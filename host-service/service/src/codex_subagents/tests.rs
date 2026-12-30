use serde_json::json;

use super::*;

const MAIN: &str = "01a2c420-0000-7000-8000-000000000001";
const ALPHA: &str = "01a2c420-0000-7000-8000-00000000000a";
const BETA: &str = "01a2c420-0000-7000-8000-00000000000b";

struct Home {
    folder: tempfile::TempDir,
    environment: TranscriptEnvironment,
}

impl Home {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let environment = TranscriptEnvironment {
            codex_home: Some(folder.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        Home { folder, environment }
    }

    fn write(&self, id: &str, version: &str, payloads: &[Value]) -> std::path::PathBuf {
        let day = self.folder.path().join("sessions/2026/12/30");
        std::fs::create_dir_all(&day).unwrap();
        let meta = json!({"type": "session_meta", "payload": {"id": id, "cli_version": version,
            "source": {"subagent": {"thread_spawn": {"agent_role": "reviewer"}}}}});
        let events = payloads.iter().map(|payload| json!({"type": "event_msg", "payload": payload}));
        let lines: Vec<String> = std::iter::once(meta).chain(events).map(|line| format!("{line}\n")).collect();
        let path = day.join(format!("rollout-2026-12-30T07-26-00-{id}.jsonl"));
        std::fs::write(&path, lines.concat()).unwrap();
        path
    }
}

fn activity(kind: &str, id: &str, path: &str) -> Value {
    json!({"type": "item_completed", "item": {"type": "SubAgentActivity", "kind": kind, "agent_thread_id": id, "agent_path": path}})
}

#[test]
fn only_those_whose_own_turn_has_not_ended_are_running() {
    let home = Home::new();
    let main = home.write(
        MAIN,
        "0.173.0",
        &[
            activity("started", ALPHA, "/root/alpha"),
            activity("started", BETA, "/root/beta"),
            activity("completed", BETA, "/root/beta"),
        ],
    );
    let names = |transcript: &Path| -> Vec<String> {
        let running = running(&home.environment, transcript).unwrap();
        running.into_iter().map(|agent| agent.name).collect()
    };
    assert_eq!(names(&main), Vec::<String>::new(), "還沒有自己的紀錄");

    let (started, done, stopped) = (
        json!({"type": "task_started"}),
        json!({"type": "task_complete", "last_agent_message": "done"}),
        json!({"type": "turn_aborted", "reason": "interrupted"}),
    );
    home.write(ALPHA, "0.173.0", std::slice::from_ref(&started));
    home.write(BETA, "0.173.0", &[started.clone(), done.clone()]);
    assert_eq!(names(&main), ["alpha"]);
    assert_eq!(running(&home.environment, &main).unwrap()[0].kind.as_deref(), Some("reviewer"));
    assert_eq!(fate(&home.environment, BETA), Ok(Some(Fate::Ended)));

    home.write(ALPHA, "0.173.0", &[started.clone(), stopped]);
    home.write(BETA, "0.173.0", &[started.clone(), done, started]);
    assert_eq!(names(&main), ["beta"], "又交代了新的事就是又在跑");
    assert_eq!(fate(&home.environment, ALPHA), Ok(Some(Fate::Killed)));
}

#[test]
fn one_whose_own_record_cannot_be_read_does_not_hide_the_others() {
    let home = Home::new();
    let main = home.write(
        MAIN,
        "0.173.0",
        &[activity("started", ALPHA, "/root/alpha"), activity("started", BETA, "/root/beta")],
    );
    let old = home.write(ALPHA, "0.173.0", &[]);
    std::fs::rename(&old, old.with_extension("jsonl.zst")).unwrap();
    home.write(BETA, "0.173.0", &[json!({"type": "task_started"})]);

    let running = running(&home.environment, &main).unwrap();

    assert_eq!(running.iter().map(|agent| &*agent.name).collect::<Vec<_>>(), ["beta"]);
}

/// 每讀一次換下一個畫面,最後一個一直重複。
struct ChangingPane(std::collections::VecDeque<String>);

impl Pane for ChangingPane {
    async fn screen(&mut self) -> Option<String> {
        if self.0.len() > 1 { self.0.pop_front() } else { self.0.front().cloned() }
    }

    async fn send_text(&mut self, _: &str) -> bool {
        true
    }

    async fn send_keys(&mut self, _: &[&str]) -> bool {
        true
    }

    async fn pause(&mut self) {}
}

#[tokio::test]
async fn one_that_is_writing_its_reply_without_a_status_line_is_not_over() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/agent-stop-screens");
    let running = std::fs::read_to_string(folder.join("codex-agent.txt")).unwrap();
    let status = running.lines().find(|line| line.contains("esc to interrupt")).unwrap();
    let writing = |line: usize| running.replace(status, &format!("• Reading part {line}"));
    let alpha = Running {
        id: ALPHA.to_owned(),
        name: "alpha".to_owned(),
        kind: None,
        is_waiting: false,
        can_be_told_apart: true,
    };
    let over = writing(0);
    for (screens, expected) in [
        ((0..9).map(writing).chain([running.clone()]).collect(), Some(Turn::Running)),
        ((0..100).map(writing).collect(), None),
        ([over].into(), Some(Turn::Over)),
    ] {
        assert_eq!(turn_of(&mut ChangingPane(screens), &alpha).await, expected);
    }
}

#[test]
fn versions_that_were_never_tried_are_not_supported() {
    let home = Home::new();
    for (version, expected) in [
        ("0.172.4", false),
        ("0.173.0", true),
        ("0.174.0-alpha.2", true),
        ("1.0.0", true),
        ("dev", false),
    ] {
        let main = home.write(MAIN, version, &[]);
        assert_eq!(is_supported(&main), expected, "{version}");
    }
}
