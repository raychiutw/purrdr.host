//! 畫面判讀的共用案例(raychiutw/purrdr.host#346、purrdr.ios spec #1401):與 app 共用 `protocol/screen-prompt-cases.json`,
//! 同一個畫面經主機判讀後的 `ScreenPromptContent` 與回答按鍵必須與期望值完全相同
//! (新舊 Agent 輸出格式、選項語意、不能回答的選項、判讀不出的 `unknown`)。

use purrdr_host_service::screen_prompt::interpret;
use serde_json::{Value, json};

const CASES: &str = include_str!("../../../protocol/screen-prompt-cases.json");

/// 判讀結果轉成案例檔的 `expected` 形狀:內容加 `keys`。
fn expected_of(screen: &str, agent: &str) -> Value {
    let interpretation = interpret(screen, agent);
    let mut value = serde_json::to_value(&interpretation.content).unwrap();
    value["keys"] = json!(interpretation.keys);
    value
}

#[test]
fn every_shared_case_yields_the_expected_prompt() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 25, "案例太少:{}", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let actual = expected_of(case["screen"].as_str().unwrap(), case["agent"].as_str().unwrap());
        assert_eq!(actual, case["expected"], "{name}");
    }
}

/// 重新產生案例檔的期望值(`UPDATE_SCREEN_CASES=1 cargo test … regenerate`);產生後要人工逐案檢查,不是守門。
#[test]
#[ignore = "只在人工重新產生案例檔時執行"]
fn regenerate_expected_values() {
    let mut file: Value = serde_json::from_str(CASES).unwrap();
    for case in file["cases"].as_array_mut().unwrap() {
        let actual = expected_of(case["screen"].as_str().unwrap(), case["agent"].as_str().unwrap());
        case["expected"] = actual;
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/screen-prompt-cases.json");
    std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
}
