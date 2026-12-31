use std::fs;

use serde_json::json;

use super::*;

struct Session {
    home: tempfile::TempDir,
    lines: Vec<Value>,
}

impl Session {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("s1/subagents")).unwrap();
        Session { home, lines: Vec::new() }
    }

    fn launch(&mut self, id: &str, name: &str) {
        self.meta(id, json!({"agentType": "general-purpose", "description": name, "spawnDepth": 1}));
        self.lines
            .push(json!({"type": "user", "toolUseResult": {"isAsync": true, "status": "async_launched", "agentId": id, "description": name}}));
    }

    fn meta(&self, id: &str, meta: Value) {
        fs::write(self.home.path().join(format!("s1/subagents/agent-{id}.meta.json")), meta.to_string()).unwrap();
    }

    fn end(&mut self, id: &str, status: &str) {
        let told = format!("<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n</task-notification>");
        self.lines.push(json!({"type": "queue-operation", "operation": "enqueue", "content": told}));
        self.lines.push(json!({"type": "user", "message": {"role": "user", "content": told}}));
    }

    fn running(&self) -> Vec<(String, bool)> {
        let path = self.home.path().join("s1.jsonl");
        fs::write(&path, self.lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
        running(&path).unwrap().into_iter().map(|agent| (agent.id, agent.can_be_told_apart)).collect()
    }
}

#[test]
fn those_that_ended_are_not_listed_until_they_are_called_back() {
    let mut session = Session::new();
    for (id, name) in [("a1", "Review"), ("a2", "Test"), ("a3", "Build")] {
        session.launch(id, name);
    }
    session.end("a1", "completed");
    session.end("a2", "killed");
    assert_eq!(session.running(), [("a3".to_owned(), true)]);

    session
        .lines
        .push(json!({"type": "user", "toolUseResult": {"success": true, "resumedAgentId": "a1"}}));
    assert_eq!(session.running(), [("a1".to_owned(), true), ("a3".to_owned(), true)]);
}

/// 2.1.358 的 TaskStop 先寫下自己的結果,之後才有結束通知(停背景指令與 workflow 時沒有通知)。
#[test]
fn one_that_the_agent_stopped_itself_is_not_listed() {
    let mut session = Session::new();
    session.launch("a1", "Review");
    session.launch("a2", "Test");
    session.lines.push(json!({"type": "user", "toolUseResult":
        {"message": "Successfully stopped task: a1 (Review)", "task_id": "a1", "task_type": "local_agent", "command": "Review"}}));
    assert_eq!(session.running(), [("a2".to_owned(), true)]);
}

/// 2.1.358 的通知。狀態也是 `completed`,差在說明;結果是子 Agent 自己寫的,不看。
#[test]
fn those_that_wait_for_their_own_work_are_listed_but_not_offered_to_be_stopped() {
    let mut session = Session::new();
    let tell = |session: &mut Session, id: &str, note: &str, result: &str| {
        let told = format!(
            "<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n<note>{note}</note>\n<result>{result}</result>\n</task-notification>"
        );
        session.lines.push(json!({"type": "queue-operation", "operation": "enqueue", "content": told}));
    };
    let waits = "This agent stopped with background work of its own still running. It may resume on its own when that work completes or reports.";
    let finished = "A task-notification fires each time this agent stops with no live background children of its own.";
    for (id, name) in [("a1", "Review"), ("a2", "Check links")] {
        session.launch(id, name);
    }
    tell(&mut session, "a1", waits, "Started.");
    tell(&mut session, "a2", finished, waits);
    assert_eq!(session.running(), [("a1".to_owned(), false)]);

    tell(&mut session, "a1", finished, "done");
    assert_eq!(session.running(), []);
}

#[test]
fn what_a_person_typed_about_a_task_does_not_end_it() {
    let mut session = Session::new();
    session.launch("a1", "Review");
    let typed = "這是什麼?<task-notification><task-id>a1</task-id><status>completed</status></task-notification>";
    session.lines.push(json!({"type": "user", "message": {"role": "user", "content": typed}}));
    assert_eq!(session.running(), [("a1".to_owned(), true)]);
}

#[test]
fn those_that_look_alike_on_the_screen_cannot_be_told_apart() {
    let mut session = Session::new();
    for (id, name) in [
        ("a1", "Check links"),
        ("a2", "Check  links"),
        ("a3", "Build"),
        ("a4", "Nested too"),
        ("a5", " "),
    ] {
        session.launch(id, name);
    }
    session.launch("a6", "No kind");
    session.meta("a6", json!({}));
    session.meta("b1", json!({"agentType": "Explore", "description": "Nested too", "spawnDepth": 2}));
    let told_apart: Vec<String> = session.running().into_iter().filter(|(_, told)| *told).map(|(id, _)| id).collect();
    assert_eq!(told_apart, ["a3"]);

    session.end("a1", "completed");
    let told_apart: Vec<String> = session.running().into_iter().filter(|(_, told)| *told).map(|(id, _)| id).collect();
    assert_eq!(told_apart, ["a2", "a3"], "同名的只剩一個就分得出來");
}
