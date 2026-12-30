//! `pane.screen_state`(raychiutw/purrdr.host#347):即時預覽與建議提示詞由主機判讀。
//! 判讀規則的案例表在 protocol/screen-preview-cases.json(screen_preview_cases.rs 讀);這裡驗接線:
//! 主機自己從 herdr 找 Agent、一次只讀一份畫面(要建議時讀含 ANSI 的)、看不懂時回 unknown 並在有對話紀錄時帶版本。

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-0000000000c1";
const FOLDER: &str = "-Users-demo-Projects-demo";
const BORDER: &str = "────────────────────────────────────────────────────────────";
const PROSE: &str = "The exporter now writes the header row before any data rows.";

struct Fixture {
    home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
}

fn snapshot() -> Value {
    let agent = |pane: &str, agent: &str| {
        json!({"pane_id": pane, "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "working",
               "cwd": "/Users/demo/Projects/demo",
               "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": CLAUDE_SESSION}})
    };
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [agent("w1:p1", "claude"), agent("w1:p2", "codex"),
                   {"pane_id": "w1:p3", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "devin", "agent_status": "working"}]
    }}})
}

fn screen(text: &str) -> Value {
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "text", "text": text, "truncated": false}}})
}

/// 工作中的 Claude 畫面:散文、spinner、輸入框(`dim` 為輸入列的建議,沒有就是空輸入框)。
fn claude_screen(input: &str) -> String {
    format!("⏺ {PROSE}\n\n✻ Pondering… (esc to interrupt)\n\n{BORDER}\n{input}\n{BORDER}\n  ? for shortcuts\n")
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
        Fixture { home, herdr, service }
    }

    async fn state(&self, pane: &str, want: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client
            .request(json!({"type": "pane.screen_state", "request_id": "r1", "pane_id": pane, "want": want}))
            .await
    }

    fn pane_reads(&self) -> Vec<Value> {
        self.herdr.requests().into_iter().filter(|request| request["method"] == "pane.read").collect()
    }
}

#[tokio::test]
async fn both_items_come_from_one_ansi_read_of_the_screen() {
    let fixture = Fixture::start(&claude_screen("❯\u{00A0}\u{1b}[0m\u{1b}[2madd subtract to calc.py\u{1b}[0m")).await;

    let reply = fixture.state("w1:p1", json!(["live_preview", "suggestion"])).await;

    assert_eq!(reply["type"], "pane.screen_state.result", "{reply}");
    assert_eq!(reply["agent"], "claude");
    assert_eq!(reply["live_preview"], json!({"state": "text", "text": PROSE}));
    assert_eq!(reply["suggestion"], json!({"state": "text", "text": "add subtract to calc.py"}));
    let reads = fixture.pane_reads();
    assert_eq!(reads.len(), 1, "兩項共用一次讀取:{reads:?}");
    assert_eq!(reads[0]["params"]["format"], "ansi");
    assert_eq!(reads[0]["params"]["strip_ansi"], false);
    assert_eq!(reads[0]["params"]["source"], "visible");
}

#[tokio::test]
async fn only_the_wanted_items_are_read_and_returned() {
    let fixture = Fixture::start(&claude_screen("❯ ")).await;

    let reply = fixture.state("w1:p1", json!(["live_preview"])).await;

    assert_eq!(reply["live_preview"], json!({"state": "text", "text": PROSE}));
    assert_eq!(reply.get("suggestion"), None);
    let reads = fixture.pane_reads();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0]["params"]["format"], "text", "只要預覽不用讀 ANSI");
}

#[tokio::test]
async fn an_agent_without_suggestions_reports_unsupported_and_is_not_read_for_them() {
    let fixture = Fixture::start("• Updating the README so the install steps match the new script.\n\nWorking (8s • esc to interrupt)\n›\n").await;

    let reply = fixture.state("w1:p2", json!(["suggestion"])).await;

    assert_eq!(reply["agent"], "codex");
    assert_eq!(reply["suggestion"], json!({"state": "unsupported"}));
    assert_eq!(reply.get("live_preview"), None);
    assert!(fixture.pane_reads().is_empty(), "沒有東西要判讀時不讀畫面");
}

#[tokio::test]
async fn an_unrecognized_item_is_rejected_and_an_agent_the_host_does_not_know_still_gets_a_preview() {
    let fixture = Fixture::start("• Updating the README so the install steps match the new script.\n\nWorking (8s • esc to interrupt)\n›\n").await;

    let rejected = fixture.state("w1:p3", json!(["live_preview", "something_newer"])).await;
    assert_eq!(rejected["code"], "invalid_message", "{rejected}");
    assert!(fixture.pane_reads().is_empty());

    let reply = fixture.state("w1:p3", json!(["live_preview"])).await;
    assert_eq!(reply["type"], "pane.screen_state.result", "{reply}");
    assert_eq!(reply.get("agent"), None, "不認得的 Agent 沒有 agent 欄");
    assert_eq!(
        reply["live_preview"],
        json!({"state": "text", "text": "Updating the README so the install steps match the new script."})
    );
    assert_eq!(reply.get("suggestion"), None);
}

impl Fixture {
    /// 把 Claude 的對話紀錄寫進假家目錄:`replies` 依序是 Agent 的回覆文字(每則一行,時間遞增)。
    fn write_transcript(&self, replies: &[&str]) {
        let path = [".claude", "projects", FOLDER, &format!("{CLAUDE_SESSION}.jsonl")]
            .iter()
            .fold(self.home.path().to_owned(), |path, part| path.join(part));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut lines = vec![
            json!({"type": "user", "uuid": "u0", "version": "2.1.334", "timestamp": "2026-12-03T01:00:00.000Z",
                                    "message": {"role": "user", "content": "hi"}}),
        ];
        for (index, reply) in replies.iter().enumerate() {
            lines.push(json!({"type": "assistant", "uuid": format!("a{index}"), "version": "2.1.334",
                              "timestamp": format!("2026-12-03T01:00:{:02}.000Z", index + 1),
                              "message": {"role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": reply}]}}));
        }
        std::fs::write(path, lines.iter().map(|line| line.to_string() + "\n").collect::<String>()).unwrap();
    }
}

#[tokio::test]
async fn a_preview_already_in_the_last_agent_reply_is_none() {
    let fixture = Fixture::start(&claude_screen("❯ ")).await;
    fixture.write_transcript(&["An older reply.", &format!("Done.\n\n**{PROSE}**\n")]);

    let reply = fixture.state("w1:p1", json!(["live_preview"])).await;

    assert_eq!(reply["live_preview"], json!({"state": "none"}), "{reply}");
}

#[tokio::test]
async fn only_the_last_agent_reply_counts_for_the_preview() {
    let fixture = Fixture::start(&claude_screen("❯ ")).await;
    // 預覽的文字在較早的回覆裡、最後一則是別的內容:預覽是新寫的,照常顯示。
    fixture.write_transcript(&[&format!("{PROSE}\n"), "A newer reply about something else entirely."]);

    let reply = fixture.state("w1:p1", json!(["live_preview"])).await;

    assert_eq!(reply["live_preview"], json!({"state": "text", "text": PROSE}), "{reply}");
}

#[tokio::test]
async fn a_pane_without_a_readable_transcript_still_gets_its_preview() {
    let fixture = Fixture::start(&claude_screen("❯ ")).await;

    let reply = fixture.state("w1:p1", json!(["live_preview"])).await;

    assert_eq!(reply["live_preview"], json!({"state": "text", "text": PROSE}));
}

#[tokio::test]
async fn an_anchorless_screen_is_an_unknown_preview_with_the_agent_version() {
    let fixture = Fixture::start(&format!("⏺ {PROSE}\n")).await;
    fixture.write_transcript(&["hello"]);

    let reply = fixture.state("w1:p1", json!(["live_preview"])).await;

    assert_eq!(reply["live_preview"], json!({"state": "unknown"}), "{reply}");
    assert_eq!(reply["agent_version"], "2.1.334");
}

#[tokio::test]
async fn an_unreadable_suggestion_is_unknown_and_carries_the_agent_version() {
    let fixture = Fixture::start(&claude_screen(
        "❯\u{00A0}\u{1b}[0m\u{1b}[2madd subtract to calc.py\u{1b}[0m\n  \u{1b}[0m\u{1b}[2mfor both functions\u{1b}[",
    ))
    .await;
    let path = [".claude", "projects", FOLDER, &format!("{CLAUDE_SESSION}.jsonl")]
        .iter()
        .fold(fixture.home.path().to_owned(), |path, part| path.join(part));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"type": "user", "uuid": "u1", "version": "2.1.334", "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": "hi"}})
            .to_string()
            + "\n",
    )
    .unwrap();

    let reply = fixture.state("w1:p1", json!(["suggestion"])).await;

    assert_eq!(reply["suggestion"], json!({"state": "unknown"}), "{reply}");
    assert_eq!(reply["agent_version"], "2.1.334");
}

#[tokio::test]
async fn an_invalid_pane_id_is_rejected_before_touching_herdr() {
    let fixture = Fixture::start("").await;

    let reply = fixture.state("../etc", json!(["live_preview"])).await;

    assert_eq!(reply["code"], "invalid_message");
    assert!(fixture.pane_reads().is_empty());
}

/// 輸入框、狀態列(含警告)與背景 agents 窗格的 Claude 畫面。
fn claude_screen_with_pane() -> String {
    format!(
        "⏺ {PROSE}\n\n{BORDER}\n❯\n{BORDER}\n  Opus 4.7 · demo · main\n  5h 92% · 7d 61% · ctx 88%\n  ⚠ Context almost full\n\n  ⏺ main\n  ◯ general-purpose  Running the suite  1m 5s · ↓ 12.5k tokens\n  ↓ 2 more\n"
    )
}

#[tokio::test]
async fn agents_pane_and_status_bar_share_one_text_read() {
    let fixture = Fixture::start(&claude_screen_with_pane()).await;

    let reply = fixture.state("w1:p1", json!(["agents_pane", "status_bar"])).await;

    assert_eq!(reply["type"], "pane.screen_state.result", "{reply}");
    assert_eq!(
        reply["agents_pane"],
        json!({"state": "found", "rows": [{"state": "running", "kind": "general-purpose", "task": "Running the suite", "elapsed_seconds": 65, "tokens": 12500}], "hidden_count": 2})
    );
    assert_eq!(
        reply["status_bar"],
        json!({"state": "found", "lines": ["Opus 4.7 · demo · main", "5h 92% · 7d 61% · ctx 88%", "⚠ Context almost full"],
               "summary": "5h 92% · 7d 61% · ctx 88%", "warning": {"kind": "warning", "text": "⚠ Context almost full"}, "bottom_rows": 7, "screen_rows": 12, "whole_screen": true})
    );
    assert_eq!(reply.get("live_preview"), None);
    assert_eq!(reply.get("suggestion"), None);
    let reads = fixture.pane_reads();
    assert_eq!(reads.len(), 1, "兩項共用一次讀取:{reads:?}");
    assert_eq!(reads[0]["params"]["format"], "text");
}

/// `rows` 列高的畫面,最下面是輸入框與 2 列狀態列。
fn tall_claude_screen(rows: usize) -> String {
    format!(
        "{}{BORDER}\n❯\n{BORDER}\n  Opus 5.5 | demo | main\n  ctx 1%\n",
        "earlier output\n".repeat(rows - 5)
    )
}

#[tokio::test]
async fn the_status_bar_is_placed_on_the_whole_screen_of_a_tall_pane() {
    for rows in [39, 40, 41, 80] {
        let fixture = Fixture::start(&tall_claude_screen(rows)).await;

        let reply = fixture.state("w1:p1", json!(["live_preview", "suggestion", "agents_pane", "status_bar"])).await;

        let bar = &reply["status_bar"];
        assert_eq!(
            (&bar["bottom_rows"], &bar["screen_rows"], &bar["whole_screen"]),
            (&json!(2), &json!(rows), &json!(true)),
            "{rows}:{reply}"
        );
        assert_eq!(fixture.pane_reads().len(), 1, "仍只讀一次");
    }
}

#[tokio::test]
async fn a_status_bar_on_a_screen_herdr_cut_short_has_no_place() {
    let fixture = Fixture::start("").await;
    let mut cut = screen(&tall_claude_screen(30));
    cut["result"]["read"]["truncated"] = json!(true);
    fixture.herdr.set_reply("pane.read", cut);

    let bar = fixture.state("w1:p1", json!(["status_bar"])).await["status_bar"].clone();

    assert_eq!(bar["state"], "found", "{bar}");
    for item in ["bottom_rows", "screen_rows", "whole_screen"] {
        assert_eq!(bar.get(item), None, "{bar}");
    }
}

#[tokio::test]
async fn the_other_items_still_look_at_the_last_forty_rows_only() {
    let screen = format!("⏺ {PROSE}\n\n{}{BORDER}\n❯\n{BORDER}\n  ctx 1%\n", "\n".repeat(40));
    let fixture = Fixture::start(&screen).await;

    let alone = fixture.state("w1:p1", json!(["live_preview", "agents_pane"])).await;
    let together = fixture.state("w1:p1", json!(["live_preview", "agents_pane", "status_bar"])).await;

    assert_eq!(alone["live_preview"]["state"], "none", "{alone}");
    for item in ["live_preview", "agents_pane"] {
        assert_eq!(alone[item], together[item], "一起要狀態列時結果一樣");
    }
    let lines: Vec<Value> = fixture.pane_reads().iter().map(|read| read["params"]["lines"].clone()).collect();
    assert_eq!(lines, [json!(40), Value::Null]);
}

#[tokio::test]
async fn an_agent_without_these_items_reports_unsupported_and_is_not_read() {
    let fixture = Fixture::start(&claude_screen_with_pane()).await;

    let reply = fixture.state("w1:p2", json!(["agents_pane", "status_bar"])).await;

    assert_eq!(reply["agent"], "codex");
    assert_eq!(reply["agents_pane"], json!({"state": "unsupported"}), "{reply}");
    assert_eq!(reply["status_bar"], json!({"state": "unsupported"}), "{reply}");
    assert!(fixture.pane_reads().is_empty(), "沒有東西要判讀時不讀畫面");
}

#[tokio::test]
async fn an_unreadable_pane_is_unknown_and_carries_the_agent_version() {
    let fixture = Fixture::start(&format!(
        "{BORDER}\n❯\n{BORDER}\n  ctx 1%\n  ⏺ main\n  ◯ general-purpose · odd layout · 5s · 1 tokens\n"
    ))
    .await;
    fixture.write_transcript(&["hello"]);

    let reply = fixture.state("w1:p1", json!(["agents_pane", "status_bar"])).await;

    assert_eq!(reply["agents_pane"], json!({"state": "unknown"}), "{reply}");
    assert_eq!(reply["status_bar"]["state"], "found", "窗格看不懂不影響狀態列:{reply}");
    assert_eq!(reply["agent_version"], "2.1.334");
}

#[tokio::test]
async fn the_items_are_read_together_with_the_ansi_suggestion_read() {
    let fixture = Fixture::start(&claude_screen_with_pane().replace("❯\n", "❯\u{00A0}\u{1b}[2mfix it\u{1b}[0m\n")).await;

    let reply = fixture.state("w1:p1", json!(["suggestion", "agents_pane", "status_bar"])).await;

    assert_eq!(reply["suggestion"], json!({"state": "text", "text": "fix it"}), "{reply}");
    assert_eq!(reply["agents_pane"]["state"], "found");
    assert_eq!(reply["status_bar"]["state"], "found");
    let reads = fixture.pane_reads();
    assert_eq!(reads.len(), 1, "三項共用一次(ANSI)讀取:{reads:?}");
    assert_eq!(reads[0]["params"]["format"], "ansi");
}
