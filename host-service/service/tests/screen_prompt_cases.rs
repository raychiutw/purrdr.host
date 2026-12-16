//! 畫面判讀的共用案例(raychiutw/purrdr.host#346、purrdr.ios spec #1401):與 app 共用 `protocol/screen-prompt-cases.json`,
//! 同一個畫面經主機判讀後的請求內容與回答按鍵必須與期望值完全相同
//! (新舊 Agent 輸出格式、選項語意、能接文字的選項、不能回答的選項、判讀不出的 terminal_only)。
//!
//! 期望值是人工依 app 的 `BlockedPromptParserTests`／`AnswerKeysTests` 與真實錄製的畫面寫成的,**不由實作產生**
//! (沒有重新產生的測試);判讀規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::screen_prompt::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/screen-prompt-cases.json");

#[test]
fn every_shared_case_yields_the_expected_request() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 30, "案例太少:{}", cases.len());
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let actual = describe(case["screen"].as_str().unwrap(), case["agent"].as_str().unwrap());
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}
