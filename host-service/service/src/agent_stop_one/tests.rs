use serde_json::Value;

use super::*;
use crate::background_agents::Running;
use crate::{antigravity_subagents, codex_subagents};

const CASES: &str = include_str!("../../../../protocol/agent-stop-cases.json");

fn screen(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/agent-stop-screens/{name}.txt"));
    std::fs::read_to_string(path).unwrap_or_else(|failure| panic!("讀不到畫面檔 {name}: {failure}"))
}

/// 送出按鍵之後才換到下一個畫面;打字與按鍵都算。清單關掉之前不會自己變。
struct SteppingPane {
    screens: Vec<String>,
    shown: usize,
    sent: Vec<String>,
}

impl SteppingPane {
    fn step(&mut self, sent: String) -> bool {
        self.sent.push(sent);
        self.shown = (self.shown + 1).min(self.screens.len() - 1);
        true
    }
}

impl Pane for SteppingPane {
    async fn screen(&mut self) -> Option<String> {
        Some(self.screens[self.shown].clone())
    }

    async fn send_text(&mut self, text: &str) -> bool {
        self.step(format!("text:{text}"))
    }

    async fn send_keys(&mut self, keys: &[&str]) -> bool {
        self.step(format!("keys:{}", keys.join(",")))
    }

    async fn pause(&mut self) {}
}

#[tokio::test]
async fn shared_cases_stop_only_the_one_that_was_meant() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases: Vec<&Value> = file["cases"].as_array().unwrap().iter().filter(|case| case.get("stop_one").is_some()).collect();
    assert!(cases.len() >= 32, "共用案例太少:{}", cases.len());
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let mut failures = Vec::new();
    for case in cases {
        let mut pane = SteppingPane {
            screens: case["screens"].as_array().unwrap().iter().map(|name| screen(name.as_str().unwrap())).collect(),
            shown: 0,
            sent: Vec::new(),
        };
        let one = &case["stop_one"];
        let is_workflow = one["workflow"] == true;
        let agent = Running {
            id: one["id"].as_str().unwrap_or_default().to_owned(),
            name: text(&one["name"]),
            kind: one["kind"].as_str().map(str::to_owned),
            is_waiting: false,
            can_be_told_apart: true,
        };
        let seen = match case["agent"].as_str() {
            Some("codex") => codex_subagents::stop_one(&mut pane, &agent).await,
            Some("agy") => Seen::without_commands(antigravity_subagents::stop_one(&mut pane, &agent).await),
            _ if is_workflow => Seen::without_commands(stop_one(&mut pane, &Target::workflow(&agent.name)).await),
            _ => Seen::without_commands(stop_one(&mut pane, &agent.target().unwrap()).await),
        };
        let outcome = seen.outcome;
        let wanted: AgentStopOutcome = serde_json::from_value(case["expect"]["outcome"].clone()).unwrap();
        let sent: Vec<String> = case["sent"].as_array().unwrap().iter().map(text).collect();
        let expect = &case["expect"];
        let is_left = expect["is_left_on_agent"].as_bool().unwrap_or(false);
        if outcome != wanted || pane.sent != sent || seen.commands != expect["background_shells"].as_i64() || seen.is_left_on_agent != is_left {
            failures.push(format!("{}: 得到 {seen:?} 送出 {:?}", case["name"], pane.sent));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn target(name: &str) -> Target {
    Target::agent(name, "general-purpose")
}

#[tokio::test]
async fn a_conversation_that_mentions_the_interrupt_hint_does_not_hide_the_list() {
    for names in [
        &[
            "one-waiting",
            "one-typed",
            "one-list",
            "one-list-on-target",
            "one-detail",
            "one-list-after",
            "one-closed",
        ][..],
        &["one-waiting", "one-typed", "one-list-after", "one-closed"],
    ] {
        let mut pane = SteppingPane {
            screens: names
                .iter()
                .map(|name| format!("⏺ The footer says esc to interrupt.\n\n{}", screen(name)))
                .collect(),
            shown: 0,
            sent: Vec::new(),
        };
        let outcome = stop_one(&mut pane, &target("Review sign-in tests")).await;
        let expected = if names.contains(&"one-detail") {
            AgentStopOutcome::Stopped
        } else {
            AgentStopOutcome::Gone
        };
        assert_eq!(outcome, expected, "{:?}", pane.sent);
        assert_eq!(pane.sent.last().unwrap(), "keys:esc", "清單一定要關掉:{:?}", pane.sent);
    }
}

#[tokio::test]
async fn a_cut_title_is_not_proof_and_nothing_is_stopped() {
    let name = "Collect every place in the project that mentions the old name";
    let detail = screen("one-detail-long-name");
    assert!(detail.contains(name));
    let mut pane = SteppingPane {
        screens: vec![
            screen("one-closed"),
            screen("one-typed"),
            screen("one-list-later"),
            detail.replace(name, "Collect every place in the project that…"),
            screen("one-closed"),
        ],
        shown: 0,
        sent: Vec::new(),
    };

    let outcome = stop_one(&mut pane, &target(name)).await;

    assert_eq!(outcome, AgentStopOutcome::Unreadable);
    assert_eq!(pane.sent, ["text:/tasks", "keys:enter", "keys:enter", "keys:esc"]);
}

#[test]
fn a_cut_name_only_matches_what_it_starts() {
    assert!(is_shown_as("Collect every pla…", "Collect every place"));
    assert!(is_shown_as("Check  links", "Check links"));
    assert!(!is_shown_as("Check", "Check links"));
    assert!(!is_shown_as("…", "Check links"));
}
