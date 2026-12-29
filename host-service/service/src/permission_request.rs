//! Claude 的權限請求(`PermissionRequest` hook,raychiutw/purrdr.host#129、purrdr.ios#ADR-0020):
//! 把 hook 輸入變成 [`AgentRequest`](agent_requests.rs)，並把裝置的回答變成 hook 要輸出的決定。
//! 只提供「允許一次」「拒絕」與 Claude 自己的選項(`permission_suggestions`)。

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent_requests::{Content, Seed};
use crate::approval_preview;
use crate::claude_hook::input_digest;
use crate::protocol::{AgentRequestKind, ApprovalCompleteness, ApprovalPreview, PermissionContent, PermissionDecision, PermissionOption};

/// 權限請求的內容:帶主機排好的核准預覽(#349)與完整程度(#520)。
pub(crate) fn permission_content(tool_name: &str, tool_input_json: String, options: Vec<PermissionOption>) -> PermissionContent {
    let previewed = approval_preview::preview(tool_name, &tool_input_json);
    previewed_content(tool_name, tool_input_json, options, previewed)
}

/// 其他 Agent 來源的權限請求:內容可能是寫給人看的文字,不是工具的參數。
pub(crate) fn source_permission_content(tool_name: &str, asked: String, options: Vec<PermissionOption>) -> PermissionContent {
    let previewed = approval_preview::preview_from_source(tool_name, &asked);
    previewed_content(tool_name, asked, options, previewed)
}

fn previewed_content(
    tool_name: &str,
    tool_input_json: String,
    options: Vec<PermissionOption>,
    (preview, completeness): (ApprovalPreview, ApprovalCompleteness),
) -> PermissionContent {
    PermissionContent {
        tool_name: tool_name.to_owned(),
        preview: Some(preview),
        completeness: Some(completeness),
        screen_details: None,
        tool_input_json,
        options,
    }
}

/// 拒絕時回給 Claude 的說明。
const DENIED_FROM_PHONE: &str = "Denied from Purrdr on the phone";

/// hook 送來的權限請求(`POST /v1/hook/permission`)。
#[derive(Debug, Deserialize)]
pub(crate) struct PermissionHookRequest {
    pub session_id: String,
    pub transcript_path: String,
    /// herdr 的 `HERDR_PANE_ID`。
    pub pane_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub permission_suggestions: Vec<Value>,
}

impl PermissionHookRequest {
    pub fn into_seed(self) -> Seed {
        let options = self
            .permission_suggestions
            .iter()
            .enumerate()
            .map(|(index, suggestion)| PermissionOption {
                index: i64::try_from(index).unwrap_or(i64::MAX),
                suggestion_json: suggestion.to_string(),
                label: None,
                semantic: None,
                persistent: None,
                accepts_text: None,
                description: None,
            })
            .collect();
        Seed {
            kind: AgentRequestKind::Permission,
            pane_id: self.pane_id,
            session_id: self.session_id,
            input_digest: input_digest(&self.tool_input),
            permission: Some(permission_content(&self.tool_name, self.tool_input.to_string(), options)),
            question: None,
            transcript_path: self.transcript_path,
            tool_name: self.tool_name,
            content: Content::Permission {
                suggestions: self.permission_suggestions,
            },
        }
    }
}

/// 拒絕理由的長度上限(字元,去掉前後空白之後算;#211)。理由會原樣交給 Agent(Claude 的 hook decision.message、
/// Antigravity 的 reason、Codex 的 `turn/steer` 使用者訊息),不設上限的話一個很長的理由就能塞滿 Agent 的上下文。
pub(crate) const MAX_DENY_MESSAGE_CHARS: usize = 2000;

/// 拒絕才看理由(其他回答忽略它);超過上限回原因,對裝置是 `invalid_message`,請求仍在等。三種 Agent 共用。
pub(crate) fn check_deny_message(decision: PermissionDecision, message: Option<&str>) -> Result<(), String> {
    if decision == PermissionDecision::Deny && message.is_some_and(|message| message.trim().chars().count() > MAX_DENY_MESSAGE_CHARS) {
        return Err(format!("message is too long (at most {MAX_DENY_MESSAGE_CHARS} characters)"));
    }
    Ok(())
}

/// 拒絕訊息:裝置有帶理由就用它(去掉前後空白),沒帶或只有空白用預設文字。
fn deny_message(message: Option<&str>) -> &str {
    message.map(str::trim).filter(|message| !message.is_empty()).unwrap_or(DENIED_FROM_PHONE)
}

/// Antigravity 的 `PreToolUse` hook 送來的工具呼叫(`POST /v1/hook/antigravity`,raychiutw/purrdr.host#207)。
#[derive(Debug, Deserialize)]
pub(crate) struct AntigravityHookRequest {
    /// agy 的 `conversationId`。
    pub session_id: String,
    pub transcript_path: String,
    /// herdr 的 `HERDR_PANE_ID`。
    pub pane_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
}

impl AntigravityHookRequest {
    pub fn into_seed(self) -> Seed {
        Seed {
            kind: AgentRequestKind::Permission,
            pane_id: self.pane_id,
            session_id: self.session_id,
            input_digest: input_digest(&self.tool_input),
            permission: Some(permission_content(&self.tool_name, self.tool_input.to_string(), Vec::new())),
            question: None,
            transcript_path: self.transcript_path,
            tool_name: self.tool_name,
            content: Content::AntigravityPermission,
        }
    }
}

/// 回答變成 Claude hook 的 `hookSpecificOutput.decision`;回答不合格時回原因。
pub(crate) fn claude_decision_output(
    suggestions: &[Value],
    decision: PermissionDecision,
    option_index: Option<i64>,
    message: Option<&str>,
) -> Result<Value, String> {
    let decision = match decision {
        PermissionDecision::AllowOnce => json!({"behavior": "allow"}),
        PermissionDecision::Deny => json!({"behavior": "deny", "message": deny_message(message)}),
        PermissionDecision::ClaudeOption => {
            let index = option_index.ok_or("option_index is required for claude_option")?;
            let suggestion = usize::try_from(index)
                .ok()
                .and_then(|index| suggestions.get(index))
                .ok_or("option_index is out of range")?;
            json!({"behavior": "allow", "updatedPermissions": [suggestion]})
        }
        PermissionDecision::Unrecognized => return Err("decision is not recognized".to_owned()),
    };
    Ok(json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}}))
}

/// Antigravity 的 `PreToolUse` 輸出。允許用 `auto_approve`:agy 1.5.25 實測 `allow` 仍會跳 TUI 提示，
/// `auto_approve` 才直接執行(組織政策或 agy 安全審查要求確認的，agy 照樣在 TUI 問)。拒絕的 `reason` 會交給模型。
pub(crate) fn antigravity_decision_output(decision: PermissionDecision, message: Option<&str>) -> Result<Value, String> {
    match decision {
        PermissionDecision::AllowOnce => Ok(json!({"decision": "auto_approve"})),
        PermissionDecision::Deny => Ok(json!({"decision": "deny", "reason": deny_message(message)})),
        PermissionDecision::ClaudeOption => Err("Antigravity has no options; answer allow_once or deny".to_owned()),
        PermissionDecision::Unrecognized => Err("decision is not recognized".to_owned()),
    }
}
