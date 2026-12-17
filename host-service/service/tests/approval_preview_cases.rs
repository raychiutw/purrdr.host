//! 核准預覽的共用案例(raychiutw/purrdr.host#349、purrdr.ios spec #1401):與 app 共用
//! `protocol/approval-preview-cases.json`,同一個工具輸入經主機排版後的 `preview` 必須與期望值完全相同
//! (指令、路徑、網址、套用修改的檔案清單、互相矛盾的欄位、截斷、看不懂的 unknown)。
//!
//! 期望值是人工依 app 的 `ApprovalText` 規則與 `ApprovalTextTests` 寫成的,**不由實作產生**
//! (沒有重新產生的測試);規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::approval_preview::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/approval-preview-cases.json");

#[test]
fn every_shared_case_yields_the_expected_preview() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 40, "案例數量變了:新增或刪除案例要同步這個數字");
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let actual = describe(case["tool_name"].as_str().unwrap(), case["tool_input_json"].as_str().unwrap());
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_every_state_and_kind_with_a_basis_each() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for state in ["found", "none", "unknown"] {
        assert!(cases.iter().any(|case| case["expected"]["state"] == state), "沒有 {state} 案例");
    }
    for kind in ["command", "path", "url", "paths", "raw"] {
        assert!(cases.iter().any(|case| case["expected"]["kind"] == kind), "沒有 {kind} 案例");
    }
    assert!(cases.iter().any(|case| !case["expected"]["working_directory"].is_null()), "沒有工作目錄案例");
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}

#[test]
fn only_found_and_unknown_carry_content() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    for case in file["cases"].as_array().unwrap() {
        let expected = &case["expected"];
        if expected["state"] == "none" {
            for field in ["kind", "text", "working_directory"] {
                assert!(expected[field].is_null(), "{}: none 不帶 {field}", case["name"]);
            }
        }
        if expected["state"] == "found" {
            assert!(
                !expected["kind"].is_null() && !expected["text"].is_null(),
                "{}: found 要有 kind 與 text",
                case["name"]
            );
        }
    }
}
