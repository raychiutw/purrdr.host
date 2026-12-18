//! 使用者訊息上傳清單(圖片與檔案)的共用案例(raychiutw/purrdr.host#349、purrdr.ios spec #1401):與 app 共用
//! `protocol/upload-list-cases.json`,同一則使用者訊息經主機判讀後的 `uploads` 必須與期望值完全相同
//! (Claude 的 `[Image #N]` 加來源註記、Codex 保留的路徑行、新舊上傳資料夾、看不懂的 unknown)。
//!
//! 期望值是人工依 app 的 `UploadedImages` 規則與 `UploadedImagesTests(圖片與檔案)` 寫成的,**不由實作產生**
//! (沒有重新產生的測試);判讀規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::upload_list::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/upload-list-cases.json");

#[test]
fn every_shared_case_yields_the_expected_reading() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 28, "案例數量變了:新增或刪除案例要同步這個數字");
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let actual = describe(case["role"].as_str().unwrap(), &case["parts"]);
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_found_none_and_unknown_with_a_basis_each() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for state in ["found", "unknown"] {
        assert!(cases.iter().any(|case| case["expected"]["state"] == state), "沒有 {state} 案例");
    }
    assert!(cases.iter().any(|case| case["expected"].is_null()), "沒有「不帶」的案例");
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}

#[test]
fn unknown_never_carries_content_and_found_always_does() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    for case in file["cases"].as_array().unwrap() {
        let expected = &case["expected"];
        if expected.is_null() {
            continue;
        }
        let found = expected["state"] == "found";
        for field in ["text", "image_count", "items"] {
            assert_eq!(!expected[field].is_null(), found, "{}: found 與 {field} 要一致", case["name"]);
        }
    }
}
