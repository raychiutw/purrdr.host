//! 讀工具執行中的輸出(`conversation.running_output`)。Agent 留下的檔案照 Claude Code 2.1.358 與 Antigravity 1.6.7 實際的樣子自己寫。

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};

const SESSION: &str = "00000000-0000-0000-0000-0000000000d1";
const PROJECT: &str = "-Users-demo-Projects-demo";
const LONG_AGO: &str = "2020-01-01T00:00:00.000Z";

struct Fixture {
    root: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
    transcript: PathBuf,
}

impl Fixture {
    async fn start(agent: &str) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let snapshot = json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
            "workspaces": [{"workspace_id": "w1", "label": "demo"}],
            "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "working",
                        "cwd": "/Users/demo/Projects/demo",
                        "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": SESSION}}]
        }}});
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let environment = TranscriptEnvironment {
            home: Some(root.path().to_owned()),
            claude_task_directory: Some(root.path().join("claude-tmp")),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), environment).await;
        let relative = match agent {
            "agy" => format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs/transcript.jsonl"),
            "codex" => format!(".codex/sessions/2026/12/31/rollout-2026-12-31T00-00-00-{SESSION}.jsonl"),
            _ => format!(".claude/projects/{PROJECT}/{SESSION}.jsonl"),
        };
        let transcript = under(root.path(), &relative);
        Fixture {
            root,
            _herdr: herdr,
            service,
            transcript,
        }
    }

    fn records(&self, lines: &[Value]) {
        write(&self.transcript, text_of(lines).as_bytes());
    }

    /// Claude Code 放這段對話的指令輸出的資料夾裡的一個檔案。
    fn task(&self, id: &str) -> PathBuf {
        under(self.root.path(), &format!("claude-tmp/{PROJECT}/{SESSION}/tasks/{id}.output"))
    }

    fn agy_task(&self, step: usize) -> PathBuf {
        let folder = self.transcript.parent().unwrap().parent().unwrap();
        folder.join("tasks").join(format!("task-{step}.log"))
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": SESSION}, "header": false}))
            .await;
        assert_eq!(located["type"], "transcript.locate.result", "{located}");
        client
    }

    async fn ask(&self, client: &mut TestClient, call: &str, known: Option<&Value>) -> Value {
        ask_of(client, &self.transcript, call, known).await
    }
}

async fn ask_of(client: &mut TestClient, transcript: &Path, call: &str, known: Option<&Value>) -> Value {
    let mut request = json!({"type": "conversation.running_output", "request_id": "o1", "path": transcript.to_string_lossy(), "call_id": call});
    if let Some(known) = known {
        request["known_version"] = known.clone();
    }
    client.request(request).await
}

fn under(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_owned(), |path, component| path.join(component))
}

fn write(path: &Path, content: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn text_of(lines: &[Value]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn calls(message: &str, call: &str, tool: &str, at: &str) -> Value {
    json!({"type": "assistant", "uuid": format!("a-{call}"), "timestamp": at, "message": {"id": message, "role": "assistant",
        "content": [{"type": "tool_use", "id": call, "name": tool, "input": {"command": "make"}}]}})
}

fn answers(call: &str, text: &str) -> Value {
    json!({"type": "user", "uuid": format!("u-{call}"), "timestamp": LONG_AGO, "message": {"role": "user",
        "content": [{"type": "tool_result", "tool_use_id": call, "content": text}]}, "toolUseResult": {"stdout": text, "stderr": ""}})
}

fn unsupported() -> Value {
    json!({"type": "conversation.running_output.result", "request_id": "o1", "state": "unsupported"})
}

#[tokio::test]
async fn a_running_command_is_read_until_its_result_is_in_the_transcript() {
    let fixture = Fixture::start("claude").await;
    let running = calls("m1", "call-1", "Bash", LONG_AGO);
    fixture.records(std::slice::from_ref(&running));
    let output = fixture.task("bfront");
    write(&output, b"line 1\nline 2\n");
    let mut client = fixture.client().await;

    let first = fixture.ask(&mut client, "call-1", None).await;
    let version = first["version"].clone();
    assert!(version.is_string(), "{first}");
    assert_eq!(
        first,
        json!({"type": "conversation.running_output.result", "request_id": "o1", "state": "running", "version": version,
               "text": "line 1\nline 2\n", "line_count": 2, "total_bytes": 14})
    );
    let same = fixture.ask(&mut client, "call-1", Some(&version)).await;
    assert_eq!(
        (&same["state"], &same["version"], same.get("text")),
        (&json!("running"), &version, None),
        "{same}"
    );

    write(&output, b"line 1\nline 2\nline 3");
    let more = fixture.ask(&mut client, "call-1", Some(&version)).await;
    assert_eq!((&more["text"], &more["line_count"]), (&json!("line 1\nline 2\nline 3"), &json!(3)), "{more}");

    std::fs::remove_file(&output).unwrap();
    fixture.records(&[running, answers("call-1", "line 1\nline 2\nline 3\nline 4")]);
    let ended = fixture.ask(&mut client, "call-1", Some(&more["version"])).await;
    assert_eq!(
        ended,
        json!({"type": "conversation.running_output.result", "request_id": "o1", "state": "finished"})
    );
}

#[tokio::test]
async fn output_that_cannot_be_told_whose_it_is_is_not_given() {
    let fixture = Fixture::start("claude").await;
    let mut client = fixture.client().await;
    let one = calls("m1", "call-1", "Bash", LONG_AGO);
    fixture.records(std::slice::from_ref(&one));
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "還沒有檔案");

    write(&fixture.task("bfront"), b"a\n");
    assert_eq!(fixture.ask(&mut client, "call-1", None).await["state"], "running");
    assert_eq!(fixture.ask(&mut client, "call-9", None).await, unsupported(), "紀錄裡沒有");
    write(&fixture.task("bother"), b"b\n");
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "兩份都可能是它的");
    std::fs::remove_file(fixture.task("bother")).unwrap();

    fixture.records(&[one.clone(), calls("m1", "call-2", "Bash", LONG_AGO)]);
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "同時有兩個指令");

    let folder = fixture.transcript.with_extension("").join("subagents");
    write(&folder.join("agent-a1.jsonl"), text_of(&[calls("s1", "call-3", "Bash", LONG_AGO)]).as_bytes());
    fixture.records(std::slice::from_ref(&one));
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "可能是子 Agent 的指令");
    std::fs::remove_dir_all(folder).unwrap();

    fixture.records(&[calls("m1", "call-1", "Read", LONG_AGO)]);
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "不是會輸出文字的工具");
    fixture.records(&[calls("m1", "call-1", "Bash", "2099-01-01T00:00:00.000Z")]);
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "檔案比指令舊,是以前留下的");
    fixture.records(&[
        one,
        json!({"type": "user", "uuid": "u9", "timestamp": LONG_AGO, "message": {"role": "user", "content": "重來"}}),
    ]);
    assert_ne!(fixture.ask(&mut client, "call-1", None).await["state"], "running", "中斷了,沒有寫下結果");
}

#[tokio::test]
async fn a_background_command_is_read_by_its_own_id_and_its_output_stays() {
    let fixture = Fixture::start("claude").await;
    let mut started = answers("call-1", "Command running in background with ID: bback");
    started["toolUseResult"] = json!({"stdout": "", "stderr": "", "backgroundTaskId": "bback"});
    let mut records = vec![calls("m1", "call-1", "Bash", LONG_AGO), started, calls("m2", "call-2", "Bash", LONG_AGO)];
    fixture.records(&records);
    write(&fixture.task("bback"), b"back 1\n");
    write(&fixture.task("bfront"), b"front 1\n");
    let mut client = fixture.client().await;

    let back = fixture.ask(&mut client, "call-1", None).await;
    let front = fixture.ask(&mut client, "call-2", None).await;
    assert_eq!((&back["state"], &back["text"]), (&json!("running"), &json!("back 1\n")), "{back}");
    assert_eq!((&front["state"], &front["text"]), (&json!("running"), &json!("front 1\n")), "{front}");

    write(&fixture.task("bback"), b"back 1\nback 2\n");
    let told = "<task-notification>\n<task-id>bback</task-id>\n<status>completed</status>\n</task-notification>";
    records.push(json!({"type": "queue-operation", "operation": "enqueue", "content": told}));
    fixture.records(&records);
    let ended = fixture.ask(&mut client, "call-1", Some(&back["version"])).await;
    assert_eq!((&ended["state"], &ended["text"]), (&json!("finished"), &json!("back 1\nback 2\n")), "{ended}");
}

/// 背景指令的檔案跑完還在;開它的子 Agent 結束了也不能當成是別的指令的。
#[tokio::test]
async fn what_an_agent_that_ended_left_behind_is_not_taken_for_a_command_that_is_waiting() {
    let fixture = Fixture::start("claude").await;
    let told = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>";
    fixture.records(&[
        json!({"type": "user", "toolUseResult": {"status": "async_launched", "agentId": "a1", "description": "Review"}}),
        calls("m1", "call-1", "Bash", LONG_AGO),
        json!({"type": "queue-operation", "operation": "enqueue", "content": told}),
    ]);
    let mut started = answers("call-3", "Command running in background with ID: bsub");
    started["toolUseResult"] = json!({"stdout": "", "stderr": "", "backgroundTaskId": "bsub"});
    let agent = fixture.transcript.with_extension("").join("subagents").join("agent-a1.jsonl");
    write(&agent, text_of(&[calls("s1", "call-3", "Bash", LONG_AGO), started]).as_bytes());
    write(&fixture.task("bsub"), b"theirs\n");
    let mut client = fixture.client().await;

    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported(), "還在等核准,沒有輸出");
    write(&fixture.task("bfront"), b"mine\n");
    assert_eq!(fixture.ask(&mut client, "call-1", None).await["text"], "mine\n");
}

/// 使用者可以把 Claude Code 的暫存資料夾改到別的地方;紀錄寫的位置要是這段對話的才讀。
#[tokio::test]
async fn a_background_command_is_read_where_the_transcript_says_and_ends_when_the_agent_stops_it() {
    let fixture = Fixture::start("claude").await;
    let elsewhere = under(fixture.root.path(), &format!("elsewhere/{PROJECT}/{SESSION}/tasks/bback.output"));
    let another = under(fixture.root.path(), "elsewhere/-Users-demo-Projects-other/s2/tasks/bother.output");
    write(&elsewhere, b"back 1\n");
    write(&another, b"not yours\n");
    let mut client = fixture.client().await;
    let started = |call: &str, id: &str, path: &Path| {
        let mut started = answers(call, &format!("Command running in background with ID: {id}"));
        started["toolUseResult"] = json!({"stdout": "", "stderr": "", "backgroundTaskId": id, "backgroundOutputPath": path.to_string_lossy()});
        started
    };
    let mut records = vec![
        calls("m1", "call-1", "Bash", LONG_AGO),
        started("call-1", "bback", &elsewhere),
        calls("m2", "call-2", "Bash", LONG_AGO),
        started("call-2", "bother", &another),
    ];
    fixture.records(&records);

    let back = fixture.ask(&mut client, "call-1", None).await;
    assert_eq!((&back["state"], &back["text"]), (&json!("running"), &json!("back 1\n")), "{back}");
    assert_eq!(fixture.ask(&mut client, "call-2", None).await, unsupported(), "別段對話的檔案不讀");

    let stopped = json!({"message": "Successfully stopped task: bback (make)", "task_id": "bback", "task_type": "local_bash", "command": "make"});
    records.push(json!({"type": "user", "uuid": "u8", "timestamp": LONG_AGO, "toolUseResult": stopped, "message": {"role": "user", "content": []}}));
    fixture.records(&records);
    let ended = fixture.ask(&mut client, "call-1", None).await;
    assert_eq!((&ended["state"], &ended["text"]), (&json!("finished"), &json!("back 1\n")), "{ended}");
}

#[tokio::test]
async fn only_the_end_of_a_long_output_is_given_and_secrets_stay_hidden() {
    let fixture = Fixture::start("claude").await;
    fixture.records(&[calls("m1", "call-1", "Bash", LONG_AGO)]);
    let mut client = fixture.client().await;
    let long: String = (0..20_000).map(|number| format!("第 {number} 行\r\n")).collect();
    let secret = format!("\u{1b}[31mghp_{}\u{1b}[0m\n", "a1B2".repeat(10));
    let output = fixture.task("bfront");
    write(&output, format!("{long}{secret}").as_bytes());

    let reply = fixture.ask(&mut client, "call-1", None).await;

    let text = reply["text"].as_str().unwrap();
    assert!(text.len() <= 64 * 1024 && text.len() > 60 * 1024, "{}", text.len());
    assert!(
        text.starts_with("第 ") && text.contains("第 19999 行\n[REDACTED]\n"),
        "從一行的開頭開始,遮蔽,不含控制字元"
    );
    assert_eq!(
        (&reply["is_partial"], &reply["line_count"], &reply["total_bytes"]),
        (&json!(true), &json!(20_001), &json!(long.len() + secret.len()))
    );

    let key: String = (0..1_500).map(|number| format!("{number:064}\n")).collect();
    write(
        &output,
        format!("-----BEGIN PRIVATE KEY-----\n{key}-----END PRIVATE KEY-----\nafter\n").as_bytes(),
    );
    let reply = fixture.ask(&mut client, "call-1", None).await;
    assert!(!reply["text"].as_str().unwrap().contains("00000"), "開頭在沒送的那一段的金鑰也不送");
    assert!(reply["text"].as_str().unwrap().ends_with("after\n"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_in_the_folder_is_not_followed() {
    let fixture = Fixture::start("claude").await;
    fixture.records(&[calls("m1", "call-1", "Bash", LONG_AGO)]);
    let elsewhere = fixture.root.path().join("elsewhere.txt");
    write(&elsewhere, b"secret\n");
    let link = fixture.task("bfront");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let mut client = fixture.client().await;

    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported());
}

#[tokio::test]
async fn an_antigravity_command_is_read_from_the_log_it_names() {
    let fixture = Fixture::start("agy").await;
    let step = |index: usize, source: &str, kind: &str, status: &str, more: Value| {
        let mut step = json!({"step_index": index, "source": source, "type": kind, "status": status, "created_at": "2026-12-31T11:32:25Z"});
        step.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        step
    };
    let command = json!({"tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"make\""}}]});
    let told = format!(
        "Created At: 2026-12-31T19:32:25+08:00\nTool is running as a background task with task id: {SESSION}/task-8\nTask Description: make\nLog output:\nline 1\r\n"
    );
    let mut records = vec![
        step(7, "MODEL", "PLANNER_RESPONSE", "DONE", command),
        step(8, "MODEL", "GENERIC", "RUNNING", json!({"content": told})),
    ];
    fixture.records(&records[..1]);
    write(&fixture.agy_task(8), b"line 1\r\nline 2\r\n");
    let mut client = fixture.client().await;
    assert_eq!(fixture.ask(&mut client, "agy-7:0", None).await, unsupported(), "還沒說輸出在哪裡");

    fixture.records(&records);
    let running = fixture.ask(&mut client, "agy-7:0", None).await;
    assert_eq!(
        (&running["state"], &running["text"], &running["line_count"]),
        (&json!("running"), &json!("line 1\nline 2\n"), &json!(2)),
        "{running}"
    );

    let ended = format!(
        "<SYSTEM_MESSAGE>\n[Message] sender={SESSION}/task-8 content=Task id \"{SESSION}/task-8\" finished with result:\nDuration: 14s\n</SYSTEM_MESSAGE>"
    );
    records.push(step(10, "SYSTEM", "SYSTEM_MESSAGE", "DONE", json!({"content": ended})));
    fixture.records(&records);
    let ended = fixture.ask(&mut client, "agy-7:0", Some(&running["version"])).await;
    assert_eq!((&ended["state"], ended.get("text")), (&json!("finished"), None), "{ended}");
}

#[tokio::test]
async fn an_agent_that_leaves_no_output_says_so_and_other_transcripts_are_refused() {
    let fixture = Fixture::start("codex").await;
    let call = json!({"timestamp": LONG_AGO, "type": "response_item", "payload": {"type": "function_call", "name": "exec_command", "call_id": "call-1", "arguments": "{}"}});
    fixture.records(&[
        json!({"timestamp": LONG_AGO, "type": "session_meta", "payload": {"id": SESSION, "cwd": "/Users/demo/Projects/demo"}}),
        call,
    ]);
    let mut client = fixture.client().await;
    assert_eq!(fixture.ask(&mut client, "call-1", None).await, unsupported());

    let stranger = fixture.root.path().join("other.jsonl");
    write(&stranger, b"{}\n");
    assert_eq!(ask_of(&mut client, &stranger, "call-1", None).await["code"], "transcript_not_allowed");
}
