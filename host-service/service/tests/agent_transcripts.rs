//! Claude 以外的 Agent 對話紀錄解析(raychiutw/purrdr.host#137):與 app 的解析器共用
//! `protocol/agent-transcript-cases.json` 的案例，逐行解析後的訊息必須與期望值完全相同。

use std::collections::BTreeSet;

use purrdr_host_service::claude_transcript::TranscriptMessage;
use purrdr_host_service::{antigravity_transcript, codex_transcript, grok_transcript, pi_journal};
use serde_json::Value;

fn cases() -> Vec<Value> {
    let vectors: Value = serde_json::from_str(include_str!("../../../protocol/agent-transcript-cases.json")).unwrap();
    vectors["cases"].as_array().unwrap().clone()
}

fn applies_to_host_service(case: &Value) -> bool {
    case["only"]
        .as_array()
        .is_none_or(|implementations| implementations.iter().any(|name| name == "host-service"))
}

fn parser(agent: &str) -> fn(&str) -> Vec<TranscriptMessage> {
    match agent {
        "codex" => codex_transcript::messages,
        "grok" => grok_transcript::messages,
        "antigravity" => antigravity_transcript::messages,
        "pi-journal" => pi_journal::messages,
        other => panic!("沒有 {other} 的解析器"),
    }
}

fn parsed(case: &Value) -> Value {
    let parse = parser(case["agent"].as_str().unwrap());
    let messages: Vec<_> = case["lines"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|line| parse(line.as_str().unwrap()))
        .collect();
    serde_json::to_value(messages).unwrap()
}

#[test]
fn parses_every_shared_case_like_the_app() {
    let cases: Vec<Value> = cases().into_iter().filter(applies_to_host_service).collect();
    assert!(cases.len() >= 30);
    let mismatches: Vec<String> = cases
        .iter()
        .filter(|case| parsed(case) != case["messages"])
        .map(|case| format!("{}\n  實際:{}\n  期望:{}", case["name"], parsed(case), case["messages"]))
        .collect();
    assert!(mismatches.is_empty(), "{} 個案例不一致:\n{}", mismatches.len(), mismatches.join("\n"));
}

#[test]
fn every_dialect_the_app_supports_has_cases() {
    let agents: BTreeSet<String> = cases().iter().map(|case| case["agent"].as_str().unwrap().to_owned()).collect();
    assert_eq!(agents, BTreeSet::from(["antigravity", "codex", "grok", "pi-journal"].map(str::to_owned)));
}

#[test]
fn codex_shows_only_the_response_item_when_event_msg_repeats_it() {
    let case = cases()
        .into_iter()
        .find(|case| case["name"].as_str().unwrap().starts_with("Codex:同一輪"))
        .unwrap();
    let texts: Vec<Value> = parsed(&case)
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["parts"][0]["text"].clone())
        .collect();
    assert_eq!(texts, ["同一句話", "回覆"]);
}
