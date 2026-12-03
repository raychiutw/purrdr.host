//! `protocol/conversation-state-cases.json`:metadata、進度、列表預覽、離開摘要的共用案例(#158);app 的 Swift 解析器跑同一組。

use std::path::PathBuf;

use purrdr_host_service::conversation::{away_summary_of, facts_after, preview_text_of};
use serde_json::{Value, json};

fn cases() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/conversation-state-cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// 案例的方言 → herdr 的 agent 名稱。
fn herdr_agent(dialect: &str) -> &str {
    match dialect {
        "antigravity" => "agy",
        "pi-journal" => "pi",
        other => other,
    }
}

fn lines_of(case: &Value) -> Vec<&str> {
    case["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect()
}

#[test]
fn metadata_and_progress_match_the_shared_cases() {
    let cases = cases();
    let facts = cases["facts"].as_array().unwrap();
    assert!(facts.len() >= 10);
    for case in facts {
        let (metadata, progress) = facts_after(herdr_agent(case["agent"].as_str().unwrap()), &lines_of(case));
        let name = &case["name"];
        assert_eq!(serde_json::to_value(metadata).unwrap(), case["metadata"], "metadata:{name}");
        assert_eq!(serde_json::to_value(progress).unwrap(), case["progress"], "progress:{name}");
    }
}

#[test]
fn previews_match_the_shared_cases() {
    let cases = cases();
    let previews = cases["preview"].as_array().unwrap();
    assert!(previews.len() >= 6);
    for case in previews {
        let preview = preview_text_of(herdr_agent(case["agent"].as_str().unwrap()), &lines_of(case));
        let actual = preview.map_or(
            Value::Null,
            |preview| json!({"text": preview.text, "date": preview.date, "is_from_user": preview.is_from_user}),
        );
        assert_eq!(actual, case["expected"], "{}", case["name"]);
    }
}

#[test]
fn away_summaries_match_the_shared_cases() {
    let cases = cases();
    let summaries = cases["away"].as_array().unwrap();
    assert!(summaries.len() >= 4);
    for case in summaries {
        let (turns, work_minutes) = away_summary_of(
            herdr_agent(case["agent"].as_str().unwrap()),
            &lines_of(case),
            case["since"].as_str().unwrap(),
            case["until"].as_str(),
        );
        assert_eq!(
            (turns, work_minutes),
            (case["turns"].as_i64().unwrap(), case["work_minutes"].as_i64().unwrap()),
            "{}",
            case["name"]
        );
    }
}
