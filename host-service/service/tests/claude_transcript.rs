//! Claude 對話紀錄解析(raychiutw/purrdr.host#122):與 app 的 `ClaudeTranscriptParser` 共用
//! `protocol/claude-transcript-cases.json` 的案例，逐行解析後的訊息必須與期望值完全相同。

use purrdr_host_service::claude_transcript;
use serde_json::Value;

fn cases() -> Vec<Value> {
    let vectors: Value = serde_json::from_str(include_str!("../../../protocol/claude-transcript-cases.json")).unwrap();
    vectors["cases"].as_array().unwrap().clone()
}

fn parsed(case: &Value) -> Value {
    // 依序整批解析(#213):App 上傳的圖由兩筆紀錄組成，來源路徑要併回前一筆 prompt。
    let lines = case["lines"].as_array().unwrap();
    let messages: Vec<_> = claude_transcript::parse_lines(lines.iter().map(|line| line.as_str().unwrap()))
        .into_iter()
        .map(|(_, message)| message)
        .collect();
    wire(messages)
}

/// 主機送給 app 的訊息(`conversation.*` 的 JSON):含 `uploads`、`toolCall.displayName`、`modelDisplay`(#362)。
fn wire(messages: Vec<claude_transcript::TranscriptMessage>) -> Value {
    Value::Array(messages.iter().map(purrdr_host_service::message_text::with_display_fields).collect())
}

#[test]
fn parses_every_shared_case_like_the_app() {
    let cases = cases();
    assert!(cases.len() >= 25);
    let mismatches: Vec<String> = cases
        .iter()
        .filter(|case| parsed(case) != case["messages"])
        .map(|case| format!("{}\n  實際:{}\n  期望:{}", case["name"], parsed(case), case["messages"]))
        .collect();
    assert!(mismatches.is_empty(), "{} 個案例不一致:\n{}", mismatches.len(), mismatches.join("\n"));
}

#[test]
fn a_broken_line_does_not_affect_the_others() {
    let case = cases()
        .into_iter()
        .find(|case| case["name"].as_str().unwrap().starts_with("單筆壞掉不影響其他"))
        .unwrap();
    let ids: Vec<Value> = parsed(&case).as_array().unwrap().iter().map(|message| message["id"].clone()).collect();
    assert_eq!(ids, ["00000000-0000-4000-8000-000000000008", "00000000-0000-4000-8000-000000000010"]);
}

#[test]
fn unrecognized_blocks_keep_their_raw_text() {
    let case = cases().into_iter().find(|case| case["name"].as_str().unwrap().contains("(assistant)")).unwrap();
    let parts = parsed(&case)[0]["parts"].clone();
    assert_eq!(parts[1]["type"], "unrecognized");
    let raw: Value = serde_json::from_str(parts[1]["raw"].as_str().unwrap()).unwrap();
    assert_eq!(raw["type"], "server_tool_use");
    assert_eq!(raw["input"]["query"], "q");
}
