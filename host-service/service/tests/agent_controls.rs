//! `agent.controls`(raychiutw/purrdr.host#344):一個 Pane 的目前模型、effort、權限模式與可選項。
//! 規則的案例表在 protocol/agent-controls-cases.json(src/agent_controls/tests.rs 讀);這裡驗接線:
//! 主機自己從 herdr 找 Agent 與 session、讀對話紀錄、status line 檔與畫面,回合成的結果。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-0000000000c1";
const AGY_SESSION: &str = "0b5c2f7e-1d2a-4c47-9a3e-5f1f7d1a2b3c";
const FOLDER: &str = "-Users-demo-Projects-demo";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

fn snapshot() -> Value {
    let agent = |pane: &str, agent: &str, session: &str| {
        json!({"pane_id": pane, "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
               "cwd": "/Users/demo/Projects/demo",
               "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": session}})
    };
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [agent("w1:p1", "claude", CLAUDE_SESSION), agent("w1:p2", "agy", AGY_SESSION),
                   {"pane_id": "w1:p3", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "devin", "agent_status": "idle"}]
    }}})
}

fn screen(text: &str) -> Value {
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "text", "text": text, "truncated": false}}})
}

impl Fixture {
    async fn start(screen_text: &str) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", snapshot()),
            ("pane.read", screen(screen_text)),
        ])
        .await;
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

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = relative.split('/').fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    async fn controls(&self, pane: &str) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client.request(json!({"type": "agent.controls", "request_id": "r1", "pane_id": pane})).await
    }
}

fn claude_transcript(permission_mode: &str) -> String {
    [
        json!({"type": "permission-mode", "permissionMode": permission_mode, "sessionId": CLAUDE_SESSION, "version": "2.1.334"}),
        json!({"type": "user", "uuid": "u1", "version": "2.1.334", "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": "hi"}}),
        json!({"type": "assistant", "uuid": "a1", "version": "2.1.334", "timestamp": "2026-12-03T01:00:05.000Z", "effort": "high",
               "message": {"role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "hello"}]}}),
    ]
    .iter()
    .map(|line| line.to_string() + "\n")
    .collect()
}

#[tokio::test]
async fn claude_values_come_from_the_transcript_and_an_explicit_screen_mode_wins() {
    let fixture = Fixture::start("╭──╮\n│ > │\n╰──╯\n  ⏵⏵ accept edits on (shift+tab to cycle)\n").await;
    fixture.write(&format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"), &claude_transcript("plan"));

    let reply = fixture.controls("w1:p1").await;

    assert_eq!(reply["type"], "agent.controls.result", "{reply}");
    assert_eq!(reply["agent"], "claude");
    assert_eq!(reply["agent_version"], "2.1.334");
    assert_eq!(
        reply["model"],
        json!({"state": "known", "value": "claude-opus-5-5", "display": "Opus 5.5", "source": "transcript"})
    );
    assert_eq!(reply["effort"], json!({"state": "known", "value": "high", "source": "transcript"}));
    assert_eq!(reply["permission_mode"], json!({"state": "known", "value": "acceptEdits", "source": "screen"}));
    assert_eq!(reply["permission_mode_options"], json!(["normal", "acceptEdits", "plan"]));
    assert_eq!(reply["effort_options"], json!(["low", "medium", "high", "xhigh", "max"]));
    // 沒有模型目錄快取:預設五級並標明是預設。
    assert_eq!(reply["effort_options_source"], "default");
}

#[tokio::test]
async fn effort_options_follow_the_current_model_in_the_claude_model_catalog() {
    let fixture = Fixture::start("? for shortcuts\n").await;
    fixture.write(&format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"), &claude_transcript("plan"));
    fixture.write(
        ".claude/cache/model-catalog/1-cc.json",
        &json!({"catalog": {"config": {"models": [
            {"id": "claude-opus-5", "name": "Opus", "thinking": {"effort_options": [{"id": "low"}, {"id": "medium"}]}}]}}})
        .to_string(),
    );

    let reply = fixture.controls("w1:p1").await;

    assert_eq!(reply["effort_options"], json!(["low", "medium"]));
    assert_eq!(reply["effort_options_source"], "catalog");
}

#[tokio::test]
async fn when_the_screen_can_only_guess_normal_the_transcript_mode_is_kept() {
    let fixture = Fixture::start("? for shortcuts\n").await;
    fixture.write(&format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"), &claude_transcript("plan"));

    let reply = fixture.controls("w1:p1").await;

    assert_eq!(reply["permission_mode"], json!({"state": "known", "value": "plan", "source": "transcript"}));
}

#[tokio::test]
async fn nothing_readable_is_reported_unknown_not_guessed() {
    let fixture = Fixture::start("$ ls\n").await;

    let reply = fixture.controls("w1:p1").await;

    assert_eq!(reply["agent"], "claude");
    assert_eq!(reply["model"], json!({"state": "unknown"}));
    assert_eq!(reply["permission_mode"], json!({"state": "unknown"}));
    assert_eq!(reply.get("agent_version"), None);
}

#[tokio::test]
async fn antigravity_reads_the_status_line_file_before_the_screen() {
    let fixture = Fixture::start("> \n────────────────────\n? for shortcuts            auto · Gemini 4 Flash · low\n").await;
    fixture.write(
        &format!(".purrdr/antigravity-usage/sessions/{AGY_SESSION}.json"),
        &json!({"captured_at": now(), "session_id": AGY_SESSION, "status_line_input": {
            "model": {"id": "Gemini 4 Neon (Medium)", "display_name": "Gemini 4 Neon (Medium)", "effort": "medium"},
            "cycle_mode": "plan", "context_window": {"used_percentage": 3.0, "context_window_size": 1000}}})
        .to_string(),
    );

    let reply = fixture.controls("w1:p2").await;

    assert_eq!(reply["agent"], "agy");
    assert_eq!(
        reply["model"],
        json!({"state": "known", "value": "Gemini 4 Neon", "display": "Gemini 4 Neon", "source": "status_line"})
    );
    assert_eq!(reply["effort"], json!({"state": "known", "value": "medium", "source": "status_line"}));
    assert_eq!(reply["permission_mode"], json!({"state": "known", "value": "plan", "source": "status_line"}));
    assert_eq!(reply["permission_mode_options"], json!(["normal", "acceptEdits", "plan", "auto"]));
    assert_eq!(reply["effort_options_source"], "default");
    // status line 檔沒有 version 時 Antigravity 的版本是未知(不回報)。
    assert_eq!(reply.get("agent_version"), None);
}

#[tokio::test]
async fn antigravity_version_comes_from_the_status_line_file_when_it_has_one() {
    let fixture = Fixture::start("$ \n").await;
    fixture.write(
        &format!(".purrdr/antigravity-usage/sessions/{AGY_SESSION}.json"),
        &json!({"captured_at": now(), "session_id": AGY_SESSION, "status_line_input": {
            "version": "1.5.20", "cycle_mode": "plan", "context_window": {"used_percentage": 3.0}}})
        .to_string(),
    );

    let reply = fixture.controls("w1:p2").await;

    assert_eq!(reply["agent_version"], "1.5.20");
}

#[tokio::test]
async fn an_agent_the_host_does_not_know_has_no_controls() {
    let fixture = Fixture::start("").await;

    let reply = fixture.controls("w1:p3").await;

    assert_eq!(reply.get("agent"), None);
    for control in ["model", "effort", "permission_mode"] {
        assert_eq!(reply[control], json!({"state": "unsupported"}), "{control}");
    }
    assert_eq!(reply["permission_mode_options"], json!([]));
}

#[tokio::test]
async fn a_pane_without_an_agent_is_an_error() {
    let fixture = Fixture::start("").await;

    let reply = fixture.controls("w9:p9").await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "herdr_error");
}

#[tokio::test]
async fn an_invalid_pane_id_is_rejected_before_touching_herdr() {
    let fixture = Fixture::start("").await;

    let reply = fixture.controls("../etc").await;

    assert_eq!(reply["code"], "invalid_message");
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn claude_transcript_with_ultracode() -> String {
    // 真實錄製(Claude Code 2.1.349,fixtures/claude-2.1.349/ultracode-effort-command.jsonl)的兩行,接在一般對話後面。
    let recorded = include_str!("../../../fixtures/claude-2.1.349/ultracode-effort-command.jsonl");
    let mut text = claude_transcript("plan");
    for line in recorded.lines().filter(|line| line.contains("Ultracode on") || line.contains("<command-name>")) {
        text += line;
        text += "\n";
    }
    text
}

#[tokio::test]
async fn claude_ultracode_comes_from_the_status_line_then_the_last_effort_command_output() {
    let on_screen = include_str!("../../../protocol/agent-controls-switch-screens/claude-ultracode-on.txt");
    let fixture = Fixture::start(on_screen).await;
    fixture.write(&format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"), &claude_transcript("plan"));
    let reply = fixture.controls("w1:p1").await;
    assert_eq!(reply["ultracode"], json!({"state": "known", "value": "on", "source": "screen"}), "{reply}");

    // 認不出狀態列(舊版畫面)時才讀對話紀錄:真實錄製的 /effort ultracode 輸出。
    let fixture = Fixture::start("? for shortcuts\n").await;
    fixture.write(
        &format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"),
        &claude_transcript_with_ultracode(),
    );
    let reply = fixture.controls("w1:p1").await;
    assert_eq!(reply["ultracode"], json!({"state": "known", "value": "on", "source": "transcript"}), "{reply}");
}

#[tokio::test]
async fn ultracode_is_unknown_for_claude_with_nothing_readable_and_unsupported_elsewhere() {
    let fixture = Fixture::start("$ ls\n").await;
    assert_eq!(fixture.controls("w1:p1").await["ultracode"], json!({"state": "unknown"}));
    assert_eq!(fixture.controls("w1:p2").await["ultracode"], json!({"state": "unsupported"}));
    assert_eq!(fixture.controls("w1:p3").await["ultracode"], json!({"state": "unsupported"}));
}

#[tokio::test]
async fn the_last_ultracode_command_output_in_the_transcript_wins() {
    let fixture = Fixture::start("? for shortcuts\n").await;
    // 錄製 06 的輸出行:`/effort ultracode off` → `Ultracode off. Effort stays medium.`,接在錄製的 on 後面。
    let off =
        json!({"type": "user", "message": {"role": "user", "content": "<local-command-stdout>Ultracode off. Effort stays medium.</local-command-stdout>"}});
    fixture.write(
        &format!(".claude/projects/{FOLDER}/{CLAUDE_SESSION}.jsonl"),
        &(claude_transcript_with_ultracode() + &off.to_string() + "\n"),
    );

    let reply = fixture.controls("w1:p1").await;

    assert_eq!(reply["ultracode"], json!({"state": "known", "value": "off", "source": "transcript"}), "{reply}");
}
