//! 工具顯示名稱的共用案例(raychiutw/purrdr.host#349、purrdr.ios spec #1401):與 app 共用
//! `protocol/tool-display-name-cases.json`,工具名稱經主機排出的 `displayName` 必須與期望值完全相同。
//! 期望值是人工依 app 的 `Conversation.displayName(ofTool:)` 寫成的,**不由實作產生**。

use purrdr_host_service::tool_display::display_name;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/tool-display-name-cases.json");

#[test]
fn every_shared_case_yields_the_expected_display_name() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 10, "案例數量變了:新增或刪除案例要同步這個數字");
    let mut failures = Vec::new();
    for case in cases {
        let actual = display_name(case["tool"].as_str().unwrap());
        if case["expected"] != actual {
            failures.push(format!("{}\n  實際 {actual:?}\n  期望 {}", case["name"], case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn every_case_has_a_basis() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    assert!(
        file["cases"]
            .as_array()
            .unwrap()
            .iter()
            .all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty()))
    );
}
