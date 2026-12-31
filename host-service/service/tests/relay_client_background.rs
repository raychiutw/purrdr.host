//! 以 client 讀取子 Agent 的對話、workflow 的進度與工具輸出全文,並停止背景 Agent。對面是行程內真的主機服務,herdr 與畫面是假的。

use std::time::Duration;

use purrdr_relay_client::{
    Capability, ConversationChange, DelegatedState, DelegationKind, Error, Message, OutputId, Part, RunningOutput, RunningOutputUpdates, StopOneOutcome,
    StopOutcome, StopReport, WorkflowAgentState, WorkflowProgress, WorkflowUpdates, delegated,
};
use serde_json::{Value, json};

use crate::relay_client_operations::{Home, first_chat, herdr_for_stopping, host_with_conversation, ids, newer, open_first, panes, replaced, sent_keys, user};
use crate::support::relay_host::{RelayHost, Way, within};
use crate::support::{CODEX_ALPHA, append_line, codex_rollout, launch_codex_agents, quiet_window};

impl Home {
    fn session_file(&self, relative: &str, text: &str) {
        let path = self.transcript().with_extension("").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn line(id: &str, role: &str, content: Value) -> String {
    let line = json!({"type": role, "uuid": id, "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": role, "content": content}});
    format!("{line}\n")
}

fn asks(id: &str, call: &str, tool: &str, input: Value) -> String {
    line(id, "assistant", json!([{"type": "tool_use", "id": call, "name": tool, "input": input}]))
}

fn answers(id: &str, call: &str, text: &str) -> String {
    line(id, "user", json!([{"type": "tool_result", "tool_use_id": call, "content": text}]))
}

fn sidechain(line: &str) -> String {
    let mut line: Value = serde_json::from_str(line).unwrap();
    line["isSidechain"] = json!(true);
    format!("{line}\n")
}

async fn an_agent_working_for_another_is_listed_and_its_conversation_is_read_like_any_other(way: Way) {
    let home = Home::new();
    home.write(
        &(asks(
            "a1",
            "call-1",
            "Agent",
            json!({"description": "找檔案", "prompt": "找", "subagent_type": "Explore", "run_in_background": true}),
        ) + &answers(
            "u1",
            "call-1",
            "Async agent launched successfully.\nagentId: a1b2c3 (internal ID)\nThe agent is working in the background.",
        )),
    );
    let host = host_with_conversation(&home).await;
    let connection = host.connect_read_only(way).await;
    let parent = within(connection.chats()).await.unwrap().remove(0).conversation.unwrap();
    let (messages, _) = replaced(&mut connection.conversation(&parent)).await;

    let work = delegated(&messages);
    let [work] = &work[..] else { panic!("{work:?}") };
    assert_eq!(
        (work.call.as_str(), work.kind, work.title.as_deref()),
        ("call-1", DelegationKind::Agent, Some("找檔案"))
    );
    assert_eq!(
        (work.agent.as_deref(), work.in_background, work.state),
        (Some("Explore"), true, DelegatedState::Running)
    );

    let child = parent.of_agent_called_by(&work.call);
    let mut reading = connection.conversation(&child);
    assert_eq!(within(reading.next()).await, Some(Err(Error::ConversationUnavailable)), "還沒寫出來");
    home.session_file("subagents/agent-x1.jsonl", &sidechain(&user("s1", "找")));
    home.session_file("subagents/agent-x1.meta.json", &json!({"toolUseId": "call-1"}).to_string());
    assert_eq!(ids(&replaced(&mut reading).await.0), ["s1"]);
    let nested = sidechain(&asks("s2", "call-2", "Agent", json!({"description": "再找", "prompt": "找"})));
    home.session_file("subagents/agent-x1.jsonl", &(sidechain(&user("s1", "找")) + &nested));
    assert_eq!(ids(&newer(&mut reading).await), ["s2"]);

    home.session_file("subagents/agent-x2.jsonl", &sidechain(&user("n1", "再找")));
    home.session_file("subagents/agent-x2.meta.json", &json!({"toolUseId": "call-2"}).to_string());
    let mut reading = connection.conversation(&child.of_agent_called_by("call-2"));
    assert_eq!(ids(&replaced(&mut reading).await.0), ["n1"], "它交代的 Agent 也讀得到");
}

async fn next_progress(updates: &mut WorkflowUpdates) -> WorkflowProgress {
    within(updates.next()).await.expect("還連著").unwrap()
}

async fn a_workflow_is_followed_until_it_ends(way: Way) {
    let home = Home::new();
    home.write(
        &(asks("a1", "call-1", "Workflow", json!({"script": "export const meta = {name: 'audit'}"}))
            + &answers(
                "u1",
                "call-1",
                "Workflow launched in the background.\nRun ID: wf_a1-b2\nYou will be notified when it completes.",
            )),
    );
    let host = host_with_conversation(&home).await;
    let connection = host.connect_read_only(way).await;
    assert!(connection.supports(Capability::Workflows));
    let conversation = within(connection.chats()).await.unwrap().remove(0).conversation.unwrap();
    let (messages, _) = replaced(&mut connection.conversation(&conversation)).await;
    let run = delegated(&messages).remove(0).workflow.expect("主機說了是哪一次");

    let mut updates = connection.workflow(&conversation, &run);
    assert_eq!(within(updates.next()).await, Some(Err(Error::ConversationUnavailable)), "還沒有紀錄");
    let started = json!({"type": "started", "agentId": "a1", "label": "links", "phase": "Check"});
    home.session_file("subagents/workflows/wf_a1-b2/journal.jsonl", &format!("{started}\n"));
    let WorkflowProgress::Known(workflow) = next_progress(&mut updates).await else {
        panic!()
    };
    assert!(workflow.is_running);
    let agent = &workflow.phases[0].agents[0];
    assert_eq!(
        (workflow.phases[0].title.as_str(), agent.label.as_str(), agent.state),
        ("Check", "links", WorkflowAgentState::Running)
    );

    let _host = host.restart().await;
    home.session_file("workflows/wf_a1-b2.json", r#"{"status": "comp"#);
    assert_eq!(
        next_progress(&mut updates).await,
        WorkflowProgress::Raw(r#"{"status": "comp"#.to_owned()),
        "看不懂就不猜"
    );

    let ended = json!({"status": "completed", "workflowName": "audit", "durationMs": 1500});
    home.session_file("workflows/wf_a1-b2.json", &ended.to_string());
    let WorkflowProgress::Known(workflow) = next_progress(&mut updates).await else {
        panic!()
    };
    assert_eq!((workflow.name.as_deref(), workflow.is_running), (Some("audit"), false));
    assert_eq!(workflow.duration, Some(Duration::from_millis(1500)));
}

async fn one_workflow_tells_its_phase_and_is_stopped_while_the_others_go_on(way: Way) {
    let home = Home::new();
    let launch = |number: usize, name: &str| {
        let call = format!("call-{number}");
        let told = format!("Workflow launched in background. Task ID: w{number}\nRun ID: wf_{number}\n");
        let mut launched: Value = serde_json::from_str(&answers(&format!("u{number}"), &call, &told)).unwrap();
        launched["toolUseResult"] = json!({"status": "async_launched", "taskId": format!("w{number}"), "taskType": "local_workflow",
            "workflowName": name, "runId": format!("wf_{number}")});
        asks(&format!("a{number}"), &call, "Workflow", json!({"script": "x"})) + &format!("{launched}\n")
    };
    home.write(&(launch(1, "release-check") + &launch(2, "link-check")));
    for run in ["wf_1", "wf_2"] {
        let started = json!({"type": "started", "agentId": "a1", "label": "links", "phase": "Verify"});
        home.session_file(&format!("subagents/workflows/{run}/journal.jsonl"), &format!("{started}\n"));
    }
    let script = "export const meta = {name:'release-check',phases:[{title:'Collect'},{title:'Verify'},{title:'Report'}]}";
    home.session_file("workflows/scripts/release-check-wf_1.js", script);
    let screens = [
        "workflow-waiting",
        "workflow-typed",
        "workflow-list",
        "workflow-list-on-target",
        "workflow-detail",
        "workflow-stopped",
        "workflow-list-after",
        "workflow-closed",
    ];
    let host = host_with_agents(&home, "claude", &screens).await;
    let connection = host.connect(way).await;
    assert!(connection.supports(Capability::StopWorkflow));
    let chat = first_chat(&connection).await;
    let conversation = chat.conversation.clone().unwrap();
    let (messages, _) = replaced(&mut connection.conversation(&conversation)).await;
    let run = delegated(&messages).remove(0).workflow.expect("主機說了是哪一次");
    let mut updates = connection.workflow(&conversation, &run);
    let WorkflowProgress::Known(workflow) = next_progress(&mut updates).await else {
        panic!()
    };
    assert_eq!((workflow.current_phase, workflow.phase_count), (Some(2), Some(3)));
    assert!(workflow.can_stop);

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.stop_workflow(&chat, &run)).await, Err(Error::ReadOnly));
    assert_eq!(sent_keys(&host.herdr), Vec::<Value>::new());

    let ending = async {
        host.herdr.wait_until(|herdr| sent_keys(herdr).contains(&json!(["x"]))).await;
        home.append(&told_to_have_ended("w1", "killed"));
    };
    let (stopped, ()) = tokio::join!(within(connection.stop_workflow(&chat, &run)), ending);
    assert_eq!(stopped, Ok(StopOneOutcome::Stopped));
    let WorkflowProgress::Known(workflow) = next_progress(&mut updates).await else {
        panic!()
    };
    assert!(!workflow.can_stop, "紀錄還沒換成結束的樣子,也知道不能再停");
    assert_eq!(within(connection.stop_workflow(&chat, &run)).await, Ok(StopOneOutcome::Gone));
}

async fn next_output(updates: &mut RunningOutputUpdates) -> RunningOutput {
    within(updates.next()).await.expect("還連著").unwrap()
}

async fn a_running_command_is_watched_until_its_result_is_in(way: Way) {
    let home = Home::new();
    let running = |call: &str| {
        let mut line: Value = serde_json::from_str(&asks(&format!("a-{call}"), call, "Bash", json!({"command": "make"}))).unwrap();
        line["message"]["id"] = json!("m1");
        line["timestamp"] = json!("2020-01-01T00:00:00.000Z");
        format!("{line}\n")
    };
    home.write(&running("call-1"));
    let tasks = home.path().join("claude-tmp/-Users-demo-Projects-ledger/session-w1-p1/tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let output = tasks.join("b1.output");
    let host = host_with_conversation(&home).await;
    let connection = host.connect_read_only(way).await;
    assert!(connection.supports(Capability::RunningOutput));
    let conversation = within(connection.chats()).await.unwrap().remove(0).conversation.unwrap();

    let mut updates = connection.running_output(&conversation, "call-1");
    assert_eq!(next_output(&mut updates).await, RunningOutput::Unsupported, "還沒有輸出的檔案");
    std::fs::write(&output, "line 1\n").unwrap();
    let RunningOutput::Running(shown) = next_output(&mut updates).await else {
        panic!()
    };
    assert_eq!(
        (shown.text.as_str(), shown.is_partial, shown.lines, shown.total_bytes),
        ("line 1\n", false, Some(1), 7)
    );
    std::fs::write(&output, "line 1\nline 2\n").unwrap();
    let RunningOutput::Running(shown) = next_output(&mut updates).await else {
        panic!()
    };
    assert_eq!((shown.text.as_str(), shown.lines), ("line 1\nline 2\n", Some(2)));

    std::fs::remove_file(&output).unwrap();
    home.write(&(running("call-1") + &answers("u1", "call-1", "line 1\nline 2\nline 3")));
    assert_eq!(next_output(&mut updates).await, RunningOutput::Finished(None));
    let (messages, _) = replaced(&mut connection.conversation(&conversation)).await;
    let result = messages.iter().flat_map(|message| &message.parts).find_map(|part| match part {
        Part::ToolResult { text, .. } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(result, Some("line 1\nline 2\nline 3"), "完整結果在對話裡");
    assert!(
        tokio::time::timeout(quiet_window(Duration::from_secs(3)), updates.next()).await.is_err(),
        "結束之後沒有別的變化"
    );
}

fn excerpts(messages: &[Message]) -> Vec<OutputId> {
    let parts = messages.iter().flat_map(|message| &message.parts);
    parts
        .filter_map(|part| match part {
            Part::ToolResult { full, truncated, .. } => {
                assert_eq!(full.is_some(), *truncated);
                full.clone()
            }
            _ => None,
        })
        .collect()
}

async fn a_long_tool_output_is_read_a_page_at_a_time(way: Way) {
    let home = Home::new();
    let long: String = (0..30_000).map(|number| format!("第{number}行\n")).collect();
    home.write(&(answers("u1", "call-1", &long) + &answers("u2", "call-2", "短的")));
    let host = host_with_conversation(&home).await;
    let connection = host.connect_read_only(way).await;
    let conversation = within(connection.chats()).await.unwrap().remove(0).conversation.unwrap();
    let mut reading = open_first(&connection).await;
    let excerpts = excerpts(&replaced(&mut reading).await.0);
    let [output] = &excerpts[..] else { panic!("{excerpts:?}") };

    let (mut text, mut from, mut pages) = (String::new(), Some(0), 0);
    while let Some(offset) = from {
        let page = within(connection.tool_output(&conversation, output, offset)).await.unwrap();
        assert_eq!(page.total_bytes, long.len() as u64);
        assert!(page.text.len() <= 256 * 1024);
        text.push_str(&page.text);
        (from, pages) = (page.next, pages + 1);
    }
    assert!(pages > 1);
    assert!(text == long, "接起來就是全文");

    home.write(&user("u1", "這一行換掉了"));
    assert_eq!(within(connection.tool_output(&conversation, output, 0)).await, Err(Error::OutputGone));
    let change = within(reading.next()).await.unwrap().unwrap();
    assert!(matches!(change, ConversationChange::Replaced { .. }));
}

async fn background_agents_are_stopped_and_what_cannot_be_stopped_is_told(way: Way) {
    let report = |outcome, agents, commands| StopReport {
        outcome,
        background_agents: agents,
        background_commands: commands,
    };
    for (agent, screens, expected, presses) in [
        (
            "claude",
            &["background-waiting", "background-kill-hint", "background-stopped"][..],
            report(StopOutcome::Stopped, Some(0), Some(0)),
            2,
        ),
        ("claude", &["shell-only"], report(StopOutcome::NothingRunning, Some(0), Some(1)), 0),
        ("claude", &["background-waiting"], report(StopOutcome::NotStopped, Some(1), Some(0)), 1),
        ("agy", &["main-running"], report(StopOutcome::Unsupported, None, None), 0),
    ] {
        let herdr = herdr_for_stopping(agent, screens).await;
        if screens == ["shell-only"] {
            herdr.set_reply("session.snapshot", panes(&[("w1:p1", "idle")]));
        }
        let host = RelayHost::start(herdr).await;
        let connection = host.connect(way).await;
        let chat = first_chat(&connection).await;
        assert_eq!(within(connection.stop_background(&chat)).await, Ok(expected), "{agent} {screens:?}");
        assert_eq!(sent_keys(&host.herdr), vec![json!(["ctrl+x", "ctrl+k"]); presses]);

        let watcher = host.connect_read_only(way).await;
        assert_eq!(within(watcher.stop_background(&chat)).await, Err(Error::ReadOnly));
        assert_eq!(sent_keys(&host.herdr).len(), presses);
    }
}

async fn stopping_the_background_with_an_unknown_outcome_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &["background-waiting"]).await).await;
    let connection = std::sync::Arc::new(host.connect(way).await);
    let chat = first_chat(&connection).await;
    let _gate = host.herdr.hold_next("pane.send_keys");
    let stopping = tokio::spawn({
        let connection = connection.clone();
        async move { connection.stop_background(&chat).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_keys") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(stopping).await.unwrap(), Err(Error::OutcomeUnknown));
    within(connection.chats()).await.unwrap();
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

/// 三個背景 Agent 還在跑,其中兩個同名。
fn launch_agents(home: &Home) {
    let mut lines = String::new();
    for (index, (id, name)) in [("a15a7", "Review sign-in tests"), ("a1", "Check links"), ("a2", "Check links")]
        .into_iter()
        .enumerate()
    {
        let call = format!("call-{index}");
        lines += &asks(
            &format!("a{index}"),
            &call,
            "Agent",
            json!({"description": name, "prompt": "p", "run_in_background": true}),
        );
        let told = format!("Async agent launched successfully.\nagentId: {id} (internal ID)");
        let mut launched: Value = serde_json::from_str(&answers(&format!("u{index}"), &call, &told)).unwrap();
        launched["toolUseResult"] = json!({"status": "async_launched", "agentId": id, "description": name});
        lines += &format!("{launched}\n");
        let meta = json!({"agentType": "general-purpose", "description": name});
        home.session_file(&format!("subagents/agent-{id}.meta.json"), &meta.to_string());
    }
    home.write(&lines);
}

fn told_to_have_ended(id: &str, status: &str) -> String {
    let told = format!("<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n</task-notification>");
    format!("{}\n", json!({"type": "queue-operation", "operation": "enqueue", "content": told}))
}

async fn host_with_agents(home: &Home, agent: &str, screens: &[&str]) -> RelayHost {
    let herdr = herdr_for_stopping(agent, screens).await;
    herdr.set_reply("pane.send_text", json!({"id": "", "result": {"type": "ok"}}));
    RelayHost::start_with(herdr, home.configure()).await
}

async fn one_background_agent_is_stopped_and_the_others_go_on(way: Way) {
    let home = Home::new();
    launch_agents(&home);
    let screens = [
        "one-waiting",
        "one-typed",
        "one-list",
        "one-list-on-target",
        "one-detail",
        "one-list-after",
        "one-closed",
    ];
    let host = host_with_agents(&home, "claude", &screens).await;
    let connection = host.connect(way).await;
    assert!(connection.supports(Capability::StopOne));
    let chat = first_chat(&connection).await;

    let found = within(connection.background_agents(&chat)).await.unwrap().unwrap();

    let shown: Vec<_> = found
        .iter()
        .map(|agent| (agent.name.as_str(), agent.kind.as_deref(), agent.task.is_some()))
        .collect();
    let kind = Some("general-purpose");
    assert_eq!(
        shown,
        [("Review sign-in tests", kind, true), ("Check links", kind, false), ("Check links", kind, false)]
    );
    let task = found[0].task.clone().unwrap();
    let (messages, _) = replaced(&mut open_first(&connection).await).await;
    assert_eq!(delegated(&messages)[0].task, Some(task.clone()), "和對話裡交代它的是同一個");

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.background_agents(&chat)).await, Ok(Some(found)));
    assert_eq!(within(watcher.stop_one(&chat, &task)).await, Err(Error::ReadOnly));
    assert_eq!(sent_keys(&host.herdr), Vec::<Value>::new());

    let ending = async {
        host.herdr.wait_until(|herdr| sent_keys(herdr).contains(&json!(["x"]))).await;
        home.append(&told_to_have_ended("a15a7", "killed"));
    };
    let (stopped, ()) = tokio::join!(within(connection.stop_one(&chat, &task)), ending);
    assert_eq!(stopped, Ok(StopOneOutcome::Stopped));
    let pressed = sent_keys(&host.herdr);
    assert_eq!(pressed.iter().filter(|keys| **keys == json!(["x"])).count(), 1);
    assert_eq!(pressed.last(), Some(&json!(["esc"])));
}

async fn what_a_stopped_codex_agent_left_running_is_told(way: Way) {
    let home = Home::new();
    launch_codex_agents(home.path(), "session-w1-p1", "0.173.0");
    let screens = [
        "codex-waiting",
        "codex-typed",
        "codex-menu",
        "codex-menu-on-target",
        "codex-agent",
        "codex-agent-stopped",
        "codex-agent-typed",
        "codex-menu-after",
        "codex-menu-on-main",
        "codex-back",
    ];
    let host = host_with_agents(&home, "codex", &screens).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;
    let found = within(connection.background_agents(&chat)).await.unwrap().unwrap();
    let names: Vec<_> = found.iter().map(|agent| agent.name.as_str()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    let task = found[0].task.clone().unwrap();

    let ending = async {
        host.herdr.wait_until(|herdr| sent_keys(herdr).contains(&json!(["esc"]))).await;
        let aborted = json!({"type": "event_msg", "payload": {"type": "turn_aborted", "reason": "interrupted"}});
        append_line(&codex_rollout(home.path(), CODEX_ALPHA), &aborted);
    };
    let (stopped, ()) = tokio::join!(within(connection.stop_one(&chat, &task)), ending);

    assert_eq!(stopped, Ok(StopOneOutcome::StoppedLeavingCommands(Some(1))));
}

async fn why_one_background_agent_was_not_stopped_can_be_told_apart(way: Way) {
    let home = Home::new();
    launch_agents(&home);
    for (agent, screen, expected) in [
        ("claude", "one-typed", StopOneOutcome::HasDraft),
        ("claude", "model-panel", StopOneOutcome::NotStopped),
        ("grok", "one-waiting", StopOneOutcome::Unsupported),
    ] {
        let host = host_with_agents(&home, "claude", &[screen]).await;
        let connection = host.connect(way).await;
        let chat = first_chat(&connection).await;
        let task = within(connection.background_agents(&chat)).await.unwrap().unwrap()[0].task.clone().unwrap();
        if agent != "claude" {
            host.herdr.set_reply("session.snapshot", {
                let mut snapshot = panes(&[("w1:p1", "working")]);
                snapshot["result"]["snapshot"]["agents"][0]["agent"] = json!(agent);
                snapshot
            });
            assert_eq!(within(connection.background_agents(&chat)).await, Ok(None));
        }
        assert_eq!(within(connection.stop_one(&chat, &task)).await, Ok(expected), "{agent} {screen}");
        assert_eq!((host.herdr.count("pane.send_text"), sent_keys(&host.herdr)), (0, Vec::new()));
    }

    let host = host_with_agents(&home, "claude", &["one-waiting"]).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;
    let task = within(connection.background_agents(&chat)).await.unwrap().unwrap()[0].task.clone().unwrap();
    home.write(&user("u9", "重新開始"));
    assert_eq!(within(connection.stop_one(&chat, &task)).await, Ok(StopOneOutcome::Gone));
    assert_eq!(host.herdr.count("pane.send_text"), 0);
}

async fn stopping_one_with_an_unknown_outcome_is_not_repeated(way: Way) {
    let home = Home::new();
    launch_agents(&home);
    let host = host_with_agents(&home, "claude", &["one-waiting"]).await;
    let connection = std::sync::Arc::new(host.connect(way).await);
    let chat = first_chat(&connection).await;
    let task = within(connection.background_agents(&chat)).await.unwrap().unwrap()[0].task.clone().unwrap();
    let _gate = host.herdr.hold_next("pane.send_text");
    let stopping = tokio::spawn({
        let connection = connection.clone();
        async move { connection.stop_one(&chat, &task).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_text") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(stopping).await.unwrap(), Err(Error::OutcomeUnknown));
    within(connection.chats()).await.unwrap();
    assert_eq!(host.herdr.count("pane.send_text"), 1);
}

crate::each_way! {
    one_background_agent_is_stopped_and_the_others_go_on
    what_a_stopped_codex_agent_left_running_is_told
    why_one_background_agent_was_not_stopped_can_be_told_apart
    stopping_one_with_an_unknown_outcome_is_not_repeated
    an_agent_working_for_another_is_listed_and_its_conversation_is_read_like_any_other
    a_workflow_is_followed_until_it_ends
    one_workflow_tells_its_phase_and_is_stopped_while_the_others_go_on
    a_long_tool_output_is_read_a_page_at_a_time
    a_running_command_is_watched_until_its_result_is_in
    background_agents_are_stopped_and_what_cannot_be_stopped_is_told
    stopping_the_background_with_an_unknown_outcome_is_not_repeated
}
