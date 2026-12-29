//! 核准預覽由主機排版(raychiutw/purrdr.host#349、purrdr.ios spec #1401):`permission` 請求多帶 `preview`,
//! app 不再自行解讀 `tool_input_json`。
//!
//! 規則搬自 app 的 `ApprovalText.preview／inputPreview／workingFolder`(核准卡是安全畫面,所以沒有常見欄位或欄位互相矛盾時
//! 一律顯示原文,不猜):
//! - 工具輸入是物件時,依序取第一個非空字串欄位:`command`、`CommandLine`(指令)、`file_path`、`path`(路徑)、`url`(網址);
//!   `command` 與 `CommandLine` 同時是非空字串而且內容不同,顯示整包原文(不猜哪個會被執行)。
//! - 沒有常見欄位、或不是物件(JSON 以外的文字、陣列…)顯示原文;空物件或空字串沒有東西可顯示(`none`)。
//! - 套用修改(見 [`crate::agent_kind::PATCH_APPROVAL_TOOLS`]):`changes` 是以路徑為 key 的物件(路徑排序),或每筆帶
//!   `path`(`file_path`)的陣列時,列出檔案路徑(每行一個);其他形狀(欄位還沒有真實錄製)是 `unknown`,記診斷,
//!   預覽退回一般規則。
//! - 工作目錄:輸入有非空的 `command` 或 `CommandLine` 時,取非空字串的 `cwd`(Codex 的 shell 指令)。
//! - 文字超過 2,000 字(以字素計)截斷並加「…」。
//! - 同時回內容的完整程度(見 [`crate::approval_completeness`]):截短以實際字數為準,不看結尾有沒有「…」;
//!   輸入是空的或 `null`、或看不懂又排不出任何東西,是主機讀不到要核准什麼。
//!
//! 純函式;共用案例在 `protocol/approval-preview-cases.json`。

use serde_json::{Map, Value, json};

use crate::agent_kind::PATCH_APPROVAL_TOOLS;
use crate::approval_completeness::judge;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::protocol::{ApprovalCompleteness, ApprovalPreview, ApprovalPreviewKind, StructuredReadingState};
use crate::transcript_json::truncated;

/// 預覽最多幾個字。
const PREVIEW_LIMIT: usize = 2_000;

/// 一般工具輸入的常見欄位,依序取第一個非空字串。
const COMMON_FIELDS: [(&str, ApprovalPreviewKind); 5] = [
    ("command", ApprovalPreviewKind::Command),
    ("CommandLine", ApprovalPreviewKind::Command),
    ("file_path", ApprovalPreviewKind::Path),
    ("path", ApprovalPreviewKind::Path),
    ("url", ApprovalPreviewKind::Url),
];

/// 指令欄位(Claude 的 `command`、Antigravity 的 `CommandLine`):常見欄位表裡種類是指令的那幾項,只有這一份。
fn command_fields() -> impl Iterator<Item = &'static str> {
    COMMON_FIELDS
        .iter()
        .filter(|(_, kind)| *kind == ApprovalPreviewKind::Command)
        .map(|(field, _)| *field)
}

/// 工具輸入的核准預覽與內容的完整程度。
pub(crate) fn preview(tool_name: &str, tool_input_json: &str) -> (ApprovalPreview, ApprovalCompleteness) {
    capped(tool_input_json, full_preview(tool_name, tool_input_json))
}

/// 其他來源核准的預覽:內容可能是來源寫給人看的文字,不是工具的參數,照原文顯示。
pub(crate) fn preview_from_source(tool_name: &str, asked: &str) -> (ApprovalPreview, ApprovalCompleteness) {
    if serde_json::from_str::<Map<String, Value>>(asked).is_ok() {
        preview(tool_name, asked)
    } else {
        capped(asked, general(asked))
    }
}

/// 截到上限並判斷完整程度。
fn capped(input: &str, mut preview: ApprovalPreview) -> (ApprovalPreview, ApprovalCompleteness) {
    let is_unreadable = preview.state == StructuredReadingState::Unknown && preview.text.is_none();
    let missing = input.is_empty() || input == "null" || is_unreadable;
    let mut is_truncated = false;
    if let Some(text) = &mut preview.text {
        let shown = truncated(text, PREVIEW_LIMIT);
        is_truncated = shown != *text;
        *text = shown;
    }
    (preview, judge(false, missing, is_truncated))
}

fn full_preview(tool_name: &str, tool_input_json: &str) -> ApprovalPreview {
    let patch_agent = PATCH_APPROVAL_TOOLS.iter().find(|(_, tool)| *tool == tool_name).map(|(agent, _)| *agent);
    let Some(agent) = patch_agent else {
        return general(tool_input_json);
    };
    if let Some(paths) = patch_paths(tool_input_json).filter(|paths| !paths.is_empty()) {
        return found(ApprovalPreviewKind::Paths, &paths.join("\n"), None);
    }
    note_unknown(Interpretation::ApprovalPreview { agent: agent.herdr_name() }, None);
    let mut fallback = general(tool_input_json);
    fallback.state = StructuredReadingState::Unknown;
    fallback
}

/// 共用案例(`protocol/approval-preview-cases.json`)比對用:回主機會多帶的 `preview`。
pub fn describe(tool_name: &str, tool_input_json: &str) -> Value {
    json!(preview(tool_name, tool_input_json).0)
}

fn found(kind: ApprovalPreviewKind, text: &str, working_directory: Option<String>) -> ApprovalPreview {
    ApprovalPreview {
        state: StructuredReadingState::Found,
        kind: Some(kind),
        text: Some(text.to_owned()),
        working_directory,
    }
}

fn nothing() -> ApprovalPreview {
    ApprovalPreview {
        state: StructuredReadingState::None,
        kind: None,
        text: None,
        working_directory: None,
    }
}

/// 一般規則(沒有套用修改的特殊形狀)。
fn general(input: &str) -> ApprovalPreview {
    let Some(Value::Object(object)) = serde_json::from_str::<Value>(input).ok() else {
        return if input.is_empty() {
            nothing()
        } else {
            found(ApprovalPreviewKind::Raw, input, None)
        };
    };
    if object.is_empty() {
        return nothing();
    }
    let working_directory = working_directory(&object);
    let mut commands = command_fields().filter_map(|field| non_empty(&object, field));
    if let (Some(first), Some(second)) = (commands.next(), commands.next())
        && first != second
    {
        return found(ApprovalPreviewKind::Raw, input, working_directory);
    }
    for (field, kind) in COMMON_FIELDS {
        if let Some(value) = non_empty(&object, field) {
            return found(kind, value, working_directory);
        }
    }
    found(ApprovalPreviewKind::Raw, input, working_directory)
}

/// 指令類請求的工作目錄:有非空的指令欄位才算。
fn working_directory(object: &Map<String, Value>) -> Option<String> {
    if command_fields().any(|field| non_empty(object, field).is_some()) {
        non_empty(object, "cwd").map(str::to_owned)
    } else {
        None
    }
}

fn non_empty<'a>(object: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    object.get(field).and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// 套用修改的檔案路徑:`changes` 是以路徑為 key 的物件(排序),或每筆帶 `path`(`file_path`)的陣列;其他形狀是 `None`。
fn patch_paths(input: &str) -> Option<Vec<String>> {
    let Value::Object(object) = serde_json::from_str::<Value>(input).ok()? else {
        return None;
    };
    match object.get("changes")? {
        Value::Object(changes) => {
            let mut paths: Vec<String> = changes.keys().cloned().collect();
            paths.sort();
            Some(paths)
        }
        Value::Array(changes) => changes
            .iter()
            .map(|change| {
                let change = change.as_object()?;
                non_empty(change, "path").or_else(|| non_empty(change, "file_path")).map(str::to_owned)
            })
            .collect(),
        _ => None,
    }
}
