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

use crate::agent_kind::{AgentKind, PATCH_APPROVAL_TOOLS};
use crate::approval_completeness::{Findings, judge};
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

/// 指令工具(Claude、Codex 的 `Bash`,Claude 在 Windows 的 `PowerShell`,Antigravity 的 `run_command`)。
const COMMAND_TOOLS: [&str; 3] = ["Bash", "PowerShell", "run_command"];

/// 寫檔工具:只顯示路徑(app 會另外提醒內容沒有顯示)。
const FILE_EDIT_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// 指令工具裡不影響執行內容的參數:說明、逾時,與只影響執行方式的 `run_in_background`。放寬權限的參數不在這裡。工作目錄另外放在 `working_directory`。
const HARMLESS_COMMAND_FIELDS: [&str; 7] = [
    "description",
    "toolSummary",
    "toolAction",
    "timeout",
    "timeout_ms",
    "WaitMsBeforeAsync",
    "run_in_background",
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
    capped(
        tool_input_json,
        lacks_arguments(tool_name, tool_input_json),
        full_preview(tool_name, tool_input_json),
    )
}

/// 其他來源核准的預覽:內容可能是來源寫給人看的文字,不是工具的參數,照原文顯示。
pub(crate) fn preview_from_source(tool_name: &str, asked: &str) -> (ApprovalPreview, ApprovalCompleteness) {
    if serde_json::from_str::<Map<String, Value>>(asked).is_ok() {
        preview(tool_name, asked)
    } else {
        capped(asked, false, general(tool_name, asked))
    }
}

/// 截到上限並判斷完整程度。
fn capped(input: &str, lacks_arguments: bool, mut preview: ApprovalPreview) -> (ApprovalPreview, ApprovalCompleteness) {
    let is_unreadable = preview.state == StructuredReadingState::Unknown && preview.text.is_none();
    let missing = input.is_empty() || input == "null" || is_unreadable || lacks_arguments;
    let mut is_truncated = false;
    if let Some(text) = &mut preview.text {
        let shown = truncated(text, PREVIEW_LIMIT);
        is_truncated = shown != *text;
        *text = shown;
    }
    let findings = Findings {
        missing,
        truncated: is_truncated,
        ..Findings::default()
    };
    (preview, judge(findings))
}

/// 空字串、空陣列、空物件、`null` 與沒開的旗標:沒有內容,也不影響執行。
fn is_inert(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

/// 指令、寫檔與套用修改一定要有參數:指令工具沒有指令、其他兩種整個是空的,就讀不到要核准什麼。
fn lacks_arguments(tool_name: &str, input: &str) -> bool {
    let is_command = COMMAND_TOOLS.contains(&tool_name);
    let needs_arguments = FILE_EDIT_TOOLS.contains(&tool_name) || patch_agent(tool_name).is_some();
    let Ok(value) = serde_json::from_str::<Value>(input) else {
        return false;
    };
    match value {
        Value::Object(object) if is_command => !command_fields().any(|field| object.get(field).is_some_and(|value| !is_inert(value))),
        Value::Object(object) => needs_arguments && object.values().all(is_inert),
        value => (is_command || needs_arguments) && is_inert(&value),
    }
}

fn patch_agent(tool_name: &str) -> Option<AgentKind> {
    PATCH_APPROVAL_TOOLS.iter().find(|(_, tool)| *tool == tool_name).map(|(agent, _)| *agent)
}

fn full_preview(tool_name: &str, tool_input_json: &str) -> ApprovalPreview {
    let Some(agent) = patch_agent(tool_name) else {
        return general(tool_name, tool_input_json);
    };
    if let Some(paths) = patch_paths(tool_input_json).filter(|paths| !paths.is_empty()) {
        return if patch_shows_everything(tool_input_json) {
            found(ApprovalPreviewKind::Paths, &paths.join("\n"), None)
        } else {
            found(ApprovalPreviewKind::Raw, tool_input_json, None)
        };
    }
    note_unknown(Interpretation::ApprovalPreview { agent: agent.herdr_name() }, None);
    let mut fallback = general(tool_name, tool_input_json);
    if fallback.state == StructuredReadingState::Found {
        fallback = found(ApprovalPreviewKind::Raw, tool_input_json, None);
    }
    fallback.state = StructuredReadingState::Unknown;
    fallback
}

/// 路徑清單是否就是全部:沒有清單以外的參數(例如要求開放寫入的 `grantRoot`;`description` 是理由),
/// 也沒有搬移目的地這種清單列不出來的東西。
fn patch_shows_everything(input: &str) -> bool {
    fn moves(value: &Value) -> bool {
        match value {
            Value::Object(fields) => fields
                .iter()
                .any(|(key, value)| (matches!(key.as_str(), "move_path" | "movePath") && !is_inert(value)) || moves(value)),
            Value::Array(items) => items.iter().any(moves),
            _ => false,
        }
    }
    serde_json::from_str::<Map<String, Value>>(input).is_ok_and(|object| {
        object
            .iter()
            .all(|(key, value)| key == "description" || is_inert(value) || (key == "changes" && !moves(value)))
    })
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
fn general(tool_name: &str, input: &str) -> ApprovalPreview {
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
            // 有會影響執行的參數沒顯示到,就顯示整包原文。
            let shows_everything = (kind == ApprovalPreviewKind::Path && FILE_EDIT_TOOLS.contains(&tool_name))
                || object.iter().all(|(key, other)| {
                    key == field || is_inert(other) || (kind == ApprovalPreviewKind::Command && is_covered(key, other, value, working_directory.as_deref()))
                });
            if shows_everything {
                return found(kind, value, working_directory);
            }
            break;
        }
    }
    found(ApprovalPreviewKind::Raw, input, working_directory)
}

/// 指令預覽以外的這個參數是否不用另外顯示:同一個指令的另一個欄位、已放進 `working_directory` 的工作目錄、說明或逾時。
fn is_covered(key: &str, value: &Value, command: &str, working_directory: Option<&str>) -> bool {
    let text = value.as_str();
    (command_fields().any(|field| field == key) && text == Some(command))
        || (WORKING_DIRECTORY_FIELDS.contains(&key) && text.is_some() && text == working_directory)
        || HARMLESS_COMMAND_FIELDS.contains(&key)
}

/// Claude、Codex 的 `cwd`,Antigravity 的 `Cwd`。
const WORKING_DIRECTORY_FIELDS: [&str; 2] = ["cwd", "Cwd"];

/// 指令類請求的工作目錄:有非空的指令欄位才算。
fn working_directory(object: &Map<String, Value>) -> Option<String> {
    if command_fields().any(|field| non_empty(object, field).is_some()) {
        WORKING_DIRECTORY_FIELDS.iter().find_map(|field| non_empty(object, field)).map(str::to_owned)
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
