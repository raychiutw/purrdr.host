//! 沒有 hook 的 Agent 等你回覆時,主機讀 Pane 畫面判讀選單並開 `agent_requests`(raychiutw/purrdr.host#346)。
//!
//! 流程:herdr 回報 blocked → 等一小段時間(hook 與 daemon 的請求這時應該已經登記,有就不重複) → 讀畫面判讀
//! → 開 `screen_prompt` 請求(`source: screen`) → 盯著畫面:同一個選單才算同一個請求,畫面變了就收掉(在終端機答掉),
//! 仍在等就重新判讀下一個選單。判讀不出時開 `unknown` 請求(app 顯示「到終端機回答」)並記診斷,不猜。
//! 回答在 `connection.rs`(`screen_prompt.answer`):送鍵前重讀畫面,與請求當時的選單不同就什麼都不送。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::agent_kind::AgentKind;
use crate::agent_requests::{AgentRequests, Content};
use crate::herdr_state::HerdrState;
use crate::protocol::{AgentRequestOutcome, ScreenPromptStatus};
use crate::screen_prompt::{self, Interpretation};

/// 判讀時間設定;測試以較短的值注入。
#[derive(Debug, Clone, Copy)]
pub struct ScreenTimings {
    /// blocked 之後等多久才讀畫面:hook 與 daemon 的請求這段時間內登記,有就不重複。
    pub settle: Duration,
    /// Antigravity 的提問沒有 hook,由讀對話紀錄的流程開請求(最多約 3 秒);畫面判讀多等這一段,避免兩邊重複。
    pub antigravity_question_grace: Duration,
    /// 盯著畫面的輪詢間隔,以及判讀不出選單時重讀的間隔(最多重讀 [`DETECT_ATTEMPTS`] 次)。
    pub poll: Duration,
}

impl Default for ScreenTimings {
    fn default() -> Self {
        ScreenTimings {
            settle: Duration::from_secs(1),
            antigravity_question_grace: Duration::from_secs(3),
            poll: Duration::from_millis(500),
        }
    }
}

/// 判讀不出選單時,放棄(送 `unknown`)前讀畫面的次數:畫面可能還沒畫好。
const DETECT_ATTEMPTS: usize = 3;

/// 發現並盯著畫面來源的請求;與觀察者共用 herdr 狀態事件。
#[derive(Clone)]
pub(crate) struct ScreenRequests {
    state: HerdrState,
    requests: AgentRequests,
    timings: ScreenTimings,
    detecting: Arc<Mutex<HashSet<String>>>,
}

/// herdr 快照裡這個 pane 的 Agent。
struct BlockedAgent {
    agent: String,
    session: String,
}

enum Watched {
    /// 請求結束了(畫面變了、答掉了),還在等的話重新判讀。
    Redetect,
    /// Pane 不再等了。
    Stop,
}

impl ScreenRequests {
    pub fn new(state: HerdrState, requests: AgentRequests, timings: ScreenTimings) -> Self {
        ScreenRequests {
            state,
            requests,
            timings,
            detecting: Arc::default(),
        }
    }

    /// herdr 回報這個 pane 的 Agent 狀態變了:blocked 就判讀畫面,離開 blocked 就結束這個 pane 畫面來源的請求。
    pub fn status_changed(&self, pane_id: &str, status: &str) {
        if status != "blocked" {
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
        });
    }

    async fn run(&self, pane_id: &str) {
        tokio::time::sleep(self.timings.settle).await;
        let mut first = true;
        loop {
            let Some(blocked) = self.blocked_agent(pane_id).await else {
                return;
            };
            if first && AgentKind::from_herdr(&blocked.agent) == Some(AgentKind::Antigravity) {
                tokio::time::sleep(self.timings.antigravity_question_grace).await;
            }
            first = false;
            // 有 hook(或 daemon、Antigravity 的提問流程)送來的請求就不重複送畫面來源的。
            if self.requests.has_structured_request(pane_id) || self.requests.has_screen_request(pane_id) {
                return;
            }
            let Some(interpretation) = self.interpret(pane_id, &blocked.agent).await else {
                return;
            };
            if interpretation.content.status == ScreenPromptStatus::Unknown {
                screen_prompt::note_unknown(&blocked.agent);
            }
            let content = Content::Screen {
                agent: blocked.agent.clone(),
                signature: interpretation.signature.clone(),
                keys: interpretation.keys.clone(),
            };
            let Ok(agent_request_id) = self.requests.open_screen(pane_id, &blocked.session, interpretation.content, content) else {
                return;
            };
            match self
                .watch(&agent_request_id, pane_id, &blocked.agent, interpretation.signature.as_deref())
                .await
            {
                Watched::Redetect => tokio::time::sleep(self.timings.settle).await,
                Watched::Stop => return,
            }
        }
    }

    /// 這個 pane 的 Agent 還在 blocked 嗎。
    async fn blocked_agent(&self, pane_id: &str) -> Option<BlockedAgent> {
        let snapshot = self.state.snapshot().await.ok()?;
        let agent = snapshot["snapshot"]["agents"].as_array()?.iter().find(|agent| agent["pane_id"] == pane_id)?;
        if agent["agent_status"] != "blocked" {
            return None;
        }
        Some(BlockedAgent {
            agent: agent["agent"].as_str().unwrap_or_default().to_owned(),
            session: agent["agent_session"]["value"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// 讀畫面並判讀;畫面可能還沒畫好,判讀不出選單時重讀幾次才放棄(`unknown`)。讀不到畫面回 `None`。
    async fn interpret(&self, pane_id: &str, agent: &str) -> Option<Interpretation> {
        let mut last = None;
        for attempt in 0..DETECT_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(self.timings.poll).await;
            }
            let text = read_visible(&self.state, pane_id).await?;
            let interpretation = screen_prompt::interpret(&text, agent);
            if interpretation.content.status != ScreenPromptStatus::Unknown {
                return Some(interpretation);
            }
            last = Some(interpretation);
        }
        last
    }

    /// 請求在等時盯著畫面:同一個選單(簽章相同)就繼續;選單變了或不見了就是在終端機答掉了。
    async fn watch(&self, agent_request_id: &str, pane_id: &str, agent: &str, signature: Option<&str>) -> Watched {
        loop {
            tokio::time::sleep(self.timings.poll).await;
            if !self.requests.is_open(agent_request_id) {
                // 回答送完、離開 blocked 或結構化請求出現:Pane 還在等就重新判讀。
                return if self.blocked_agent(pane_id).await.is_some() {
                    Watched::Redetect
                } else {
                    Watched::Stop
                };
            }
            let Some(text) = read_visible(&self.state, pane_id).await else { continue };
            let current = screen_prompt::signature_of(&text, agent);
            let changed = match signature {
                // 判讀不出的請求:畫面上出現選單了才換(畫面會動,不比對內容)。
                None => current.is_some(),
                Some(signature) => current.as_deref() != Some(signature),
            };
            if changed {
                // 主機正在送鍵回答時 close 不處理那個請求:等它做完。
                let outcome = if signature.is_some() {
                    AgentRequestOutcome::AnsweredOnTerminal
                } else {
                    AgentRequestOutcome::Gone
                };
                self.requests.close(agent_request_id, outcome);
            }
        }
    }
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
