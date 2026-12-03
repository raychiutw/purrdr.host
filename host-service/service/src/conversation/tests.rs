//! `conversation` 的單元測試:共用案例(`protocol/conversation-state-cases.json`,app 的 Swift 解析器跑同一組)與內部接縫。

use serde_json::{Value, json};

use super::*;

fn agent_of(herdr_name: &str) -> Option<AgentKind> {
    AgentKind::from_herdr(herdr_name)
}

fn records_of(lines: &[&str]) -> Vec<Record> {
    lines
        .iter()
        .map(|line| Record {
            length: line.len() as u64,
            text: (*line).to_owned(),
        })
        .collect()
}

fn messages_of(agent: AgentKind, lines: &[&str]) -> Vec<TranscriptMessage> {
    parse_records(agent, &records_of(lines)).into_iter().map(|(_, message)| message).collect()
}

/// 依序讀過 `lines` 後的 metadata 與進度。
fn facts_after(herdr_agent: &str, lines: &[&str]) -> (Option<ConversationMetadata>, Option<ConversationProgress>) {
    let mut facts = ConversationFacts::default();
    fold_facts(&mut facts, agent_of(herdr_agent).expect("認得的 agent"), &records_of(lines));
    (facts.metadata(), facts.progress())
}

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
        let agent = agent_of(herdr_agent(case["agent"].as_str().unwrap())).unwrap();
        let actual = preview_of(&messages_of(agent, &lines_of(case))).map_or(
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
        let agent = agent_of(herdr_agent(case["agent"].as_str().unwrap())).unwrap();
        let (turns, work_minutes) = away_of(
            &messages_of(agent, &lines_of(case)),
            parse_time(case["since"].as_str().unwrap()).unwrap(),
            case["until"].as_str().map(|until| parse_time(until).unwrap()),
        );
        assert_eq!(
            (turns, work_minutes),
            (case["turns"].as_i64().unwrap(), case["work_minutes"].as_i64().unwrap()),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn an_unknown_agent_name_is_not_an_agent() {
    assert!(agent_of("no-such-agent").is_none());
}

fn user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": text}}).to_string() + "\n"
}

#[test]
fn resuming_from_a_cursor_whose_file_was_replaced_meanwhile_returns_a_reset_snapshot() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    std::fs::write(&path, user_line("old", "舊內容舊內容舊內容")).unwrap();
    let offset = std::fs::metadata(&path).unwrap().len();
    let (head, anchor) = identity_at(&path, offset).unwrap();
    std::fs::write(&path, user_line("new1", "全新內容全新內容全新內容") + &user_line("new2", "第二句")).unwrap();

    let (page, _) = resume(&path, AgentKind::Claude, 10, None, offset, head, anchor).unwrap();

    assert!(page.reset, "驗證之後換檔要回快照");
    assert_eq!(page.messages.len(), 2);
}
