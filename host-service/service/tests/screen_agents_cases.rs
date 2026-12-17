//! 背景 agents 窗格與狀態列警告的共用案例(raychiutw/purrdr.host#348、purrdr.ios spec #1401):與 app 共用
//! `protocol/screen-agents-status-cases.json`,同一個畫面經主機判讀後的結果必須與期望值完全相同
//! (新舊 Agent 輸出格式、特殊字元、CRLF、看不懂的 unknown、Agent 沒有的 unsupported)。
//!
//! 期望值是人工依 app 的 `AgentsPaneTests`／`TerminalStatusBarTests` 與真實錄製的畫面寫成的,**不由實作產生**
//! (沒有重新產生的測試);判讀規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::agent_kind::AgentKind;
use purrdr_host_service::protocol::ScreenStateItem;
use purrdr_host_service::screen_preview::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/screen-agents-status-cases.json");

fn item_of(name: &str, kind: &str) -> ScreenStateItem {
    match kind {
        "agents_pane" => ScreenStateItem::AgentsPane,
        "status_bar" => ScreenStateItem::StatusBar,
        other => panic!("{name}: 不認得的 kind {other}"),
    }
}

#[test]
fn every_shared_case_yields_the_expected_reading() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 40, "案例太少:{}", cases.len());
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let item = item_of(name, case["kind"].as_str().unwrap());
        let agent = case["agent"].as_str().and_then(AgentKind::from_herdr);
        let actual = describe(item, agent, case["screen"].as_str().unwrap(), None);
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_every_state_for_both_kinds() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for kind in ["agents_pane", "status_bar"] {
        for state in ["found", "none", "unknown", "unsupported"] {
            assert!(
                cases.iter().any(|case| case["kind"] == kind && case["expected"]["state"] == state),
                "{kind} 沒有 {state} 案例"
            );
        }
    }
    assert!(
        cases
            .iter()
            .any(|case| case["kind"] == "status_bar" && case["expected"]["warning"]["kind"] == "limit"),
        "沒有 limit 警告案例"
    );
    assert!(
        cases
            .iter()
            .any(|case| case["kind"] == "status_bar" && case["expected"]["warning"]["kind"] == "warning"),
        "沒有 warning 警告案例"
    );
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}
