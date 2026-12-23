//! herdr 狀態(raychiutw/purrdr.host#121):主機服務裡唯一請求 `session.snapshot` 的地方，並訂閱 herdr 維持各 pane 的 Agent 狀態。
//!
//! 推播、Send When Done 佇列、取檔規則與連線請求共讀這裡。同時要 snapshot 的請求共用一次讀取;讀完不快取，
//! 因為 herdr 不為每種變化(工作目錄、session)發事件。共用的讀取一定是呼叫之後才向 herdr 要的。

use crate::switch_observations::SwitchObservations;
use crate::work_signal::{MarkKind, RootKind, Work, WorkSignal};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::claude_live_session::ClaudeSessions;
use crate::codex_pane_title;
use crate::herdr_client::{HerdrClient, HerdrFailure, HerdrSubscription};
use crate::herdr_snapshot::{self, HerdrSnapshot};
use crate::protocol::AgentStatus;
use crate::shell_activity::ShellActivity;
use crate::transcript::TranscriptEnvironment;

/// herdr 讀全部狀態的方法名稱(錯誤回報也用它)。
pub(crate) const SNAPSHOT_METHOD: &str = "session.snapshot";

/// herdr 在共用 daemon 下會把別的 Pane 的 thread 報在這個 Pane 身上:標題帶 thread ID 的 Codex Pane 才問 daemon,
/// 連不上、逾時或剛失敗過就維持 herdr 的值。
struct CodexLookup {
    socket: PathBuf,
    failed_at: Arc<Mutex<Option<Instant>>>,
}

impl CodexLookup {
    async fn correct(self, snapshot: &mut HerdrSnapshot) {
        if !codex_pane_title::needs_loaded_threads(snapshot) {
            return;
        }
        if self.failed_at.lock().unwrap().is_some_and(|failed| failed.elapsed() < CODEX_RETRY_AFTER) {
            return;
        }
        match tokio::time::timeout(CODEX_LOOKUP_TIMEOUT, crate::codex_live::loaded_threads(&self.socket)).await {
            Ok(Some(loaded)) => {
                *self.failed_at.lock().unwrap() = None;
                codex_pane_title::correct(snapshot, &loaded);
            }
            _ => *self.failed_at.lock().unwrap() = Some(Instant::now()),
        }
    }
}

type SharedRead = Shared<BoxFuture<'static, Result<SnapshotRead, HerdrFailure>>>;

/// 同一次讀取的兩種形式;session 的更正兩邊都有。
#[derive(Clone)]
struct SnapshotRead {
    typed: Arc<HerdrSnapshot>,
    raw: Arc<Value>,
}

/// 最多一個進行中、一個待跑的讀取(見 [`HerdrState::typed_snapshot`])。
#[derive(Default)]
struct Reads {
    /// 已經向 herdr 要了,不再讓人加入。
    running: Option<SharedRead>,
    /// 還沒開始;呼叫者加入的是這一個。
    pending: Option<SharedRead>,
}

/// herdr 狀態;複製後共用同一份讀取。
#[derive(Clone)]
pub(crate) struct HerdrState {
    herdr: HerdrClient,
    /// 進行中與待跑的 snapshot 讀取。
    reading: Arc<Mutex<Reads>>,
    /// 建過幾次讀取;序號越大越晚向 herdr 要。
    reads: Arc<AtomicU64>,
    /// 純終端機 Pane 的工作中／閒置(raychiutw/purrdr.host#203);由 Agent 觀察者定期更新，`agents.list` 讀取。
    shell_activity: ShellActivity,
    /// Codex 共用 daemon 的 control socket(Pane 標題對應,raychiutw/purrdr.host#228);沒有就不更正。
    codex_control_socket: Option<PathBuf>,
    /// 上次問 daemon 失敗或逾時的時間:`CODEX_RETRY_AFTER` 內不再問,避免卡住的 daemon 拖慢每一次快照。
    codex_failed_at: Arc<Mutex<Option<Instant>>>,
    /// 以 Claude Code 自己的紀錄更正 session(`/branch` 後 herdr 仍報舊的,ADR-0039);沒有就不更正。
    claude: Option<ClaudeSessions>,
    requests: Option<WorkSignal>,
    /// 已確認的 Agent 控制切換(`switch_observations`);每次快照清掉 Agent 已結束或換 session 的。
    switch_observations: SwitchObservations,
}

/// 向 daemon 問已載入清單的整體上限(連線、握手與翻頁合計)。
const CODEX_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
/// 問 daemon 失敗或逾時之後,多久內不再問。
const CODEX_RETRY_AFTER: Duration = Duration::from_secs(10);

impl HerdrState {
    pub(crate) fn new(herdr: HerdrClient) -> Self {
        HerdrState {
            herdr,
            reading: Arc::default(),
            reads: Arc::default(),
            shell_activity: ShellActivity::default(),
            codex_control_socket: None,
            codex_failed_at: Arc::new(Mutex::new(None)),
            claude: None,
            requests: None,
            switch_observations: SwitchObservations::default(),
        }
    }

    /// 每個 snapshot 呼叫者排進讀取時記一次。
    pub(crate) fn with_work_signal(mut self, signal: WorkSignal) -> Self {
        self.requests = Some(signal);
        self
    }

    /// 以 Codex 共用 daemon 的已載入 thread 更正快照裡 Codex 的 `agent_session`(ADR-0028)。
    pub(crate) fn with_codex_control_socket(mut self, socket: PathBuf) -> Self {
        self.codex_control_socket = Some(socket);
        self
    }

    /// 以 Claude Code 的 session 紀錄更正快照裡 Claude 的 `agent_session`(ADR-0039)。
    pub(crate) fn with_claude_sessions(mut self, environment: TranscriptEnvironment) -> Self {
        self.claude = Some(ClaudeSessions::new(environment));
        self
    }

    /// 更正讓某個 Pane 的 session 改變時收到它的 pane_id。
    pub(crate) fn session_changes(&self) -> Option<broadcast::Receiver<String>> {
        self.claude.as_ref().map(ClaudeSessions::changes)
    }

    pub(crate) fn switch_observations(&self) -> &SwitchObservations {
        &self.switch_observations
    }

    pub(crate) fn shell_activity(&self) -> &ShellActivity {
        &self.shell_activity
    }

    /// 送其他 herdr 請求(讀畫面、送 prompt)用的 client。
    pub(crate) fn client(&self) -> &HerdrClient {
        &self.herdr
    }

    /// herdr 的 snapshot(`session.snapshot` 的 `result`),一定是呼叫**之後**才向 herdr 要的
    /// (raychiutw/purrdr.host#434):事件之後的重讀、依它做決定(送不送字或鍵)都靠這一點。
    ///
    /// 已經開始的讀取不讓後到者加入;後到者共用下一次,它等進行中的讀取結束才開始。所以最多一個進行中、一個待跑,
    /// 大量同時的請求只多讀一次。
    pub(crate) async fn typed_snapshot(&self) -> Result<Arc<HerdrSnapshot>, HerdrFailure> {
        self.read().await.map(|read| read.typed)
    }

    /// [`HerdrState::typed_snapshot`] 的原始 JSON。
    pub(crate) async fn snapshot(&self) -> Result<Value, HerdrFailure> {
        self.read().await.map(|read| (*read.raw).clone())
    }

    async fn read(&self) -> Result<SnapshotRead, HerdrFailure> {
        let read = {
            let mut reads = self.reading.lock().unwrap();
            reads.pending.get_or_insert_with(|| self.new_read()).clone()
        };
        if let Some(signal) = &self.requests {
            signal.mark(MarkKind::SnapshotRequest);
        }
        let result = read.clone().await;
        // 讀完就放掉,不把 snapshot 留在記憶體。
        {
            let mut reads = self.reading.lock().unwrap();
            if reads.running.as_ref().is_some_and(|running| running.ptr_eq(&read)) {
                reads.running = None;
            }
        }
        result
    }

    /// 排在下一個的讀取:第一次 poll 時等進行中的那一次結束,把自己從「待跑」改成「進行中」,才向 herdr 要。
    fn new_read(&self) -> SharedRead {
        let (reading, generations) = (self.reading.clone(), self.reads.clone());
        // 更正放在共用的讀取裡:同時要 snapshot 的請求只問一次 daemon。
        let (herdr, codex, claude) = (self.herdr.clone(), self.codex_lookup(), self.claude.clone());
        let observations = self.switch_observations.clone();
        async move {
            let previous = reading.lock().unwrap().running.clone();
            if let Some(previous) = previous {
                // 結果不重要:它是在這次的呼叫者呼叫之前要的。
                let _ = previous.await;
            }
            {
                let mut reads = reading.lock().unwrap();
                reads.running = reads.pending.take();
            }
            // 序號越大越晚向 herdr 要。
            let generation = generations.fetch_add(1, Ordering::Relaxed) + 1;
            let mut raw = herdr.request(SNAPSHOT_METHOD, json!({})).await?;
            let reported = HerdrSnapshot::parse(&raw);
            let mut snapshot = reported.clone();
            if let Some(codex) = codex {
                codex.correct(&mut snapshot).await;
            }
            if let Some(claude) = claude {
                claude.correct(&herdr, &mut snapshot, generation).await;
            }
            observations.retain(&snapshot);
            snapshot.write_sessions(&reported, &mut raw);
            Ok(SnapshotRead {
                typed: Arc::new(snapshot),
                raw: Arc::new(raw),
            })
        }
        .boxed()
        .shared()
    }

    fn codex_lookup(&self) -> Option<CodexLookup> {
        Some(CodexLookup {
            socket: self.codex_control_socket.clone()?,
            failed_at: self.codex_failed_at.clone(),
        })
    }
    /// 開始訂閱 herdr 的 Agent 狀態:逐一 pane 訂閱(pane 增減時重新訂閱、斷線退避重連),每次訂閱上後以 snapshot 對帳。
    /// 收到的一方 drop 時停止。
    /// 每個事件帶一份 `Event` 工作的 guard(#354):事件**產生時**就開始,由處理它的一方 `finish`,所以「已產生、還沒處理完」不會被誤判為閒置。
    pub(crate) fn track(&self, options: TrackOptions, signal: WorkSignal) -> (mpsc::UnboundedReceiver<(StateEvent, Work)>, AbortOnDrop) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let state = self.clone();
        (
            receiver,
            AbortOnDrop(tokio::spawn(async move { state.run_tracking(options, sender, signal).await })),
        )
    }

    async fn run_tracking(self, options: TrackOptions, events: mpsc::UnboundedSender<(StateEvent, Work)>, signal: WorkSignal) {
        // 決定要重新訂閱的當下就開始、交給重新訂閱後的 `Subscribed`:事件還沒產生的空檔也算進行中。
        let mut pending: Option<Work> = None;
        let mut statuses: HashMap<String, AgentStatus> = HashMap::new();
        // 上次回報的各 pane 格數。
        let mut sizes = PaneSizes::new();
        let mut delay = options.reconnect_initial;
        // 上一輪是因 pane 增減而重新訂閱。
        let mut resubscribing = false;
        loop {
            if let Some((subscription, subscribed_panes)) = self.subscribe_to_panes().await {
                delay = options.reconnect_initial;
                let mut panes_changed = false;
                // 對帳用的 snapshot 在訂閱成功之後才向 herdr 要(typed_snapshot() 保證):之前的轉換在 snapshot 裡、之後的在訂閱裡,不會漏掉。
                let reconciliation = self.typed_snapshot().await.ok().map(|snapshot| {
                    // 讀 snapshot 到訂閱之間新開或關掉的 pane:訂閱沒涵蓋，重新訂閱。
                    panes_changed = snapshot_panes(&snapshot) != subscribed_panes;
                    let current = snapshot_statuses(&snapshot);
                    let previous = std::mem::replace(&mut statuses, current.clone());
                    sizes = pane_sizes(&snapshot);
                    Reconciliation {
                        previous,
                        current,
                        panes: sizes.clone(),
                        targets: pane_targets(&snapshot),
                    }
                });
                if events
                    .send((
                        StateEvent::Subscribed {
                            reconciliation,
                            after_resubscribe: resubscribing,
                        },
                        pending.take().unwrap_or_else(|| signal.begin(RootKind::Event)),
                    ))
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
                                pending.get_or_insert_with(|| signal.begin(RootKind::Event));
                                signal.mark(MarkKind::HerdrLine);
                                continue;
                            };
                            let previous = statuses.insert(pane_id.clone(), status);
                            if events.send((StateEvent::Changed { pane_id, previous, status, agent }, signal.begin(RootKind::Event))).is_err() {
                                return;
                            }
                            // 這一行處理完(它產生的事件已帶著 guard 進了 channel):測試拿行數對 FakeHerdr 送出的行數。
                            signal.mark(MarkKind::HerdrLine);
                        }
                        _ = checks.tick() => {
                            // herdr 不一定為每個新 pane 發事件(例如新 workspace 的第一個 pane):定時比對一次。
                            if let Ok(snapshot) = self.typed_snapshot().await {
                                if snapshot_panes(&snapshot) != subscribed_panes {
                                    panes_changed = true;
                                    pending.get_or_insert_with(|| signal.begin(RootKind::Event));
                                } else if pane_sizes(&snapshot) != sizes {
                                    // pane 沒增減、只改了格數(調整版面):常駐觀察者要以新格數重開(raychiutw/purrdr.host#202)。
                                    sizes = pane_sizes(&snapshot);
                                    if events.send((StateEvent::PanesResized { panes: sizes.clone(), targets: pane_targets(&snapshot) }, signal.begin(RootKind::Event))).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
                resubscribing = panes_changed;
                if panes_changed {
                    pending.get_or_insert_with(|| signal.begin(RootKind::Event));
                    continue;
                }
            }
            resubscribing = false;
            if events
                .send((StateEvent::Lost, pending.take().unwrap_or_else(|| signal.begin(RootKind::Event))))
                .is_err()
            {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(options.reconnect_maximum);
        }
    }

    /// herdr 0.9.5 的 `pane.agent_status_changed` 只能逐一 pane 訂閱(必須帶 `pane_id`,raychiutw/purrdr.host#71):
    /// 讀 snapshot 的 pane,訂閱每個 pane 的狀態變化，加上不必指定 pane 的 `pane.created`／`pane.closed`。
    async fn subscribe_to_panes(&self) -> Option<(HerdrSubscription, BTreeSet<String>)> {
        // 訂閱後的對帳會比對 pane,不一致就重新訂閱。
        let snapshot = self.typed_snapshot().await.ok()?;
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
        previous: Option<AgentStatus>,
        status: AgentStatus,
        /// 事件帶的 herdr agent 名稱(如 `claude`);沒帶時 None。
        agent: Option<String>,
    },
    /// pane 沒增減，格數變了(定時比對 snapshot 時發現)。
    PanesResized { panes: PaneSizes, targets: HashSet<String> },
    /// herdr 結束訂閱或訂閱不上，退避後重連。
    Lost,
}

/// 各 pane 的格數(pane id → (欄, 列)),取自 snapshot 的版面。
pub(crate) type PaneSizes = BTreeMap<String, (usize, usize)>;

/// 對帳前後各 pane 的 Agent 狀態(pane id → `agent_status`)。
#[derive(Debug)]
pub(crate) struct Reconciliation {
    pub previous: HashMap<String, AgentStatus>,
    pub current: HashMap<String, AgentStatus>,
    /// snapshot 裡所有 pane 與格數(常駐觀察者依此補起或收掉，raychiutw/purrdr.host#202)。
    pub panes: PaneSizes,
    /// snapshot 裡所有 pane 的 pane id 與 terminal id:app 開終端機串流可以用兩種 id,model 依這個決定還在不在。
    pub targets: HashSet<String>,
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

fn snapshot_statuses(snapshot: &HerdrSnapshot) -> HashMap<String, AgentStatus> {
    snapshot
        .agents
        .iter()
        .filter_map(|agent| Some((agent.pane_id.clone()?, agent.agent_status?)))
        .collect()
}

/// snapshot 裡所有 pane 的 id(不論有沒有 Agent)。
fn snapshot_panes(snapshot: &HerdrSnapshot) -> BTreeSet<String> {
    snapshot.panes.iter().filter_map(|pane| pane.pane_id.clone()).collect()
}

/// pane 沒出現在版面時的格數(herdr 的預設終端機寬度;列數取 `scroll.viewport_rows`)。
const FALLBACK_COLUMNS: usize = 80;
const FALLBACK_ROWS: usize = 24;

/// snapshot 裡每個 pane 的格數:取 `layouts[].panes[].rect`(herdr 0.9.5 的實際 pane 大小);
/// 版面沒有這個 pane 時欄數用 80、列數用 `scroll.viewport_rows`。
pub(crate) fn pane_sizes(snapshot: &HerdrSnapshot) -> PaneSizes {
    let rects: HashMap<&str, (usize, usize)> = snapshot
        .layouts
        .iter()
        .flat_map(|layout| &layout.panes)
        .filter_map(|pane| Some((pane.pane_id.as_deref()?, (as_size(pane.rect.width)?, as_size(pane.rect.height)?))))
        .collect();
    snapshot
        .panes
        .iter()
        .filter_map(|pane| {
            let pane_id = pane.pane_id.as_deref()?;
            let size = rects
                .get(pane_id)
                .copied()
                .unwrap_or_else(|| (FALLBACK_COLUMNS, as_size(pane.viewport_rows).unwrap_or(FALLBACK_ROWS)));
            Some((pane_id.to_owned(), size))
        })
        .collect()
}

/// snapshot 裡所有 pane 的 pane id 與 terminal id(常駐 model 與串流 model 的 key 都是其中之一)。
pub(crate) fn pane_targets(snapshot: &HerdrSnapshot) -> HashSet<String> {
    snapshot
        .panes
        .iter()
        .flat_map(|pane| [&pane.pane_id, &pane.terminal_id])
        .flatten()
        .cloned()
        .collect()
}

fn as_size(value: Option<impl TryInto<usize>>) -> Option<usize> {
    value.and_then(|value| value.try_into().ok()).filter(|&value| value > 0)
}

fn status_change(event: &Value) -> Option<(String, AgentStatus, Option<String>)> {
    if event["event"] != "pane.agent_status_changed" {
        return None;
    }
    let data = &event["data"];
    Some((
        data["pane_id"].as_str()?.to_owned(),
        herdr_snapshot::agent_status(data["agent_status"].as_str()?),
        data["agent"].as_str().map(str::to_owned),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_sizes_come_from_the_layout_rect_with_a_fallback() {
        // herdr 0.9.5 實測的 snapshot 形狀:版面的 rect 是 pane 的實際格數。
        let snapshot = json!({"snapshot": {
            "layouts": [{"tab_id": "w1:t1", "panes": [{"pane_id": "w1:p1", "rect": {"x": 0, "y": 0, "width": 120, "height": 40}}]}],
            "panes": [
                {"pane_id": "w1:p1", "scroll": {"viewport_rows": 40}},
                {"pane_id": "w1:p2", "scroll": {"viewport_rows": 32}},
                {"pane_id": "w1:p3"},
            ],
        }});
        assert_eq!(
            pane_sizes(&HerdrSnapshot::parse(&snapshot)),
            PaneSizes::from([("w1:p1".to_owned(), (120, 40)), ("w1:p2".to_owned(), (80, 32)), ("w1:p3".to_owned(), (80, 24))])
        );
    }

    #[test]
    fn pane_targets_has_every_pane_id_and_terminal_id_in_the_snapshot() {
        let snapshot = json!({"snapshot": {"panes": [
            {"pane_id": "w1:p1", "terminal_id": "term_a"},
            {"pane_id": "w1:p2"},
            {"terminal_id": "term_orphan"},
        ]}});
        assert_eq!(
            pane_targets(&HerdrSnapshot::parse(&snapshot)),
            HashSet::from(["w1:p1".to_owned(), "term_a".to_owned(), "w1:p2".to_owned(), "term_orphan".to_owned()])
        );
        assert!(pane_targets(&HerdrSnapshot::default()).is_empty());
    }
}
