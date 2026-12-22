use super::*;

fn record(value: &str, origin: Origin) -> Record {
    Record {
        value: value.to_owned(),
        origin,
    }
}

/// 名稱、控制項、切過去的值、之後的紀錄、畫面上的新值、結果。
type Case = (&'static str, Control, &'static str, Vec<Record>, Option<&'static str>, Verdict);

/// 來源先後:畫面上較新的值 > 紀錄跟上或更新 > 切換的觀察。
#[test]
fn precedence_table() {
    use Control::{Effort, Model};
    use Origin::{InFlightReply, NewTurnReply, Setting};
    let screen = |value: &str| Verdict::Screen(value.to_owned());
    let cases: [Case; 11] = [
        ("什麼新的都沒有", Effort, "max", vec![], None, Verdict::Observation),
        (
            "這一輪還在跑的回覆帶舊值",
            Effort,
            "max",
            vec![record("medium", InFlightReply)],
            None,
            Verdict::Observation,
        ),
        (
            "這一輪的回覆已是新值:紀錄跟上",
            Effort,
            "max",
            vec![record("max", InFlightReply)],
            None,
            Verdict::Record,
        ),
        ("新一輪的回覆帶別的值", Effort, "max", vec![record("low", NewTurnReply)], None, Verdict::Record),
        (
            "新一輪的回覆帶同一個值",
            Effort,
            "max",
            vec![record("max", NewTurnReply)],
            None,
            Verdict::Record,
        ),
        ("之後明寫的設定", Effort, "max", vec![record("low", Setting)], None, Verdict::Record),
        ("畫面是別的值", Effort, "max", vec![], Some("low"), screen("low")),
        ("畫面勝過紀錄", Effort, "max", vec![record("high", NewTurnReply)], Some("low"), screen("low")),
        ("畫面是同一個值不影響", Effort, "max", vec![], Some("max"), Verdict::Observation),
        (
            "模型名稱與 id 是同一個",
            Model,
            "Sonnet 5.6",
            vec![record("claude-sonnet-5-6", InFlightReply)],
            None,
            Verdict::Record,
        ),
        (
            "模型:這一輪舊模型的回覆",
            Model,
            "Haiku 5.5",
            vec![record("claude-sonnet-5-6", InFlightReply)],
            Some("Haiku 5.5"),
            Verdict::Observation,
        ),
    ];
    for (name, control, observed, records, seen, expected) in cases {
        assert_eq!(precedence(control, observed, &records, seen), expected, "{name}");
    }
}

#[test]
fn what_starts_a_turn() {
    let cases = [
        (r#"{"type":"user","message":{"content":"hi"}}"#, true),
        (r#"{"type":"user","message":{"content":"<command-message>review</command-message>"}}"#, true),
        (r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"go on"}}"#, true),
        (r#"{"type":"user","isMeta":true,"message":{"content":"caveat"}}"#, false),
        (r#"{"type":"user","message":{"content":"<command-name>/effort</command-name>"}}"#, false),
        (
            r#"{"type":"user","message":{"content":"<local-command-stdout>x</local-command-stdout>"}}"#,
            false,
        ),
        (r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#, false),
        (
            r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
            false,
        ),
        (r#"{"type":"attachment","attachment":{"type":"total_tokens_reminder"}}"#, false),
    ];
    for (line, expected) in cases {
        assert_eq!(starts_turn(&serde_json::from_str(line).unwrap()), expected, "{line}");
    }
}

/// 切換前就在畫面上的輸出不算新的;同一個值再出現一次才算。
#[test]
fn only_outputs_that_appeared_after_the_switch_count() {
    let observation = |baseline: &[&str]| Observation {
        value: "Haiku 5.5".to_owned(),
        offset: 0,
        new_turn: false,
        screen_baseline: baseline.iter().map(|value| (*value).to_owned()).collect(),
    };
    let screen = "  ⎿  Set model to Sonnet 5.6 for this session only\n";
    assert_eq!(newer_on_screen(Control::Model, screen, &observation(&["Sonnet 5.6", "Haiku 5.5"])), None);
    assert_eq!(
        newer_on_screen(Control::Model, screen, &observation(&["Haiku 5.5"])).as_deref(),
        Some("Sonnet 5.6")
    );
    let twice = format!("{screen}{screen}");
    assert_eq!(
        newer_on_screen(Control::Model, &twice, &observation(&["Sonnet 5.6", "Haiku 5.5"])).as_deref(),
        Some("Sonnet 5.6")
    );
}

fn current<'a>(session: &'a str) -> Current<'a> {
    Current {
        pane_id: "w1:p1",
        session: Some(session),
        transcript: None,
        screen: None,
    }
}

/// 換 session、Agent 結束都清掉;讀不到快照裡的 session 時保留。
#[test]
fn observations_are_dropped_with_the_session_or_the_agent() {
    let observations = SwitchObservations::default();
    observations.record(&current("a"), Control::Effort, "max");
    assert_eq!(observations.observed(&current("a")).effort.as_deref(), Some("max"));
    assert_eq!(observations.observed(&current("b")).effort, None);
    assert_eq!(observations.observed(&current("a")).effort, None, "清掉後不能復活");

    let snapshot = |agent: serde_json::Value| serde_json::json!({"snapshot": {"agents": [agent]}});
    for (name, agent, kept) in [
        (
            "同一個 session",
            serde_json::json!({"pane_id": "w1:p1", "agent": "claude", "agent_session": {"value": "a"}}),
            true,
        ),
        ("沒回報 session", serde_json::json!({"pane_id": "w1:p1", "agent": "claude"}), true),
        (
            "換了 session",
            serde_json::json!({"pane_id": "w1:p1", "agent": "claude", "agent_session": {"value": "b"}}),
            false,
        ),
        ("換了 Agent", serde_json::json!({"pane_id": "w1:p1", "agent": "codex"}), false),
        ("Pane 不見", serde_json::json!({"pane_id": "w1:p2", "agent": "claude"}), false),
    ] {
        observations.record(&current("a"), Control::Effort, "max");
        observations.retain(&snapshot(agent));
        assert_eq!(observations.observed(&current("a")).effort.is_some(), kept, "{name}");
    }
}
