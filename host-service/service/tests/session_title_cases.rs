//! session 標題的共用案例(raychiutw/purrdr.host#349、purrdr.ios spec #1401):與 app 共用
//! `protocol/session-title-cases.json`,同一個終端機標題經主機判讀後的 `title_is_default` 與 `session_title`
//! 必須與期望值完全相同(Claude 與其他種類取整個標題、Codex 去掉結尾「 | 資料夾」、預設標題、resume 指令、session id 片段)。
//!
//! 期望值是人工依 app 的 `SessionDialect.title` 規則與 `SessionDialectTests` 寫成的,**不由實作產生**
//! (沒有重新產生的測試);規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::agent_kind::AgentKind;
use purrdr_host_service::session_title::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/session-title-cases.json");

#[test]
fn every_shared_case_yields_the_expected_title() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 47, "案例數量變了:新增或刪除案例要同步這個數字");
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let agent = case["agent"].as_str().and_then(AgentKind::from_herdr);
        let actual = describe(agent, case["herdr_session_title"].as_str(), case["title"].as_str().unwrap());
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_both_rules_and_both_outcomes_with_a_basis_each() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for agent in ["claude", "codex"] {
        for default in [true, false] {
            assert!(
                cases
                    .iter()
                    .any(|case| case["agent"] == agent && case["expected"]["title_is_default"] == default),
                "{agent} 沒有 title_is_default={default} 的案例"
            );
        }
    }
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}

#[test]
fn a_session_title_exists_exactly_when_the_title_is_not_default() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    for case in file["cases"].as_array().unwrap() {
        let expected = &case["expected"];
        assert_eq!(
            expected["title_is_default"] == false,
            !expected["session_title"].is_null(),
            "{}: session_title 與 title_is_default 要一致",
            case["name"]
        );
    }
}
