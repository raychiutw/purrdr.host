//! 從對話的訊息整理出交代給別的 Agent 與 workflow 的工作。只看得到手上這些訊息裡的;哪些還在跑由主機說的是 [`Connection::background_agents`](crate::Connection::background_agents)。

use crate::message::{DelegationKind, DelegationResult, Message, Part, TaskId, WorkflowId};

/// 對話裡交代出去的一件工作。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Delegated {
    /// 那次呼叫;給 [`ConversationId::of_agent_called_by`](crate::ConversationId::of_agent_called_by) 讀 Agent 自己的對話。
    pub call: String,
    pub kind: DelegationKind,
    pub title: Option<String>,
    /// Agent 的類型。
    pub agent: Option<String>,
    pub model: Option<String>,
    /// 交代之後不等它做完。
    pub in_background: bool,
    pub state: DelegatedState,
    /// 啟動了的 workflow;給 [`Connection::workflow`](crate::Connection::workflow) 讀進度。
    pub workflow: Option<WorkflowId>,
    /// 被交代的 Agent;給 [`Connection::stop_one`](crate::Connection::stop_one) 只停這一個,能不能停看 [`Connection::background_agents`](crate::Connection::background_agents)。
    pub task: Option<TaskId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DelegatedState {
    /// 對話裡還沒有說它結束;Agent 程式關掉時不會有紀錄,那時也停在這裡。
    Running,
    Completed,
    /// 失敗或被停掉。
    Failed,
    /// 看不出來。
    Unknown,
}

/// 照交代的順序。`messages` 由舊到新。
pub fn delegated<'a>(messages: impl IntoIterator<Item = &'a Message>) -> Vec<Delegated> {
    let mut all: Vec<Delegated> = Vec::new();
    for part in messages.into_iter().flat_map(|message| &message.parts) {
        match part {
            Part::Delegation {
                call: Some(call),
                kind,
                title,
                agent,
                model,
                background,
                ..
            } if all.iter().all(|known| known.call != *call) => all.push(Delegated {
                call: call.clone(),
                kind: *kind,
                title: title.clone(),
                agent: agent.clone(),
                model: model.clone(),
                in_background: *background,
                state: DelegatedState::Running,
                workflow: None,
                task: None,
            }),
            Part::ToolResult {
                failed: false,
                delegation: Some(DelegationResult::Resumed { task: Some(task) }),
                ..
            } => {
                if let Some(work) = all.iter_mut().find(|work| work.task.as_ref() == Some(task)) {
                    (work.in_background, work.state) = (true, DelegatedState::Running);
                }
            }
            Part::ToolResult {
                call: Some(call),
                failed,
                delegation,
                ..
            } => {
                if let Some(work) = all.iter_mut().find(|work| work.call == *call) {
                    work.answered(*failed, delegation.as_ref());
                }
            }
            Part::TaskEnded { call, task, completed, .. } => {
                let is_it = |work: &&mut Delegated| call.as_ref() == Some(&work.call) || (task.is_some() && *task == work.task);
                if let Some(work) = all.iter_mut().find(is_it) {
                    work.state = if *completed { DelegatedState::Completed } else { DelegatedState::Failed };
                }
            }
            _ => {}
        }
    }
    all
}

impl Delegated {
    fn answered(&mut self, failed: bool, result: Option<&DelegationResult>) {
        match result {
            _ if failed => self.state = DelegatedState::Failed,
            Some(DelegationResult::Started { task }) => {
                self.in_background = true;
                self.task.clone_from(task);
            }
            Some(DelegationResult::WorkflowStarted(run)) => {
                self.in_background = true;
                self.workflow = Some(run.clone());
            }
            Some(DelegationResult::Completed { task, .. }) => {
                self.state = DelegatedState::Completed;
                self.task.clone_from(task);
            }
            Some(DelegationResult::Resumed { .. } | DelegationResult::Unrecognized) => self.state = DelegatedState::Unknown,
            None if !self.in_background => self.state = DelegatedState::Completed,
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::message::messages;

    fn states(parts: serde_json::Value) -> Vec<(String, bool, DelegatedState)> {
        let texts: Vec<String> = parts
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(index, part)| json!({"id": format!("m{index}"), "role": "assistant", "parts": [part]}).to_string())
            .collect();
        let work = delegated(&messages(&texts, false));
        work.into_iter().map(|work| (work.call, work.in_background, work.state)).collect()
    }

    #[test]
    fn work_runs_until_the_conversation_says_how_it_ended() {
        let call = |id: &str, background: bool| json!({"type": "delegation", "kind": "subagent", "callId": id, "isBackground": background});
        let result = |id: &str, failed: bool, outcome: &str| {
            json!({"type": "toolResult", "callId": id, "text": "", "isError": failed,
            "delegation": {"outcome": outcome}})
        };
        let ended = |id: &str, status: &str| json!({"type": "taskNotification", "callId": id, "status": status});

        let work = states(json!([
            call("waiting", false),
            call("background", true),
            call("turned-background", false),
            result("turned-background", false, "async_launched"),
            call("done", true),
            result("done", false, "async_launched"),
            ended("done", "completed"),
            call("killed", true),
            ended("killed", "killed"),
            call("refused", true),
            result("refused", true, "unknown"),
            call("unclear", true),
            result("unclear", false, "unknown"),
            call("answered", false),
            result("answered", false, "completed"),
            {"type": "toolResult", "callId": "another tool", "text": "", "isError": false},
        ]));

        use DelegatedState::{Completed, Failed, Running, Unknown};
        let expected = [
            ("waiting", false, Running),
            ("background", true, Running),
            ("turned-background", true, Running),
            ("done", true, Completed),
            ("killed", true, Failed),
            ("refused", true, Failed),
            ("unclear", true, Unknown),
            ("answered", false, Completed),
        ];
        assert_eq!(work, expected.map(|(call, background, state)| (call.to_owned(), background, state)));
    }

    #[test]
    fn an_agent_told_to_go_on_is_running_again_until_it_ends_again() {
        let call = json!({"type": "delegation", "kind": "subagent", "callId": "c1", "isBackground": true});
        let result =
            |call: &str, delegation: serde_json::Value| json!({"type": "toolResult", "callId": call, "text": "", "isError": false, "delegation": delegation});
        let started = result("c1", json!({"outcome": "async_launched", "agentId": "a1"}));
        let ended = json!({"type": "taskNotification", "callId": "c1", "taskId": "a1", "status": "completed"});
        let resumed = result("c2", json!({"outcome": "resumed", "resumedAgentId": "a1"}));
        let another = result("c3", json!({"outcome": "resumed", "resumedAgentId": "a2"}));
        let failed = json!({"type": "taskNotification", "taskId": "a1", "status": "failed"});

        let state = |parts: &[&serde_json::Value]| states(json!(parts)).remove(0).2;
        assert_eq!(state(&[&call, &started, &ended, &another]), DelegatedState::Completed);
        assert_eq!(state(&[&call, &started, &ended, &resumed]), DelegatedState::Running);
        assert_eq!(state(&[&call, &started, &ended, &resumed, &failed]), DelegatedState::Failed);

        let answered = result("c1", json!({"outcome": "completed", "agentId": "a1"}));
        assert_eq!(state(&[&call, &answered, &resumed]), DelegatedState::Running);
    }

    #[test]
    fn a_host_that_does_not_explain_results_still_tells_waiting_from_background() {
        let work = states(json!([
            {"type": "delegation", "kind": "subagent", "callId": "a", "isBackground": false},
            {"type": "toolResult", "callId": "a", "text": "ok", "isError": false},
            {"type": "delegation", "kind": "subagent", "callId": "b", "isBackground": true},
            {"type": "toolResult", "callId": "b", "text": "started", "isError": false},
        ]));
        assert_eq!(
            work,
            [
                ("a".to_owned(), false, DelegatedState::Completed),
                ("b".to_owned(), true, DelegatedState::Running)
            ]
        );
    }
}
