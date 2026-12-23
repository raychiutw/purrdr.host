//! Codex 即時層(raychiutw/purrdr.host#206):主機服務接上 Codex TUI 所用的共用 app-server daemon。
//! 切面:真正的 WebSocket client 連主機服務(`TestClient`),背後是假 herdr 與暫存資料夾裡的 rollout,
//! daemon 是重播真實錄製的 `FakeCodexAppServer`(`fixtures/codex-0.174.0/`)。主機服務在錄製裡扮演 `B`(或 `B1`、`B2`),
//! 測試扮演 Codex TUI(`A`)。

use crate::support;
use crate::support::{HANG_LIMIT, quiet_window};

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::codex_app_server::{CodexClient, FakeCodexAppServer, LOADED_THREAD_LIST};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_codex_live_service};
use tempfile::TempDir;

/// herdr 回報的 Codex session(rollout 檔名裡的 id)。
const HERDR_SESSION: &str = "019a5b2c-0000-7000-8000-000000000206";
/// rollout 第一行 session_meta 的 id,也就是 daemon 裡的 thread id(fixture 清洗後的值)。
const THREAD: &str = "00000000-0000-4000-8000-000000000002";
/// 預設的重試間隔(測試縮短,但要夠測試端在主機服務重試前扮演 TUI 連上去)。
const RETRY: Duration = Duration::from_millis(1500);

struct Fixture {
    _home: TempDir,
    /// CODEX_HOME:unix socket 路徑有長度上限(macOS 104 bytes),放在短的 /tmp 底下。
    codex: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        Fixture::start_with_agent("codex").await
    }

    async fn start_with_agent(agent: &str) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let codex = support::control_socket::short_temp_dir();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot(agent))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            codex_home: Some(codex.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_codex_live_service(herdr.socket.clone(), transcripts, RETRY).await;
        Fixture {
            _home: home,
            codex,
            _herdr: herdr,
            service,
        }
    }

    fn home(&self) -> &Path {
        self._home.path()
    }

    fn codex_home(&self) -> PathBuf {
        self.codex.path().to_owned()
    }

    /// 共用 daemon 的 control socket。
    fn control_socket(&self) -> PathBuf {
        self.codex_home().join("app-server-control").join("app-server-control.sock")
    }

    fn rollout(&self, lines: &[Value]) -> PathBuf {
        let path = self
            .codex_home()
            .join(format!("sessions/2026/12/05/rollout-2026-12-05T00-00-00-{HERDR_SESSION}.jsonl"));
        write_lines(&path, lines);
        path
    }

    /// 連線、定位 Pane 的對話紀錄並以 live 開啟。
    async fn open_live(&self) -> Live {
        self.open(true).await
    }

    async fn open(&self, live: bool) -> Live {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": HERDR_SESSION}, "header": false}))
            .await;
        let path = located["path"].as_str().unwrap_or_else(|| panic!("{located}")).to_owned();
        let mut open = json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 50});
        if live {
            open["live"] = json!(true);
        }
        client.send(open).await;
        let mut live = Live {
            client,
            pending: VecDeque::new(),
            lives: VecDeque::new(),
        };
        let opened = live.next_other().await;
        assert_eq!(opened["type"], "conversation.open.result", "{opened}");
        live
    }
}

fn write_lines(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = lines.iter().map(|line| line.to_string() + "\n").collect();
    std::fs::write(path, text).unwrap();
}

fn append_lines(path: &Path, lines: &[Value]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for line in lines {
        file.write_all((line.to_string() + "\n").as_bytes()).unwrap();
    }
}

/// 一條開著 live 對話的連線:`conversation.live` 與其他訊息分開讀(兩者沒有先後保證)。
struct Live {
    client: TestClient,
    /// 讀 `conversation.live` 時順便讀到、還沒取走的其他訊息。
    pending: VecDeque<Value>,
    /// 讀其他訊息時順便讀到、還沒取走的 `conversation.live`。
    lives: VecDeque<Value>,
}

impl Live {
    /// 下一則 `conversation.live`。
    async fn next_live(&mut self) -> Value {
        if let Some(message) = self.lives.pop_front() {
            return message;
        }
        loop {
            let message = self.client.receive_within(HANG_LIMIT).await;
            if message["type"] == "conversation.live" {
                return message;
            }
            self.pending.push_back(message);
        }
    }

    /// 下一則不是 `conversation.live` 的訊息(即時層的訊息丟進 `lives`)。
    async fn next_other(&mut self) -> Value {
        if let Some(message) = self.pending.pop_front() {
            return message;
        }
        loop {
            let message = self.client.receive_within(HANG_LIMIT).await;
            if message["type"] != "conversation.live" {
                return message;
            }
            self.lives.push_back(message);
        }
    }
}

fn snapshot(agent: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "working",
                    "cwd": "/tmp/codex-fixture-work",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": HERDR_SESSION}}]
    }}})
}

fn session_meta() -> Value {
    json!({"timestamp": "2026-12-05T00:00:00.000Z", "type": "session_meta",
           "payload": {"id": THREAD, "timestamp": "2026-12-05T00:00:00.000Z", "cwd": "/tmp/codex-fixture-work", "originator": "codex_cli_rs"}})
}

fn methods_sent_by(server: &FakeCodexAppServer, client: &str) -> Vec<String> {
    server
        .received()
        .iter()
        .filter(|entry| entry.client == client)
        .map(|entry| entry.message["method"].as_str().unwrap_or("(reply)").to_owned())
        .collect()
}

/// fixture 01 的 TUI 那一端(A):開 thread、跑完一輪。
async fn tui_runs_the_first_turn(socket: &Path) -> CodexClient {
    let mut tui = CodexClient::connect(socket).await;
    tui.initialize().await;
    let started = tui.request(2, "thread/start", json!({"cwd": "/tmp/codex-fixture-work"})).await;
    assert_eq!(started["result"]["thread"]["id"], THREAD);
    tui.request(3, "turn/start", json!({"threadId": THREAD, "input": []})).await;
    tui.receive_until("turn/completed").await;
    tui
}

// MARK: - 功能契約

#[tokio::test]
async fn welcome_declares_the_codex_live_feature() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let features: Vec<&str> = welcome["features"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(features.contains(&"codex_live"), "{features:?}");
}

// MARK: - Pane → thread

#[tokio::test]
async fn live_conversation_resumes_the_thread_named_by_the_rollout_session_meta() {
    let fixture = Fixture::start().await;
    fixture.rollout(&[session_meta()]);
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), "01-thread-resume-and-agent-message.ndjson", &[LOADED_THREAD_LIST]);
    let _tui = tui_runs_the_first_turn(&fixture.control_socket()).await;

    let mut client = fixture.open_live().await;
    let live = client.next_live().await;

    assert_eq!(
        live,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "live", "codex_version": "0.174.0"})
    );
    assert_eq!(
        methods_sent_by(&server, "B"),
        ["initialize", "initialized", "thread/loaded/list", "thread/resume"]
    );
    let resume = server.received().into_iter().find(|entry| entry.message["method"] == "thread/resume").unwrap();
    assert_eq!(
        resume.message["params"]["threadId"], THREAD,
        "以 rollout 的 session_meta id 加入,不是 herdr 的 session 值"
    );
}

// MARK: - delta → 草稿

#[tokio::test]
async fn agent_message_deltas_become_drafts_until_the_turn_completes() {
    let fixture = Fixture::start().await;
    fixture.rollout(&[session_meta()]);
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), "02-approval-user-input-and-preempt.ndjson", &[LOADED_THREAD_LIST]);
    let mut tui = CodexClient::connect(&fixture.control_socket()).await;
    tui.initialize().await;

    let mut client = fixture.open_live().await;
    tui.request(2, "thread/resume", json!({"threadId": THREAD})).await;
    assert_eq!(client.next_live().await["state"], "live");

    // TUI 開始一輪、核准 echo hello;主機服務只看,不回核准。
    tui.send(json!({"jsonrpc": "2.0", "id": 3, "method": "turn/start", "params": {"threadId": THREAD, "input": []}}))
        .await;
    let approval = tui.receive_until("item/commandExecution/requestApproval").await;
    tui.send(json!({"jsonrpc": "2.0", "id": approval["id"], "result": {"decision": "accept"}}))
        .await;
    tui.receive_until("turn/completed").await;

    let mut drafts: Vec<Value> = Vec::new();
    let turn_completed = loop {
        let live = client.next_live().await;
        assert_eq!(live["state"], "live", "{live}");
        if let Some(turn) = live.get("turn_completed") {
            break turn.clone();
        }
        drafts.push(live["draft"].clone());
    };

    let finished: Vec<(&str, &str)> = drafts
        .iter()
        .filter(|draft| draft["completed"] == true)
        .map(|draft| (draft["item_id"].as_str().unwrap(), draft["text"].as_str().unwrap()))
        .collect();
    assert_eq!(finished.len(), 2, "{drafts:?}");
    assert_eq!(finished[0].1, "I’ll run `echo hello` in the current directory.");
    assert_eq!(finished[1].1, "The command printed `hello`.");
    for draft in &drafts {
        let (item, text) = (draft["item_id"].as_str().unwrap(), draft["text"].as_str().unwrap());
        let whole = finished.iter().find(|(id, _)| *id == item).unwrap().1;
        assert!(whole.starts_with(text), "草稿是寫完的全文的開頭,不重複也不跳字:{text:?} / {whole:?}");
        assert_eq!(draft["turn_id"], turn_completed);
    }
    let in_progress: Vec<&str> = drafts
        .iter()
        .filter(|draft| draft["completed"] == false)
        .map(|draft| draft["text"].as_str().unwrap())
        .collect();
    assert!(!in_progress.is_empty(), "寫完之前要先有進行中的草稿:{drafts:?}");
    assert!(
        in_progress.iter().all(|text| !text.is_empty()),
        "進行中的草稿帶到目前為止的文字:{in_progress:?}"
    );
    assert_eq!(
        methods_sent_by(&server, "B"),
        ["initialize", "initialized", "thread/loaded/list", "thread/resume"],
        "主機服務只讀:不回核准、不送其他請求"
    );
}

// MARK: - 沒有即時層:回報原因,照常讀對話紀錄

fn assistant_line(timestamp: &str, text: &str) -> Value {
    json!({"timestamp": timestamp, "type": "response_item",
           "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}})
}

/// 頁裡訊息的文字。
fn texts_of(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{page}"))
        .iter()
        .map(|text| {
            let message: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
            message["parts"][0]["text"].as_str().unwrap_or_default().to_owned()
        })
        .collect()
}

/// fixture 03 的 TUI 那一端(A):把 thread 開在 daemon 裡。
async fn tui_opens_the_thread_in_the_daemon(socket: &Path) -> CodexClient {
    let mut tui = CodexClient::connect(socket).await;
    tui.initialize().await;
    tui.request(2, "thread/start", json!({"cwd": "/tmp/codex-fixture-work"})).await;
    tui.request(3, "thread/inject_items", json!({"threadId": THREAD, "items": []})).await;
    tui
}

#[tokio::test]
async fn without_a_daemon_the_reason_is_reported_and_the_transcript_still_streams() {
    let fixture = Fixture::start().await;
    let rollout = fixture.rollout(&[session_meta(), assistant_line("2026-12-05T00:00:01.000Z", "第一則")]);

    let mut client = fixture.open_live().await;
    let live = client.next_live().await;
    append_lines(&rollout, &[assistant_line("2026-12-05T00:00:02.000Z", "第二則")]);
    let update = client.next_other().await;

    assert_eq!(
        live,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "unavailable", "reason": "daemon_not_found"})
    );
    assert_eq!(update["type"], "conversation.update", "{update}");
    assert_eq!(texts_of(&update["page"]), ["第二則"]);
}

#[tokio::test]
async fn a_thread_the_daemon_has_not_loaded_is_never_resumed_until_the_tui_joins() {
    // fixture 03:主機服務第一次查(B1)時 thread 不在 daemon 裡(例如 TUI 以 --no-daemon 跑);
    // TUI 把 thread 開在 daemon 裡之後,主機服務重試(B2)才加入。
    let fixture = Fixture::start().await;
    fixture.rollout(&[session_meta()]);
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), "03-loaded-thread-check-before-resume.ndjson", &[]);

    let mut client = fixture.open_live().await;
    let first = client.next_live().await;
    assert_eq!(
        first,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "unavailable", "reason": "thread_not_in_daemon"})
    );
    assert_eq!(
        methods_sent_by(&server, "B1"),
        ["initialize", "initialized", "thread/loaded/list"],
        "不在 daemon 裡就不 resume"
    );

    let _tui = tui_opens_the_thread_in_the_daemon(&fixture.control_socket()).await;
    let second = client.next_live().await;

    assert_eq!(second["state"], "live", "{second}");
    assert_eq!(
        methods_sent_by(&server, "B2"),
        ["initialize", "initialized", "thread/loaded/list", "thread/resume"]
    );
    server.finish().await;
}

#[tokio::test]
async fn a_daemon_older_than_0_157_0_is_reported_as_too_old() {
    let fixture = Fixture::start().await;
    fixture.rollout(&[session_meta()]);
    // 錄不到舊版 daemon:把 03 錄到的 userAgent 版本改成 0.156.0。
    let server = FakeCodexAppServer::start_rewritten(&fixture.control_socket(), "03-loaded-thread-check-before-resume.ndjson", &[], |message| {
        if let Some(agent) = message.pointer_mut("/result/userAgent") {
            *agent = json!("purrdr-fixture-recorder/0.156.0 (fixture)");
        }
    });

    let mut client = fixture.open_live().await;
    let live = client.next_live().await;

    assert_eq!(
        live,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "unavailable", "reason": "codex_too_old", "codex_version": "0.156.0"})
    );
    assert_eq!(methods_sent_by(&server, "B1"), ["initialize"], "太舊就不再往下談");
}

#[tokio::test]
async fn agents_other_than_codex_report_no_live_layer() {
    let fixture = Fixture::start_with_agent("claude").await;
    let transcript = fixture.home().join(format!(".claude/projects/-tmp-codex-fixture-work/{HERDR_SESSION}.jsonl"));
    write_lines(
        &transcript,
        &[json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-05T00:00:00.000Z", "message": {"role": "user", "content": "嗨"}})],
    );

    let mut client = fixture.open_live().await;
    let live = client.next_live().await;

    assert_eq!(
        live,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "unavailable", "reason": "unsupported_agent"})
    );
}

#[tokio::test]
async fn without_live_the_host_never_connects_to_the_daemon_or_sends_live_messages() {
    // 0.56.x app 不帶 live:不連 daemon、不送它解不開的 conversation.live。
    let fixture = Fixture::start().await;
    fixture.rollout(&[session_meta()]);
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), "03-loaded-thread-check-before-resume.ndjson", &[]);

    let mut client = fixture.open(false).await;
    let (frames, closed) = client.client.read_for(RETRY * 2).await;

    assert!(!closed);
    assert!(frames.iter().all(|frame| !frame.to_string().contains("conversation.live")), "{frames:?}");
    assert!(server.received().is_empty(), "{:?}", server.received());
}

// MARK: - 斷線後重新同步

#[tokio::test]
async fn after_the_daemon_goes_away_the_transcript_carries_on_and_the_live_layer_comes_back() {
    let fixture = Fixture::start().await;
    let rollout = fixture.rollout(&[session_meta()]);
    let first_daemon = FakeCodexAppServer::start_at(&fixture.control_socket(), "01-thread-resume-and-agent-message.ndjson", &[LOADED_THREAD_LIST]);
    let _tui = tui_runs_the_first_turn(&fixture.control_socket()).await;
    let mut client = fixture.open_live().await;
    assert_eq!(client.next_live().await["state"], "live");

    // daemon 結束(重啟或被關掉):即時層斷了,app 丟草稿、以對話紀錄為準。
    first_daemon.shut_down().await;
    assert_eq!(
        client.next_live().await,
        json!({"type": "conversation.live", "stream_id": "c1", "state": "unavailable", "reason": "disconnected"})
    );
    // 斷線期間寫完的回覆照樣從對話紀錄送來。
    append_lines(&rollout, &[assistant_line("2026-12-05T00:00:03.000Z", "斷線期間寫完的回覆")]);
    let update = client.next_other().await;
    assert_eq!(texts_of(&update["page"]), ["斷線期間寫完的回覆"]);
    assert_eq!(client.next_live().await["reason"], "daemon_not_found", "重試時 socket 已經不在");

    // daemon 回來,TUI 重新把 thread 開在 daemon 裡:即時層接回。
    let second_daemon = FakeCodexAppServer::start_at(&fixture.control_socket(), "03-loaded-thread-check-before-resume.ndjson", &[]);
    assert_eq!(client.next_live().await["reason"], "thread_not_in_daemon");
    let _tui = tui_opens_the_thread_in_the_daemon(&fixture.control_socket()).await;
    assert_eq!(client.next_live().await["state"], "live");
    second_daemon.finish().await;

    let (frames, _) = client.client.read_for(quiet_window(Duration::from_millis(600))).await;
    assert!(
        frames.iter().all(|frame| !frame.to_string().contains("斷線期間寫完的回覆")),
        "對話紀錄的訊息只送一次:{frames:?}"
    );
}
