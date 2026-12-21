//! 續接歷史 session(raychiutw/purrdr.host#32):sessions.list 列出工作資料夾過去的 Claude／Codex session,
//! agent.start 的 resume_session 轉成各 Agent 的續接參數，且只續接存在的 session。

use crate::support;

use std::path::Path;
use std::time::{Duration, SystemTime};

use purrdr_host_service::transcript::{TranscriptEnvironment, claude_project_folder};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1})
}

const OLDER: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";
const NEWER: &str = "48b84c34-58a1-465f-94b2-370ed0699957";

fn project_folder() -> String {
    if cfg!(windows) {
        r"C:\Users\demo\Projects\garden-journal".to_owned()
    } else {
        "/Users/demo/Projects/garden-journal".to_owned()
    }
}

fn write(path: &Path, lines: &[Value], modified: SystemTime) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(path, text).unwrap();
    std::fs::File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn user(content: Value) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": content}})
}

/// 暫存家目錄裡的 Claude 專案資料夾：兩個 session,加上應略過的資料夾與檔案。
fn claude_home() -> TempDir {
    let home = TempDir::new().unwrap();
    let projects = home.path().join(".claude").join("projects").join(claude_project_folder(&project_folder()));
    write(
        &projects.join(format!("{OLDER}.jsonl")),
        &[
            json!({"type": "permission-mode", "permissionMode": "default"}),
            json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": "<local-command-caveat>ignored</local-command-caveat>"}}),
            user(json!("<command-name>/clear</command-name>")),
            user(json!([{"type": "text", "text": "Add a daily   watering\nreminder to README.md"}])),
            user(json!("a later message")),
        ],
        at(1_763_600_000),
    );
    write(
        &projects.join(format!("{NEWER}.jsonl")),
        &[
            user(json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}])),
            user(json!("x".repeat(300))),
        ],
        at(1_763_690_000),
    );
    std::fs::create_dir_all(projects.join("memory")).unwrap();
    write(&projects.join("notes.txt"), &[json!("not a transcript")], at(1_763_700_000));
    write(&projects.join("not safe.jsonl"), &[user(json!("skipped"))], at(1_763_700_000));
    home
}

fn environment(home: &TempDir) -> TranscriptEnvironment {
    TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    }
}

async fn connected(herdr: &FakeHerdr, home: &TempDir) -> (TestHostService, TestClient) {
    let service = start_service_with_transcripts(herdr.socket.clone(), environment(home)).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    (service, client)
}

async fn plain_herdr() -> FakeHerdr {
    // herdr 0.9.5 在這個平台錄的 resume 啟動(Windows 錄自 Windows 主機)。
    let started = if cfg!(windows) {
        recorded("windows/agent.start.resume.ndjson")
    } else {
        recorded("agent.start.resume.ndjson")
    };
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("agent.start", started)]).await
}

#[tokio::test]
async fn claude_sessions_of_the_folder_newest_first_with_the_first_user_message() {
    let home = claude_home();
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({"type": "sessions.list", "request_id": "r2", "cwd": project_folder(), "agent_kind": "claude"}))
        .await;

    assert_eq!(
        reply,
        json!({
            "type": "sessions.list.result",
            "request_id": "r2",
            "sessions": [
                {"id": NEWER, "modified": "2025-11-21T01:53:20Z", "summary": "x".repeat(120), "agent_kind": "claude", "cwd": project_folder()},
                {"id": OLDER, "modified": "2025-11-20T00:53:20Z", "summary": "Add a daily watering reminder to README.md", "agent_kind": "claude", "cwd": project_folder()},
            ],
        })
    );
}

#[tokio::test]
async fn codex_sessions_are_the_rollouts_whose_cwd_is_the_folder() {
    let home = TempDir::new().unwrap();
    let day = home.path().join(".codex").join("sessions").join("2025").join("11").join("20");
    let meta = |id: &str, cwd: &str| json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}});
    write(
        &day.join(format!("rollout-2025-11-20T08-00-00-{OLDER}.jsonl")),
        &[
            meta(OLDER, &project_folder()),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>ignored</environment_context>"}]}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Fix the flaky watering test"}}),
        ],
        at(1_763_600_000),
    );
    write(
        &day.join(format!("rollout-2025-11-20T09-00-00-{NEWER}.jsonl")),
        &[meta(NEWER, "/Users/demo/Projects/elsewhere")],
        at(1_763_690_000),
    );
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({"type": "sessions.list", "request_id": "r2", "cwd": project_folder(), "agent_kind": "codex"}))
        .await;

    assert_eq!(
        reply["sessions"],
        json!([{"id": OLDER, "modified": "2025-11-20T00:53:20Z", "summary": "Fix the flaky watering test", "agent_kind": "codex", "cwd": project_folder()}])
    );
}

#[tokio::test]
async fn a_folder_without_sessions_lists_nothing_and_relative_folders_are_rejected() {
    let home = TempDir::new().unwrap();
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let empty = client
        .request(json!({"type": "sessions.list", "request_id": "r2", "cwd": project_folder(), "agent_kind": "claude"}))
        .await;
    let relative = client
        .request(json!({"type": "sessions.list", "request_id": "r3", "cwd": "Projects/garden-journal", "agent_kind": "claude"}))
        .await;

    assert_eq!(empty, json!({"type": "sessions.list.result", "request_id": "r2", "sessions": []}));
    assert_eq!(relative["code"], "invalid_message");
}

fn forwarded_start(herdr: &FakeHerdr) -> Value {
    herdr
        .requests()
        .into_iter()
        .find(|request| request["method"] == "agent.start")
        .expect("沒有送出 agent.start")["params"]
        .clone()
}

#[tokio::test]
async fn resuming_claude_passes_resume_after_the_permission_mode() {
    let home = claude_home();
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({
            "type": "agent.start", "request_id": "r2", "pane_id": "w9:p1", "name": "garden-resume", "kind": "claude",
            "permission_mode": "plan", "resume_session": OLDER,
        }))
        .await;

    assert_eq!(reply, json!({"type": "agent.start.result", "request_id": "r2", "launch_pending": true}));
    assert_eq!(
        forwarded_start(&herdr),
        json!({"name": "garden-resume", "kind": "claude", "pane_id": "w9:p1", "args": ["--permission-mode", "plan", "--resume", OLDER]})
    );
}

#[tokio::test]
async fn resuming_codex_puts_no_daemon_before_the_resume_subcommand() {
    let home = TempDir::new().unwrap();
    let rollout = home
        .path()
        .join(".codex")
        .join("sessions")
        .join("2025")
        .join("11")
        .join("20")
        .join(format!("rollout-2025-11-20T08-00-00-{OLDER}.jsonl"));
    write(
        &rollout,
        &[json!({"type": "session_meta", "payload": {"id": OLDER, "cwd": project_folder()}})],
        at(1_763_600_000),
    );
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({"type": "agent.start", "request_id": "r2", "pane_id": "w9:p1", "name": "garden-codex", "kind": "codex", "resume_session": OLDER}))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(forwarded_start(&herdr)["args"], json!(["--no-daemon", "resume", OLDER]));
}

#[tokio::test]
async fn a_session_without_a_transcript_is_not_started() {
    let home = claude_home();
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({
            "type": "agent.start", "request_id": "r2", "pane_id": "w9:p1", "name": "garden-missing", "kind": "claude",
            "resume_session": "00000000-0000-0000-0000-00000000dead",
        }))
        .await;

    assert_eq!(reply["code"], "transcript_absent");
    assert_eq!(herdr.methods(), ["ping"]);
}

#[tokio::test]
async fn a_session_whose_original_file_is_gone_is_not_resumed_through_its_fork() {
    let home = claude_home();
    let missing_original = "00000000-0000-0000-0000-00000000f0f0";
    let projects = home.path().join(".claude").join("projects").join(claude_project_folder(&project_folder()));
    let forked_from = json!({"sessionId": missing_original, "messageUuid": "m1"});
    write(
        &projects.join(format!("{NEWER}.jsonl")),
        &[json!({"type": "user", "uuid": "u1", "forkedFrom": forked_from, "message": {"role": "user", "content": "fork"}})],
        at(1_763_800_000),
    );
    let herdr = plain_herdr().await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({
            "type": "agent.start", "request_id": "r2", "pane_id": "w9:p1", "name": "garden-missing", "kind": "claude",
            "resume_session": missing_original,
        }))
        .await;

    assert_eq!(reply["code"], "transcript_absent");
}

#[tokio::test]
async fn unsafe_ids_and_other_agents_cannot_resume() {
    for (kind, session) in [
        ("claude", "../../etc/passwd"),
        ("claude", "--dangerously-skip-permissions"),
        ("claude", ""),
        ("opencode", OLDER),
    ] {
        let home = claude_home();
        let herdr = plain_herdr().await;
        let (_service, mut client) = connected(&herdr, &home).await;

        let reply = client
            .request(json!({"type": "agent.start", "request_id": "r2", "pane_id": "w9:p1", "name": "garden", "kind": kind, "resume_session": session}))
            .await;

        assert_eq!(reply["code"], "invalid_message", "{kind} {session:?}");
        assert_eq!(herdr.methods(), ["ping"], "{kind} {session:?}");
    }
}

// ---- 整台主機(raychiutw/purrdr.host#412)----

const THIRD: &str = "7c1d2e3f-4a5b-4c6d-8e7f-0a1b2c3d4e5f";
const RUNNING: &str = "99999999-aaaa-4bbb-8ccc-dddddddddddd";

fn claude_file(home: &TempDir, folder: &str, id: &str, cwd: Option<&str>, text: &str, modified: u64) {
    let mut line = json!({"type": "user", "message": {"role": "user", "content": text}});
    if let Some(cwd) = cwd {
        line["cwd"] = json!(cwd);
    }
    write(
        &home.path().join(".claude").join("projects").join(folder).join(format!("{id}.jsonl")),
        &[line],
        at(modified),
    );
}

fn codex_file(home: &TempDir, id: &str, cwd: &str, text: &str, modified: u64) {
    let day = home.path().join(".codex").join("sessions").join("2025").join("11").join("20");
    write(
        &day.join(format!("rollout-2025-11-20T08-00-00-{id}.jsonl")),
        &[
            json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": text}}),
        ],
        at(modified),
    );
}

/// 兩個專案的 Claude session、一個 Codex session、一個沒有 cwd 的 Claude session(要略過)與一個正在跑的。
fn whole_host_home() -> TempDir {
    let home = TempDir::new().unwrap();
    claude_file(
        &home,
        "-Users-demo-garden-journal",
        OLDER,
        Some("/Users/demo/garden-journal"),
        "water the plants",
        1_763_600_000,
    );
    claude_file(
        &home,
        "-Users-demo-notes-app",
        NEWER,
        Some("/Users/demo/notes-app"),
        "fix the notes sync",
        1_763_690_000,
    );
    claude_file(
        &home,
        "-Users-demo-notes-app",
        "11111111-2222-4333-8444-555555555555",
        None,
        "no folder recorded",
        1_763_700_000,
    );
    claude_file(
        &home,
        "-Users-demo-garden-journal",
        RUNNING,
        Some("/Users/demo/garden-journal"),
        "still open",
        1_763_710_000,
    );
    codex_file(&home, THIRD, "/Users/demo/scratch", "try the codex thing", 1_763_650_000);
    home
}

async fn herdr_running(session: Option<&str>) -> FakeHerdr {
    let agents = session.map_or_else(Vec::new, |session| {
        vec![
            json!({"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "claude", "agent_status": "idle",
                    "agent_session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": session}}),
        ]
    });
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        (
            "session.snapshot",
            json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {"workspaces": [], "agents": agents}}}),
        ),
    ])
    .await
}

#[tokio::test]
async fn without_a_folder_the_whole_host_is_listed_newest_first_with_kind_and_folder() {
    let home = whole_host_home();
    let herdr = herdr_running(Some(RUNNING)).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client.request(json!({"type": "sessions.list", "request_id": "r2"})).await;

    assert_eq!(
        reply["sessions"],
        json!([
            {"id": NEWER, "modified": "2025-11-21T01:53:20Z", "summary": "fix the notes sync", "agent_kind": "claude", "cwd": "/Users/demo/notes-app"},
            {"id": THIRD, "modified": "2025-11-20T14:46:40Z", "summary": "try the codex thing", "agent_kind": "codex", "cwd": "/Users/demo/scratch"},
            {"id": OLDER, "modified": "2025-11-20T00:53:20Z", "summary": "water the plants", "agent_kind": "claude", "cwd": "/Users/demo/garden-journal"},
        ])
    );
}

#[tokio::test]
async fn whole_host_listing_can_be_limited_to_one_agent() {
    let home = whole_host_home();
    let herdr = herdr_running(None).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({"type": "sessions.list", "request_id": "r2", "agent_kind": "codex"}))
        .await;

    let ids: Vec<&str> = reply["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [THIRD]);
}

#[tokio::test]
async fn whole_host_listing_stops_at_fifty_and_keeps_the_newest() {
    let home = TempDir::new().unwrap();
    for index in 0..60_u64 {
        claude_file(
            &home,
            "-Users-demo-many",
            &format!("00000000-0000-4000-8000-{index:012}"),
            Some("/Users/demo/many"),
            "hi",
            1_763_000_000 + index,
        );
    }
    let herdr = herdr_running(None).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client.request(json!({"type": "sessions.list", "request_id": "r2"})).await;

    let sessions = reply["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 50);
    assert_eq!(sessions[0]["id"], "00000000-0000-4000-8000-000000000059");
    assert_eq!(sessions[49]["id"], "00000000-0000-4000-8000-000000000010");
}

#[tokio::test]
async fn a_folder_without_an_agent_kind_is_rejected() {
    let home = TempDir::new().unwrap();
    let herdr = herdr_running(None).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client
        .request(json!({"type": "sessions.list", "request_id": "r2", "cwd": project_folder()}))
        .await;

    assert_eq!(reply["code"], "invalid_message");
}

#[tokio::test]
async fn the_fifty_limit_applies_to_both_agents_together() {
    let home = TempDir::new().unwrap();
    for index in 0..40_u64 {
        claude_file(
            &home,
            "-Users-demo-many",
            &format!("00000000-0000-4000-8000-{index:012}"),
            Some("/Users/demo/many"),
            "hi",
            1_763_000_000 + index * 2,
        );
        codex_file(
            &home,
            &format!("00000000-0000-4000-9000-{index:012}"),
            "/Users/demo/many",
            "hi",
            1_763_000_001 + index * 2,
        );
    }
    let herdr = herdr_running(None).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client.request(json!({"type": "sessions.list", "request_id": "r2"})).await;

    let sessions = reply["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 50);
    assert_eq!(sessions[0]["agent_kind"], "codex");
    assert_eq!(sessions[1]["agent_kind"], "claude");
}

#[tokio::test]
async fn when_herdr_cannot_say_what_is_open_the_list_still_comes_with_a_warning() {
    let home = whole_host_home();
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("error.workspace-not-found.ndjson")),
    ])
    .await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client.request(json!({"type": "sessions.list", "request_id": "r2"})).await;

    assert_eq!(reply["type"], "sessions.list.result", "{reply}");
    let ids: Vec<&str> = reply["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [RUNNING, NEWER, THIRD, OLDER]);
    assert_eq!(reply["running_unknown"], true);
}

#[tokio::test]
async fn the_warning_is_absent_when_the_open_sessions_were_excluded() {
    let home = whole_host_home();
    let herdr = herdr_running(Some(RUNNING)).await;
    let (_service, mut client) = connected(&herdr, &home).await;

    let reply = client.request(json!({"type": "sessions.list", "request_id": "r2"})).await;

    assert!(reply.get("running_unknown").is_none(), "{reply}");
}
