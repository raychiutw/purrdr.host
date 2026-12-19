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
    assert!(cases.len() >= 10);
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

fn user_line(texts: &[&str]) -> String {
    let content: Vec<Value> = texts.iter().map(|text| json!({"type": "input_text", "text": text})).collect();
    json!({"timestamp":"2026-12-19T14:46:34.893Z","type":"response_item","payload":{"type":"message","role":"user","content":content}}).to_string()
}

#[test]
fn bracketed_user_text_is_never_taken_for_a_question_reply() {
    // 沒有包裝標籤:使用者自己打的 `[draft]`。
    let plain = last_message(&[&user_line(&["[draft]"])]);
    assert_eq!(plain["parts"][0]["type"], "text");
    assert_eq!(plain["parts"][0]["text"], "[draft]");
    // 有包裝標籤、內文不是答案(舊格式純文字):照一般使用者文字,不判成 unknown。
    let wrapped = last_message(&[&user_line(&["<send_user_message_question_reply>[draft]</send_user_message_question_reply>"])]);
    assert_eq!(wrapped["parts"][0]["type"], "text");
    assert_eq!(wrapped["parts"][0]["text"], "[draft]");
}

#[test]
fn many_pending_questions_keep_the_newest_options_when_the_oldest_are_dropped() {
    // 上限 512 個呼叫:第 0 個最舊,淘汰時只丟最舊的,不是整張表清掉。
    let mut lines = Vec::new();
    for index in 0..600 {
        lines.push(
            json!({"timestamp":"2026-12-19T14:46:00.000Z","type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":format!("call_{index}"),
                "arguments":"{\"questions\":[{\"title\":\"Q\",\"options\":[\"A\"]}]}"}})
            .to_string(),
        );
    }
    let reply = |index: usize| {
        let body = json!([{"answer":"typed","question":"Q","questionItemId":format!("[\"request_user_input_async\",\"call_{index}\",0]")}]).to_string();
        user_line(&[&format!("<send_user_message_question_reply>\n{body}\n</send_user_message_question_reply>")])
    };
    lines.push(reply(511));
    lines.push(reply(0));
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let messages = messages_of(&refs);
    let newest = &messages[messages.len() - 2]["parts"][0]["answers"][0];
    let oldest = &messages[messages.len() - 1]["parts"][0]["answers"][0];
    assert_eq!(newest["custom"], "typed", "新的呼叫選項還在:{newest}");
    assert_eq!(oldest["selected"], json!(["typed"]), "最舊的被淘汰,維持所選:{oldest}");
}
