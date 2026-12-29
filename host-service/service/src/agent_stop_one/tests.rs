use serde_json::Value;

use super::*;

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
    assert!(cases.len() >= 13, "共用案例太少:{}", cases.len());
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let mut failures = Vec::new();
    for case in cases {
        let mut pane = SteppingPane {
            screens: case["screens"].as_array().unwrap().iter().map(|name| screen(name.as_str().unwrap())).collect(),
            shown: 0,
            sent: Vec::new(),
        };
        let target = Target {
            name: text(&case["stop_one"]["name"]),
            kind: text(&case["stop_one"]["kind"]),
        };
        let outcome = stop_one(&mut pane, &target).await;
        let wanted: AgentStopOutcome = serde_json::from_value(case["expect"]["outcome"].clone()).unwrap();
        let sent: Vec<String> = case["sent"].as_array().unwrap().iter().map(text).collect();
        if outcome != wanted || pane.sent != sent {
            failures.push(format!("{}: 得到 {outcome:?} 送出 {:?}", case["name"], pane.sent));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_cut_name_only_matches_what_it_starts() {
    assert!(is_shown_as("Collect every pla…", "Collect every place"));
    assert!(is_shown_as("Check  links", "Check links"));
    assert!(!is_shown_as("Check", "Check links"));
    assert!(!is_shown_as("…", "Check links"));
}
