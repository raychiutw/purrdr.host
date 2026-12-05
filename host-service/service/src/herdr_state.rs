//! herdr 狀態(raychiutw/purrdr.host#121):主機服務裡唯一請求 `session.snapshot` 的地方，並訂閱 herdr 維持各 pane 的 Agent 狀態。
//!
//! 推播、Send When Done 佇列、取檔規則與連線請求共讀這裡。同時要 snapshot 的請求共用一次讀取;讀完不快取，
//! 因為 herdr 不為每種變化(工作目錄、session)發事件。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::herdr_client::{HerdrClient, HerdrFailure, HerdrSubscription};
use crate::shell_activity::ShellActivity;

/// herdr 讀全部狀態的方法名稱(錯誤回報也用它)。
pub(crate) const SNAPSHOT_METHOD: &str = "session.snapshot";

type SharedRead = Shared<BoxFuture<'static, Result<Arc<Value>, HerdrFailure>>>;

/// herdr 狀態;複製後共用同一份讀取。
#[derive(Clone)]
pub(crate) struct HerdrState {
    herdr: HerdrClient,
    /// 進行中的 snapshot 讀取;後到的請求等同一份結果。
    reading: Arc<Mutex<Option<SharedRead>>>,
    /// 純終端機 Pane 的工作中／閒置(raychiutw/purrdr.host#203);由 Agent 觀察者定期更新，`agents.list` 讀取。
    shell_activity: ShellActivity,
}

impl HerdrState {
    pub(crate) fn new(herdr: HerdrClient) -> Self {
        HerdrState {
            herdr,
            reading: Arc::new(Mutex::new(None)),
            shell_activity: ShellActivity::default(),
        }
    }

    pub(crate) fn shell_activity(&self) -> &ShellActivity {
        &self.shell_activity
    }

    /// 送其他 herdr 請求(讀畫面、送 prompt)用的 client。
    pub(crate) fn client(&self) -> &HerdrClient {
        &self.herdr
    }

    /// herdr 目前的 snapshot(`session.snapshot` 的 `result`);已有讀取進行中時共用它的結果。
    pub(crate) async fn snapshot(&self) -> Result<Value, HerdrFailure> {
        let read = {
            let mut reading = self.reading.lock().unwrap();
            reading
                .get_or_insert_with(|| {
                    let herdr = self.herdr.clone();
                    async move { herdr.request(SNAPSHOT_METHOD, json!({})).await.map(Arc::new) }.boxed().shared()
                })
                .clone()
        };
        let result = read.clone().await;
        // 讀完就不再共用：之後的請求重新讀。
        let mut reading = self.reading.lock().unwrap();
        if reading.as_ref().is_some_and(|current| current.ptr_eq(&read)) {
            *reading = None;
        }
        result.map(|snapshot| (*snapshot).clone())
    }
    /// 開始訂閱 herdr 的 Agent 狀態:逐一 pane 訂閱(pane 增減時重新訂閱、斷線退避重連),每次訂閱上後以 snapshot 對帳。
    /// 收到的一方 drop 時停止。
    pub(crate) fn track(&self, options: TrackOptions) -> (mpsc::UnboundedReceiver<StateEvent>, AbortOnDrop) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let state = self.clone();
        (receiver, AbortOnDrop(tokio::spawn(async move { state.run_tracking(options, sender).await })))
    }

    async fn run_tracking(self, options: TrackOptions, events: mpsc::UnboundedSender<StateEvent>) {
        let mut statuses: HashMap<String, String> = HashMap::new();
        let mut delay = options.reconnect_initial;
        // 上一輪是因 pane 增減而重新訂閱。
        let mut resubscribing = false;
        loop {
            if let Some((subscription, subscribed_panes)) = self.subscribe_to_panes().await {
                delay = options.reconnect_initial;
                let mut panes_changed = false;
                // 訂閱之後才讀 snapshot:中間的轉換會在訂閱裡，不會漏掉。
                let reconciliation = self.snapshot().await.ok().map(|snapshot| {
                    // 讀 snapshot 到訂閱之間新開或關掉的 pane:訂閱沒涵蓋，重新訂閱。
                    panes_changed = snapshot_panes(&snapshot) != subscribed_panes;
                    let current = snapshot_statuses(&snapshot);
                    let previous = std::mem::replace(&mut statuses, current.clone());
                    Reconciliation { previous, current }
                });
                if events
                    .send(StateEvent::Subscribed {
                        reconciliation,
                        after_resubscribe: resubscribing,
                    })
                    .is_err()
                {
                    return;
                }
                let (mut herdr_events, reader) = read_events(subscription);
                let _reader = AbortOnDrop(reader);
                let mut checks = check_interval(options.pane_check_interval);
                while !panes_changed {
                    tokio::select! {
                        event = herdr_events.recv() => {
                            let Some(event) = event else { break };
                            // 訂閱裡除了 Agent 狀態只有 pane 新增／關閉;不比對事件名稱(herdr 有 `pane.x` 與 `pane_x` 兩種寫法)。
                            let Some((pane_id, status, agent)) = status_change(&event) else {
                                panes_changed = true;
                                continue;
                            };
                            let previous = statuses.insert(pane_id.clone(), status.clone());
                            if events.send(StateEvent::Changed { pane_id, previous, status, agent }).is_err() {
                                return;
                            }
                        }
                        _ = checks.tick() => {
                            // herdr 不一定為每個新 pane 發事件(例如新 workspace 的第一個 pane):定時比對一次。
                            if let Ok(snapshot) = self.snapshot().await
                                && snapshot_panes(&snapshot) != subscribed_panes
                            {
                                panes_changed = true;
                            }
                        }
                    }
                }
                resubscribing = panes_changed;
                if panes_changed {
                    continue;
                }
            }
            resubscribing = false;
            if events.send(StateEvent::Lost).is_err() {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(options.reconnect_maximum);
        }
    }

    /// herdr 0.9.5 的 `pane.agent_status_changed` 只能逐一 pane 訂閱(必須帶 `pane_id`,raychiutw/purrdr.host#71):
    /// 讀 snapshot 的 pane,訂閱每個 pane 的狀態變化，加上不必指定 pane 的 `pane.created`／`pane.closed`。
    async fn subscribe_to_panes(&self) -> Option<(HerdrSubscription, BTreeSet<String>)> {
        let snapshot = self.snapshot().await.ok()?;
        let panes = snapshot_panes(&snapshot);
        let subscriptions: Vec<Value> = [json!({"type": "pane.created"}), json!({"type": "pane.closed"})]
            .into_iter()
            .chain(panes.iter().map(|pane_id| json!({"type": "pane.agent_status_changed", "pane_id": pane_id})))
            .collect();
        let subscription = self.herdr.subscribe(json!({ "subscriptions": subscriptions })).await.ok()?;
        Some((subscription, panes))
    }
}

/// 訂閱的時間設定。
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackOptions {
    /// 訂閱斷掉後第一次重連前等多久，之後每次加倍。
    pub reconnect_initial: Duration,
    /// 重連等待的上限。
    pub reconnect_maximum: Duration,
    /// 多久比對一次 pane 有沒有增減。
    pub pane_check_interval: Duration,
}

/// Agent 狀態的變化。
#[derive(Debug)]
pub(crate) enum StateEvent {
    /// 訂閱上了;snapshot 讀得到時附對帳結果。`after_resubscribe` 表示是 pane 增減而重新訂閱(中間沒有斷線)。
    Subscribed {
        reconciliation: Option<Reconciliation>,
        after_resubscribe: bool,
    },
    /// herdr 事件帶來的狀態轉換;`previous` 是之前記得的狀態。
    Changed {
        pane_id: String,
        previous: Option<String>,
        status: String,
        /// 事件帶的 herdr agent 名稱(如 `claude`);沒帶時 None。
        agent: Option<String>,
    },
    /// herdr 結束訂閱或訂閱不上，退避後重連。
    Lost,
}

/// 對帳前後各 pane 的 Agent 狀態(pane id → `agent_status`)。
#[derive(Debug)]
pub(crate) struct Reconciliation {
    pub previous: HashMap<String, String>,
    pub current: HashMap<String, String>,
}

/// 定時檢查用的 interval:落後時不連發，每次檢查之間一定會讓出執行緒給其他 task。
pub(crate) fn check_interval(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// drop 時中止 task。
pub(crate) struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 在另一個 task 讀訂閱(讀一行不能被中途取消),事件經 channel 交出;訂閱結束時 channel 關閉。
fn read_events(mut subscription: HerdrSubscription) -> (mpsc::UnboundedReceiver<Value>, JoinHandle<()>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        while let Ok(Some(event)) = subscription.next_event().await {
            if sender.send(event).is_err() {
                return;
            }
        }
    });
    (receiver, reader)
}

fn snapshot_statuses(snapshot: &Value) -> HashMap<String, String> {
    snapshot["snapshot"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|agent| Some((agent["pane_id"].as_str()?.to_owned(), agent["agent_status"].as_str()?.to_owned())))
        .collect()
}

/// snapshot 裡所有 pane 的 id(不論有沒有 Agent)。
fn snapshot_panes(snapshot: &Value) -> BTreeSet<String> {
    snapshot["snapshot"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pane| Some(pane["pane_id"].as_str()?.to_owned()))
        .collect()
}

fn status_change(event: &Value) -> Option<(String, String, Option<String>)> {
    if event["event"] != "pane.agent_status_changed" {
        return None;
    }
    let data = &event["data"];
    Some((
        data["pane_id"].as_str()?.to_owned(),
        data["agent_status"].as_str()?.to_owned(),
        data["agent"].as_str().map(str::to_owned),
    ))
}
