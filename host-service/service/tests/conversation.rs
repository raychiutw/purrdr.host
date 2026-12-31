//! 核心聊天通道(raychiutw/purrdr.host#158、ADR-0024):主機服務直接讀對話紀錄，送已解析的訊息、metadata 與進度。
//! 以真正的 WebSocket client 連上主機服務，背後是回放錄製 snapshot 的假 herdr 與暫存家目錄裡的對話紀錄。

use crate::support;
use crate::support::{HANG_LIMIT, quiet_window};

use std::path::{Path, PathBuf};
use std::time::Duration;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";
const CODEX_SESSION: &str = "019a5b2c-0000-7000-8000-000000000158";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start(snapshot: Value) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture { home, _herdr: herdr, service }
    }

    async fn claude() -> Fixture {
        Fixture::start(recorded("session.snapshot.ndjson")).await
    }

    async fn codex() -> Fixture {
        Fixture::start(snapshot_with("codex", CODEX_SESSION)).await
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = relative.split('/').fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn claude_transcript(&self, content: &str) -> PathBuf {
        self.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}.jsonl"), content)
    }

    fn codex_rollout(&self, content: &str) -> PathBuf {
        self.write(
            &format!(".codex/sessions/2026/11/17/rollout-2026-11-17T10-00-00-{CODEX_SESSION}.jsonl"),
            content,
        )
    }

    /// 連線並定位 session,回傳連線與對話紀錄路徑。
    async fn locate(&self, session: &str) -> (TestClient, String) {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": session}, "header": false}))
            .await;
        let path = located["path"].as_str().unwrap_or_else(|| panic!("{located}")).to_owned();
        (client, path)
    }
}

fn snapshot_with(agent: &str, value: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": value}}]
    }}})
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": text}}).to_string() + "\n"
}

fn assistant_line(uuid: &str, text: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-12-03T01:00:05.000Z",
        "message": {"role": "assistant", "model": "claude-opus-4-6", "content": [{"type": "text", "text": text}]}})
    .to_string()
        + "\n"
}

fn open_request(request_id: &str, stream_id: &str, path: &str, limit: u32) -> Value {
    json!({"type": "conversation.open", "request_id": request_id, "stream_id": stream_id, "path": path, "limit": limit})
}

/// 頁裡的訊息 JSON 文字解成物件。
fn messages_of(page: &Value) -> Vec<Value> {
    page["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{page}"))
        .iter()
        .map(|text| serde_json::from_str(text.as_str().unwrap()).unwrap())
        .collect()
}

fn ids_of(page: &Value) -> Vec<String> {
    messages_of(page).iter().map(|message| message["id"].as_str().unwrap().to_owned()).collect()
}

// MARK: - 快照

#[tokio::test]
async fn open_returns_the_latest_messages_parsed_with_a_cursor() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&(user_line("u1", "第一句") + &assistant_line("a1", "回覆一") + &user_line("u2", "第二句") + &assistant_line("a2", "回覆二")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 2)).await;

    assert_eq!(reply["type"], "conversation.open.result", "{reply}");
    assert_eq!(reply["stream_id"], "c1");
    let page = &reply["page"];
    assert_eq!(page["reset"], true);
    assert_eq!(ids_of(page), ["u2", "a2"]);
    assert_eq!(
        messages_of(page)[1],
        json!({"id": "a2", "role": "assistant", "date": "2026-12-03T01:00:05.000Z", "isSidechain": false,
               "parts": [{"type": "text", "text": "回覆二"}]})
    );
    assert!(page["cursor"].is_string());
    assert!(page["older_cursor"].is_string(), "還有更早的訊息");
}

#[tokio::test]
async fn open_of_a_short_conversation_reaches_the_top() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&(user_line("u1", "你好") + &assistant_line("a1", "哈囉")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 50)).await;

    assert_eq!(ids_of(&reply["page"]), ["u1", "a1"]);
    assert_eq!(reply["page"].get("older_cursor"), None, "已到最前面");
}

#[tokio::test]
async fn open_parses_codex_rollouts_too() {
    let fixture = Fixture::codex().await;
    let message = json!({"timestamp": "2026-12-03T01:00:00Z", "type": "response_item",
        "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "你好 Codex"}]}});
    fixture.codex_rollout(&format!("{}\n{}\n", json!({"type": "session_meta", "payload": {"id": CODEX_SESSION}}), message));
    let (mut client, path) = fixture.locate(CODEX_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 10)).await;

    let messages = messages_of(&reply["page"]);
    assert_eq!(messages.len(), 1, "{reply}");
    assert_eq!(messages[0]["parts"], json!([{"type": "text", "text": "你好 Codex"}]));
}

#[tokio::test]
async fn open_refuses_paths_the_connection_has_not_located() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u0", "自己的"));
    fixture.claude_transcript(&user_line("u0", "自己的"));
    let stranger = fixture.write(".claude/projects/-tmp/other.jsonl", &user_line("u1", "秘密"));
    let (mut client, _) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &stranger.to_string_lossy(), 10)).await;

    assert_eq!(reply["code"], "transcript_not_allowed", "{reply}");
}

#[tokio::test]
async fn open_rejects_a_stream_id_already_in_use() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    let reply = client.request(open_request("r3", "c1", &path, 10)).await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
}

#[tokio::test]
async fn open_masks_secrets_and_trims_tool_output_like_the_journal_did() {
    let fixture = Fixture::claude().await;
    let result = json!({"type": "user", "uuid": "t1", "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "x", "content": "token ghp_".to_owned() + &"a".repeat(36) + " 之後 " + &"長".repeat(6000)}]}});
    fixture.claude_transcript(&(result.to_string() + "\n"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 10)).await;

    let text = reply["page"]["messages"][0].as_str().unwrap();
    assert!(!text.contains("ghp_"), "機密要遮蔽");
    assert!(text.contains("[REDACTED]"));
    assert!(text.chars().count() < 5000, "工具輸出只留摘錄");
}

#[tokio::test]
async fn open_does_not_create_an_event_journal() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    client.request(open_request("r2", "c1", &path, 10)).await;

    assert!(!fixture.service.stored_files().contains("journal"), "{}", fixture.service.stored_files());
}

// MARK: - 增量與游標

#[tokio::test]
async fn new_lines_are_pushed_as_parsed_increments() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    append(&transcript, &assistant_line("a1", "哈囉"));
    let push = client.receive().await;

    assert_eq!(push["type"], "conversation.update", "{push}");
    assert_eq!(push["stream_id"], "c1");
    assert_eq!(push["page"]["reset"], false);
    assert_eq!(ids_of(&push["page"]), ["a1"]);
    assert!(push["page"]["cursor"].is_string());
    assert_eq!(push["page"].get("older_cursor"), None);
}

#[tokio::test]
async fn open_with_a_valid_cursor_returns_only_what_came_after() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "你好") + &assistant_line("a1", "哈囉")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let first = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = first["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    append(&transcript, &user_line("u2", "又來"));

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": path, "limit": 10, "cursor": cursor}))
        .await;

    assert_eq!(reply["page"]["reset"], false, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["u2"]);
}

#[tokio::test]
async fn open_with_a_cursor_from_a_replaced_transcript_resends_the_snapshot() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "舊的第一句") + &assistant_line("a1", "舊的回覆")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let first = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = first["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    std::fs::write(
        &transcript,
        user_line("n1", "全新的對話內容比較長一些") + &assistant_line("n2", "全新的回覆也比較長一些") + &user_line("n3", "再多一句"),
    )
    .unwrap();

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": path, "limit": 10, "cursor": cursor}))
        .await;

    assert_eq!(reply["type"], "conversation.open.result", "不回錯誤:{reply}");
    assert_eq!(reply["page"]["reset"], true);
    assert_eq!(ids_of(&reply["page"]), ["n1", "n2", "n3"]);
}

#[tokio::test]
async fn open_with_a_garbage_cursor_resends_the_snapshot() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 10, "cursor": "垃圾"}))
        .await;

    assert_eq!(reply["page"]["reset"], true, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["u1"]);
}

#[tokio::test]
async fn a_replaced_transcript_while_following_pushes_a_fresh_snapshot() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "舊的第一句") + &assistant_line("a1", "舊的回覆")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    std::fs::write(
        &transcript,
        user_line("n1", "全新的對話內容比較長一些") + &assistant_line("n2", "全新的回覆也比較長一些") + &user_line("n3", "再多一句"),
    )
    .unwrap();
    let push = client.receive().await;

    assert_eq!(push["type"], "conversation.update", "{push}");
    assert_eq!(push["page"]["reset"], true);
    assert_eq!(ids_of(&push["page"]), ["n1", "n2", "n3"]);
    assert!(push.get("ended").is_none());
}

#[tokio::test]
async fn close_stops_the_pushes_and_unknown_streams_are_fine() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    let closed = client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    let unknown = client
        .request(json!({"type": "conversation.close", "request_id": "r4", "stream_id": "nope"}))
        .await;
    append(&transcript, &assistant_line("a1", "不該收到"));
    let (frames, _) = client.read_for(quiet_window(Duration::from_millis(800))).await;

    assert_eq!(closed, json!({"type": "conversation.close.result", "request_id": "r3"}));
    assert_eq!(unknown["type"], "conversation.close.result");
    assert!(frames.is_empty(), "關閉後不再推送");
}

#[tokio::test]
async fn a_vanished_transcript_ends_the_stream() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    std::fs::remove_file(&transcript).unwrap();
    let push = client.receive().await;

    assert_eq!(push["type"], "conversation.update", "{push}");
    assert_eq!(push["ended"], "absent");
}

// MARK: - rewind 只顯示目前分支(#201)

/// 帶 parentUuid 的 user 紀錄。
fn user_child(uuid: &str, parent: &str, text: &str) -> String {
    let mut line: Value = serde_json::from_str(&user_line(uuid, text)).unwrap();
    line["parentUuid"] = json!(parent);
    line.to_string() + "\n"
}

/// 明確帶 `parentUuid: null` 的 user 紀錄(分支判斷裡的「根」;沒有這個欄位的行不參與判斷、一律保留)。
fn user_root(uuid: &str, text: &str) -> String {
    let mut line: Value = serde_json::from_str(&user_line(uuid, text)).unwrap();
    line["parentUuid"] = Value::Null;
    line.to_string() + "\n"
}

fn assistant_child(uuid: &str, parent: &str, text: &str) -> String {
    let mut line: Value = serde_json::from_str(&assistant_line(uuid, text)).unwrap();
    line["parentUuid"] = json!(parent);
    line.to_string() + "\n"
}

fn tool_use_child(uuid: &str, parent: &str, call: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "parentUuid": parent,
        "message": {"role": "assistant", "model": "claude-opus-4-6", "content": [{"type": "tool_use", "id": call, "name": "Bash", "input": {"command": "ls"}}]}})
    .to_string()
        + "\n"
}

fn tool_result_child(uuid: &str, parent: &str, call: &str) -> String {
    json!({"type": "user", "uuid": uuid, "parentUuid": parent,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": "ok", "is_error": false}]}})
    .to_string()
        + "\n"
}

/// u1 → a1 → u2 → a2 之後，從 a1 分出 u2b → a3(rewind)。
fn rewound_transcript() -> String {
    user_line("u1", "第一句")
        + &assistant_child("a1", "u1", "回覆一")
        + &user_child("u2", "a1", "舊的第二句")
        + &assistant_child("a2", "u2", "舊的回覆二")
        + &user_child("u2b", "a1", "改過的第二句")
        + &assistant_child("a3", "u2b", "新的回覆二")
}

#[tokio::test]
async fn open_after_a_rewind_returns_only_the_current_branch() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 10)).await;

    assert_eq!(ids_of(&reply["page"]), ["u1", "a1", "u2b", "a3"], "{reply}");
}

/// 往前翻也只看目前的分支(#201):快照只取最後兩則(u2b、a3),往前翻那頁裡的 u2、a2 是 rewind 前的舊分支,
/// 不能因為它們剛好是那一頁的最後兩行就被當成目前的鏈。
#[tokio::test]
async fn older_after_a_rewind_does_not_show_the_old_branch() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 2)).await;
    assert_eq!(ids_of(&opened["page"]), ["u2b", "a3"], "{opened}");
    let cursor = opened["page"]["older_cursor"].as_str().expect("還有更早的訊息").to_owned();

    let older = client
        .request(json!({"type": "conversation.older", "request_id": "r3", "path": path, "cursor": cursor, "limit": 10}))
        .await;

    assert_eq!(ids_of(&older["page"]), ["u1", "a1"], "舊分支的 u2、a2 不能出現:{older}");
}

/// 一次翻一則:每一頁都接得上上一頁的目前分支,走到最前面時合起來正好是目前的鏈。
#[tokio::test]
async fn paging_older_one_message_at_a_time_after_a_rewind_walks_only_the_current_branch() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 1)).await;
    let mut seen = ids_of(&opened["page"]);
    let mut cursor = opened["page"]["older_cursor"].as_str().map(str::to_owned);

    let mut pages = 0;
    while let Some(current) = cursor {
        pages += 1;
        assert!(pages < 10, "翻不完:{seen:?}");
        let reply = client
            .request(json!({"type": "conversation.older", "request_id": format!("o{pages}"), "path": path, "cursor": current, "limit": 1}))
            .await;
        let mut page_ids = ids_of(&reply["page"]);
        page_ids.extend(seen);
        seen = page_ids;
        cursor = reply["page"]["older_cursor"].as_str().map(str::to_owned);
    }

    assert_eq!(seen, ["u1", "a1", "u2b", "a3"], "往前翻到最前面應該只有目前的鏈");
}

/// 回到第一則訊息重來(新的第一則 user 紀錄 parentUuid 是 null,與舊的第一則各自成為一個根):
/// 往前翻到鏈的起點之後,更早的舊根那一串都是舊分支,不能再冒出來。
#[tokio::test]
async fn paging_older_stops_at_the_root_of_the_current_chain() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(
        &(user_root("u1", "舊的第一句")
            + &assistant_child("a1", "u1", "舊的回覆")
            + &user_root("u1b", "重來的第一句")
            + &assistant_child("a1b", "u1b", "新的回覆")),
    );
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 1)).await;
    let mut seen = ids_of(&opened["page"]);
    let mut cursor = opened["page"]["older_cursor"].as_str().map(str::to_owned);

    let mut pages = 0;
    while let Some(current) = cursor {
        pages += 1;
        assert!(pages < 10, "翻不完:{seen:?}");
        let reply = client
            .request(json!({"type": "conversation.older", "request_id": format!("o{pages}"), "path": path, "cursor": current, "limit": 1}))
            .await;
        let mut page_ids = ids_of(&reply["page"]);
        page_ids.extend(seen);
        seen = page_ids;
        cursor = reply["page"]["older_cursor"].as_str().map(str::to_owned);
    }

    assert_eq!(seen, ["u1b", "a1b"], "舊的第一則那一串是舊分支");
}

/// 往前翻游標的分支接點是 app 帶回來的,不信任:格式不對就當沒有接點,不出錯、不 panic。
#[tokio::test]
async fn a_tampered_branch_anchor_in_the_older_cursor_is_ignored() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 2)).await;
    let cursor = opened["page"]["older_cursor"].as_str().expect("還有更早的訊息").to_owned();
    let base = cursor.rsplit_once('~').expect("帶著分支接點").0.to_owned();

    for tampered in [
        format!("{base}~has spaces"),
        format!("{base}~{}", "x".repeat(500)),
        format!("{base}~../../etc"),
        format!("{base}~~~"),
    ] {
        let reply = client
            .request(json!({"type": "conversation.older", "request_id": "t1", "path": path, "cursor": tampered, "limit": 10}))
            .await;
        assert_eq!(reply["type"], "conversation.older.result", "{tampered}:{reply}");
    }
    let unknown = client
        .request(json!({"type": "conversation.older", "request_id": "t2", "path": path, "cursor": format!("{base}~no-such-uuid"), "limit": 10}))
        .await;
    assert_eq!(
        ids_of(&unknown["page"]),
        ["u1", "a1", "u2", "a2"],
        "接點不在這頁裡:看不出誰是目前的鏈,全部保留(同接不上的片段):{unknown}"
    );
}

#[tokio::test]
async fn open_after_a_rewind_still_fills_the_limit_from_the_current_branch() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 3)).await;

    assert_eq!(ids_of(&reply["page"]), ["a1", "u2b", "a3"], "{reply}");
}

#[tokio::test]
async fn a_rewind_while_following_pushes_a_reset_with_the_new_branch() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "第一句") + &assistant_child("a1", "u1", "回覆一") + &user_child("u2", "a1", "舊的第二句")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let first = client.request(open_request("r2", "c1", &path, 10)).await;
    assert_eq!(ids_of(&first["page"]), ["u1", "a1", "u2"]);

    append(&transcript, &user_child("u2b", "a1", "改過的第二句"));
    let push = client.receive().await;

    assert_eq!(push["type"], "conversation.update", "{push}");
    assert_eq!(push["page"]["reset"], true, "rewind 要換掉整段對話:{push}");
    assert_eq!(ids_of(&push["page"]), ["u1", "a1", "u2b"]);

    append(&transcript, &assistant_child("a3", "u2b", "新的回覆"));
    let next = client.receive().await;
    assert_eq!(next["page"]["reset"], false, "reset 之後新分支上的新行是一般增量:{next}");
    assert_eq!(ids_of(&next["page"]), ["a3"]);
}

#[tokio::test]
async fn a_regenerated_reply_while_following_pushes_a_reset() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "問題") + &assistant_child("a1", "u1", "第一版")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    append(&transcript, &assistant_child("a1b", "u1", "重新生成"));
    let push = client.receive().await;

    assert_eq!(push["page"]["reset"], true, "{push}");
    assert_eq!(ids_of(&push["page"]), ["u1", "a1b"]);
}

#[tokio::test]
async fn a_linear_conversation_never_pushes_a_reset() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "你好") + &assistant_child("a1", "u1", "哈囉")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    append(&transcript, &user_child("u2", "a1", "再問"));
    let push = client.receive().await;

    assert_eq!(push["page"]["reset"], false, "{push}");
    assert_eq!(ids_of(&push["page"]), ["u2"]);
}

#[tokio::test]
async fn parallel_tool_results_are_siblings_not_a_rewind() {
    let fixture = Fixture::claude().await;
    let transcript =
        fixture.claude_transcript(&(user_line("u1", "跑兩個指令") + &tool_use_child("t1", "u1", "call_a") + &tool_use_child("t2", "t1", "call_b")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    append(&transcript, &tool_result_child("r1", "t1", "call_a"));
    let first = client.receive().await;
    assert_eq!(first["page"]["reset"], false, "{first}");
    append(&transcript, &tool_result_child("r2", "t2", "call_b"));
    let second = client.receive().await;
    assert_eq!(second["page"]["reset"], false, "{second}");
    append(&transcript, &assistant_child("a1", "r2", "做完了"));
    let third = client.receive().await;
    assert_eq!(third["page"]["reset"], false, "{third}");
    assert_eq!(ids_of(&third["page"]), ["a1"]);
}

#[tokio::test]
async fn open_with_a_cursor_resends_a_snapshot_when_a_rewind_happened_meanwhile() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "第一句") + &assistant_child("a1", "u1", "回覆一") + &user_child("u2", "a1", "舊的第二句")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let first = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = first["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    append(&transcript, &user_child("u2b", "a1", "改過的第二句"));

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": path, "limit": 10, "cursor": cursor}))
        .await;

    assert_eq!(reply["page"]["reset"], true, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["u1", "a1", "u2b"]);
}

// MARK: - 往前翻

fn many_turns(count: usize) -> String {
    (0..count)
        .map(|index| user_line(&format!("u{index}"), &format!("問題{index}")) + &assistant_line(&format!("a{index}"), &format!("回覆{index}")))
        .collect()
}

#[tokio::test]
async fn older_pages_back_until_the_top_without_gaps_or_overlap() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&many_turns(10));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 6)).await;
    let mut all_ids = ids_of(&opened["page"]);
    let mut cursor = opened["page"]["older_cursor"].as_str().map(str::to_owned);
    let mut pages = 0;

    while let Some(current) = cursor {
        let reply = client
            .request(json!({"type": "conversation.older", "request_id": format!("o{pages}"), "path": path, "cursor": current, "limit": 6}))
            .await;
        assert_eq!(reply["type"], "conversation.older.result", "{reply}");
        assert_eq!(reply["page"]["reset"], false);
        let mut earlier = ids_of(&reply["page"]);
        earlier.append(&mut all_ids);
        all_ids = earlier;
        cursor = reply["page"]["older_cursor"].as_str().map(str::to_owned);
        pages += 1;
        assert!(pages < 10, "不該翻不完");
    }

    let expected: Vec<String> = (0..10).flat_map(|index| [format!("u{index}"), format!("a{index}")]).collect();
    assert_eq!(all_ids, expected);
}

#[tokio::test]
async fn paging_older_from_another_host_version_starts_over_without_gaps_or_overlap() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&rewound_transcript());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 1)).await;
    let cursor = opened["page"]["older_cursor"].as_str().unwrap();
    let (position, branch) = cursor.rsplit_once('~').expect("帶著分支接點");
    let unversioned = format!("{}~{branch}", position.rsplit('~').next().unwrap());

    for earlier in [unversioned.clone(), format!("0.31.0-beta.121~{unversioned}")] {
        let mut page = older_page(&mut client, &path, &earlier).await;
        assert_eq!(page["reset"], true, "{page}");
        assert!(page["cursor"].is_string(), "{page}");
        let mut seen = ids_of(&page);
        while let Some(cursor) = page["older_cursor"].as_str() {
            page = older_page(&mut client, &path, cursor).await;
            assert_eq!(page["reset"], false, "{page}");
            seen.splice(0..0, ids_of(&page));
            assert!(seen.len() < 10, "翻不完:{seen:?}");
        }

        assert_eq!(seen, ["u1", "a1", "u2b", "a3"], "{earlier}");
    }
}

async fn older_page(client: &mut TestClient, path: &str, cursor: &str) -> Value {
    let reply = client
        .request(json!({"type": "conversation.older", "request_id": "older", "path": path, "cursor": cursor, "limit": 1}))
        .await;
    assert_eq!(reply["type"], "conversation.older.result", "{reply}");
    reply["page"].clone()
}

#[tokio::test]
async fn older_with_a_cursor_from_a_replaced_transcript_resends_the_latest_snapshot() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&many_turns(10));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 4)).await;
    let cursor = opened["page"]["older_cursor"].as_str().unwrap().to_owned();
    std::fs::write(
        &transcript,
        user_line("n1", "完全不同的內容 完全不同的內容") + &assistant_line("n2", "完全不同的回覆 完全不同的回覆"),
    )
    .unwrap();

    let reply = client
        .request(json!({"type": "conversation.older", "request_id": "r3", "path": path, "cursor": cursor, "limit": 4}))
        .await;

    assert_eq!(reply["type"], "conversation.older.result", "不回錯誤:{reply}");
    assert_eq!(reply["page"]["reset"], true);
    assert_eq!(ids_of(&reply["page"]), ["n1", "n2"]);
    assert!(reply["page"]["cursor"].is_string());
}

#[tokio::test]
async fn open_and_older_stay_within_max_bytes_on_a_big_transcript() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&many_turns(3000));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 100000, "max_bytes": 4096}))
        .await;

    let count = ids_of(&reply["page"]).len();
    assert!(count > 0 && count < 100, "只讀 max_bytes 內的訊息:{count}");
    assert!(reply["page"]["older_cursor"].is_string(), "上限內讀不完時仍可往前翻");
}

#[tokio::test]
async fn open_rejects_non_positive_limits() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let zero_limit = client.request(open_request("r2", "c1", &path, 0)).await;
    let zero_bytes = client
        .request(json!({"type": "conversation.open", "request_id": "r3", "stream_id": "c2", "path": path, "limit": 5, "max_bytes": 0}))
        .await;

    assert_eq!(zero_limit["code"], "invalid_message");
    assert_eq!(zero_bytes["code"], "invalid_message");
}

// MARK: - metadata 與進度

fn claude_reply_with_usage(uuid: &str, model: &str, input: i64, effort: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "isSidechain": false, "effort": effort,
        "message": {"role": "assistant", "model": model, "content": [{"type": "text", "text": "好"}],
                    "usage": {"input_tokens": input, "output_tokens": 10}}})
    .to_string()
        + "\n"
}

#[tokio::test]
async fn snapshot_carries_metadata_and_progress_including_state_older_than_the_messages() {
    let fixture = Fixture::claude().await;
    let permission = json!({"type": "permission-mode", "permissionMode": "bypassPermissions"}).to_string() + "\n";
    let todo = json!({"type": "assistant", "uuid": "t0", "message": {"role": "assistant", "model": "claude-opus-4-6", "content": [
        {"type": "tool_use", "id": "x", "name": "TodoWrite", "input": {"todos": [{"content": "寫測試", "status": "in_progress"}]}}]}})
    .to_string()
        + "\n";
    fixture.claude_transcript(&(permission + &todo + &many_turns(20) + &claude_reply_with_usage("last", "claude-haiku-4-5", 1000, "high")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 3)).await;

    let page = &reply["page"];
    assert_eq!(page["metadata"], json!({"model": "claude-haiku-4-5", "effort": "high"}));
    assert_eq!(page["progress"]["context"], json!({"tokens": 1010, "limit": 200000}));
    assert_eq!(page["progress"]["todos"], json!([{"text": "寫測試", "status": "in_progress"}]));
    assert_eq!(page["progress"]["permission_mode"], "bypassPermissions");
    assert_eq!(page["progress"]["observed_permission_modes"], json!(["bypassPermissions"]));
}

#[tokio::test]
async fn updates_carry_metadata_and_progress_only_when_they_change() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&claude_reply_with_usage("a1", "claude-haiku-4-5", 1000, "low"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    append(&transcript, &claude_reply_with_usage("a2", "claude-haiku-4-5", 2000, "low"));
    let changed_context = client.receive().await;
    append(&transcript, &user_line("u1", "只有文字"));
    let nothing_new = client.receive().await;

    assert_eq!(changed_context["page"]["progress"]["context"], json!({"tokens": 2010, "limit": 200000}));
    assert_eq!(changed_context["page"].get("metadata"), None, "模型與 effort 沒變就不帶");
    assert_eq!(nothing_new["page"].get("progress"), None);
    assert_eq!(nothing_new["page"].get("metadata"), None);
    assert_eq!(ids_of(&nothing_new["page"]), ["u1"]);
}

#[tokio::test]
async fn claude_tasks_follow_the_conversation_and_go_away_once_they_are_uncertain() {
    let recorded = include_str!("../../../fixtures/claude-2.1.358/tasks.jsonl").replace(r#""permissionMode":"default","#, "");
    let lines: Vec<&str> = recorded.split_inclusive('\n').collect();
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&lines[..4].concat());
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let opened = client.request(open_request("r2", "c1", &path, 10)).await;
    assert_eq!(opened["page"]["progress"]["todos"], json!([{"text": "整理標籤", "status": "pending"}]));

    append(&transcript, &lines[4..].concat());
    let changed = client.receive().await;
    assert_eq!(
        changed["page"]["progress"]["todos"],
        json!([
            {"text": "整理標籤", "status": "completed"},
            {"text": "更新說明文件", "status": "in_progress"},
            {"text": "接著做", "status": "pending"},
        ])
    );

    let call = json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "x", "name": "TaskUpdate", "input": {"taskId": "8", "status": "completed"}}]}});
    let result = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "x", "content": "好"}]},
        "toolUseResult": {"success": true, "taskId": "8", "updatedFields": ["status"], "statusChange": {"from": "pending", "to": "completed"}}});
    append(&transcript, &format!("{call}\n{result}\n"));
    let uncertain = client.receive().await;
    assert_eq!(uncertain["page"]["progress"], json!({"todos_known": false}));
}

#[tokio::test]
async fn a_metadata_only_change_is_pushed_without_messages() {
    let fixture = Fixture::codex().await;
    let meta = json!({"type": "session_meta", "payload": {"id": CODEX_SESSION}});
    let rollout = fixture.codex_rollout(&format!("{meta}\n"));
    let (mut client, path) = fixture.locate(CODEX_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 10)).await;
    assert_eq!(opened["page"].get("metadata"), None, "Agent 沒有的欄位就缺席");

    append(&rollout, &(json!({"timestamp": "2026-12-03T01:00:00Z", "type": "turn_context", "payload": {"model": "gpt-5.5", "effort": "high", "approval_policy": "on-request"}}).to_string() + "\n"));
    let push = client.receive().await;

    assert_eq!(push["page"]["messages"], json!([]));
    assert_eq!(
        push["page"]["metadata"],
        json!({"model": "gpt-5.5", "effort": "high", "approval_policy": "on-request"})
    );
}

// MARK: - 預覽與離開摘要

#[tokio::test]
async fn previews_return_the_last_sentence_progress_and_skip_unchanged_versions() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u1", "你好") + &assistant_line("a1", "**整理**好了")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let request = |request_id: &str, known: Option<&str>| {
        let mut entry = json!({"key": "w1:p1", "path": path});
        if let Some(known) = known {
            entry["known_version"] = json!(known);
        }
        json!({"type": "conversation.previews", "request_id": request_id, "entries": [entry]})
    };

    let first = client.request(request("r2", None)).await;
    let preview = &first["previews"][0];
    let version = preview["version"].as_str().unwrap().to_owned();
    let unchanged = client.request(request("r3", Some(&version))).await;
    append(&transcript, &assistant_line("a2", "又一則"));
    let appended = client.request(request("r4", Some(&version))).await;

    assert_eq!(first["type"], "conversation.previews.result", "{first}");
    assert_eq!(preview["change"], "whole");
    assert_eq!(preview["text"], "整理好了");
    assert_eq!(preview["is_from_user"], false);
    assert_eq!(preview["date"], "2026-12-03T01:00:05.000Z");
    assert_eq!(preview["progress"]["permission_mode"], Value::Null);
    assert_eq!(unchanged["previews"][0]["change"], "unchanged");
    assert_eq!(unchanged["previews"][0].get("text"), None);
    assert_eq!(appended["previews"][0]["change"], "appended");
    assert_eq!(appended["previews"][0]["text"], "又一則");
}

#[tokio::test]
async fn previews_refuse_unlocated_paths_and_skip_unreadable_ones() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let stranger = fixture.write(".claude/projects/-tmp/other.jsonl", &user_line("u1", "秘密"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let refused = client
        .request(json!({"type": "conversation.previews", "request_id": "r2", "entries": [{"key": "a", "path": path}, {"key": "b", "path": stranger.to_string_lossy()}]}))
        .await;

    assert_eq!(refused["code"], "transcript_not_allowed");
}

#[tokio::test]
async fn away_counts_the_turns_since_the_given_time() {
    let fixture = Fixture::claude().await;
    let line = |kind: &str, uuid: &str, text: &str, time: &str| {
        let message = if kind == "user" {
            json!({"role": "user", "content": text})
        } else {
            json!({"role": "assistant", "model": "claude-opus-4-6", "content": [{"type": "text", "text": text}]})
        };
        json!({"type": kind, "uuid": uuid, "timestamp": time, "message": message}).to_string() + "\n"
    };
    fixture.claude_transcript(
        &(line("user", "u0", "早", "2026-12-03T00:00:00.000Z")
            + &line("assistant", "a0", "早的回覆", "2026-12-03T00:01:00.000Z")
            + &line("user", "u1", "問", "2026-12-03T01:00:00.000Z")
            + &line("assistant", "a1", "答", "2026-12-03T01:10:00.000Z")),
    );
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.away", "request_id": "r2", "path": path, "since": "2026-12-03T00:30:00Z"}))
        .await;
    let bad = client
        .request(json!({"type": "conversation.away", "request_id": "r3", "path": path, "since": "昨天"}))
        .await;

    assert_eq!(
        reply,
        json!({"type": "conversation.away.result", "request_id": "r2", "turns": 1, "work_minutes": 10})
    );
    assert_eq!(bad["code"], "invalid_message");
}

// MARK: - subagent

#[tokio::test]
async fn subagent_returns_its_path_and_the_parent_messages_that_mention_the_call() {
    let fixture = Fixture::claude().await;
    let call = json!({"type": "assistant", "uuid": "p1", "message": {"role": "assistant", "model": "claude-opus-4-6", "content": [
        {"type": "tool_use", "id": "toolu_77", "name": "Task", "input": {"description": "找檔案", "prompt": "找", "subagent_type": "Explore"}}]}});
    let parent = fixture.claude_transcript(&format!("{call}\n{}", user_line("u2", "無關")));
    let session_folder = parent.with_extension("");
    let subagents = session_folder.join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(subagents.join("agent-x1.meta.json"), json!({"toolUseId": "toolu_77"}).to_string()).unwrap();
    std::fs::write(subagents.join("agent-x1.jsonl"), user_line("s1", "子任務") + &assistant_line("s2", "找到了")).unwrap();
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.subagent", "request_id": "r2", "path": path, "call_id": "toolu_77"}))
        .await;
    let again = client
        .request(json!({"type": "conversation.subagent", "request_id": "r3", "path": path, "call_id": "toolu_77", "known_checksum": reply["checksum"]}))
        .await;
    let subagent_path = reply["subagent_path"].as_str().unwrap().to_owned();
    let opened = client.request(open_request("r4", "sub", &subagent_path, 10)).await;

    assert_eq!(reply["type"], "conversation.subagent.result", "{reply}");
    assert_eq!(reply["messages"].as_array().unwrap().len(), 1);
    assert!(reply["messages"][0].as_str().unwrap().contains("toolu_77"));
    assert_eq!(again["checksum"], reply["checksum"]);
    assert_eq!(again.get("messages"), None, "checksum 沒變就省略訊息");
    assert_eq!(ids_of(&opened["page"]), ["s1", "s2"], "subagent 走同一組通道");
}

#[tokio::test]
async fn subagent_without_a_transcript_yet_still_returns_the_parent_messages() {
    let fixture = Fixture::claude().await;
    let call = json!({"type": "assistant", "uuid": "p1", "message": {"role": "assistant", "model": "claude-opus-4-6", "content": [
        {"type": "tool_use", "id": "toolu_78", "name": "Task", "input": {"description": "找檔案", "prompt": "找", "subagent_type": "Explore"}}]}});
    fixture.claude_transcript(&format!("{call}\n"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.subagent", "request_id": "r2", "path": path, "call_id": "toolu_78"}))
        .await;

    assert_eq!(reply.get("subagent_path"), None, "{reply}");
    assert_eq!(reply["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn subagent_rejects_unsafe_ids() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client
        .request(json!({"type": "conversation.subagent", "request_id": "r2", "path": path, "call_id": "../../etc"}))
        .await;

    assert_eq!(reply["code"], "invalid_message");
}

#[tokio::test]
async fn messages_with_the_same_id_in_one_page_keep_the_first_position_and_the_last_content() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&(user_line("u1", "問") + &assistant_line("a1", "舊版") + &user_line("u2", "再問") + &assistant_line("a1", "新版")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 10)).await;

    assert_eq!(ids_of(&reply["page"]), ["u1", "a1", "u2"]);
    assert_eq!(messages_of(&reply["page"])[1]["parts"], json!([{"type": "text", "text": "新版"}]));
}

// MARK: - 第三批 review:往前翻一定有進展、游標綁定檔案、追趕上限、串流種類、上限

/// 一路往前翻到頂,回傳依時間排好的 id;每一頁游標都必須嚴格變小。
async fn page_back_to_the_top(client: &mut TestClient, path: &str, opened: &Value, limit: u32, max_bytes: u64) -> Vec<String> {
    let mut all_ids = ids_of(&opened["page"]);
    let mut cursor = opened["page"]["older_cursor"].as_str().map(str::to_owned);
    let mut steps = 0;
    while let Some(current) = cursor {
        let reply = client
            .request(json!({"type": "conversation.older", "request_id": format!("o{steps}"), "path": path, "cursor": current, "limit": limit, "max_bytes": max_bytes}))
            .await;
        assert_eq!(reply["type"], "conversation.older.result", "{reply}");
        assert_eq!(reply["page"]["reset"], false, "{reply}");
        let next = reply["page"]["older_cursor"].as_str().map(str::to_owned);
        assert_ne!(next.as_deref(), Some(current.as_str()), "往前翻不能回同一個游標");
        let mut earlier = ids_of(&reply["page"]);
        earlier.append(&mut all_ids);
        all_ids = earlier;
        cursor = next;
        steps += 1;
        assert!(steps < 30, "翻不完");
    }
    all_ids
}

#[tokio::test]
async fn an_oversized_last_line_does_not_stall_paging_back() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&(many_turns(2) + &user_line("huge", &"字".repeat(5 << 20))));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let opened = client.request(open_request("r2", "c1", &path, 10)).await;
    let ids = page_back_to_the_top(&mut client, &path, &opened, 10, 4 << 20).await;

    assert_eq!(ids, ["u0", "a0", "u1", "a1"], "超大行略過,其餘訊息都翻得到");
}

#[tokio::test]
async fn an_oversized_last_line_is_skipped_and_new_lines_still_follow() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&(user_line("u0", "前") + &user_line("huge", &"字".repeat(20_000))));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client
        .request(json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 10, "max_bytes": 4096}))
        .await;

    append(&transcript, &assistant_line("a1", "後"));
    let push = client.receive().await;

    assert_eq!(ids_of(&opened["page"]), ["u0"], "超大行略過,再往前取到前一則");
    assert_eq!(ids_of(&push["page"]), ["a1"]);
}

#[tokio::test]
async fn an_oversized_middle_line_is_skipped_when_paging_back() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&(many_turns(2) + &user_line("huge", &"字".repeat(20_000)) + &user_line("u8", "後一") + &assistant_line("a8", "後二")));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let opened = client
        .request(json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 10, "max_bytes": 4096}))
        .await;
    let ids = page_back_to_the_top(&mut client, &path, &opened, 10, 4096).await;

    assert_eq!(ids, ["u0", "a0", "u1", "a1", "u8", "a8"]);
}

#[tokio::test]
async fn a_cursor_from_an_empty_transcript_is_not_valid_for_another_file() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript("");
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = opened["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    let other = transcript.with_extension("").join("subagents").join("agent-other.jsonl");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, user_line("o1", "別的檔") + &assistant_line("o2", "別的回覆")).unwrap();

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": other.to_string_lossy(), "limit": 10, "cursor": cursor}))
        .await;

    assert_eq!(reply["page"]["reset"], true, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["o1", "o2"]);
}

#[tokio::test]
async fn a_cursor_is_not_valid_for_a_forked_or_renamed_copy_with_the_same_content() {
    let fixture = Fixture::claude().await;
    let content = user_line("u1", "你好") + &assistant_line("a1", "哈囉");
    let transcript = fixture.claude_transcript(&content);
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let opened = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = opened["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    let copy = transcript.with_extension("").join("subagents").join("agent-copy.jsonl");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, &content).unwrap();

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": copy.to_string_lossy(), "limit": 10, "cursor": cursor}))
        .await;

    assert_eq!(reply["page"]["reset"], true, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["u1", "a1"]);
}

#[tokio::test]
async fn a_cursor_stays_valid_across_appends_to_the_same_file() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;
    append(&transcript, &assistant_line("a1", "哈囉"));
    let push = client.receive().await;
    let live_cursor = push["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    append(&transcript, &user_line("u2", "又來"));

    let reply = client
        .request(json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": path, "limit": 10, "cursor": live_cursor}))
        .await;

    assert_eq!(reply["page"]["reset"], false, "{reply}");
    assert_eq!(ids_of(&reply["page"]), ["u2"]);
}

#[tokio::test]
async fn open_with_a_cursor_further_behind_than_the_snapshot_limit_resets_with_a_bounded_snapshot() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u0", "起點"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let first = client.request(open_request("r2", "c1", &path, 10)).await;
    let cursor = first["page"]["cursor"].as_str().unwrap().to_owned();
    client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "c1"}))
        .await;
    append(&transcript, &many_turns(400));

    let reply = client
        .request(
            json!({"type": "conversation.open", "request_id": "r4", "stream_id": "c2", "path": path, "limit": 100000, "max_bytes": 4096, "cursor": cursor}),
        )
        .await;

    assert_eq!(reply["page"]["reset"], true, "{reply}");
    let count = ids_of(&reply["page"]).len();
    assert!(count > 0 && count < 100, "有上限的快照:{count}");
    assert!(reply["page"]["older_cursor"].is_string());
}

#[tokio::test]
async fn conversation_close_does_not_stop_a_transcript_follow_stream() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    let size = std::fs::metadata(&transcript).unwrap().len();
    client
        .request(json!({"type": "transcript.follow", "request_id": "r2", "stream_id": "t1", "path": path, "from": size, "limit": 65536}))
        .await;

    let closed = client
        .request(json!({"type": "conversation.close", "request_id": "r3", "stream_id": "t1"}))
        .await;
    append(&transcript, &assistant_line("a1", "還在追"));
    let push = client.receive().await;

    assert_eq!(closed["type"], "conversation.close.result");
    assert_eq!(push["type"], "transcript.update", "{push}");
}

#[tokio::test]
async fn transcript_unfollow_does_not_stop_a_conversation_stream() {
    let fixture = Fixture::claude().await;
    let transcript = fixture.claude_transcript(&user_line("u1", "你好"));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;
    client.request(open_request("r2", "c1", &path, 10)).await;

    let unfollowed = client
        .request(json!({"type": "transcript.unfollow", "request_id": "r3", "stream_id": "c1"}))
        .await;
    append(&transcript, &assistant_line("a1", "還在追"));
    let push = client.receive().await;

    assert_eq!(unfollowed["type"], "transcript.unfollow.result");
    assert_eq!(push["type"], "conversation.update", "{push}");
}

#[tokio::test]
async fn limit_is_clamped_to_a_maximum_number_of_messages() {
    let fixture = Fixture::claude().await;
    fixture.claude_transcript(&many_turns(700));
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 1_000_000)).await;

    assert_eq!(ids_of(&reply["page"]).len(), 1000, "夾到上限");
    assert!(reply["page"]["older_cursor"].is_string());
}

#[tokio::test]
async fn max_bytes_is_clamped_so_one_read_never_takes_a_huge_range() {
    let fixture = Fixture::claude().await;
    let lines: String = (0..40).map(|index| user_line(&format!("u{index}"), &"字".repeat(170_000))).collect();
    fixture.claude_transcript(&lines);
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let request = json!({"type": "conversation.open", "request_id": "r2", "stream_id": "c1", "path": path, "limit": 100, "max_bytes": 1u64 << 30});
    client.send_text(&request.to_string()).await;
    // 要讀、解析再送回約 8 MiB,慢的 CI 機器(debug build)超過預設的 10 秒。
    let reply = client.receive_within(HANG_LIMIT).await;

    let count = ids_of(&reply["page"]).len();
    assert!((1..=16).contains(&count), "單次讀取夾到 8 MiB:{count}");
}

// MARK: - 分叉定位(#340)

#[tokio::test]
async fn open_after_a_fork_reads_the_messages_written_after_the_fork() {
    let fixture = Fixture::claude().await;
    let original = fixture.claude_transcript(&(user_line("u1", "分叉前") + &assistant_line("a1", "回覆一")));
    let fork_session = "00000000-0000-0000-0000-0000000000f1";
    let forked_from = json!({"sessionId": CLAUDE_SESSION, "messageUuid": "a1"});
    let fork_lines = format!("{}\n{}\n", json!({"type": "session-owner"}), json!({"type": "api-request-route"}))
        + &(user_line("u1", "分叉前") + &assistant_line("a1", "回覆一") + &user_line("u2", "分叉後") + &assistant_line("a2", "回覆二"))
            .lines()
            .map(|line| {
                let mut value: Value = serde_json::from_str(line).unwrap();
                value["forkedFrom"] = forked_from.clone();
                value.to_string() + "\n"
            })
            .collect::<String>();
    let fork = fixture.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{fork_session}.jsonl"), &fork_lines);
    let set = |path: &Path, seconds: u64| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    };
    set(&original, 1_000);
    set(&fork, 2_000);
    let (mut client, path) = fixture.locate(CLAUDE_SESSION).await;

    let reply = client.request(open_request("r2", "c1", &path, 10)).await;

    assert_eq!(path, fork.to_string_lossy());
    assert_eq!(ids_of(&reply["page"]), ["u1", "a1", "u2", "a2"]);
}
