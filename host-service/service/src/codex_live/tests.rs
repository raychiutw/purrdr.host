use serde_json::json;

use super::*;

// MARK: - 版本

#[test]
fn version_is_read_from_the_initialize_user_agent() {
    // 真的 daemon(codex-cli 0.174.0)回的 userAgent 格式;版本在第一個 `/` 之後。
    let real = "purrdr-fixture-recorder/0.174.0 (Mac OS 27.2.1; arm64) herdr/0.9.5 (purrdr-fixture-recorder; 0)";
    assert_eq!(version_of(real), Some(("0.174.0".to_owned(), (0, 174, 0))));
    assert_eq!(
        version_of("codex_cli_rs/0.157.0-alpha.3 (Ubuntu 24.04; x86_64)"),
        Some(("0.157.0-alpha.3".to_owned(), (0, 157, 0)))
    );
}

#[test]
fn unreadable_user_agents_have_no_version() {
    for text in ["", "codex", "codex/", "codex/abc (x)", "codex/1.2 (x)", "codex/1.2.3.4 (x)"] {
        assert_eq!(version_of(text), None, "{text}");
    }
}

#[test]
fn versions_below_0_157_0_are_too_old() {
    assert!((0, 156, 9) < MINIMUM_VERSION);
    assert!((0, 157, 0) >= MINIMUM_VERSION);
    assert!((1, 0, 0) >= MINIMUM_VERSION);
}

#[test]
fn control_socket_is_under_codex_home() {
    assert_eq!(
        control_socket(Path::new("/home/demo/.codex")),
        Path::new("/home/demo/.codex/app-server-control/app-server-control.sock")
    );
}

// MARK: - 草稿

const THREAD: &str = "t1";

fn notification(method: &str, params: serde_json::Value) -> serde_json::Value {
    json!({"method": method, "params": params})
}

fn started(item: &str) -> serde_json::Value {
    notification(
        "item/started",
        json!({"threadId": THREAD, "turnId": "turn1", "item": {"type": "agentMessage", "id": item, "text": ""}}),
    )
}

fn delta(item: &str, text: &str) -> serde_json::Value {
    notification(
        "item/agentMessage/delta",
        json!({"threadId": THREAD, "turnId": "turn1", "itemId": item, "delta": text}),
    )
}

fn completed(item: &str, text: &str) -> serde_json::Value {
    notification(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "turn1", "item": {"type": "agentMessage", "id": item, "text": text}}),
    )
}

fn draft_texts(events: &[LiveEvent]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            LiveEvent::Draft(draft) => Some((draft.text.clone(), draft.completed)),
            LiveEvent::TurnCompleted(_) => None,
        })
        .collect()
}

/// 一批一批送進去,每批之後 flush,回傳所有事件。
fn run(drafts: &mut Drafts, batches: &[&[serde_json::Value]]) -> Vec<LiveEvent> {
    let mut events = Vec::new();
    for batch in batches {
        for message in *batch {
            events.extend(drafts.receive(message));
        }
        events.extend(drafts.flush());
    }
    events
}

#[test]
fn deltas_of_one_batch_become_one_draft_with_the_whole_text_so_far() {
    let mut drafts = Drafts::new(THREAD);
    let events = run(
        &mut drafts,
        &[
            &[started("m1"), delta("m1", "Hel"), delta("m1", "lo")],
            &[delta("m1", "!")],
            &[completed("m1", "Hello!")],
        ],
    );

    assert_eq!(
        draft_texts(&events),
        [("Hello".to_owned(), false), ("Hello!".to_owned(), false), ("Hello!".to_owned(), true)]
    );
}

#[test]
fn a_reply_already_half_written_when_joining_is_not_sent() {
    // 接上時 m1 已經寫到一半(沒看到 item/started):缺開頭的文字不送,寫完也不送(等對話紀錄)。
    let mut drafts = Drafts::new(THREAD);
    let events = run(
        &mut drafts,
        &[&[delta("m1", "lo")], &[completed("m1", "Hello")], &[started("m2"), delta("m2", "Next")]],
    );

    assert_eq!(draft_texts(&events), [("Next".to_owned(), false)]);
}

#[test]
fn drafts_are_redacted_as_a_whole_even_when_a_secret_is_split_across_deltas() {
    let mut drafts = Drafts::new(THREAD);
    let token = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    let (head, tail) = token.split_at(10);
    let events = run(&mut drafts, &[&[started("m1"), delta("m1", "key "), delta("m1", head)], &[delta("m1", tail)]]);

    let texts = draft_texts(&events);
    assert_eq!(texts.last().unwrap().0, "key [REDACTED]");
    assert!(texts.iter().all(|(text, _)| !text.contains(tail)), "{texts:?}");
}

#[test]
fn messages_of_other_threads_and_server_requests_are_ignored() {
    let mut drafts = Drafts::new(THREAD);
    let other = notification(
        "item/started",
        json!({"threadId": "other", "turnId": "turn1", "item": {"type": "agentMessage", "id": "m1", "text": ""}}),
    );
    let request = json!({"id": 0, "method": "item/agentMessage/delta", "params": {"threadId": THREAD, "itemId": "m1", "delta": "x"}});
    let events = run(&mut drafts, &[&[other, delta("m1", "x"), request]]);

    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn turn_completed_drops_the_unsent_drafts_of_that_turn() {
    let mut drafts = Drafts::new(THREAD);
    let turn_completed = notification("turn/completed", json!({"threadId": THREAD, "turn": {"id": "turn1", "status": "completed"}}));
    let events = run(
        &mut drafts,
        &[&[started("m1"), delta("m1", "partial"), turn_completed], &[delta("m1", " more")]],
    );

    assert_eq!(events, [LiveEvent::TurnCompleted("turn1".to_owned())]);
}
