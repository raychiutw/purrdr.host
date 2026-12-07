//! 錄製沒有的請求形狀(檔案變更、網路核准、密碼題、限選項的題)。欄位依 codex-cli 0.174.0
//! `codex app-server generate-json-schema` 的結構手寫,不是真實錄製。

use serde_json::json;

use super::*;
use crate::protocol::QuestionAnswerItem;

fn target() -> Target {
    Target {
        thread_id: "t1".to_owned(),
        pane_id: "w1:p1".to_owned(),
        session_id: "s1".to_owned(),
        rollout: PathBuf::from("/nonexistent/rollout.jsonl"),
    }
}

fn seeded(method: &str, params: Value, changes: &HashMap<String, Value>) -> Option<Seed> {
    seed(method, &params, &target(), changes, watch::channel(None).1)
}

#[test]
fn a_file_change_card_shows_the_changes_seen_when_the_item_started() {
    let changes = HashMap::from([("i1".to_owned(), json!([{"path": "/w/a.txt", "diff": "+a"}]))]);
    let seed = seeded(
        FILE_APPROVAL,
        json!({"threadId": "t1", "turnId": "u1", "itemId": "i1", "reason": "寫檔"}),
        &changes,
    )
    .unwrap();

    let permission = seed.permission.unwrap();
    assert_eq!(permission.tool_name, "apply_patch");
    let input: Value = serde_json::from_str(&permission.tool_input_json).unwrap();
    assert_eq!(input, json!({"changes": [{"path": "/w/a.txt", "diff": "+a"}], "description": "寫檔"}));
}

#[test]
fn requests_the_phone_cannot_show_faithfully_stay_on_the_computer() {
    let none = HashMap::new();
    // 不知道改了什麼的檔案變更。
    assert!(seeded(FILE_APPROVAL, json!({"itemId": "i1"}), &none).is_none());
    // 網路核准、非指令的核准、沒有「允許一次」。
    assert!(seeded(COMMAND_APPROVAL, json!({"command": "curl", "networkApprovalContext": {"host": "x"}}), &none).is_none());
    assert!(seeded(COMMAND_APPROVAL, json!({"command": "y", "kind": "writeStdin"}), &none).is_none());
    assert!(seeded(COMMAND_APPROVAL, json!({"command": "ls", "availableDecisions": ["cancel"]}), &none).is_none());
    assert!(seeded("item/permissions/requestApproval", json!({"itemId": "i1"}), &none).is_none());
    assert!(seeded(COMMAND_APPROVAL, json!({"command": "ls"}), &none).is_some());
}

fn question(is_other: bool, is_secret: bool) -> Seed {
    let params = json!({"itemId": "c1", "questions": [{"id": "q", "header": "H", "question": "Which?",
        "isOther": is_other, "isSecret": is_secret, "options": [{"label": "A", "description": "a"}]}]});
    seeded(USER_INPUT, params, &HashMap::new()).unwrap()
}

fn typed(text: &str) -> QuestionAnswer {
    QuestionAnswer {
        request_id: "r".to_owned(),
        agent_request_id: "a".to_owned(),
        action: QuestionAction::Answer,
        answers: vec![QuestionAnswerItem {
            selected: None,
            text: Some(text.to_owned()),
        }],
        note: None,
    }
}

#[test]
fn custom_text_is_only_accepted_when_codex_allows_it() {
    assert!(reply(&question(false, false).content, &typed("其他")).is_err());

    let accepted = reply(&question(true, false).content, &typed("其他")).unwrap();
    assert_eq!(accepted.output, json!({"result": {"answers": {"q": {"answers": ["其他"]}}}}));
}

#[test]
fn secret_questions_are_terminal_only() {
    assert_eq!(question(false, true).question.unwrap().terminal_only, Some(true));
    assert_eq!(question(false, false).question.unwrap().terminal_only, None);
}

fn shown_allow_other(question: serde_json::Value) -> Option<bool> {
    let params = json!({"itemId": "c1", "questions": [question]});
    let seed = seeded(USER_INPUT, params, &HashMap::new()).unwrap();
    seed.question.unwrap().questions[0].allow_other
}

#[test]
fn a_question_with_options_and_no_custom_answer_tells_the_app() {
    let options = json!([{"label": "A", "description": "a"}]);
    let base = |is_other: serde_json::Value, options: serde_json::Value| json!({"id": "q", "header": "H", "question": "Which?", "isOther": is_other, "options": options});
    assert_eq!(shown_allow_other(base(json!(false), options.clone())), Some(false));
    assert_eq!(shown_allow_other(base(json!(true), options.clone())), None);
    // 沒給 isOther 視同不能自訂。
    assert_eq!(shown_allow_other(json!({"id": "q", "question": "Which?", "options": options})), Some(false));
    // 純文字題(沒有選項)不送,即使 isOther 為 false。
    assert_eq!(shown_allow_other(base(json!(false), json!([]))), None);
}
