//! Agent 等裝置回答的請求(raychiutw/purrdr.host#129、purrdr.ios#ADR-0020):權限請求與之後的提問共用這一層。
//!
//! hook 行程(`PermissionRequest`)開一個請求後等 [`Waiting::wait`];裝置回答、TUI 先答、Agent 離開或逾時，
//! 哪個先到哪個贏，每個請求只結束一次。請求識別碼是隨機值，只在這次等待之內有效，舊的一律被拒。
//! 只存在記憶體;內容不進任何紀錄檔。新增一種請求只需加 [`Content`] 的一個變體與它的回答檢查(提問見 `question_request.rs`)。

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::{broadcast, oneshot, watch};

use crate::protocol::{AgentRequest, AgentRequestKind, AgentRequestOutcome, AgentRequestSource, PermissionContent, QuestionContent, ScreenPromptContent};
use crate::question_request::AskedQuestion;
use crate::text_format::hex;

/// 等裝置回答的上限:比 hook 的 `timeout`(24 小時)早兩分鐘結束，逾時由主機服務這邊收尾。
pub const DEFAULT_WAIT: Duration = Duration::from_secs(24 * 60 * 60 - 120);
/// 提問回答送出後，等對話紀錄出現結果的預設上限(實測約 0.3 秒內出現)。
pub const DEFAULT_CONFIRMATION_WAIT: Duration = Duration::from_secs(10);
/// 記著等對上權限請求的 `PreToolUse` 最多幾筆(大多數工具呼叫不會問權限，靠 `PostToolUse` 與 `Stop` 清掉)。
const MAXIMUM_TOOL_USES: usize = 512;
/// 訂閱者落後時最多留幾個變化。
const CHANGE_CAPACITY: usize = 256;

/// 等待的結果。
#[derive(Debug)]
pub(crate) enum Resolution {
    /// 裝置回答了:要交給 hook 輸出的 JSON。
    Answered(Value),
    /// 沒人回答就結束:hook 什麼都不輸出，Agent 照原本的方式問。
    Closed,
}

/// 請求的變化(推給訂閱者)。
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // 請求本體含畫面判讀內容較大;Change 只經廣播短暫存在,不值得為此多一層 Box
pub(crate) enum Change {
    Opened(AgentRequest),
    Closed {
        agent_request_id: String,
        kind: AgentRequestKind,
        outcome: AgentRequestOutcome,
    },
}

/// 各種請求回答時要核對的內容。
#[derive(Debug, Clone)]
pub(crate) enum Content {
    /// Claude 的 `permission_suggestions`(原樣 JSON，`claude_option` 依序號取用)。
    Permission { suggestions: Vec<Value> },
    /// Agent 的提問:題目(檢查回答用)與 hook 收到的原始工具輸入(回答時原樣帶回)。
    Question { questions: Vec<AskedQuestion>, input: Value },
    /// Antigravity 的提問(`ask_question`):沒有 hook，主機依題目送鍵;`call_step` 是對話紀錄裡提問那個 step 的序號。
    TerminalQuestion { questions: Vec<AskedQuestion>, call_step: i64 },
    /// Codex 共用 daemon 的核准請求(raychiutw/purrdr.host#211):只有允許一次與拒絕。
    /// `delivered`:拒絕理由是否送進 Codex(daemon 回應後才有值)。
    CodexApproval { delivered: watch::Receiver<Option<bool>> },
    /// Codex 的 `requestUserInput`:`ids` 與 `allow_other`(可否自訂文字)依題目順序;`call_id` 用來在 rollout 找結果。
    CodexQuestion {
        questions: Vec<AskedQuestion>,
        ids: Vec<String>,
        allow_other: Vec<bool>,
        call_id: String,
    },
    /// Antigravity 的工具呼叫(`PreToolUse` hook,raychiutw/purrdr.host#207):只有允許一次與拒絕。
    /// hook 在等時 agy 不顯示 TUI 提示，所以只在有裝置收權限請求時才開，最後一個裝置離開就放手。
    AntigravityPermission,
    /// 沒有 hook 時主機讀畫面判讀出來的選單(raychiutw/purrdr.host#346):回答由主機送按鍵,送鍵前先核對畫面仍是同一個選單。
    Screen {
        /// herdr 的 Agent 名稱(送鍵前重讀畫面時用同一種判讀)。
        agent: String,
        /// 判讀當時的簽章;`unknown` 沒有簽章(不能回答)。
        signature: Option<String>,
        /// 每個選項要送的按鍵,與請求內容的選項同序;`None` 是不能從裝置回答。
        keys: Vec<Option<Vec<String>>>,
    },
}

/// 回答被接受後，要到哪裡確認結果(提問以對話紀錄為準)。
#[derive(Debug, Clone)]
pub(crate) struct Receipt {
    pub content: Content,
    pub pane_id: String,
    pub session_id: String,
    pub transcript_path: String,
    /// 開啟請求時對話紀錄的長度:之前的內容不算這次的結果。
    pub transcript_offset: u64,
    pub tool_use_id: Option<String>,
}

/// 回答被拒的原因。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AnswerFailure {
    /// 識別碼不認得、已結束或是舊的。
    Unknown,
    /// 題目只能在終端機回答(請求仍在等)。
    TerminalOnly,
    /// 回答本身不合格(請求仍在等)。
    Invalid(String),
}

/// 畫面來源請求回答前要核對的東西。
#[derive(Debug, Clone)]
pub(crate) struct ScreenRequest {
    pub pane_id: String,
    pub agent: String,
    pub signature: Option<String>,
    pub keys: Vec<Option<Vec<String>>>,
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0))
}

/// 開一個請求要的資料。
pub(crate) struct Seed {
    pub kind: AgentRequestKind,
    pub pane_id: String,
    pub session_id: String,
    pub tool_name: String,
    /// 工具輸入的指紋(`claude_hook::input_digest`),用來對上 `PreToolUse` 的 `tool_use_id`。
    pub input_digest: String,
    pub permission: Option<PermissionContent>,
    pub question: Option<QuestionContent>,
    pub transcript_path: String,
    pub content: Content,
}

struct Open {
    request: AgentRequest,
    content: Content,
    session_id: String,
    tool_name: String,
    input_digest: String,
    tool_use_id: Option<String>,
    transcript_path: String,
    transcript_offset: u64,
    /// 主機正在送鍵回答:期間其他結束原因(離開 blocked、終端機先答)都等它做完。
    answering: bool,
    resolve: oneshot::Sender<Resolution>,
}

struct ToolUse {
    session_id: String,
    tool_name: String,
    input_digest: String,
    tool_use_id: String,
}

#[derive(Default)]
struct State {
    open: Vec<Open>,
    tool_uses: VecDeque<ToolUse>,
    /// 正在收權限請求的訂閱數(`PermissionListener` 的數目)。
    permission_listeners: usize,
}

/// 全主機共用的請求登記。
#[derive(Clone)]
pub(crate) struct AgentRequests {
    state: Arc<Mutex<State>>,
    changes: broadcast::Sender<Change>,
}

impl Default for AgentRequests {
    fn default() -> Self {
        AgentRequests {
            state: Arc::default(),
            changes: broadcast::channel(CHANGE_CAPACITY).0,
        }
    }
}

impl AgentRequests {
    /// 開一個請求並通知訂閱者;回傳的 [`Waiting`] 被 drop(hook 行程被結束)就算 Agent 離開。
    pub fn open(&self, seed: Seed) -> io::Result<Waiting> {
        let (agent_request_id, resolution) = self.register(seed, false)?.expect("不要求有人在收時一定會開");
        Ok(Waiting {
            requests: self.clone(),
            agent_request_id,
            resolution,
        })
    }

    /// 有裝置在收權限請求時才開(Antigravity 的 `PreToolUse`:沒人收就不讓 Agent 等);沒有時回 `None`。
    /// 檢查與登記在同一把鎖裡，最後一個裝置剛好離開時不會留下沒人收的請求。
    pub fn open_when_listened(&self, seed: Seed) -> io::Result<Option<Waiting>> {
        Ok(self.register(seed, true)?.map(|(agent_request_id, resolution)| Waiting {
            requests: self.clone(),
            agent_request_id,
            resolution,
        }))
    }

    /// 這條訂閱開始收權限請求;回傳的守衛 drop(取消訂閱、連線結束)就不再算。
    pub fn listen_for_permissions(&self) -> PermissionListener {
        self.lock().permission_listeners += 1;
        PermissionListener { requests: self.clone() }
    }

    /// 開一個沒有 hook 在等的請求(Antigravity 的提問):結束由對話紀錄、pane 狀態或回答決定。回傳請求識別碼。
    pub fn open_observed(&self, seed: Seed) -> io::Result<String> {
        self.register(seed, false).map(|registered| registered.expect("不要求有人在收時一定會開").0)
    }

    fn register(&self, seed: Seed, only_when_listened: bool) -> io::Result<Option<(String, oneshot::Receiver<Resolution>)>> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let agent_request_id = hex(&random);
        let request = AgentRequest {
            agent_request_id: agent_request_id.clone(),
            kind: seed.kind,
            pane_id: seed.pane_id,
            session_id: seed.session_id.clone(),
            opened_at: now_seconds(),
            permission: seed.permission,
            question: seed.question,
            source: None,
            screen: None,
        };
        let transcript_offset = std::fs::metadata(&seed.transcript_path).map_or(0, |metadata| metadata.len());
        let (resolve, resolution) = oneshot::channel();
        let mut state = self.lock();
        if only_when_listened && state.permission_listeners == 0 {
            return Ok(None);
        }
        let tool_use_id = state.take_tool_use(&seed.session_id, &seed.tool_name, &seed.input_digest);
        state.open.push(Open {
            request: request.clone(),
            content: seed.content,
            session_id: seed.session_id,
            tool_name: seed.tool_name,
            input_digest: seed.input_digest,
            tool_use_id,
            transcript_path: seed.transcript_path,
            transcript_offset,
            answering: false,
            resolve,
        });
        let pane_id = request.pane_id.clone();
        let _ = self.changes.send(Change::Opened(request));
        drop(state);
        // 有結構化來源(hook、daemon)的請求出現了:同一個 Pane 畫面來源的請求是重複的,收掉(hook 比畫面判讀晚到時)。
        self.close_screen_requests(&pane_id, AgentRequestOutcome::Gone);
        Ok(Some((agent_request_id, resolution)))
    }

    /// 開一個畫面來源的請求(raychiutw/purrdr.host#346):沒有 hook 在等,結束由畫面、Pane 狀態或回答決定。回傳請求識別碼。
    pub fn open_screen(&self, pane_id: &str, session_id: &str, screen: ScreenPromptContent, content: Content) -> io::Result<String> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let agent_request_id = hex(&random);
        let request = AgentRequest {
            agent_request_id: agent_request_id.clone(),
            kind: AgentRequestKind::ScreenPrompt,
            pane_id: pane_id.to_owned(),
            session_id: session_id.to_owned(),
            opened_at: now_seconds(),
            permission: None,
            question: None,
            source: Some(AgentRequestSource::Screen),
            screen: Some(screen),
        };
        let (resolve, _) = oneshot::channel();
        let mut state = self.lock();
        state.open.push(Open {
            request: request.clone(),
            content,
            session_id: session_id.to_owned(),
            tool_name: String::new(),
            input_digest: String::new(),
            tool_use_id: None,
            transcript_path: String::new(),
            transcript_offset: 0,
            answering: false,
            resolve,
        });
        let _ = self.changes.send(Change::Opened(request));
        Ok(agent_request_id)
    }

    /// 畫面來源請求回答前要核對的東西(不改變請求);不是畫面來源或已結束回 `None`。
    pub fn screen_snapshot(&self, agent_request_id: &str) -> Option<ScreenRequest> {
        let state = self.lock();
        let open = state.open.iter().find(|open| open.request.agent_request_id == agent_request_id)?;
        let Content::Screen { agent, signature, keys } = &open.content else {
            return None;
        };
        Some(ScreenRequest {
            pane_id: open.request.pane_id.clone(),
            agent: agent.clone(),
            signature: signature.clone(),
            keys: keys.clone(),
        })
    }

    /// 回答被擋下(畫面變了等):放開「正在回答」,請求照舊在等,由畫面監看收掉。
    pub fn abort_answer(&self, agent_request_id: &str) {
        if let Some(open) = self.lock().open.iter_mut().find(|open| open.request.agent_request_id == agent_request_id) {
            open.answering = false;
        }
    }

    /// 這個 Pane 有結構化來源(hook、daemon、Antigravity 的提問)的請求在等:不需要畫面判讀。
    pub fn has_structured_request(&self, pane_id: &str) -> bool {
        self.lock()
            .open
            .iter()
            .any(|open| open.request.pane_id == pane_id && !matches!(open.content, Content::Screen { .. }))
    }

    /// 這個 Pane 有畫面來源的請求在等。
    pub fn has_screen_request(&self, pane_id: &str) -> bool {
        self.lock()
            .open
            .iter()
            .any(|open| open.request.pane_id == pane_id && matches!(open.content, Content::Screen { .. }))
    }

    /// 結束這個 Pane 上畫面來源的請求。
    pub fn close_screen_requests(&self, pane_id: &str, outcome: AgentRequestOutcome) -> usize {
        self.close_where(
            |open| open.request.pane_id == pane_id && matches!(open.content, Content::Screen { .. }),
            outcome,
        )
    }

    /// 這個請求若是畫面來源的,回它的 Pane(回答時鎖住 Pane 用);其他回 `None`。
    pub fn screen_pane(&self, agent_request_id: &str) -> Option<String> {
        self.lock()
            .open
            .iter()
            .find(|open| open.request.agent_request_id == agent_request_id && matches!(open.content, Content::Screen { .. }))
            .map(|open| open.request.pane_id.clone())
    }

    /// 裝置回答:`build` 依請求內容檢查並產生要交給 hook 的 JSON;成功就結束請求(先答先贏)。
    pub fn answer(&self, agent_request_id: &str, build: impl FnOnce(&Content) -> Result<Value, String>) -> Result<Receipt, AnswerFailure> {
        let mut state = self.lock();
        let index = state
            .open
            .iter()
            .position(|open| open.request.agent_request_id == agent_request_id)
            .ok_or(AnswerFailure::Unknown)?;
        let target = &state.open[index];
        if target.answering {
            return Err(AnswerFailure::Invalid("the request is already being answered".to_owned()));
        }
        if target.request.question.as_ref().is_some_and(|question| question.terminal_only == Some(true)) {
            return Err(AnswerFailure::TerminalOnly);
        }
        let output = build(&target.content).map_err(AnswerFailure::Invalid)?;
        if matches!(target.content, Content::TerminalQuestion { .. } | Content::Screen { .. }) {
            // 主機還要送鍵:先佔住，送完(或停手)才由 `finish_answer` 結束，其他裝置才看得到真實結果。
            let target = &mut state.open[index];
            target.answering = true;
            return Ok(Receipt {
                content: target.content.clone(),
                pane_id: target.request.pane_id.clone(),
                session_id: target.session_id.clone(),
                transcript_path: target.transcript_path.clone(),
                transcript_offset: target.transcript_offset,
                tool_use_id: target.tool_use_id.clone(),
            });
        }
        let open = state.open.remove(index);
        let _ = open.resolve.send(Resolution::Answered(output));
        let _ = self.changes.send(Change::Closed {
            agent_request_id: open.request.agent_request_id,
            kind: open.request.kind,
            outcome: AgentRequestOutcome::Answered,
        });
        Ok(Receipt {
            content: open.content,
            pane_id: open.request.pane_id,
            session_id: open.session_id,
            transcript_path: open.transcript_path,
            transcript_offset: open.transcript_offset,
            tool_use_id: open.tool_use_id,
        })
    }

    /// 主機送鍵的提問送完或停手:結束請求並通知訂閱者(`Answered` 或 `Unconfirmed`)。
    pub fn finish_answer(&self, agent_request_id: &str, outcome: AgentRequestOutcome) {
        let mut state = self.lock();
        let Some(index) = state.open.iter().position(|open| open.request.agent_request_id == agent_request_id) else {
            return;
        };
        let open = state.open.remove(index);
        let _ = open.resolve.send(Resolution::Closed);
        let _ = self.changes.send(Change::Closed {
            agent_request_id: open.request.agent_request_id,
            kind: open.request.kind,
            outcome,
        });
    }

    /// 這個請求若是主機送鍵的提問(Antigravity)，回它的 pane;其他回 `None`。
    pub fn terminal_pane(&self, agent_request_id: &str) -> Option<String> {
        self.lock()
            .open
            .iter()
            .find(|open| open.request.agent_request_id == agent_request_id && matches!(open.content, Content::TerminalQuestion { .. }))
            .map(|open| open.request.pane_id.clone())
    }

    /// 這個 pane 已經有主機送鍵的提問在等。
    pub fn has_terminal_question(&self, pane_id: &str) -> bool {
        self.lock()
            .open
            .iter()
            .any(|open| open.request.pane_id == pane_id && matches!(open.content, Content::TerminalQuestion { .. }))
    }

    /// 結束這個 pane 上主機送鍵的提問(pane 不再等回答)。
    pub fn close_terminal_questions(&self, pane_id: &str, outcome: AgentRequestOutcome) -> usize {
        self.close_where(
            |open| open.request.pane_id == pane_id && matches!(open.content, Content::TerminalQuestion { .. }),
            outcome,
        )
    }

    /// 請求還在等。
    pub fn is_open(&self, agent_request_id: &str) -> bool {
        self.lock().open.iter().any(|open| open.request.agent_request_id == agent_request_id)
    }

    /// 結束一個請求(沒有答案);已經結束就什麼都不做。
    pub fn close(&self, agent_request_id: &str, outcome: AgentRequestOutcome) -> bool {
        self.close_where(|open| open.request.agent_request_id == agent_request_id, outcome) > 0
    }

    /// `PreToolUse`:記下 `tool_use_id`,等之後(或已經在等)的權限請求對上。
    pub fn tool_started(&self, session_id: &str, tool_name: &str, input_digest: &str, tool_use_id: &str) {
        let mut state = self.lock();
        if let Some(open) = state
            .open
            .iter_mut()
            .find(|open| open.tool_use_id.is_none() && open.session_id == session_id && open.tool_name == tool_name && open.input_digest == input_digest)
        {
            open.tool_use_id = Some(tool_use_id.to_owned());
            return;
        }
        if state.tool_uses.len() >= MAXIMUM_TOOL_USES {
            state.tool_uses.pop_front();
        }
        state.tool_uses.push_back(ToolUse {
            session_id: session_id.to_owned(),
            tool_name: tool_name.to_owned(),
            input_digest: input_digest.to_owned(),
            tool_use_id: tool_use_id.to_owned(),
        });
    }

    /// `PostToolUse`:這次工具呼叫做完了。若還有權限請求在等它，就是 TUI 先答了。
    pub fn tool_finished(&self, session_id: &str, tool_use_id: &str) {
        self.lock()
            .tool_uses
            .retain(|tool_use| !(tool_use.session_id == session_id && tool_use.tool_use_id == tool_use_id));
        self.close_where(
            |open| open.session_id == session_id && open.tool_use_id.as_deref() == Some(tool_use_id),
            AgentRequestOutcome::AnsweredOnTerminal,
        );
    }

    /// `Stop`:這一輪結束，Agent 不會再等這個 session 的請求。
    pub fn turn_ended(&self, session_id: &str) {
        self.lock().tool_uses.retain(|tool_use| tool_use.session_id != session_id);
        self.close_where(|open| open.session_id == session_id, AgentRequestOutcome::Gone);
    }

    /// 還在等的請求(依開啟順序)。
    pub fn pending(&self) -> Vec<AgentRequest> {
        self.lock().open.iter().map(|open| open.request.clone()).collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    fn close_where(&self, matches: impl Fn(&Open) -> bool, outcome: AgentRequestOutcome) -> usize {
        let mut state = self.lock();
        let (closing, remaining): (Vec<Open>, Vec<Open>) = std::mem::take(&mut state.open).into_iter().partition(|open| !open.answering && matches(open));
        state.open = remaining;
        let count = closing.len();
        for open in closing {
            let _ = open.resolve.send(Resolution::Closed);
            let _ = self.changes.send(Change::Closed {
                agent_request_id: open.request.agent_request_id,
                kind: open.request.kind,
                outcome,
            });
        }
        count
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl State {
    /// 取走最早一筆相符的 `PreToolUse`(同 session、同工具、同輸入)。
    fn take_tool_use(&mut self, session_id: &str, tool_name: &str, input_digest: &str) -> Option<String> {
        let index = self
            .tool_uses
            .iter()
            .position(|tool_use| tool_use.session_id == session_id && tool_use.tool_name == tool_name && tool_use.input_digest == input_digest)?;
        self.tool_uses.remove(index).map(|tool_use| tool_use.tool_use_id)
    }
}

/// 一條收權限請求的訂閱(見 [`AgentRequests::listen_for_permissions`])。最後一個離開時，Antigravity 的工具呼叫
/// 不再有人回答，結束它們(`gone`),hook 放手讓 agy 自己決定(需要時在 TUI 問)。
pub(crate) struct PermissionListener {
    requests: AgentRequests,
}

impl Drop for PermissionListener {
    fn drop(&mut self) {
        let mut state = self.requests.lock();
        state.permission_listeners = state.permission_listeners.saturating_sub(1);
        let nobody_listens = state.permission_listeners == 0;
        drop(state);
        if nobody_listens {
            self.requests
                .close_where(|open| matches!(open.content, Content::AntigravityPermission), AgentRequestOutcome::Gone);
        }
    }
}

/// hook 行程等待中的請求。
pub(crate) struct Waiting {
    requests: AgentRequests,
    agent_request_id: String,
    resolution: oneshot::Receiver<Resolution>,
}

impl Waiting {
    /// 只有 Codex daemon 路徑(Unix)用到。
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn agent_request_id(&self) -> &str {
        &self.agent_request_id
    }

    /// 等到結果或 `limit`;逾時不放行，以 `timed_out` 結束。
    pub async fn wait(mut self, limit: Duration) -> Resolution {
        match tokio::time::timeout(limit, &mut self.resolution).await {
            Ok(resolved) => resolved.unwrap_or(Resolution::Closed),
            Err(_) => {
                self.requests.close(&self.agent_request_id, AgentRequestOutcome::TimedOut);
                // 逾時的瞬間才被回答時，結果已經在通道裡。
                (&mut self.resolution).await.unwrap_or(Resolution::Closed)
            }
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.requests.close(&self.agent_request_id, AgentRequestOutcome::Gone);
    }
}
