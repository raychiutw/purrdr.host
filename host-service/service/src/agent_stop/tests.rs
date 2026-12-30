use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use super::*;

const CASES: &str = include_str!("../../../../protocol/agent-stop-cases.json");

fn screen(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/agent-stop-screens/{name}.txt"));
    fs::read_to_string(path).unwrap_or_else(|failure| panic!("讀不到畫面檔 {name}: {failure}"))
}

/// 按順序回畫面(讀完重複最後一個)、記下送出的鍵的模擬 Pane。
struct ScriptedPane {
    screens: Vec<Option<String>>,
    reads: usize,
    sent: Vec<String>,
}

impl Pane for ScriptedPane {
    async fn screen(&mut self) -> Option<String> {
        let index = self.reads.min(self.screens.len().checked_sub(1)?);
        self.reads += 1;
        self.screens[index].clone()
    }

    async fn send_text(&mut self, text: &str) -> bool {
        self.sent.push(format!("text:{text}"));
        true
    }

    async fn send_keys(&mut self, keys: &[&str]) -> bool {
        self.sent.push(format!("keys:{}", keys.join(",")));
        true
    }

    async fn pause(&mut self) {}
}

/// 案例檔裡手寫的 wire 值解成 codegen 的列舉。
fn wire<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

#[tokio::test]
async fn shared_cases_stop_as_expected() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 20, "共用案例太少:{}", cases.len());
    let mut failures = Vec::new();
    for case in cases.iter().filter(|case| case.get("stop_one").is_none()) {
        let name = case["name"].as_str().unwrap();
        let mut pane = ScriptedPane {
            screens: case["screens"].as_array().unwrap().iter().map(|spec| spec.as_str().map(screen)).collect(),
            reads: 0,
            sent: Vec::new(),
        };
        let agent = AgentKind::from_herdr(case["agent"].as_str().unwrap()).unwrap();
        let report = stop(&mut pane, agent, wire(&case["status"]), wire(&case["target"])).await;
        let expect = &case["expect"];
        let wanted = Report {
            outcome: wire(&expect["outcome"]),
            background_agents: expect.get("background_agents").and_then(Value::as_i64),
            background_shells: expect.get("background_shells").and_then(Value::as_i64),
            ..Report::without_counts(wire(&expect["outcome"]))
        };
        let sent: Vec<&str> = case["sent"].as_array().unwrap().iter().map(|sent| sent.as_str().unwrap()).collect();
        if report != wanted || pane.sent != sent {
            failures.push(format!("{name}: 得到 {report:?} 送出 {:?}", pane.sent));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_draft_over_several_lines_is_still_the_composer() {
    let drafted = screen("main-running").replacen("\n❯", "\n❯ 第一行\n  第二行", 1);
    assert!(activity(&drafted).expect("認得輸入框").main_running);
}

#[test]
fn the_composer_rule_may_carry_a_title() {
    let titled = screen("background-waiting").replacen(&"─".repeat(20), &format!("{} ultracode ─", "─".repeat(20)), 1);
    assert_eq!(activity(&titled).expect("認得輸入框").agents, 1);
}

/// 窄畫面的頁尾會截掉 `esc to interrupt`,輸入框上方的 spinner 行仍看得出主回合在跑。
#[test]
fn a_spinner_above_the_composer_means_the_turn_is_running_even_when_the_footer_is_cut() {
    let cut = screen("main-running").replace(" · esc to interrupt", "");
    assert!(cut.contains("Pondering…") && !cut.contains("esc to interrupt"));
    assert!(activity(&cut).expect("認得輸入框").main_running);
}

/// bash 模式的輸入框裡按 Esc 只會離開 bash 模式,頁尾也看不到背景 shell:停止一律回讀不懂,不送任何鍵。
#[tokio::test]
async fn shell_mode_composer_is_left_alone() {
    let rule = "─".repeat(40);
    let screen = format!("✻ Pondering… (esc to interrupt)\n\n{rule} 假的 匯出 #12 ─\n!\u{a0}ls\n{rule}\n  ! for shell mode\n");
    let mut pane = ScriptedPane {
        screens: vec![Some(screen)],
        reads: 0,
        sent: Vec::new(),
    };

    let report = stop(&mut pane, AgentKind::Claude, AgentStatus::Working, AgentStopTarget::Turn).await;

    assert_eq!(report, Report::without_counts(AgentStopOutcome::Unreadable));
    assert!(pane.sent.is_empty());
}
