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
        /// 只有摘錄的結果才有:以 [`Connection::tool_output`](crate::Connection::tool_output) 讀全文;主機太舊時是空的。
        full: Option<OutputId>,
        /// 這是 [`Part::Delegation`] 的結果時,主機看出來的;主機太舊時是空的。
        delegation: Option<DelegationResult>,
    },
    /// 使用者訊息附的圖片。
    Images {
        /// 一共幾張,不會少於 `paths`。
        count: u64,
        /// 說得出在哪裡的那幾張在主機上的路徑,照出現的順序;直接貼在終端機的沒有路徑,主機太舊時全部沒有。
        /// 以 [`Connection::find_file`](crate::Connection::find_file) 讀取,主機照平常的規則決定給不給。
        paths: Vec<String>,
    },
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
        kind: DelegationKind,
        title: Option<String>,
        detail: Option<String>,
        agent: Option<String>,
        /// 主機排好的模型名稱。
        model: Option<String>,
        background: bool,
    },
    /// 背景工作結束了。
    TaskEnded {
        /// 啟動它的那次呼叫;又交代一次才做完的沒有。
        call: Option<String>,
        task: Option<TaskId>,
        completed: bool,
        summary: Option<String>,
        result: Option<String>,
    },
    /// 另一個 Agent 交回的報告。
    HandBack {
        from: String,
        report: String,
    },
    /// Agent 訊息:Agent 互相寄的,不是使用者說的話。以 [`Client::reading_agent_messages`](crate::Client::reading_agent_messages) 連上的才有。
    AgentMessages {
        direction: AgentMessageDirection,
        /// 依主機的順序。
        messages: Vec<AgentMessage>,
    },
    /// 安靜回覆:Agent 表示這一輪沒有要說的話。以 [`Client::reading_agent_messages`](crate::Client::reading_agent_messages) 連上的才有。
    Quiet,
    /// 使用者在 Agent 裡直接執行的指令。
    Command(String),
    CommandOutput {
        stdout: String,
        stderr: String,
        truncated: bool,
        /// Agent 記下的結束代碼;沒有記下時是空的,不代表成功。
        exit_code: Option<i64>,
    },
    /// Agent 動過的檔案。
    File {
        action: FileAction,
        /// 主機上的路徑;主機不知道時是空的。
        path: String,
        /// `action` 是 [`FileAction::Image`] 時,圖片從哪裡來;這個版本不認得的來源是空的,當成一般圖片。
        image: Option<ImageSource>,
    },
    /// 較新版本才有,或主機也認不得的內容。
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMessageDirection {
    /// 別的 Agent 寄給這個 Agent。
    Received,
    /// 這個 Agent 寄給別的 Agent。
    Sent,
}

/// 一則 Agent 訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMessage {
    /// 收到的是寄件者,寄出的是收件者;主機不知道時是空的。
    pub name: Option<String>,
    pub subject: Option<String>,
    /// 主機只知道是誰寄的、或寄出的信只知道主旨時是空字串。
    pub body: String,
    /// 寄出的信是要問對方還是交給對方;主機沒說或說了不認得的時是空的。
    pub purpose: Option<AgentMessagePurpose>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMessagePurpose {
    Question,
    Handoff,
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

/// 圖片從哪裡來。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageSource {
    /// Agent 讀了主機上的圖片檔。
    Read,
    /// 工具交回的,例如畫面擷取。
    Captured,
    /// Agent 產生的。
    Generated,
}

/// 一個工具結果的全文在哪裡;只用來讀它,在產生這則訊息的對話裡有效。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OutputId(pub(crate) String);

/// 一次 workflow 的執行;只用來讀它的進度,在啟動它的對話裡有效。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkflowId(pub(crate) String);

/// 一個被交代工作的 Agent;同一個 Agent 又被交代時一樣,在交代它的對話裡有效。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskId(pub(crate) String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DelegationKind {
    Agent,
    Workflow,
    /// 這個版本不認得的。
    Unrecognized,
}

/// 委派的工具結果說了什麼。沒有 `task` 的對不到之後的事。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DelegationResult {
    /// 在背景執行,之後另有 [`Part::TaskEnded`]。
    Started {
        task: Option<TaskId>,
    },
    WorkflowStarted(WorkflowId),
    Completed {
        task: Option<TaskId>,
        report: Option<String>,
    },
    /// 又交代一個先前的 Agent 在背景繼續做;這次呼叫本身不是 [`Part::Delegation`]。
    Resumed {
        task: Option<TaskId>,
    },
    /// 主機看不懂;顯示原文。
    Unrecognized,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDelegation {
    outcome: String,
    agent_id: Option<String>,
    resumed_agent_id: Option<String>,
    run_id: Option<String>,
    report: Option<String>,
}

impl From<WireDelegation> for DelegationResult {
    fn from(wire: WireDelegation) -> Self {
        let task = wire.agent_id.map(TaskId);
        match (wire.outcome.as_str(), wire.run_id) {
            ("async_launched", _) => DelegationResult::Started { task },
            ("workflow_launched", Some(run)) => DelegationResult::WorkflowStarted(WorkflowId(run)),
            ("completed", _) => DelegationResult::Completed { task, report: wire.report },
            ("resumed", _) => DelegationResult::Resumed {
                task: wire.resumed_agent_id.map(TaskId),
            },
            _ => DelegationResult::Unrecognized,
        }
    }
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
        source: Option<String>,
        delegation: Option<WireDelegation>,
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
        #[serde(default)]
        kind: String,
        title: Option<String>,
        detail: Option<String>,
        agent_type: Option<String>,
        model: Option<String>,
        model_display: Option<String>,
        is_background: bool,
    },
    TaskNotification {
        call_id: Option<String>,
        task_id: Option<String>,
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
        exit_code: Option<i64>,
    },
    AgentFile {
        origin: String,
        path: String,
    },
    AgentMessages {
        direction: String,
        items: Vec<WireAgentMessage>,
    },
    Quiet {},
}

#[derive(Deserialize)]
struct WireAgentMessage {
    name: Option<String>,
    subject: Option<String>,
    body: String,
    purpose: Option<Value>,
}

/// 主機送來的一頁。`of_subagent` 是假的時,背景 Agent 自己的訊息不屬於這個對話,略過。
pub(crate) fn messages(texts: &[String], of_subagent: bool) -> Vec<Message> {
    texts
        .iter()
        .filter_map(|text| serde_json::from_str::<WireMessage>(text).ok())
        .filter(|message| of_subagent || !message.is_sidechain)
        .map(message)
        .collect()
}

fn message(wire: WireMessage) -> Message {
    let mut parts: Vec<Part> = wire.parts.into_iter().map(part).collect();
    if let Some(uploads) = wire.uploads.filter(|uploads| uploads.state == "found") {
        parts.retain(|part| !matches!(part, Part::Text(_) | Part::Images { .. }));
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
    let paths_of = |kind: &str| -> Vec<String> {
        let items = uploads.items.iter().filter(|item| item.kind == kind);
        items.map(|item| item.path.clone()).collect()
    };
    let (paths, files) = (paths_of("image"), paths_of("file"));
    let text = uploads.text.filter(|text| !text.is_empty()).map(Part::Text);
    let count = uploads.image_count.unwrap_or(0).max(paths.len() as u64);
    let images = (count > 0).then_some(Part::Images { count, paths });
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
            source,
            delegation,
        } => Part::ToolResult {
            call: call_id,
            text,
            failed: is_error,
            truncated,
            full: source.filter(|_| truncated).map(OutputId),
            delegation: delegation.map(DelegationResult::from),
        },
        WirePart::Skill { name } => Part::Skill(name),
        WirePart::Note { text } => Part::Note(text),
        WirePart::Interruption { kind } => match kind.as_str() {
            "stopped" => Part::Stopped,
            "toolNotRun" => Part::ToolNotRun,
            _ => Part::Unsupported,
        },
        WirePart::Images { count } => Part::Images { count, paths: Vec::new() },
        WirePart::Delegation {
            call_id,
            kind,
            title,
            detail,
            agent_type,
            model,
            model_display,
            is_background,
        } => Part::Delegation {
            call: call_id,
            kind: match kind.as_str() {
                "subagent" => DelegationKind::Agent,
                "workflow" => DelegationKind::Workflow,
                _ => DelegationKind::Unrecognized,
            },
            title,
            detail,
            agent: agent_type,
            model: model_display.or(model),
            background: is_background,
        },
        WirePart::TaskNotification {
            call_id,
            task_id,
            status,
            summary,
            result,
        } => Part::TaskEnded {
            call: call_id,
            task: task_id.map(TaskId),
            completed: status == "completed",
            summary,
            result,
        },
        WirePart::HandBack { from, report } => Part::HandBack { from, report },
        WirePart::ShellInput { command } => Part::Command(command),
        WirePart::ShellOutput {
            stdout,
            stderr,
            is_truncated,
            exit_code,
        } => Part::CommandOutput {
            stdout,
            stderr,
            truncated: is_truncated,
            exit_code,
        },
        WirePart::AgentFile { origin, path } => match origin.as_str() {
            "created" => file(FileAction::Created, path),
            "overwritten" => file(FileAction::Overwritten, path),
            "edited" => file(FileAction::Edited, path),
            "readImage" => image(Some(ImageSource::Read), path),
            "toolImage" => image(Some(ImageSource::Captured), path),
            "generatedImage" => image(Some(ImageSource::Generated), path),
            later if later.ends_with("Image") => image(None, path),
            _ => Part::Unsupported,
        },
        WirePart::AgentMessages { direction, items } => {
            let direction = match direction.as_str() {
                "received" => AgentMessageDirection::Received,
                "sent" => AgentMessageDirection::Sent,
                _ => return Part::Unsupported,
            };
            let messages = items.into_iter().map(|item| AgentMessage {
                name: item.name,
                subject: item.subject,
                body: item.body,
                purpose: match item.purpose.as_ref().and_then(Value::as_str) {
                    Some("question") => Some(AgentMessagePurpose::Question),
                    Some("handoff") => Some(AgentMessagePurpose::Handoff),
                    _ => None,
                },
            });
            Part::AgentMessages {
                direction,
                messages: messages.collect(),
            }
        }
        WirePart::Quiet {} => Part::Quiet,
    }
}

fn file(action: FileAction, path: String) -> Part {
    Part::File { action, path, image: None }
}

fn image(image: Option<ImageSource>, path: String) -> Part {
    Part::File {
        action: FileAction::Image,
        path,
        image,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parsed(message: Value) -> Vec<Part> {
        messages(&[message.to_string()], false).remove(0).parts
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
    fn an_exit_code_is_told_only_when_the_host_knows_it() {
        let ended = |code: Value| {
            let mut part = json!({"type": "shellOutput", "stdout": "a", "stderr": "b", "isTruncated": false});
            if !code.is_null() {
                part["exitCode"] = code;
            }
            parsed(json!({"id": "m1", "role": "user", "parts": [part]})).remove(0)
        };
        let told = |exit_code| Part::CommandOutput {
            stdout: "a".to_owned(),
            stderr: "b".to_owned(),
            truncated: false,
            exit_code,
        };
        assert_eq!(ended(json!(3)), told(Some(3)));
        assert_eq!(ended(json!(0)), told(Some(0)));
        assert_eq!(ended(Value::Null), told(None));
    }

    #[test]
    fn where_an_image_came_from_is_told_and_an_unknown_source_is_still_an_image() {
        let from = |origin: &str| parsed(json!({"id": "m1", "role": "user", "parts": [{"type": "agentFile", "origin": origin, "path": "/a.png"}]})).remove(0);
        let image = |image| Part::File {
            action: FileAction::Image,
            path: "/a.png".to_owned(),
            image,
        };
        assert_eq!(from("readImage"), image(Some(ImageSource::Read)));
        assert_eq!(from("toolImage"), image(Some(ImageSource::Captured)));
        assert_eq!(from("generatedImage"), image(Some(ImageSource::Generated)));
        assert_eq!(from("scannedImage"), image(None));
        assert_eq!(from("later"), Part::Unsupported);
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
                    kind: DelegationKind::Agent,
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
                Part::Images {
                    count: 1,
                    paths: vec!["/tmp/purrdr-uploads/a.png".to_owned()]
                },
                Part::Files(vec!["/tmp/purrdr-uploads/a.csv".to_owned()])
            ]
        );
    }

    #[test]
    fn what_a_delegation_led_to_is_told_and_only_an_excerpt_can_be_read_in_full() {
        let results = json!({"id": "m1", "role": "user", "parts": [
            {"type": "toolResult", "callId": "w1", "text": "", "isError": false, "delegation": {"outcome": "workflow_launched", "runId": "wf_1"}},
            {"type": "toolResult", "callId": "w2", "text": "", "isError": false, "delegation": {"outcome": "workflow_launched"}},
            {"type": "toolResult", "callId": "t1", "text": "", "isError": false, "truncated": true, "source": "s"},
            {"type": "toolResult", "callId": "t2", "text": "", "isError": false, "source": "s"}
        ]});
        let told: Vec<_> = parsed(results)
            .into_iter()
            .map(|part| match part {
                Part::ToolResult { full, delegation, .. } => (full, delegation),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            told,
            [
                (None, Some(DelegationResult::WorkflowStarted(WorkflowId("wf_1".to_owned())))),
                (None, Some(DelegationResult::Unrecognized)),
                (Some(OutputId("s".to_owned())), None),
                (None, None),
            ]
        );
    }

    #[test]
    fn the_shared_agent_message_cases_become_the_same_parts() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/agent-message-cases.json");
        let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let mut kinds = std::collections::BTreeSet::new();
        for case in cases["cases"].as_array().unwrap() {
            for message in case["messages"].as_array().unwrap() {
                for wire in message[1].as_array().unwrap() {
                    kinds.insert(wire["type"].as_str().unwrap());
                    let expected = match wire["type"].as_str().unwrap() {
                        "agentMessages" => Part::AgentMessages {
                            direction: match wire["direction"].as_str().unwrap() {
                                "received" => AgentMessageDirection::Received,
                                "sent" => AgentMessageDirection::Sent,
                                other => panic!("{other}"),
                            },
                            messages: wire["items"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|item| AgentMessage {
                                    name: text(&item["name"]),
                                    subject: text(&item["subject"]),
                                    body: text(&item["body"]).unwrap(),
                                    purpose: item["purpose"].as_str().map(|purpose| match purpose {
                                        "question" => AgentMessagePurpose::Question,
                                        "handoff" => AgentMessagePurpose::Handoff,
                                        other => panic!("{other}"),
                                    }),
                                })
                                .collect(),
                        },
                        "quiet" => Part::Quiet,
                        "text" => Part::Text(text(&wire["text"]).unwrap()),
                        _ => continue,
                    };
                    assert_eq!(part(wire.clone()), expected, "{}", case["name"]);
                }
            }
        }
        assert!(["agentMessages", "quiet", "text"].iter().all(|kind| kinds.contains(kind)), "{kinds:?}");
    }

    #[test]
    fn the_shared_upload_cases_keep_the_images_and_files_the_user_sent() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/upload-list-cases.json");
        let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut told = 0;
        for case in cases["cases"].as_array().unwrap() {
            let read = &case["expected"];
            let message = parsed(json!({"id": "m1", "role": case["role"], "parts": case["parts"], "uploads": read}));
            let images: Vec<_> = message
                .iter()
                .filter_map(|part| match part {
                    Part::Images { count, paths } => Some((*count, paths.clone())),
                    _ => None,
                })
                .collect();
            let files: Vec<_> = message
                .iter()
                .filter_map(|part| match part {
                    Part::Files(paths) => Some(paths.clone()),
                    _ => None,
                })
                .collect();
            let listed = |kind: &str| -> Vec<String> {
                let items = read["items"].as_array().into_iter().flatten().filter(|item| item["kind"] == kind);
                items.map(|item| item["path"].as_str().unwrap().to_owned()).collect()
            };
            if read["state"] != "found" {
                let attached = case["parts"].as_array().unwrap().iter().filter(|part| part["type"] == "images");
                let expected: Vec<_> = attached.map(|part| (part["count"].as_u64().unwrap(), Vec::new())).collect();
                assert_eq!((images, files), (expected, Vec::new()), "{}", case["name"]);
                continue;
            }
            told += 1;
            let count = read["image_count"].as_u64().unwrap();
            let expected: Vec<_> = (count > 0).then(|| (count, listed("image"))).into_iter().collect();
            assert_eq!(images, expected, "{}", case["name"]);
            assert_eq!(files.concat(), listed("file"), "{}", case["name"]);
        }
        assert!(told > 10, "{told}");
    }

    #[test]
    fn images_without_a_path_are_still_counted() {
        let message = |uploads: Value| parsed(json!({"id": "m1", "role": "user", "parts": [{"type": "images", "count": 3}], "uploads": uploads}));
        let one_known = json!({"state": "found", "text": "", "image_count": 3, "items": [{"kind": "image", "path": "/u/a.png"}]});
        let paths = vec!["/u/a.png".to_owned()];
        assert_eq!(message(one_known), [Part::Images { count: 3, paths }]);
        let older_host = [Part::Images { count: 3, paths: Vec::new() }];
        assert_eq!(message(Value::Null), older_host);
    }

    #[test]
    fn a_direction_from_a_newer_host_is_not_guessed() {
        let newer = json!({"type": "agentMessages", "direction": "overheard", "items": [{"body": "好"}]});
        assert_eq!(part(newer), Part::Unsupported);
    }

    #[test]
    fn a_purpose_from_a_newer_host_is_left_out() {
        let newer = json!({"type": "agentMessages", "direction": "sent", "items": [{"body": "好", "purpose": "broadcast"}]});
        let Part::AgentMessages { messages, .. } = part(newer) else { panic!() };
        assert_eq!(messages[0].purpose, None);
    }

    #[test]
    fn a_part_from_a_newer_host_keeps_its_message_and_subagent_messages_are_left_out() {
        let newer = json!({"id": "m1", "role": "assistant", "parts": [{"type": "hologram"}, {"type": "text", "text": "好"}]});
        assert_eq!(parsed(newer), [Part::Unsupported, Part::Text("好".to_owned())]);

        let subagent = json!({"id": "m2", "role": "assistant", "isSidechain": true, "parts": []});
        assert_eq!(messages(&[subagent.to_string()], false), []);
        assert_eq!(messages(&[subagent.to_string()], true).len(), 1, "讀子 Agent 自己的對話時就是要這些");
    }
}
