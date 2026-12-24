//! 對話裡的一則訊息。內容已由主機解析,名稱與上傳清單都用主機排好的;認不得的片段留著,不丟掉整則。

use serde::Deserialize;
use serde_json::Value;

/// 對話裡的一則訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// 同一個對話裡不會重複。
    pub id: String,
    pub role: Role,
    /// UTC 的 RFC 3339;對話紀錄沒有記時是空的。
    pub sent_at: Option<String>,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
    System,
}

/// 訊息的一個片段。文字是原文(可能有多行與控制字元),要顯示在終端機的人自己清理。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Part {
    /// Markdown。
    Text(String),
    Thinking(String),
    ToolCall {
        /// 同一次呼叫的結果帶一樣的值。
        call: Option<String>,
        /// 主機排好的工具名稱。
        tool: String,
        input: String,
    },
    ToolResult {
        call: Option<String>,
        text: String,
        failed: bool,
        /// 文字只是摘錄。
        truncated: bool,
    },
    /// 使用者訊息附的圖片張數。
    Images(u64),
    /// 使用者訊息附的檔案在主機上的路徑。
    Files(Vec<String>),
    Skill(String),
    Note(String),
    /// 使用者停止了 Agent。
    Stopped,
    /// 使用者中斷,正要執行的工具沒有執行。
    ToolNotRun,
    /// 交給另一個 Agent 或 workflow 做。
    Delegation {
        call: Option<String>,
        title: Option<String>,
        detail: Option<String>,
        agent: Option<String>,
        /// 主機排好的模型名稱。
        model: Option<String>,
        background: bool,
    },
    /// 背景工作結束了。
    TaskEnded {
        completed: bool,
        summary: Option<String>,
        result: Option<String>,
    },
    /// 另一個 Agent 交回的報告。
    HandBack {
        from: String,
        report: String,
    },
    /// 使用者在 Agent 裡直接執行的指令。
    Command(String),
    CommandOutput {
        stdout: String,
        stderr: String,
        truncated: bool,
    },
    /// Agent 動過的檔案。
    File {
        action: FileAction,
        /// 主機上的路徑;主機不知道時是空的。
        path: String,
    },
    /// 較新版本才有,或主機也認不得的內容。
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileAction {
    Created,
    Overwritten,
    Edited,
    /// 讀了或產生了一張圖片。
    Image,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireMessage {
    id: String,
    role: String,
    date: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(default)]
    parts: Vec<Value>,
    uploads: Option<WireUploads>,
}

#[derive(Deserialize)]
struct WireUploads {
    state: String,
    text: Option<String>,
    image_count: Option<u64>,
    #[serde(default)]
    items: Vec<WireUpload>,
}

#[derive(Deserialize)]
struct WireUpload {
    kind: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum WirePart {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        id: Option<String>,
        name: String,
        display_name: Option<String>,
        input: String,
    },
    ToolResult {
        call_id: Option<String>,
        text: String,
        is_error: bool,
        #[serde(default)]
        truncated: bool,
    },
    Skill {
        name: String,
    },
    Note {
        text: String,
    },
    Interruption {
        kind: String,
    },
    Images {
        count: u64,
    },
    Delegation {
        call_id: Option<String>,
        title: Option<String>,
        detail: Option<String>,
        agent_type: Option<String>,
        model: Option<String>,
        model_display: Option<String>,
        is_background: bool,
    },
    TaskNotification {
        status: String,
        summary: Option<String>,
        result: Option<String>,
    },
    HandBack {
        from: String,
        report: String,
    },
    ShellInput {
        command: String,
    },
    ShellOutput {
        stdout: String,
        stderr: String,
        is_truncated: bool,
    },
    AgentFile {
        origin: String,
        path: String,
    },
}

/// 主機送來的一頁;背景子 Agent 自己的訊息不屬於這個對話,略過。
pub(crate) fn messages(texts: &[String]) -> Vec<Message> {
    texts
        .iter()
        .filter_map(|text| serde_json::from_str::<WireMessage>(text).ok())
        .filter(|message| !message.is_sidechain)
        .map(message)
        .collect()
}

fn message(wire: WireMessage) -> Message {
    let mut parts: Vec<Part> = wire.parts.into_iter().map(part).collect();
    if let Some(uploads) = wire.uploads.filter(|uploads| uploads.state == "found") {
        parts.retain(|part| !matches!(part, Part::Text(_) | Part::Images(_)));
        parts.extend(uploaded(uploads));
    }
    Message {
        id: wire.id,
        role: match wire.role.as_str() {
            "user" => Role::User,
            "assistant" => Role::Agent,
            _ => Role::System,
        },
        sent_at: wire.date,
        parts,
    }
}

/// 使用者打的字與附的東西;原文裡的標記與路徑行主機已經拿掉。
fn uploaded(uploads: WireUploads) -> Vec<Part> {
    let files: Vec<String> = uploads.items.into_iter().filter(|item| item.kind == "file").map(|item| item.path).collect();
    let text = uploads.text.filter(|text| !text.is_empty()).map(Part::Text);
    let images = uploads.image_count.filter(|count| *count > 0).map(Part::Images);
    let files = (!files.is_empty()).then_some(Part::Files(files));
    [text, images, files].into_iter().flatten().collect()
}

fn part(value: Value) -> Part {
    let Ok(wire) = serde_json::from_value(value) else {
        return Part::Unsupported;
    };
    match wire {
        WirePart::Text { text } => Part::Text(text),
        WirePart::Thinking { text } => Part::Thinking(text),
        WirePart::ToolCall { id, name, display_name, input } => Part::ToolCall {
            call: id,
            tool: display_name.unwrap_or(name),
            input,
        },
        WirePart::ToolResult {
            call_id,
            text,
            is_error,
            truncated,
        } => Part::ToolResult {
            call: call_id,
            text,
            failed: is_error,
            truncated,
        },
        WirePart::Skill { name } => Part::Skill(name),
        WirePart::Note { text } => Part::Note(text),
        WirePart::Interruption { kind } => match kind.as_str() {
            "stopped" => Part::Stopped,
            "toolNotRun" => Part::ToolNotRun,
            _ => Part::Unsupported,
        },
        WirePart::Images { count } => Part::Images(count),
        WirePart::Delegation {
            call_id,
            title,
            detail,
            agent_type,
            model,
            model_display,
            is_background,
        } => Part::Delegation {
            call: call_id,
            title,
            detail,
            agent: agent_type,
            model: model_display.or(model),
            background: is_background,
        },
        WirePart::TaskNotification { status, summary, result } => Part::TaskEnded {
            completed: status == "completed",
            summary,
            result,
        },
        WirePart::HandBack { from, report } => Part::HandBack { from, report },
        WirePart::ShellInput { command } => Part::Command(command),
        WirePart::ShellOutput { stdout, stderr, is_truncated } => Part::CommandOutput {
            stdout,
            stderr,
            truncated: is_truncated,
        },
        WirePart::AgentFile { origin, path } => match origin.as_str() {
            "created" => file(FileAction::Created, path),
            "overwritten" => file(FileAction::Overwritten, path),
            "edited" => file(FileAction::Edited, path),
            "readImage" | "toolImage" | "generatedImage" => file(FileAction::Image, path),
            _ => Part::Unsupported,
        },
    }
}

fn file(action: FileAction, path: String) -> Part {
    Part::File { action, path }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parsed(message: Value) -> Vec<Part> {
        messages(&[message.to_string()]).remove(0).parts
    }

    #[test]
    fn every_part_of_the_shared_cases_is_understood_unless_the_host_did_not_understand_it_either() {
        for cases in ["claude-transcript-cases.json", "agent-transcript-cases.json"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol").join(cases);
            let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let mut parts = 0;
            for case in cases["cases"].as_array().unwrap() {
                for message in case["messages"].as_array().into_iter().flatten() {
                    assert!(serde_json::from_value::<WireMessage>(message.clone()).is_ok(), "{message}");
                    for wire in message["parts"].as_array().unwrap() {
                        parts += 1;
                        assert_eq!(part(wire.clone()) == Part::Unsupported, wire["type"] == "unrecognized", "{wire}");
                    }
                }
            }
            assert!(parts > 0);
        }
    }

    #[test]
    fn names_and_uploads_come_from_the_host() {
        let call = json!({"id": "m1", "role": "assistant", "isSidechain": false, "parts": [
            {"type": "toolCall", "id": "c1", "name": "mcp__github__get_issue", "displayName": "github get_issue", "input": "#7"},
            {"type": "delegation", "kind": "subagent", "isBackground": false, "model": "opus", "modelDisplay": "Opus"}
        ]});
        assert_eq!(
            parsed(call),
            [
                Part::ToolCall {
                    call: Some("c1".to_owned()),
                    tool: "github get_issue".to_owned(),
                    input: "#7".to_owned()
                },
                Part::Delegation {
                    call: None,
                    title: None,
                    detail: None,
                    agent: None,
                    model: Some("Opus".to_owned()),
                    background: false
                }
            ]
        );

        let uploaded = json!({"id": "m2", "role": "user", "isSidechain": false,
        "parts": [{"type": "text", "text": "[Image #1] 看這個\n/tmp/purrdr-uploads/a.csv"}, {"type": "images", "count": 1}],
        "uploads": {"state": "found", "text": "看這個", "image_count": 1, "items": [
            {"kind": "image", "path": "/tmp/purrdr-uploads/a.png"}, {"kind": "file", "path": "/tmp/purrdr-uploads/a.csv"}
        ]}});
        assert_eq!(
            parsed(uploaded),
            [
                Part::Text("看這個".to_owned()),
                Part::Images(1),
                Part::Files(vec!["/tmp/purrdr-uploads/a.csv".to_owned()])
            ]
        );
    }

    #[test]
    fn a_part_from_a_newer_host_keeps_its_message_and_subagent_messages_are_left_out() {
        let newer = json!({"id": "m1", "role": "assistant", "parts": [{"type": "hologram"}, {"type": "text", "text": "好"}]});
        assert_eq!(parsed(newer), [Part::Unsupported, Part::Text("好".to_owned())]);

        let subagent = json!({"id": "m2", "role": "assistant", "isSidechain": true, "parts": []});
        assert_eq!(messages(&[subagent.to_string()]), []);
    }
}
