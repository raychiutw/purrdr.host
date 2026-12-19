//! Codex 0.178 非同步提問的回覆(raychiutw/purrdr.host#395、purrdr.ios spec #1401):
//! 與 app 共用 `protocol/codex-question-reply-cases.json`,回覆訊息必須是結構化的 toolResult,不再是使用者文字。

use purrdr_host_service::agent_kind::AgentKind;
use serde_json::{Value, json};

fn cases() -> Vec<Value> {
    let cases: Value = serde_json::from_str(include_str!("../../../protocol/codex-question-reply-cases.json")).unwrap();
    cases["cases"].as_array().unwrap().clone()
}

/// 整段解析出的全部訊息,序列化成送給 app 的樣子。
fn messages_of(lines: &[&str]) -> Vec<Value> {
    AgentKind::Codex
        .parse_lines(lines.iter().copied())
        .iter()
        .map(|(_, message)| serde_json::to_value(message).unwrap())
        .collect()
}

fn last_message(lines: &[&str]) -> Value {
    messages_of(lines).pop().expect("至少有一則訊息")
}

#[test]
fn every_shared_case_yields_exactly_the_expected_tool_results() {
    let cases = cases();
    assert!(cases.len() >= 7);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let lines: Vec<&str> = case["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect();
        let messages = messages_of(&lines);
        let mut actual = Vec::new();
        for message in &messages {
            for part in message["parts"].as_array().unwrap() {
                if part["type"] != "toolResult" {
                    continue;
                }
                let mut shown = serde_json::Map::new();
                for key in ["callId", "outcome", "answers"] {
                    if let Some(value) = part.get(key) {
                        shown.insert(key.to_owned(), value.clone());
                    }
                }
                actual.push(Value::Object(shown));
            }
        }
        assert_eq!(Value::Array(actual), case["expected"], "{name}");
        // 回覆那則是使用者角色、整則都是 toolResult,不是使用者文字。
        for message in messages
            .iter()
            .filter(|message| message["parts"].to_string().contains("\"answers\"") || message["parts"].to_string().contains("\"unknown\""))
        {
            assert_eq!(message["role"], "user", "role:{name}");
            assert!(
                message["parts"].as_array().unwrap().iter().all(|part| part["type"] == "toolResult"),
                "整則都是 toolResult:{name}"
            );
        }
    }
}

#[test]
fn plain_text_replies_stay_user_text() {
    let line = json!({"timestamp":"2026-12-19T14:46:34.893Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<send_user_message_question_reply>選 A</send_user_message_question_reply>"}]}}).to_string();
    let message = last_message(&[&line]);
    assert_eq!(message["parts"][0]["type"], "text");
    assert_eq!(message["parts"][0]["text"], "選 A");
}
