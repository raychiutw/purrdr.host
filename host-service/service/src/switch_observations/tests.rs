use super::*;

fn record(value: &str, origin: Origin) -> Record {
    Record {
        value: value.to_owned(),
        origin,
    }
}

/// 名稱、控制項、切過去的值、之後的紀錄、畫面上的新值、結果。
type Case = (&'static str, Control, &'static str, Vec<Record>, Option<&'static str>, Verdict);

/// 來源先後:畫面上較新的值 > 紀錄跟上或更新 > 切換的觀察。四項控制 × 工作中(只有這一輪的回覆、新一輪)／閒置(指令輸出、畫面)。
#[test]
fn precedence_table() {
    use Control::{Effort, Model, PermissionMode, Ultracode};
    use Origin::{InFlightReply, NewTurnReply, Setting};
    let kept = || Verdict::Observation;
    let caught = || Verdict::Record;
    let screen = |value: &str| Verdict::Screen(value.to_owned());
    let cases: Vec<Case> = vec![
        ("模型／工作中:沒有新紀錄", Model, "Haiku 5.5", vec![], None, kept()),
        (
            "模型／工作中:這一輪舊模型的回覆",
            Model,
            "Haiku 5.5",
            vec![record("claude-sonnet-5-6", InFlightReply)],
            None,
            kept(),
        ),
        (
            "模型／工作中:回覆已是新模型(名稱對 id)",
            Model,
            "Sonnet 5.6",
            vec![record("claude-sonnet-5-6", InFlightReply)],
            None,
            caught(),
        ),
        (
            "模型／工作中:下一輪用了別的模型",
            Model,
            "Haiku 5.5",
            vec![record("claude-opus-5-6", NewTurnReply)],
            None,
            caught(),
        ),
        (
            "模型／閒置:指令輸出記下別的模型",
            Model,
            "Haiku 5.5",
            vec![record("Opus 5.6", Setting)],
            None,
            caught(),
        ),
        ("模型／閒置:畫面是別的模型", Model, "Haiku 5.5", vec![], Some("Opus 5.6"), screen("Opus 5.6")),
        ("模型／閒置:畫面是同一個模型", Model, "Haiku 5.5", vec![], Some("Haiku 5.5"), kept()),
        ("effort／工作中:沒有新紀錄", Effort, "max", vec![], None, kept()),
        (
            "effort／工作中:這一輪的回覆帶舊值",
            Effort,
            "max",
            vec![record("medium", InFlightReply)],
            None,
            kept(),
        ),
        (
            "effort／工作中:這一輪的回覆已是新值",
            Effort,
            "max",
            vec![record("max", InFlightReply)],
            None,
            caught(),
        ),
        (
            "effort／工作中:下一輪帶別的值",
            Effort,
            "max",
            vec![record("low", NewTurnReply)],
            None,
            caught(),
        ),
        (
            "effort／工作中:終端機改了,畫面勝過紀錄",
            Effort,
            "max",
            vec![record("high", NewTurnReply)],
            Some("low"),
            screen("low"),
        ),
        ("effort／閒置:之後明寫的設定", Effort, "max", vec![record("low", Setting)], None, caught()),
        ("effort／閒置:畫面是別的值", Effort, "max", vec![], Some("low"), screen("low")),
        ("effort／閒置:畫面是同一個值", Effort, "max", vec![], Some("max"), kept()),
        ("權限模式／工作中:沒有新紀錄", PermissionMode, "plan", vec![], None, kept()),
        (
            "權限模式／工作中:紀錄寫了目前模式",
            PermissionMode,
            "plan",
            vec![record("plan", Setting)],
            None,
            caught(),
        ),
        (
            "權限模式／工作中:終端機又切了,畫面勝出",
            PermissionMode,
            "plan",
            vec![],
            Some("acceptEdits"),
            screen("acceptEdits"),
        ),
        (
            "權限模式／閒置:之後的紀錄是別的模式",
            PermissionMode,
            "plan",
            vec![record("auto", Setting)],
            None,
            caught(),
        ),
        ("權限模式／閒置:畫面是同一個模式", PermissionMode, "plan", vec![], Some("plan"), kept()),
        ("Ultracode／工作中:沒有新紀錄", Ultracode, "on", vec![], None, kept()),
        ("Ultracode／工作中:畫面顯示已關", Ultracode, "on", vec![], Some("off"), screen("off")),
        (
            "Ultracode／閒置:指令輸出記下 off",
            Ultracode,
            "on",
            vec![record("off", Setting)],
            None,
            caught(),
        ),
        ("Ultracode／閒置:畫面是同一個值", Ultracode, "off", vec![], Some("off"), kept()),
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
        // 插在進行中這一輪裡的排隊訊息、系統行不是新一輪。
        (r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"go on"}}"#, false),
        (
            r#"{"type":"user","isCompactSummary":true,"message":{"content":"This session is being continued"}}"#,
            false,
        ),
        (r#"{"type":"user","promptSource":"system","message":{"content":"<task-notification>"}}"#, false),
        (
            r#"{"type":"user","origin":{"kind":"task-notification"},"message":{"content":"<task-notification>"}}"#,
            false,
        ),
        (r#"{"type":"user","origin":{"kind":"human"},"message":{"content":"hi"}}"#, true),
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
        recorded: 0,
        screen_ticket: 0,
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
        ticket: 0,
    }
}

/// 換 session、Agent 結束都清掉;讀不到快照裡的 session 時保留。
#[test]
fn observations_are_dropped_with_the_session_or_the_agent() {
    let observations = SwitchObservations::default();
    observations.record(&current("a"), Control::Effort, "max");
    assert_eq!(observations.observed(&current("a")).effort.as_deref(), Some("max"));
    let other = Current {
        ticket: observations.ticket(),
        ..current("b")
    };
    assert_eq!(observations.observed(&other).effort, None);
    assert_eq!(observations.observed(&current("a")).effort, None, "清掉後不能復活");

    let snapshot = |agent: serde_json::Value| HerdrSnapshot::parse(&serde_json::json!({"snapshot": {"agents": [agent]}}));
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

fn read<'a>(ticket: u64, transcript: Option<&'a Path>, screen: Option<&'a str>) -> Current<'a> {
    Current {
        pane_id: "w1:p1",
        session: Some("a"),
        transcript,
        screen,
        ticket,
    }
}

const SHOWS_LOW: &str = "  ◐ low · /effort\n";
const SHOWS_HIGH: &str = "  ◐ high · /effort\n";

/// 切換前就開始的讀取,手上是舊畫面:不可蓋掉新觀察;較早開始、較晚回來的讀取也不可蓋掉較新的畫面值。
#[test]
fn an_older_read_cannot_overwrite_a_newer_observation() {
    let observations = SwitchObservations::default();
    let before_switch = observations.ticket();
    observations.record(&read(0, None, None), Control::Effort, "max");
    assert_eq!(
        observations.observed(&read(before_switch, None, Some(SHOWS_LOW))).effort.as_deref(),
        Some("max")
    );
    let (earlier, later) = (observations.ticket(), observations.ticket());
    assert_eq!(observations.observed(&read(later, None, Some(SHOWS_HIGH))).effort.as_deref(), Some("high"));
    assert_eq!(observations.observed(&read(earlier, None, Some(SHOWS_LOW))).effort.as_deref(), Some("high"));
}

/// 切換前開始的讀取帶著舊 session,不可把新 session 的觀察清掉。
#[test]
fn an_older_read_of_the_previous_session_keeps_the_newer_observation() {
    let observations = SwitchObservations::default();
    let before_switch = observations.ticket();
    observations.record(&read(0, None, None), Control::Effort, "max");
    let stale = Current {
        session: Some("previous"),
        ..read(before_switch, None, None)
    };
    assert_eq!(observations.observed(&stale).effort, None);
    assert_eq!(observations.observed(&read(observations.ticket(), None, None)).effort.as_deref(), Some("max"));
}

/// 單行超過一次讀取上限(大圖的提示)時位置照樣前進。
#[test]
fn a_line_longer_than_the_read_limit_does_not_stall_the_reader() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    std::fs::write(&path, "").unwrap();
    let observations = SwitchObservations::default();
    observations.record(&read(0, Some(&path), None), Control::Effort, "max");
    let huge = "x".repeat(READ_MAXIMUM_BYTES as usize + 1);
    let lines = format!(
        "{{\"type\":\"user\",\"message\":{{\"content\":\"{huge}\"}}}}\n{{\"type\":\"assistant\",\"effort\":\"low\",\"message\":{{\"model\":\"claude-opus-5-6\",\"content\":[]}}}}\n"
    );
    std::fs::write(&path, lines).unwrap();
    let mut effort = Some("max".to_owned());
    for _ in 0..3 {
        effort = observations.observed(&read(observations.ticket(), Some(&path), None)).effort;
    }
    assert_eq!(effort, None, "新一輪的回覆要讀得到");
}

/// 閒置切 Ultracode 的確認:只認切換開始之後新寫的指令輸出。
#[test]
fn recorded_ultracode_only_counts_lines_after_the_mark() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let output = |text: &str| format!("{{\"type\":\"user\",\"message\":{{\"content\":\"<local-command-stdout>{text}</local-command-stdout>\"}}}}\n");
    std::fs::write(&path, output("Ultracode on. Effort stays medium.")).unwrap();
    let mark = transcript_mark(&path);
    assert_eq!(recorded_ultracode_since(&path, mark), None);
    let both = output("Ultracode on. Effort stays medium.") + &output("Ultracode off. Effort stays medium.");
    std::fs::write(&path, both).unwrap();
    assert_eq!(recorded_ultracode_since(&path, mark).as_deref(), Some("off"));
}

/// 比觀察舊的讀取手上是舊畫面:它不可蓋過紀錄裡已經跟上的值(否則紀錄被讀掉、舊觀察留下)。
#[test]
fn an_older_screen_does_not_outrank_the_transcript() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    std::fs::write(&path, "").unwrap();
    let observations = SwitchObservations::default();
    let before_switch = observations.ticket();
    observations.record(&read(0, Some(&path), None), Control::Effort, "max");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n{\"type\":\"assistant\",\"effort\":\"high\",\"message\":{\"model\":\"claude-opus-5-6\",\"content\":[]}}\n",
    )
    .unwrap();
    assert_eq!(observations.observed(&read(before_switch, Some(&path), Some(SHOWS_LOW))).effort, None);
}
