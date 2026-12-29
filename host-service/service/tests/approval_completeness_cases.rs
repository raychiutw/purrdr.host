//! 核准內容完整程度與畫面欄位的共用案例(raychiutw/purrdr.host#520):與 app 共用
//! `protocol/approval-completeness-cases.json`,各種來源經主機整理後的 `completeness` 與 `screen_details`
//! 必須與期望值完全相同。期望值人工寫成,**不由實作產生**。

use purrdr_host_service::approval_completeness::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/approval-completeness-cases.json");

fn cases() -> Vec<Value> {
    let file: Value = serde_json::from_str(CASES).unwrap();
    file["cases"].as_array().unwrap().clone()
}

#[test]
fn every_shared_case_yields_the_expected_completeness() {
    let cases = cases();
    assert_eq!(cases.len(), 59, "案例數量變了:新增或刪除案例要同步這個數字");
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let actual = describe(case);
            (actual != case["expected"]).then(|| format!("{}\n  實際 {actual}\n  期望 {}", case["name"], case["expected"]))
        })
        .collect();
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_every_completeness_and_source_with_a_basis_each() {
    let cases = cases();
    for completeness in ["complete", "truncated", "offscreen", "missing"] {
        assert!(
            cases.iter().any(|case| case["expected"]["completeness"] == completeness),
            "沒有 {completeness} 案例"
        );
    }
    for source in ["screen", "claude_hook", "antigravity_hook", "codex", "agent_source"] {
        assert!(cases.iter().any(|case| case["source"] == source), "沒有 {source} 案例");
    }
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}
