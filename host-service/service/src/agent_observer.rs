//! Agent 觀察者(raychiutw/purrdr.host#30):依 herdr 狀態 module(`herdr_state`)回報的 Agent 狀態轉換工作，不論 app 是否連線。
//!
//! 第一個用途是 Send When Done:每個 pane 一條佇列，Agent 從 working 變成 idle／done 時送出第一則
//! (經 `pane_guard` 比對 expected_session);`blocked` 之後的 idle 不算做完，session 不符時暫停並標記。
//! 佇列存在狀態資料夾，重啟後還原。另外定時讀 working Agent 的畫面指紋判斷可能卡住、看 blocked 多久提醒仍在等你
//! (raychiutw/purrdr.host#31),經推播配對送後台。觀察者不記活動紀錄與對話內容(佇列本身就是使用者要送的文字)。

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::agent_kind::AgentKind;
use crate::agent_push;
use crate::antigravity_flow::AntigravityQuestions;
use crate::attention::{Alert, AttentionDetector, REMINDER_AFTER, STUCK_AFTER};
use crate::direct_push::DirectDelivery;
use crate::herdr_snapshot::HerdrSnapshot;
use crate::herdr_state::{HerdrState, Reconciliation, StateEvent, TrackOptions, check_interval};
use crate::pane_guard::{self, GuardFailure};
use crate::pane_lock::PaneLocks;
use crate::pane_screen;
use crate::plan_usage::PlanUsage;
use crate::protocol::{AgentStatus, PaneQueue, QueueChanged, QueuePause, QueuedPrompt, ServerMessage};
use crate::resident_models::ResidentModels;
use crate::screen_requests::{ScreenPacing, ScreenRequests};
use crate::text_format::hex;
use crate::transcript::{AgentSessionInfo, TranscriptEnvironment};
use crate::update_push::HttpPushTransport;
use crate::work_signal::{ChildKind, RootKind, Work, WorkSignal};

/// 每個 pane 最多排幾則。
pub const MAXIMUM_QUEUED_PROMPTS: usize = 20;
/// 每則最多幾 bytes(與 Pane 終端機單則輸入相同)。
pub const MAXIMUM_PROMPT_BYTES: usize = 64 * 1024;
/// 查 shell Pane 前景程序的預設間隔。
pub const SHELL_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// 佇列檔名(狀態資料夾裡)。
const QUEUE_FILE: &str = "send-queue.json";

/// 觀察者的時間設定;測試以較短的值注入。
#[derive(Debug, Clone)]
pub struct ObserverOptions {
    /// herdr 訂閱斷掉後第一次重連前等多久，之後每次加倍。
    pub reconnect_initial: Duration,
    /// 重連等待的上限。
    pub reconnect_maximum: Duration,
    /// 多久讀一次 working Agent 的畫面指紋、檢查 blocked 多久(raychiutw/purrdr.host#31)。
    pub screen_check_interval: Duration,
    /// 畫面不變多久算可能卡住。
    pub stuck_after: Duration,
    /// 停在「需要你」多久再提醒。
    pub reminder_after: Duration,
    /// 多久以 herdr `pane.process_info` 查一次 shell Pane 的前景程序(raychiutw/purrdr.host#203);沒有 shell Pane 時不查。
    pub shell_check_interval: Duration,
    /// 沒有 hook 時判讀與回答畫面選單的等待與期限(raychiutw/purrdr.host#346);測試換成逐步放行的實作。
    pub screen_pacing: ScreenPacing,
}

impl Default for ObserverOptions {
    fn default() -> Self {
        ObserverOptions {
            reconnect_initial: Duration::from_secs(1),
            reconnect_maximum: Duration::from_secs(60),
            screen_check_interval: Duration::from_secs(30),
            stuck_after: STUCK_AFTER,
            reminder_after: REMINDER_AFTER,
            shell_check_interval: SHELL_CHECK_INTERVAL,
            screen_pacing: ScreenPacing::default(),
        }
    }
}

/// 佇列操作失敗的原因。
#[derive(Debug)]
pub(crate) enum QueueFailure {
    Full,
    UnknownItem,
    /// 存不了佇列檔。
    Storage(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredQueues {
    #[serde(default)]
    panes: BTreeMap<String, StoredQueue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredQueue {
    #[serde(default)]
    items: Vec<StoredPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paused: Option<QueuePause>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredPrompt {
    pub item_id: String,
    pub text: String,
    /// 送出前比對的 Agent session(必填：對象換了就不送)。
    pub expected_session: String,
}

/// Send When Done 佇列與變更通知;連線與觀察者 task 共用。
#[derive(Clone)]
pub(crate) struct AgentObserver {
    queues: Arc<Mutex<StoredQueues>>,
    file: PathBuf,
    changes: broadcast::Sender<ServerMessage>,
}

impl AgentObserver {
    /// 從狀態資料夾讀回佇列(檔案不在或壞了就從空的開始)。
    pub(crate) fn load(state_directory: &Path) -> Self {
        let file = state_directory.join(QUEUE_FILE);
        let queues = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let (changes, _) = broadcast::channel(64);
        AgentObserver {
            queues: Arc::new(Mutex::new(queues)),
            file,
            changes,
        }
    }

    /// 佇列變更的推送(queue.changed)。
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ServerMessage> {
        self.changes.subscribe()
    }

    pub(crate) fn list(&self, pane_id: Option<&str>) -> Vec<PaneQueue> {
        let queues = self.queues.lock().unwrap();
        queues
            .panes
            .iter()
            .filter(|(pane, queue)| pane_id.is_none_or(|wanted| wanted == pane.as_str()) && !queue.items.is_empty())
            .map(|(pane, queue)| pane_queue(pane, queue))
            .collect()
    }

    pub(crate) fn add(&self, pane_id: &str, text: String, expected_session: String) -> Result<String, QueueFailure> {
        let item_id = new_item_id().map_err(|error| QueueFailure::Storage(error.to_string()))?;
        self.change(pane_id, None, |queue| {
            if queue.items.len() >= MAXIMUM_QUEUED_PROMPTS {
                return Err(QueueFailure::Full);
            }
            queue.items.push(StoredPrompt {
                item_id: item_id.clone(),
                text,
                expected_session,
            });
            // 不解除暫停：暫停是因為第一則的對象換了，加在後面不會改變這件事。
            Ok(())
        })?;
        Ok(item_id)
    }

    pub(crate) fn remove(&self, pane_id: &str, item_id: &str) -> Result<(), QueueFailure> {
        self.change(pane_id, None, |queue| {
            let position = queue.items.iter().position(|item| item.item_id == item_id).ok_or(QueueFailure::UnknownItem)?;
            queue.items.remove(position);
            queue.paused = None;
            Ok(())
        })
    }

    /// `item_ids` 必須恰好是目前佇列的所有項目。
    pub(crate) fn reorder(&self, pane_id: &str, item_ids: &[String]) -> Result<(), QueueFailure> {
        self.change(pane_id, None, |queue| {
            let mut current: Vec<&str> = queue.items.iter().map(|item| item.item_id.as_str()).collect();
            let mut wanted: Vec<&str> = item_ids.iter().map(String::as_str).collect();
            current.sort_unstable();
            wanted.sort_unstable();
            if current != wanted {
                return Err(QueueFailure::UnknownItem);
            }
            let mut items = std::mem::take(&mut queue.items);
            for item_id in item_ids {
                let position = items.iter().position(|item| &item.item_id == item_id).expect("已確認是同一組 id");
                queue.items.push(items.remove(position));
            }
            queue.paused = None;
            Ok(())
        })
    }

    /// 改一個 pane 的佇列：成功時存檔並推 queue.changed;失敗時不動。
    fn change(&self, pane_id: &str, sent_item_id: Option<String>, edit: impl FnOnce(&mut StoredQueue) -> Result<(), QueueFailure>) -> Result<(), QueueFailure> {
        let mut queues = self.queues.lock().unwrap();
        let mut queue = queues.panes.get(pane_id).cloned().unwrap_or_default();
        edit(&mut queue)?;
        let mut updated = queues.clone();
        if queue.items.is_empty() {
            updated.panes.remove(pane_id);
        } else {
            updated.panes.insert(pane_id.to_owned(), queue.clone());
        }
        save(&self.file, &updated).map_err(|error| QueueFailure::Storage(error.to_string()))?;
        *queues = updated;
        let _ = self.changes.send(ServerMessage::QueueChanged(QueueChanged {
            queue: pane_queue(pane_id, &queue),
            sent_item_id,
        }));
        Ok(())
    }

    /// 這個 pane 下一則要送的(暫停時沒有)。
    fn next(&self, pane_id: &str) -> Option<StoredPrompt> {
        let queues = self.queues.lock().unwrap();
        let queue = queues.panes.get(pane_id)?;
        if queue.paused.is_some() {
            return None;
        }
        queue.items.first().cloned()
    }
}

fn pane_queue(pane_id: &str, queue: &StoredQueue) -> PaneQueue {
    PaneQueue {
        pane_id: pane_id.to_owned(),
        items: queue
            .items
            .iter()
            .map(|item| QueuedPrompt {
                item_id: item.item_id.clone(),
                text: item.text.clone(),
                expected_session: item.expected_session.clone(),
            })
            .collect(),
        paused: queue.paused,
    }
}

/// 先寫暫存檔再改名，中途失敗不會留下半個檔案。
fn save(file: &Path, queues: &StoredQueues) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(queues).map_err(std::io::Error::other)?)?;
    std::fs::rename(&temporary, file)
}

fn new_item_id() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes)?;
    Ok(hex(&bytes))
}

/// 啟動常駐 task:依 herdr 狀態 module 回報的狀態轉換送出佇列，並定時檢查卡住與仍在等你。
/// `home` 是推播配對(`~/.purrdr/push-*`)所在的家目錄;None 時不推播。
/// `direct` 不為 None 時，轉換成 blocked／done 也由主機服務直接推播(raychiutw/purrdr.host#48):
/// 每個檢查週期(預設 30 秒)重新判斷能不能送(舊版外掛在就不送)並更新 lease,訂閱斷掉時收回 lease。
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn(
    state: HerdrState,
    observer: AgentObserver,
    pane_locks: PaneLocks,
    options: ObserverOptions,
    home: Option<PathBuf>,
    direct: Option<DirectDelivery>,
    plan_usage: PlanUsage,
    antigravity_questions: AntigravityQuestions,
    screen_requests: ScreenRequests,
    transcripts: TranscriptEnvironment,
    mut resident: ResidentModels,
    signal: WorkSignal,
) -> JoinHandle<()> {
    let queue = QueueSender {
        state: state.clone(),
        observer,
        pane_locks,
        home: home.clone(),
        waiting: Arc::default(),
    };
    tokio::spawn(async move {
        // 上次異常結束可能留下還新鮮的 lease;先收回，確定能送了才重新宣告。
        if let Some(direct) = &direct {
            direct.release();
        }
        let (mut state_events, _tracking) = state.track(
            TrackOptions {
                reconnect_initial: options.reconnect_initial,
                reconnect_maximum: options.reconnect_maximum,
                pane_check_interval: options.screen_check_interval,
            },
            signal.clone(),
        );
        let mut attention = AttentionDetector::new(options.stuck_after, options.reminder_after);
        let mut sending = false;
        let mut subscribed = false;
        // 第一次檢查在一個週期之後(不在剛訂閱時就查)。
        let mut shell_checks = shell_check_interval(options.shell_check_interval);
        let mut checks = check_interval(options.screen_check_interval);
        loop {
            tokio::select! {
                event = state_events.recv() => {
                    // guard 由事件追蹤端在事件產生時就開始、跟著事件過來:這個事件的處理(含它派出去的推播與用量查詢)做完才算一筆(#354)。
                    let Some((event, work)) = event else { return };
                    match event {
                        StateEvent::Subscribed { reconciliation, after_resubscribe } => {
                            if let Some(reconciliation) = reconciliation {
                                // 訂閱前就在等的 Pane(主機服務重啟)也要判讀。
                                for (pane_id, status) in &reconciliation.current {
                                    if *status == AgentStatus::Blocked {
                                        screen_requests.status_changed(pane_id, AgentStatus::Blocked);
                                    }
                                }
                                // 每個 Pane 的常駐 terminal model(raychiutw/purrdr.host#202):補起新的、收掉關掉的。
                                resident.reconcile(&reconciliation.panes, &reconciliation.targets);
                                reconcile(&state, &queue, &mut attention, reconciliation, after_resubscribe, home.as_deref(), &work);
                            }
                            sending = match &direct {
                                Some(direct) => direct.refresh().await,
                                None => false,
                            };
                            subscribed = true;
                            checks = check_interval(options.screen_check_interval);
                            shell_checks = shell_check_interval(options.shell_check_interval);
                        }
                        StateEvent::Changed { pane_id, previous, status, agent } => {
                            let now = Instant::now();
                            // 要在 status() 之前算:done 的期間會把開始時間清掉。
                            let work_seconds = if status == AgentStatus::Done { attention.finish_work(&pane_id, now) } else { None };
                            attention.status(&pane_id, status_name(status), now);
                            // Antigravity 的提問沒有 hook:blocked 時讀對話紀錄找題目(只處理 agy 的 pane)。
                            if agent.as_deref().is_none_or(|name| AgentKind::from_herdr(name) == Some(AgentKind::Antigravity)) {
                                antigravity_questions.status_changed(&pane_id, status_name(status));
                            }
                            // 沒有 hook 時由主機判讀畫面(raychiutw/purrdr.host#346);有 hook 的請求先到就不重複。
                            screen_requests.status_changed(&pane_id, status);
                            if previous == Some(AgentStatus::Working) && is_finished(status) {
                                queue.send_next(&pane_id, &work);
                                // 做完一輪才查用量(不定時查);另開 task,查詢慢不擋事件處理。
                                if let Some(kind) = agent.as_deref().and_then(AgentKind::from_herdr) {
                                    let plan_usage = plan_usage.clone();
                                    let round = work.child(ChildKind::UsageRound);
                                    tokio::spawn(async move {
                                        plan_usage.after_round(kind, &round).await;
                                        round.finish();
                                    });
                                }
                            }
                            // 只在「事件」上送、狀態有變才送;重連後的對帳不補送(斷線期間可能已由外掛接手)。
                            if sending
                                && previous != Some(status)
                                && let Some(kind) = direct_status(status)
                                && let Some(home) = home.as_deref()
                            {
                                let (state, home, transcripts) = (state.clone(), home.to_owned(), transcripts.clone());
                                let push_work = work.child(ChildKind::Push);
                                tokio::spawn(async move {
                                    push(&state, &home, &pane_id, kind, work_seconds, false, Some(&transcripts)).await;
                                    push_work.finish();
                                });
                            }
                        }
                        StateEvent::PanesResized { panes, targets } => resident.reconcile(&panes, &targets),
                        StateEvent::Lost => {
                            // 沒有人在觀察，收回 lease 讓外掛接手。
                            subscribed = false;
                            sending = false;
                            state.shell_activity().clear();
                            if let Some(direct) = &direct {
                                direct.release();
                            }
                        }
                    }
                    work.finish();
                }
                _ = checks.tick(), if subscribed => {
                    // 一輪定時檢查(含它派出去的推播)做完才算一筆 `check`。
                    let work = signal.begin(RootKind::Check);
                    if let Some(direct) = &direct {
                        sending = direct.refresh().await;
                    }
                    check_attention(&state, &mut attention, home.as_deref(), &work).await;
                    work.finish();
                }
                _ = shell_checks.tick(), if subscribed => {
                    let work = signal.begin(RootKind::ShellCheck);
                    check_shell_panes(&state, sending, home.as_deref(), &work).await;
                    work.finish();
                }
            }
        }
    })
}

/// 訂閱上後的對帳：重新訂閱空檔裡變成 blocked／done 的補推播，斷線期間做完的 Agent 照樣送出佇列。
fn reconcile(
    state: &HerdrState,
    queue: &QueueSender,
    attention: &mut AttentionDetector,
    reconciliation: Reconciliation,
    after_resubscribe: bool,
    home: Option<&Path>,
    work: &Work,
) {
    let Reconciliation { previous, current, .. } = reconciliation;
    // 重新訂閱的空檔裡變成 blocked／done 的 pane:外掛看到 lease 會讓位，所以由主機服務補送。
    if after_resubscribe && let Some(home) = home {
        for (pane_id, status) in &current {
            if previous.get(pane_id) != Some(status)
                && let Some(kind) = direct_status(*status)
            {
                let (state, home, pane_id) = (state.clone(), home.to_owned(), pane_id.clone());
                let push_work = work.child(ChildKind::Push);
                tokio::spawn(async move {
                    push(&state, &home, &pane_id, kind, None, false, None).await;
                    push_work.finish();
                });
            }
        }
    }
    for (pane_id, status) in &current {
        attention.snapshot_status(pane_id, status_name(*status), Instant::now());
    }
    let finished: Vec<&String> = current
        .iter()
        .filter(|(pane_id, status)| previous.get(*pane_id) == Some(&AgentStatus::Working) && is_finished(**status))
        .map(|(pane_id, _)| pane_id)
        .collect();
    for pane_id in finished {
        queue.send_next(pane_id, work);
    }
}

/// working 的 Agent 讀畫面指紋判斷可能卡住;blocked 夠久的提醒仍在等你。
async fn check_attention(state: &HerdrState, attention: &mut AttentionDetector, home: Option<&Path>, work: &Work) {
    let mut alerts = Vec::new();
    for pane_id in attention.working_panes() {
        if let Ok(fingerprint) = pane_screen::current_fingerprint(state.client(), &pane_id).await
            && attention.screen(&pane_id, &fingerprint, Instant::now()) == Some(Alert::Stuck)
        {
            alerts.push((pane_id, "stuck"));
        }
    }
    alerts.extend(attention.reminders(Instant::now()).into_iter().map(|pane_id| (pane_id, "reminder")));
    let Some(home) = home else {
        return;
    };
    // 另開 task 送：後台慢的時候不擋住 Send When Done 的事件處理。
    for (pane_id, status) in alerts {
        let (state, home) = (state.clone(), home.to_owned());
        let push_work = work.child(ChildKind::Push);
        tokio::spawn(async move {
            push(&state, &home, &pane_id, status, None, false, None).await;
            push_work.finish();
        });
    }
}

/// 第一次檢查在一個週期之後的 interval。
fn shell_check_interval(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// 查一輪 shell Pane 的前景程序(raychiutw/purrdr.host#203);跑了一陣子的指令回到 shell 時沿用既有的 `done` 推播。
/// 沒有 shell Pane 時只讀 snapshot，不問 `pane.process_info`。
async fn check_shell_panes(state: &HerdrState, sending: bool, home: Option<&Path>, work: &Work) {
    let Ok(snapshot) = state.snapshot().await else {
        return;
    };
    // 整輪有時間上限:herdr 卡住時不長時間擋住事件處理。
    let Ok(finished) = tokio::time::timeout(Duration::from_secs(10), state.shell_activity().check(state.client(), &snapshot, Instant::now())).await else {
        return;
    };
    // 與 Agent 的 done 一樣:只在主機服務負責送(沒有舊版外掛搶著送)時推。
    let Some(home) = home.filter(|_| sending) else {
        return;
    };
    for command in finished {
        let (state, home) = (state.clone(), home.to_owned());
        let push_work = work.child(ChildKind::Push);
        tokio::spawn(async move {
            push(&state, &home, &command.pane_id, "done", Some(command.busy_for.as_secs()), true, None).await;
            push_work.finish();
        });
    }
}

/// `is_shell_completion` 只有 shell Pane 指令跑完的 done 為 true(#246,讓關了 shell_done 的裝置跳過)。
/// 推播一則 Agent 狀態:workspace 名稱與 session(靜音比對)取自當下的 snapshot。
/// `transcripts` 不為 None 且狀態是 done／blocked 時，開了「帶內容」的裝置會多帶最後回覆的開頭(raychiutw/purrdr.host#215)。
#[allow(clippy::too_many_arguments)]
async fn push(
    state: &HerdrState,
    home: &Path,
    pane_id: &str,
    status: &'static str,
    work_seconds: Option<u64>,
    is_shell_completion: bool,
    transcripts: Option<&TranscriptEnvironment>,
) {
    let Ok(snapshot) = state.snapshot().await else {
        return;
    };
    let session = snapshot.session_id(pane_id).map(str::to_owned);
    let Some(workspace) = workspace_label(&snapshot, pane_id) else {
        return;
    };
    let tab = tab_name(&snapshot, pane_id);
    let source = transcripts.and_then(|environment| Some((environment.clone(), snapshot.agent(pane_id)?.session_info()?)));
    let (home, pane_id) = (home.to_owned(), pane_id.to_owned());
    let _ = tokio::task::spawn_blocking(move || {
        let mut preview_source = move || {
            let (environment, info) = source.as_ref()?;
            last_reply(environment, info)
        };
        agent_push::send(
            &home,
            &mut HttpPushTransport::default(),
            status,
            &workspace,
            &pane_id,
            session.as_deref(),
            tab.as_deref(),
            work_seconds,
            is_shell_completion,
            &mut preview_source,
        );
    })
    .await;
}

/// Agent 對話紀錄裡最後一則訊息的文字;最後一則是使用者的(Agent 還沒回覆)或讀不到時 None。
fn last_reply(environment: &TranscriptEnvironment, info: &AgentSessionInfo) -> Option<String> {
    let kind = AgentKind::from_herdr(&info.agent)?;
    let path = crate::transcript::locate(environment, info).ok()?;
    let preview = crate::conversation::preview(&path, kind, String::new(), None).ok()?;
    if preview.is_from_user != Some(false) {
        return None;
    }
    preview.text
}

/// pane 所在 workspace 的名稱(沒有名稱時用 workspace id,同主機外掛)。
fn workspace_label(snapshot: &HerdrSnapshot, pane_id: &str) -> Option<String> {
    let workspace_id = snapshot.pane(pane_id)?.workspace_id.as_ref()?;
    let label = snapshot
        .workspaces
        .iter()
        .find(|workspace| workspace.workspace_id.as_ref() == Some(workspace_id))
        .and_then(|workspace| workspace.label.as_ref())
        .filter(|label| !label.is_empty());
    Some(label.unwrap_or(workspace_id).clone())
}

/// 推播的 `tab`(與主機外掛相同):pane 所在 Tab 的名稱，沒有就用該 pane 的 Agent 名稱，都沒有就 None。
/// herdr 沒命名的 Tab 預設叫順序號(`1`、`2`…),不是使用者取的名字，視為沒有。不取終端機標題(可能含對話內容)。
/// 規則順序(`notify.sh`、`notify.ps1` 相同):修頭尾空白 → 最多 100 個 UTF-16 單位 → 不切開代理對 → 截斷後再修尾端空白。
fn tab_name(snapshot: &HerdrSnapshot, pane_id: &str) -> Option<String> {
    let agent = snapshot.pane(pane_id)?;
    let label = snapshot
        .tabs
        .iter()
        .find(|tab| tab.tab_id == agent.tab_id)
        .and_then(|tab| tab.label.as_deref())
        .map(str::trim)
        .filter(|label| !label.is_empty() && !label.bytes().all(|byte| byte.is_ascii_digit()));
    let name = label.or_else(|| agent.agent.as_deref().map(str::trim).filter(|name| !name.is_empty()))?;
    Some(cut_to_utf16_units(name, MAX_TAB_UTF16_UNITS).trim_end().to_owned())
}

/// 後台 `/v1/push` 的 `tab` 欄位長度上限:100 字元(超過回 400)。
/// 以 UTF-16 單位計(JavaScript 的 `length`):不管後台怎麼數字元，單位數不超過 100 就一定不超過 100 字元。
pub(crate) const MAX_TAB_UTF16_UNITS: usize = 100;

/// 取最多 `limit` 個 UTF-16 單位的開頭:一個字元(如 emoji 的代理對佔 2 個單位)放不下就整個捨棄，不切開。
pub(crate) fn cut_to_utf16_units(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

/// 由主機服務直接推播的狀態(與主機外掛相同:需要你、完成)。
pub(crate) fn direct_status(status: AgentStatus) -> Option<&'static str> {
    match status {
        AgentStatus::Blocked | AgentStatus::Done => Some(status_name(status)),
        _ => None,
    }
}

/// Agent 做完了(working 之後變成這些狀態才送佇列)。
pub(crate) fn is_finished(status: AgentStatus) -> bool {
    matches!(status, AgentStatus::Idle | AgentStatus::Done)
}

pub(crate) fn status_name(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "idle",
        AgentStatus::Working => "working",
        AgentStatus::Blocked => "blocked",
        AgentStatus::Done => "done",
        AgentStatus::Unknown => "unknown",
        AgentStatus::Unrecognized => "unrecognized",
    }
}

pub(crate) enum QueuedDelivery {
    Sent,
    SessionChanged,
    Unconfirmed,
    NotSent,
}

pub(crate) async fn send_first<D>(observer: &AgentObserver, pane_id: &str, deliver: impl FnOnce(StoredPrompt) -> D) -> bool
where
    D: Future<Output = QueuedDelivery>,
{
    let Some(item) = observer.next(pane_id) else {
        return false;
    };
    let item_id = item.item_id.clone();
    let pause = match deliver(item).await {
        QueuedDelivery::Sent => {
            let _ = observer.change(pane_id, Some(item_id.clone()), |queue| {
                queue.items.retain(|queued| queued.item_id != item_id);
                Ok(())
            });
            return false;
        }
        QueuedDelivery::NotSent => return false,
        QueuedDelivery::SessionChanged => QueuePause::SessionChanged,
        QueuedDelivery::Unconfirmed => QueuePause::Unconfirmed,
    };
    let mut newly_paused = false;
    let saved = observer.change(pane_id, None, |queue| {
        if queue.items.first().is_some_and(|first| first.item_id == item_id) {
            newly_paused = queue.paused.is_none();
            queue.paused = Some(pause);
        }
        Ok(())
    });
    saved.is_ok() && newly_paused
}

/// 替 herdr 的 Agent 送出佇列。
#[derive(Clone)]
struct QueueSender {
    state: HerdrState,
    observer: AgentObserver,
    pane_locks: PaneLocks,
    home: Option<PathBuf>,
    /// 已經在排順位的 Pane:等的途中又做完一輪,仍然只送一則。
    waiting: Arc<Mutex<HashSet<String>>>,
}

impl QueueSender {
    /// 和 app 的寫入排同一個順位,輪到了才送:主機正在操作畫面(只停一個、切換設定)時送的字會被當成按鍵。
    /// 另開 task,等的時候不卡住事件迴圈。
    fn send_next(&self, pane_id: &str, work: &Work) {
        if !self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(pane_id.to_owned()) {
            return;
        }
        let mut turn = self.pane_locks.enqueue(pane_id);
        let (sender, pane_id, sending) = (self.clone(), pane_id.to_owned(), work.child(ChildKind::QueuedPrompt));
        tokio::spawn(async move {
            let had_to_wait = turn.wait().await;
            sender.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&pane_id);
            if !had_to_wait || sender.is_still_finished(&pane_id).await {
                sender.send_now(&pane_id, &sending).await;
            }
            drop(turn);
            sending.finish();
        });
    }

    /// 還在忙的等它下次做完再送。
    async fn is_still_finished(&self, pane_id: &str) -> bool {
        let snapshot = self.state.snapshot().await;
        snapshot.is_ok_and(|snapshot| snapshot.agent(pane_id).and_then(|agent| agent.agent_status).is_some_and(is_finished))
    }

    /// 送出佇列第一則：比對通過才送，送出後從佇列移除;session 不符時暫停並標記(並推播 `queue_paused`,raychiutw/purrdr.host#97);herdr 失敗時留著等下次。
    async fn send_now(&self, pane_id: &str, work: &Work) {
        let state = &self.state;
        let newly_paused = send_first(&self.observer, pane_id, |item| async move {
            match pane_guard::check(state, pane_id, Some(&item.expected_session), None).await {
                Ok(()) => {}
                Err(GuardFailure::Changed(_)) => return QueuedDelivery::SessionChanged,
                Err(GuardFailure::Herdr { .. }) => return QueuedDelivery::NotSent,
            }
            match state.client().request("agent.prompt", json!({"target": pane_id, "text": item.text})).await {
                Ok(_) => QueuedDelivery::Sent,
                Err(_) => QueuedDelivery::NotSent,
            }
        })
        .await;
        // 只在「由未暫停變成暫停」時推播:同一次暫停不重送，佇列恢復(移除、重排)後再暫停才會再送。
        if newly_paused && let Some(home) = self.home.clone() {
            // 推播要抓 snapshot 再等 HTTP,不能占著 Pane 的順位:與其他推播一樣 spawn 出去。
            let (state, pane_id) = (self.state.clone(), pane_id.to_owned());
            let push_work = work.child(ChildKind::Push);
            tokio::spawn(async move {
                push(&state, &home, &pane_id, "queue_paused", None, false, None).await;
                push_work.finish();
            });
        }
    }
}
