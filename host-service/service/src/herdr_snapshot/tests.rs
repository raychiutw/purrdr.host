use super::*;

fn recorded(line: &str) -> Value {
    serde_json::from_str::<Value>(line).unwrap()["result"].clone()
}

fn text(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[test]
fn the_recorded_snapshot_is_parsed_into_workspaces_tabs_panes_and_agents() {
    let snapshot = HerdrSnapshot::parse(&recorded(include_str!("../../../../fixtures/herdr-0.9.5/session.snapshot.ndjson")));

    assert_eq!(
        snapshot.workspaces[0],
        HerdrWorkspace {
            workspace_id: text("w1"),
            label: text("garden-journal"),
        }
    );
    assert_eq!(
        snapshot.tabs[1],
        HerdrTab {
            tab_id: text("w1:tA"),
            workspace_id: text("w1"),
            label: text("2"),
        }
    );
    let agent = HerdrPane {
        pane_id: text("w1:pA"),
        terminal_id: text("term_65ffed5fc3b453"),
        workspace_id: text("w1"),
        tab_id: text("w1:tA"),
        focused: Some(true),
        cwd: text("/Users/demo/Projects"),
        foreground_cwd: text("/Users/demo/Projects"),
        agent: text("claude"),
        agent_status: Some(AgentStatus::Working),
        terminal_title: text("◐ 規劃天氣小工具"),
        terminal_title_stripped: text("規劃天氣小工具"),
        session: Some(HerdrSession {
            source: text("herdr:claude"),
            agent: text("claude"),
            kind: text("id"),
            value: text("00000000-0000-0000-0000-000000000002"),
        }),
        viewport_rows: None,
    };
    assert_eq!(snapshot.agents[1], agent);
    assert_eq!(
        snapshot.panes[1],
        HerdrPane {
            viewport_rows: Some(32),
            ..agent
        }
    );
    let shell = &snapshot.panes[3];
    assert_eq!(
        (&shell.agent, shell.agent_status, &shell.session),
        (&None, Some(AgentStatus::Unknown), &None),
        "純終端機 Pane"
    );
    assert_eq!((snapshot.panes.len(), snapshot.agents.len()), (4, 3));
}

#[test]
fn the_recorded_split_layout_is_parsed() {
    let snapshot = HerdrSnapshot::parse(&recorded(include_str!("../../../../fixtures/herdr-0.9.5/session.snapshot.split.ndjson")));

    let layout = &snapshot.layouts[0];
    let rect = |x, y, width, height| HerdrRect {
        x: Some(x),
        y: Some(y),
        width: Some(width),
        height: Some(height),
    };
    assert_eq!((layout.zoomed, layout.area), (Some(false), rect(0, 0, 120, 40)));
    assert_eq!(
        layout.panes[2],
        HerdrLayoutPane {
            pane_id: text("w1:p3"),
            focused: Some(false),
            rect: rect(48, 20, 72, 20),
        }
    );
    assert_eq!(
        layout.splits[0],
        HerdrLayoutSplit {
            id: text("split_0_root"),
            direction: text("right"),
            ratio: Some(0.4),
            rect: rect(0, 0, 120, 40),
        }
    );
}

#[test]
fn missing_or_malformed_fields_become_none_without_losing_the_entry() {
    let session = |kind: Option<&str>, value: Option<&str>| {
        Some(HerdrSession {
            kind: kind.map(str::to_owned),
            value: value.map(str::to_owned),
            ..HerdrSession::default()
        })
    };
    let pane = HerdrPane::default;
    for (name, entry, expected) in [
        ("空的項目", json!({}), pane()),
        ("項目不是物件", json!(7), pane()),
        ("欄位型別不對", json!({"pane_id": 1, "cwd": [], "focused": "yes", "agent_status": 3}), pane()),
        ("欄位是 null", json!({"pane_id": null, "agent_session": null}), pane()),
        (
            "不認得的欄位",
            json!({"pane_id": "w1:p1", "later": {"a": 1}}),
            HerdrPane {
                pane_id: text("w1:p1"),
                ..pane()
            },
        ),
        (
            "不認得的狀態",
            json!({"agent_status": "sleeping"}),
            HerdrPane {
                agent_status: Some(AgentStatus::Unrecognized),
                ..pane()
            },
        ),
        (
            "session 缺 kind",
            json!({"agent_session": {"value": "s"}}),
            HerdrPane {
                session: session(None, Some("s")),
                ..pane()
            },
        ),
        (
            "session 的 kind 型別不對",
            json!({"agent_session": {"kind": 1, "value": "s"}}),
            HerdrPane {
                session: session(None, Some("s")),
                ..pane()
            },
        ),
        (
            "session 缺 value",
            json!({"agent_session": {"kind": "id"}}),
            HerdrPane {
                session: session(Some("id"), None),
                ..pane()
            },
        ),
        ("session 不是物件", json!({"agent_session": "s"}), pane()),
    ] {
        let snapshot = HerdrSnapshot::parse(&json!({"snapshot": {"agents": [entry, {"pane_id": "w1:p9"}], "panes": [entry]}}));
        assert_eq!((&snapshot.agents[0], &snapshot.panes[0]), (&expected, &expected), "{name}");
        assert_eq!(snapshot.agents[1].pane_id, text("w1:p9"), "{name}:其他項目不受影響");
    }
}

#[test]
fn a_result_without_the_expected_lists_is_an_empty_snapshot() {
    for result in [
        json!({}),
        json!(null),
        json!({"snapshot": []}),
        json!({"snapshot": {"agents": {}, "panes": "x", "tabs": null}}),
    ] {
        let snapshot = HerdrSnapshot::parse(&result);
        assert_eq!(snapshot, HerdrSnapshot::default(), "{result}");
        let mut raw = result.clone();
        snapshot.write_sessions(&snapshot, &mut raw);
        assert_eq!(raw, result);
    }
}

#[test]
fn only_a_complete_session_is_reported_to_the_app() {
    let complete = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s"});
    for missing in [None, Some("source"), Some("agent"), Some("kind"), Some("value")] {
        let mut session = complete.clone();
        if let Some(key) = missing {
            session.as_object_mut().unwrap().remove(key);
        }
        let snapshot = HerdrSnapshot::parse(&json!({"snapshot": {"agents": [{"agent_session": session}]}}));
        assert_eq!(snapshot.agents[0].complete_session().is_some(), missing.is_none(), "缺 {missing:?}");
    }
}

#[test]
fn corrected_sessions_are_written_back_to_the_raw_snapshot() {
    let mut raw = json!({"snapshot": {
        "agents": [
            {"pane_id": "w1:p1", "agent_session": {"kind": "id", "value": "old"}, "later": 1},
            {"pane_id": "w1:p2", "agent_session": {"kind": "id", "value": "gone"}},
            {"pane_id": "w1:p3", "agent_session": {"value": "kept"}},
        ],
        "panes": [{"pane_id": "w1:p1"}],
    }});
    let reported = HerdrSnapshot::parse(&raw);
    let mut corrected = reported.clone();
    let session = HerdrSession {
        source: text("purrdr:test"),
        agent: text("claude"),
        kind: text("id"),
        value: text("new"),
    };
    corrected.agents[0].session = Some(session.clone());
    corrected.agents[1].session = None;
    corrected.panes[0].session = Some(session);

    corrected.write_sessions(&reported, &mut raw);

    let new = json!({"source": "purrdr:test", "agent": "claude", "kind": "id", "value": "new"});
    assert_eq!(
        raw,
        json!({"snapshot": {
            "agents": [
                {"pane_id": "w1:p1", "agent_session": new, "later": 1},
                {"pane_id": "w1:p2"},
                {"pane_id": "w1:p3", "agent_session": {"value": "kept"}},
            ],
            "panes": [{"pane_id": "w1:p1", "agent_session": new}],
        }})
    );
}
