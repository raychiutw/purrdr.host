//! 沒有 hook 的 Agent 等你回覆時,主機讀 Pane 畫面判讀選單並開 `agent_requests`(raychiutw/purrdr.host#346)。
//!
//! 請求與 hook 來源同一個形狀(核准類是 `permission`、提問類是 `question`,多一個 `source: screen`),回答也走既有的
//! `permission.answer`／`question.answer`;差別只在主機怎麼做:
//!
//! - 發現:herdr 回報 blocked → 等一小段時間(hook 與 daemon 的請求這時應該已經登記,有就不重複) → 讀畫面判讀 → 開請求 →
//!   盯著畫面:同一個選單(簽章相同)才算同一個請求,畫面變了就收掉(在終端機答掉),仍在等就重新判讀下一個選單。
//!   判讀不出時開 `terminal_only` 的空提問(app 顯示「到終端機回答」)並記診斷,不猜。
//! - 回答:先重讀畫面,與請求當時的選單簽章不同就什麼都不送(`pane_changed`);相同才送按鍵(要接文字的選項再送文字與 Enter),
//!   再重讀畫面確認選單離開了。**送鍵與確認合計有期限**([`Pause::AnswerDeadline`]),到了回 `timed_out`、請求以 `unconfirmed` 結束,
//!   app 不自己計時。
//!
//! **殘餘空窗**:herdr 的 `pane.send_keys` 沒有「畫面仍是這個才送」的條件,所以比對簽章與送出按鍵之間隔著一次 herdr 往返(毫秒級):
//! 這段時間畫面剛好換成另一個編號選單時,數字鍵會落在新的選單上。比對把空窗縮到最小、不能消除;回答期間請求被佔住、
//! 其他裝置的回答與本機的收尾都等它做完,所以只剩終端機上的人剛好同時操作這一種情況。
//!
//! 時間(等多久、輪詢多快、期限)全經 [`ScreenPacing`]:正式用真的時鐘,測試換成逐步放行的實作,不靠牆鐘。

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::agent_kind::AgentKind;
use crate::agent_requests::{AgentRequests, AnswerFailure};
use crate::herdr_state::HerdrState;
use crate::protocol::{AgentRequestOutcome, AgentStatus};
use crate::screen_prompt::{self, Interpretation, ScreenState};

/// 流程裡會停下來等的地方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pause {
    /// blocked 之後等多久才讀畫面:hook 與 daemon 的請求這段時間內登記,有就不重複。
    Settle,
    /// Antigravity 的提問沒有 hook,由讀對話紀錄的流程開請求(最多約 3 秒);畫面判讀多等這一段,避免兩邊重複。
    AntigravityGrace,
    /// 判讀不出選單時重讀的間隔(畫面可能還沒畫好)。
    Redetect,
    /// 盯著畫面的輪詢間隔。
    Watch,
    /// 送鍵之後重讀畫面確認的間隔。
    Confirm,
    /// 回答(重讀比對、送鍵、確認)的總期限:這個「停」結束就是逾時。
    AnswerDeadline,
}

/// 等待的來源;正式是真的時鐘,測試逐步放行。
pub trait Pacing: Send + Sync {
    fn pause(&self, pause: Pause) -> Pin<Box<dyn Future<Output = ()> + Send>>;

    /// 一個 Pane 的判讀流程結束(沒有請求要開、不再盯著);給測試當同步點,正式不做事。
    fn detection_ended(&self, _pane_id: &str) {}
}

/// 正式的時鐘。
struct RealClock;

impl Pacing for RealClock {
    fn pause(&self, pause: Pause) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let duration = match pause {
            Pause::Settle => Duration::from_secs(1),
            Pause::AntigravityGrace => Duration::from_secs(3),
            Pause::Redetect | Pause::Watch => Duration::from_millis(500),
            Pause::Confirm => Duration::from_millis(150),
            Pause::AnswerDeadline => Duration::from_secs(8),
        };
        Box::pin(tokio::time::sleep(duration))
    }
}

#[derive(Clone)]
pub struct ScreenPacing(Arc<dyn Pacing>);

impl ScreenPacing {
    pub fn new(pacing: impl Pacing + 'static) -> Self {
        ScreenPacing(Arc::new(pacing))
    }

    async fn pause(&self, pause: Pause) {
        self.0.pause(pause).await;
    }
}

impl Default for ScreenPacing {
    fn default() -> Self {
        ScreenPacing::new(RealClock)
    }
}

impl std::fmt::Debug for ScreenPacing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ScreenPacing")
    }
}

/// 判讀不出選單時,放棄(開 `terminal_only`)前讀畫面的次數:畫面可能還沒畫好。
const DETECT_ATTEMPTS: usize = 3;

/// 回答送出的內容:按鍵;之後有文字就輸入文字;`submit` 再按 Enter(要接文字的選項:選了之後停在輸入框,Enter 才送出)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub keys: Vec<String>,
    pub text: Option<String>,
    pub submit: bool,
}

/// 回答的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// 按鍵已送出,重讀畫面看到選單離開了。
    Delivered,
    /// 期限到了,沒有確認結果。
    TimedOut,
}

/// 回答失敗的原因。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AnswerError {
    Rejected(AnswerFailure),
    /// 畫面已經不是請求當時的選單(什麼都沒送)。
    PaneChanged(String),
    /// herdr 讀不到畫面或拒絕送鍵。
    Herdr(String),
}

/// 發現並盯著畫面來源的請求;與觀察者共用 herdr 狀態事件。
#[derive(Clone)]
pub(crate) struct ScreenRequests {
    state: HerdrState,
    requests: AgentRequests,
    pacing: ScreenPacing,
    detecting: Arc<Mutex<HashSet<String>>>,
}

/// herdr 快照裡這個 pane 的 Agent。
struct BlockedAgent {
    agent: Option<AgentKind>,
    session: String,
}

enum Watched {
    /// 請求結束了(畫面變了、答掉了),還在等的話重新判讀。
    Redetect,
    /// Pane 不再等了。
    Stop,
}

impl ScreenRequests {
    pub fn new(state: HerdrState, requests: AgentRequests, pacing: ScreenPacing) -> Self {
        ScreenRequests {
            state,
            requests,
            pacing,
            detecting: Arc::default(),
        }
    }

    /// herdr 回報這個 pane 的 Agent 狀態變了:blocked 就判讀畫面,離開 blocked 就結束這個 pane 畫面來源的請求。
    pub fn status_changed(&self, pane_id: &str, status: AgentStatus) {
        if status != AgentStatus::Blocked {
            self.requests.close_screen_requests(pane_id, AgentRequestOutcome::Gone);
            return;
        }
        if !self
            .detecting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pane_id.to_owned())
        {
            return;
        }
        let this = self.clone();
        let pane_id = pane_id.to_owned();
        tokio::spawn(async move {
            this.run(&pane_id).await;
            this.detecting.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&pane_id);
            this.pacing.0.detection_ended(&pane_id);
        });
    }

    async fn run(&self, pane_id: &str) {
        self.pacing.pause(Pause::Settle).await;
        let mut first = true;
        loop {
            let Some(blocked) = self.blocked_agent(pane_id).await else {
                return;
            };
            if first && blocked.agent == Some(AgentKind::Antigravity) {
                self.pacing.pause(Pause::AntigravityGrace).await;
            }
            first = false;
            // 有 hook(或 daemon、Antigravity 的提問流程)送來的請求就不重複送畫面來源的。
            if self.requests.has_structured_request(pane_id) || self.requests.has_screen_request(pane_id) {
                return;
            }
            let Some((interpretation, opened_text)) = self.interpret(pane_id, blocked.agent).await else {
                return;
            };
            if interpretation.is_unknown() {
                screen_prompt::note_unknown(blocked.agent);
            }
            let watched = interpretation.state.clone();
            let Ok(agent_request_id) = self.requests.open_screen(pane_id, &blocked.session, interpretation) else {
                return;
            };
            match self.watch(&agent_request_id, pane_id, &watched, &opened_text).await {
                Watched::Redetect => self.pacing.pause(Pause::Settle).await,
                Watched::Stop => return,
            }
        }
    }

    /// 這個 pane 的 Agent 還在 blocked 嗎。
    async fn blocked_agent(&self, pane_id: &str) -> Option<BlockedAgent> {
        // 由 herdr 事件觸發:事件之前開始的讀取還看不到 blocked。
        let snapshot = self.state.fresh_snapshot().await.ok()?;
        let agent = snapshot["snapshot"]["agents"].as_array()?.iter().find(|agent| agent["pane_id"] == pane_id)?;
        if serde_json::from_value::<AgentStatus>(agent["agent_status"].clone()).ok() != Some(AgentStatus::Blocked) {
            return None;
        }
        Some(BlockedAgent {
            agent: agent["agent"].as_str().and_then(AgentKind::from_herdr),
            session: agent["agent_session"]["value"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// 讀畫面並判讀;畫面可能還沒畫好,判讀不出選單時重讀幾次才放棄(`terminal_only`)。讀不到畫面回 `None`。
    /// 一併回判讀依據的畫面文字(盯畫面時判斷判讀不出的提問是不是已經消失)。
    async fn interpret(&self, pane_id: &str, agent: Option<AgentKind>) -> Option<(Interpretation, String)> {
        let mut last = None;
        for attempt in 0..DETECT_ATTEMPTS {
            if attempt > 0 {
                self.pacing.pause(Pause::Redetect).await;
            }
            let text = read_visible(&self.state, pane_id).await?;
            let interpretation = screen_prompt::interpret(&text, agent);
            if !interpretation.is_unknown() {
                return Some((interpretation, text));
            }
            last = Some((interpretation, text));
        }
        last
    }

    /// 請求在等時盯著畫面:同一個選單(簽章相同)就繼續;選單變了或不見了就是在終端機答掉了。
    /// `opened_text` 是判讀當時的畫面文字:判讀不出的提問(只能在終端機回答)提問區塊從畫面上消失就視為已在終端機答掉。
    async fn watch(&self, agent_request_id: &str, pane_id: &str, shown: &ScreenState, opened_text: &str) -> Watched {
        loop {
            self.pacing.pause(Pause::Watch).await;
            if !self.requests.is_open(agent_request_id) {
                // 回答送完、離開 blocked 或結構化請求出現:Pane 還在等就重新判讀。
                return if self.blocked_agent(pane_id).await.is_some() {
                    Watched::Redetect
                } else {
                    Watched::Stop
                };
            }
            let Some(text) = read_visible(&self.state, pane_id).await else { continue };
            let current = screen_prompt::signature_of(&text, shown.agent);
            let changed = match &shown.signature {
                // 判讀不出的請求:畫面上出現選單了才換(畫面會動,不比對內容)。
                None => current.is_some(),
                Some(signature) => current.as_ref() != Some(signature),
            };
            if changed {
                // 主機正在送鍵回答時 close 不處理那個請求:等它做完。
                let outcome = if shown.signature.is_some() {
                    AgentRequestOutcome::AnsweredOnTerminal
                } else {
                    AgentRequestOutcome::Gone
                };
                self.requests.close(agent_request_id, outcome);
            } else if shown.signature.is_none() && block_vanished(opened_text, &text) {
                // 判讀不出的提問只能在終端機回答:判讀當時的區塊已從畫面消失(也沒有新選單),就是在終端機答掉了。
                // 不等 Pane 離開 blocked 才以 gone 結束(app 會把 gone 的卡片留著,聊天一直顯示「到終端機回答」)。
                self.requests.close(agent_request_id, AgentRequestOutcome::AnsweredOnTerminal);
            }
        }
    }

    /// 回答畫面來源的請求:`plan_for` 依請求當時的選單決定要送什麼(不合格就在佔住請求之前擋下,請求仍在等)。
    pub async fn answer(&self, agent_request_id: &str, plan_for: impl FnOnce(&ScreenState) -> Result<Plan, AnswerFailure>) -> Result<Delivery, AnswerError> {
        let shown = self
            .requests
            .screen_snapshot(agent_request_id)
            .ok_or(AnswerError::Rejected(AnswerFailure::Unknown))?;
        let pane_id = self
            .requests
            .screen_pane(agent_request_id)
            .ok_or(AnswerError::Rejected(AnswerFailure::Unknown))?;
        if shown.signature.is_none() {
            return Err(AnswerError::Rejected(AnswerFailure::TerminalOnly));
        }
        let plan = plan_for(&shown).map_err(AnswerError::Rejected)?;
        // 佔住請求:送鍵期間其他裝置的回答與本機的收尾都等它做完。
        self.requests.answer(agent_request_id, |_| Ok(Value::Null)).map_err(AnswerError::Rejected)?;
        let delivered = tokio::select! {
            result = self.deliver(&pane_id, &shown, &plan) => result.map(|()| Delivery::Delivered),
            () = self.pacing.pause(Pause::AnswerDeadline) => Ok(Delivery::TimedOut),
        };
        match delivered {
            Ok(Delivery::Delivered) => self.requests.finish_answer(agent_request_id, AgentRequestOutcome::Answered),
            Ok(Delivery::TimedOut) => self.requests.finish_answer(agent_request_id, AgentRequestOutcome::Unconfirmed),
            Err(_) => self.requests.abort_answer(agent_request_id),
        }
        delivered
    }

    /// 重讀畫面比對、送鍵、確認選單離開。
    async fn deliver(&self, pane_id: &str, shown: &ScreenState, plan: &Plan) -> Result<(), AnswerError> {
        let before = read_visible(&self.state, pane_id)
            .await
            .ok_or_else(|| AnswerError::Herdr("the pane could not be read".to_owned()))?;
        if screen_prompt::signature_of(&before, shown.agent) != shown.signature {
            return Err(AnswerError::PaneChanged(format!("the screen of pane {pane_id} has changed")));
        }
        self.send("pane.send_keys", json!({"pane_id": pane_id, "keys": plan.keys})).await?;
        if let Some(text) = &plan.text {
            self.send("pane.send_text", json!({"pane_id": pane_id, "text": text})).await?;
        }
        if plan.submit {
            self.send("pane.send_keys", json!({"pane_id": pane_id, "keys": ["enter"]})).await?;
        }
        loop {
            self.pacing.pause(Pause::Confirm).await;
            let Some(text) = read_visible(&self.state, pane_id).await else { continue };
            if screen_prompt::signature_of(&text, shown.agent) != shown.signature {
                return Ok(());
            }
        }
    }

    async fn send(&self, method: &str, params: Value) -> Result<(), AnswerError> {
        self.state
            .client()
            .request(method, params)
            .await
            .map(|_| ())
            .map_err(|failure| AnswerError::Herdr(format!("herdr {method} failed: {failure:?}")))
    }
}

/// 判讀不出的提問沒有題目可認:以判讀當時畫面底部的提問區塊(最後一條分隔線之後)的各行當特徵,
/// 現在的畫面還找得到的不到一半才算消失。上方的歷史輸出不參與;計時、spinner 只會動區塊裡的一兩行。
/// 找不到區塊、或現在讀到空畫面(重繪、清屏、換畫面)一律不算消失。
fn block_vanished(opened: &str, current: &str) -> bool {
    let block = screen_prompt::bottom_block(opened);
    if block.is_empty() || current.trim().is_empty() {
        return false;
    }
    let visible: HashSet<&str> = current.lines().map(str::trim).collect();
    let remaining = block.iter().filter(|line| visible.contains(line.as_str())).count();
    remaining * 2 < block.len()
}

/// 讀 Pane 目前可見的畫面文字。
pub(crate) async fn read_visible(state: &HerdrState, pane_id: &str) -> Option<String> {
    let result = state
        .client()
        .request("pane.read", json!({"pane_id": pane_id, "source": "visible", "format": "text"}))
        .await
        .ok()?;
    result["read"]["text"].as_str().map(str::to_owned)
}
