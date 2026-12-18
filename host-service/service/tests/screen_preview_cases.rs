//! 即時預覽與建議提示詞的共用案例(raychiutw/purrdr.host#347、purrdr.ios spec #1401):與 app 共用 `protocol/screen-preview-cases.json`,
//! 同一個畫面經主機判讀後的結果必須與期望值完全相同(新舊 Agent 輸出格式、特殊字元、換行、看不懂的 unknown、Agent 沒有的 unsupported)。
//!
//! 期望值是人工依 app 的 `LivePreviewTests`／`PromptSuggestionTests` 與真實錄製的畫面寫成的,**不由實作產生**
//! (沒有重新產生的測試);判讀規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::agent_kind::AgentKind;
use purrdr_host_service::protocol::ScreenStateItem;
use purrdr_host_service::screen_preview::describe;
use serde_json::Value;

const CASES: &str = include_str!("../../../protocol/screen-preview-cases.json");

#[test]
fn every_shared_case_yields_the_expected_reading() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 55, "案例太少:{}", cases.len());
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let item = match case["kind"].as_str().unwrap() {
            "live_preview" => ScreenStateItem::LivePreview,
            "suggestion" => ScreenStateItem::Suggestion,
            other => panic!("{name}: 不認得的 kind {other}"),
        };
        let agent = AgentKind::from_herdr(case["agent"].as_str().unwrap());
        let actual = describe(item, agent, case["screen"].as_str().unwrap(), case["last_reply"].as_str());
        if actual != case["expected"] {
            failures.push(format!("{name}\n  實際 {actual}\n  期望 {}", case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_every_state_and_both_kinds() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for kind in ["live_preview", "suggestion"] {
        assert!(
            cases.iter().any(|case| case["kind"] == kind && case["expected"]["state"] == "text"),
            "{kind} 沒有 text 案例"
        );
        assert!(
            cases.iter().any(|case| case["kind"] == kind && case["expected"]["state"] == "none"),
            "{kind} 沒有 none 案例"
        );
    }
    for state in ["unknown", "unsupported"] {
        assert!(cases.iter().any(|case| case["expected"]["state"] == state), "沒有 {state} 案例");
    }
    assert!(
        cases
            .iter()
            .any(|case| case["kind"] == "live_preview" && case["expected"]["state"] == "unknown"),
        "即時預覽沒有 unknown 案例"
    );
    assert!(cases.iter().any(|case| case.get("last_reply").is_some()), "沒有預覽去重的案例");
}
