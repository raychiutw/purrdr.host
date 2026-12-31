//! Orca 的對話有幾個背景工作、停止時一起停了幾個,以及正在用什麼工具。

use serde_json::{Value, json};

use crate::orca_actions::{SESSION, agent_until, app, greet, orca_with_a_chat, pane_until, stop};
use crate::support::TestClient;

fn child(id: &str, kind: &str, state: &str) -> Value {
    json!({ "id": id, "kind": kind, "state": state, "membership": "live", "firstObservedAt": 1, "observedAt": 1, "stoppable": false })
}

fn settled(id: &str, kind: &str) -> Value {
    let mut child = child(id, kind, "done");
    child["membership"] = json!("settled");
    child
}

fn tasks(children: &[Value]) -> Value {
    json!({ "state": "running", "tasks": [], "children": children, "supportsStopAll": false })
}

fn counts(agents: usize, shells: usize, others: usize) -> Value {
    json!({ "agents": agents, "shells": shells, "others": others })
}

async fn work_becomes(client: &mut TestClient, expected: &Value) -> Value {
    agent_until(client, |agent| agent["background_work"] == *expected).await
}

#[tokio::test]
async fn background_work_is_counted_by_kind_and_changes_are_pushed() {
    let orca = orca_with_a_chat().await;
    let (service, mut client) = app(&orca).await;
    orca.run_in_background(SESSION, Value::Null);
    orca.begin_turn(SESSION);
    work_becomes(&mut client, &counts(0, 0, 0)).await;
    let mut watching = greet(&service).await;
    let subscribe =
        json!({"type": "events.subscribe", "request_id": "subscribe", "stream_id": "sources", "subscriptions": [{"event": "agent_sources.changed"}]});
    assert_eq!(watching.request(subscribe).await["type"], "events.subscribe.result");

    orca.run_in_background(
        SESSION,
        tasks(&[
            child("a", "agent", "working"),
            child("b", "agent", "working"),
            child("c", "command", "working"),
            child("d", "workflow", "waiting"),
            child("e", "monitor", "working"),
            child("resting", "agent", "idle"),
            settled("over", "command"),
        ]),
    );
    assert_eq!(watching.receive().await["event"], "agent_sources.changed");
    work_becomes(&mut client, &counts(2, 1, 2)).await;

    orca.run_in_background(SESSION, tasks(&[settled("a", "agent"), child("b", "agent", "working")]));
    work_becomes(&mut client, &counts(1, 0, 0)).await;

    orca.run_in_background(SESSION, Value::Null);
    work_becomes(&mut client, &counts(0, 0, 0)).await;
}

#[tokio::test]
async fn work_that_outlives_its_turn_is_still_counted() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;

    orca.run_in_background(SESSION, tasks(&[child("a", "command", "working")]));

    let agent = work_becomes(&mut client, &counts(0, 1, 0)).await;
    assert_eq!(agent["status"], "idle");
}

#[tokio::test]
async fn work_that_cannot_be_counted_is_unknown_and_not_none() {
    let live = child("a", "agent", "working");
    let mut incomplete = tasks(std::slice::from_ref(&live));
    incomplete["incomplete"] = json!(true);
    let without_children = json!({ "state": "running", "tasks": [], "supportsStopAll": false });
    let unverifiable = tasks(&[live, child("b", "command", "unverifiable")]);
    for unclear in [incomplete, without_children, unverifiable] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.run_in_background(SESSION, tasks(&[child("a", "agent", "working")]));
        work_becomes(&mut client, &counts(1, 0, 0)).await;

        let mut unclear_with_more = unclear.clone();
        if let Some(children) = unclear_with_more["children"].as_array_mut() {
            children.push(child("c", "agent", "working"));
        }
        orca.run_in_background(SESSION, unclear_with_more);

        work_becomes(&mut client, &Value::Null).await;
    }
}

#[tokio::test]
async fn an_orca_that_does_not_report_background_work_says_nothing() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.begin_turn(SESSION);
    agent_until(&mut client, |agent| agent["status"] == "working").await;

    let reply = stop(&mut client).await;

    assert_eq!(reply["outcome"], "stopped", "{reply}");
    assert_eq!(reply.get("stopped_background"), None, "{reply}");
    let agent = agent_until(&mut client, |agent| agent["status"] == "idle").await;
    assert_eq!(agent.get("background_work"), None, "{agent}");
}

#[tokio::test]
async fn stopping_says_how_much_background_work_stopped_with_it() {
    let running = [
        child("a", "agent", "working"),
        child("b", "agent", "working"),
        child("c", "command", "working"),
        settled("over", "agent"),
    ];
    for (left, stopped) in [
        (Value::Null, counts(2, 1, 0)),
        (
            tasks(&[settled("a", "agent"), settled("b", "agent"), child("c", "command", "working")]),
            counts(2, 0, 0),
        ),
        (tasks(&running), counts(0, 0, 0)),
    ] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.run_in_background(SESSION, tasks(&running));
        orca.leave_in_background_after_stop(SESSION, left);
        orca.begin_turn(SESSION);
        work_becomes(&mut client, &counts(2, 1, 0)).await;

        let reply = stop(&mut client).await;

        assert_eq!((&reply["outcome"], &reply["stopped_background"]), (&json!("stopped"), &stopped), "{reply}");
    }
}

#[tokio::test]
async fn stopping_with_no_background_work_says_none_stopped() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.run_in_background(SESSION, Value::Null);
    orca.begin_turn(SESSION);
    agent_until(&mut client, |agent| agent["status"] == "working").await;

    let reply = stop(&mut client).await;

    assert_eq!(
        (&reply["outcome"], &reply["stopped_background"]),
        (&json!("stopped"), &counts(0, 0, 0)),
        "{reply}"
    );
}

#[tokio::test]
async fn a_stop_whose_background_work_cannot_be_compared_does_not_guess() {
    let running = tasks(&[child("a", "agent", "working")]);
    let mut incomplete = running.clone();
    incomplete["incomplete"] = json!(true);
    for (before, after) in [(incomplete.clone(), Value::Null), (running, incomplete)] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.run_in_background(SESSION, before);
        orca.leave_in_background_after_stop(SESSION, after);
        orca.begin_turn(SESSION);
        agent_until(&mut client, |agent| agent["status"] == "working").await;

        let reply = stop(&mut client).await;

        assert_eq!(reply["outcome"], "stopped", "{reply}");
        assert_eq!(reply.get("stopped_background"), None, "{reply}");
    }
}

#[tokio::test]
async fn the_tool_in_use_is_shown_only_while_the_turn_runs() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.begin_turn(SESSION);
    let agent = agent_until(&mut client, |agent| agent["status"] == "working").await;
    assert_eq!(agent.get("activity"), None, "{agent}");

    orca.change_summary(
        SESSION,
        json!({ "toolName": "Bash", "toolInput": "TOKEN=ghp_0123456789abcdefghijABCDEFGHIJ012345 cargo test" }),
    );
    let agent = agent_until(&mut client, |agent| agent["activity"].is_object()).await;
    assert_eq!(agent["activity"]["tool"], "Bash");
    let detail = agent["activity"]["detail"].as_str().unwrap();
    assert!(detail.contains("cargo test") && !detail.contains("ghp_0123456789"), "{detail}");

    orca.change_summary(SESSION, json!({ "toolName": "Read", "toolInput": null }));
    let agent = agent_until(&mut client, |agent| agent["activity"]["tool"] == "Read").await;
    assert_eq!(agent["activity"], json!({ "tool": "Read" }));

    orca.change_summary(SESSION, json!({ "status": "idle" }));
    agent_until(&mut client, |agent| agent["status"] == "idle" && agent.get("activity").is_none()).await;
}

#[tokio::test]
async fn a_lead_agent_that_rests_shows_no_tool_while_its_subagent_works() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.change_summary(SESSION, json!({ "toolName": "Bash", "toolInput": "cargo test" }));

    orca.run_in_background(SESSION, tasks(&[child("a", "agent", "working")]));

    let agent = work_becomes(&mut client, &counts(1, 0, 0)).await;
    assert_eq!((&agent["status"], agent.get("activity")), (&json!("working"), None), "{agent}");
}

#[tokio::test]
async fn a_stop_after_which_the_work_can_no_longer_be_read_does_not_say_none_stopped() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.run_in_background(SESSION, tasks(&[child("a", "agent", "working")]));
    orca.begin_turn(SESSION);
    work_becomes(&mut client, &counts(1, 0, 0)).await;
    orca.lose_history_at_rest_after(SESSION, 2);

    let reply = stop(&mut client).await;

    assert_eq!(reply["outcome"], "stopped", "{reply}");
    assert_eq!(reply.get("stopped_background"), None, "{reply}");
}

#[tokio::test]
async fn an_agent_in_a_terminal_shows_its_tool_and_no_background_work() {
    let orca = orca_with_a_chat().await;
    let pane = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
    let shown = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
    orca.open_agent_terminal(pane, "root-t", "codex", "");
    orca.name_conversation(pane);
    orca.change_row("root-t", json!({ "state": "working" }));
    orca.change_agent_status(pane, json!({ "toolName": "shell", "toolInput": "cargo test" }));
    let (_service, mut client) = app(&orca).await;

    let agent = pane_until(&mut client, shown, |agent| agent["activity"].is_object()).await;

    assert_eq!(agent["activity"], json!({ "tool": "shell", "detail": "cargo test" }));
    assert_eq!(agent.get("background_work"), None, "{agent}");
    orca.change_row("root-t", json!({ "state": "done" }));
    pane_until(&mut client, shown, |agent| agent["status"] == "done" && agent.get("activity").is_none()).await;
}
