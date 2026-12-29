//! 核准內容的完整程度(raychiutw/purrdr.host#520):app 看得到的是不是全部。所有來源的 `permission` 請求與畫面判讀的
//! 「完整判斷」都只問 [`judge`],判斷只有這一份。
//!
//! 共用案例在 `protocol/approval-completeness-cases.json`。

use serde_json::{Map, Value, json};

use crate::agent_kind::AgentKind;
use crate::permission_request::{permission_content, source_permission_content};
use crate::protocol::ApprovalCompleteness;
use crate::screen_prompt::{self, Content};

/// 同時符合多種時只回最需要提醒的一種:offscreen > missing > truncated > complete(schema 的 `ApprovalCompleteness`)。
pub(crate) fn judge(offscreen: bool, missing: bool, truncated: bool) -> ApprovalCompleteness {
    if offscreen {
        ApprovalCompleteness::Offscreen
    } else if missing {
        ApprovalCompleteness::Missing
    } else if truncated {
        ApprovalCompleteness::Truncated
    } else {
        ApprovalCompleteness::Complete
    }
}

/// 共用案例比對用:回主機會多帶的 `completeness` 與 `screen_details`。
#[doc(hidden)]
pub fn describe(case: &Value) -> Value {
    let text = |field: &str| case[field].as_str().unwrap_or_default();
    let content = match text("source") {
        "screen" => match screen_prompt::interpret(text("screen"), AgentKind::from_herdr(text("agent"))).content {
            Content::Permission(content) => content,
            Content::Question(_) => return json!({"error": "not a permission prompt"}),
        },
        "agent_source" => source_permission_content(text("tool_name"), text("tool_input_json").to_owned(), Vec::new()),
        _ => permission_content(text("tool_name"), text("tool_input_json").to_owned(), Vec::new()),
    };
    let mut described = Map::new();
    described.insert("completeness".to_owned(), json!(content.completeness));
    if let Some(details) = content.screen_details {
        described.insert("screen_details".to_owned(), json!(details));
    }
    Value::Object(described)
}
