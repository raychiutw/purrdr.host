//! 「看不懂 Agent 輸出」的診斷(raychiutw/purrdr.ios#1401):主機判讀 Agent 的文字或畫面失敗時,
//! 只記類別與 Agent 版本,不含任何內容;同一類別、同一 Agent 版本只記一次。
//! 所有判讀(提問結果、委派結果…)都只經這一個入口,版本字串過白名單與長度限制。

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use crate::service_log::ServiceLog;

/// 判讀的類別(記進 log 的固定字串)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Interpretation {
    /// AskUserQuestion 的結果。
    QuestionResult,
    /// 委派(subagent／workflow)工具的結果。
    DelegationResult,
    /// `agent.controls` 讀不出某項控制(`agent` 是固定的 Agent 種類名稱、`control` 是固定的控制名稱)。
    AgentControl { agent: &'static str, control: &'static str },
    /// `agent.controls.switch` 按了鍵卻確認不到結果(面板或畫面看不懂;`control` 是固定的控制名稱)。
    AgentSwitch { agent: &'static str, control: &'static str },
    /// `agent.stop` 畫面判不出主回合或背景子代理,或送了鍵沒確認停下(#429)。
    AgentStop { agent: &'static str },
    /// 沒有 hook 時,Pane 畫面上的選單判讀不出來(`agent` 是固定的 Agent 種類名稱,不認得的種類是 `other`)。
    ScreenPrompt { agent: &'static str },
    /// `pane.screen_state` 讀不出畫面上的某一項(`agent` 是固定的 Agent 種類名稱、`item` 是固定的項目名稱)。
    ScreenReading { agent: &'static str, item: &'static str },
    /// 使用者訊息裡看起來是上傳圖片來源註記(`[Image: source: …]`)卻抽不出路徑(訊息層沒有 Agent 版本)。
    Uploads,
    /// 套用修改(`apply_patch`)請求的欄位形狀認不得,核准預覽退回一般規則(`agent` 是固定的 Agent 種類名稱)。
    ApprovalPreview { agent: &'static str },
    /// herdr 的 `terminal.closed` 原因主機認不得(raychiutw/purrdr.host#350;只記類別,不含原文)。
    TerminalClose,
    /// Codex 非同步提問的選項表滿了,最舊的被淘汰(之後那些呼叫的自行輸入會當作所選;raychiutw/purrdr.host#395)。
    CodexQuestionOptionsEvicted,
}

impl Interpretation {
    fn label(self) -> String {
        match self {
            Self::QuestionResult => "question result".to_owned(),
            Self::DelegationResult => "delegation result".to_owned(),
            Self::AgentControl { control, .. } => format!("agent control {control}"),
            Self::AgentSwitch { control, .. } => format!("agent switch {control}"),
            Self::AgentStop { .. } => "agent stop".to_owned(),
            Self::ScreenPrompt { .. } => "screen prompt".to_owned(),
            Self::ScreenReading { item, .. } => format!("screen {item}"),
            Self::Uploads => "uploaded images".to_owned(),
            Self::ApprovalPreview { .. } => "approval preview".to_owned(),
            Self::TerminalClose => "terminal close reason".to_owned(),
            Self::CodexQuestionOptionsEvicted => "codex question options evicted".to_owned(),
        }
    }

    fn agent(self) -> &'static str {
        match self {
            Self::AgentControl { agent, .. }
            | Self::AgentSwitch { agent, .. }
            | Self::AgentStop { agent }
            | Self::ScreenPrompt { agent }
            | Self::ScreenReading { agent, .. }
            | Self::ApprovalPreview { agent } => agent,
            // 訊息層看不出是哪個 Agent。
            Self::Uploads => "unknown",
            Self::TerminalClose => "herdr",
            Self::CodexQuestionOptionsEvicted => "codex",
            _ => "claude",
        }
    }
}

/// 版本字串只留短而單純的(白名單字元、最多 32 字),否則記成 `unknown`。
fn sanitized(version: Option<&str>) -> &str {
    version
        .filter(|version| version.len() <= 32 && version.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c)))
        .unwrap_or("unknown")
}

/// 記過哪些(類別, 版本);`message` 只在第一次回傳要記的那行。
#[derive(Default)]
pub(crate) struct Notes {
    seen: Mutex<HashSet<(Interpretation, String)>>,
}

impl Notes {
    pub(crate) fn message(&self, interpretation: Interpretation, version: Option<&str>) -> Option<String> {
        let version = sanitized(version);
        let first_time = self
            .seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((interpretation, version.to_owned()));
        first_time.then(|| {
            format!(
                "conversation: unrecognized {} (agent={}, version={version})",
                interpretation.label(),
                interpretation.agent()
            )
        })
    }
}

static SINK: OnceLock<ServiceLog> = OnceLock::new();
static NOTES: OnceLock<Notes> = OnceLock::new();

/// 啟動時接上服務 log(只接一次)。
pub(crate) fn install(log: ServiceLog) {
    let _ = SINK.set(log);
}

/// 看不懂:同一類別、同一 Agent 版本只記一次。
pub(crate) fn note_unknown(interpretation: Interpretation, version: Option<&str>) {
    let notes = NOTES.get_or_init(Notes::default);
    if let Some(message) = notes.message(interpretation, version)
        && let Some(log) = SINK.get()
    {
        log.record(&message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_category_and_version_is_noted_once() {
        let notes = Notes::default();
        let first = notes.message(Interpretation::DelegationResult, Some("2.1.340"));
        assert_eq!(
            first.as_deref(),
            Some("conversation: unrecognized delegation result (agent=claude, version=2.1.340)")
        );
        assert_eq!(notes.message(Interpretation::DelegationResult, Some("2.1.340")), None);
        // 別的版本、別的類別各記一次。
        assert!(notes.message(Interpretation::DelegationResult, Some("2.1.341")).is_some());
        assert!(notes.message(Interpretation::QuestionResult, Some("2.1.340")).is_some());
    }

    #[test]
    fn odd_versions_collapse_into_unknown_and_carry_no_content() {
        let notes = Notes::default();
        let hostile = "x\nsecret=1";
        let message = notes.message(Interpretation::QuestionResult, Some(hostile)).unwrap();
        assert!(message.ends_with("version=unknown)"), "{message}");
        assert!(
            notes.message(Interpretation::QuestionResult, Some(&"9".repeat(33))).is_none(),
            "過長的也是 unknown,已記過"
        );
        assert!(notes.message(Interpretation::QuestionResult, None).is_none());
    }

    #[test]
    fn an_agent_control_is_noted_once_per_agent_control_and_version() {
        let notes = Notes::default();
        let model = Interpretation::AgentControl {
            agent: "agy",
            control: "model",
        };
        assert_eq!(
            notes.message(model, Some("1.5.20")).as_deref(),
            Some("conversation: unrecognized agent control model (agent=agy, version=1.5.20)")
        );
        assert_eq!(notes.message(model, Some("1.5.20")), None);
        assert!(
            notes
                .message(
                    Interpretation::AgentControl {
                        agent: "claude",
                        control: "model"
                    },
                    Some("1.5.20")
                )
                .is_some()
        );
    }

    #[test]
    fn an_unknown_terminal_close_is_noted_once_without_the_reason_text() {
        let notes = Notes::default();
        assert_eq!(
            notes.message(Interpretation::TerminalClose, None).as_deref(),
            Some("conversation: unrecognized terminal close reason (agent=herdr, version=unknown)")
        );
        assert_eq!(notes.message(Interpretation::TerminalClose, None), None);
    }

    #[test]
    fn a_screen_reading_is_noted_once_per_agent_item_and_version_without_content() {
        let notes = Notes::default();
        let suggestion = Interpretation::ScreenReading {
            agent: "claude",
            item: "suggestion",
        };
        assert_eq!(
            notes.message(suggestion, Some("2.1.340")).as_deref(),
            Some("conversation: unrecognized screen suggestion (agent=claude, version=2.1.340)")
        );
        assert_eq!(notes.message(suggestion, Some("2.1.340")), None);
        assert!(notes.message(suggestion, Some("2.1.341")).is_some());
        let other_item = Interpretation::ScreenReading {
            agent: "claude",
            item: "live preview",
        };
        assert!(notes.message(other_item, Some("2.1.340")).is_some());
    }
}
