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
fn a_missing_list_only_means_none_yet_when_the_calls_can_be_seen() {
    let known = |agent: &str, lines: &[&str]| {
        let mut facts = ConversationFacts::default();
        fold_facts(&mut facts, agent_of(agent).unwrap(), &records_of(lines));
        facts.page_progress().and_then(|progress| progress.todos_known)
    };
    let start = r#"{"type":"session_meta","payload":{}}"#;
    let direct = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{}"}}"#;
    let wrapped = r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":""}}"#;
    let claude = r#"{"type":"assistant","message":{"model":"claude-opus-5-6","content":[{"type":"tool_use","id":"a","name":"Bash","input":{}}]}}"#;
    assert_eq!(known("codex", &[start]), None);
    assert_eq!(known("codex", &[start, direct]), Some(true));
    assert_eq!(known("codex", &[direct, wrapped]), None);
    assert_eq!(known("claude", &[claude]), None);
    let [asked, answered] = updated("8", "completed");
    assert_eq!(known("claude", &[&asked, &answered]), Some(false), "列過但說不準");
}

#[test]
fn a_missing_list_is_not_none_yet_when_only_part_of_the_conversation_was_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("conversation.jsonl");
    let call = |name: &str, arguments: &str| {
        json!({"type": "response_item", "payload": {"type": "function_call", "name": name, "arguments": arguments}}).to_string() + "\n"
    };
    let plan = call("update_plan", r#"{"plan":[{"step":"寫測試","status":"pending"}]}"#);
    let said = json!({"type": "event_msg", "payload": {"type": "user_message", "message": "哈囉"}}).to_string() + "\n";
    let read = |calls: usize| {
        std::fs::write(&path, plan.clone() + &call("exec_command", "{}").repeat(calls) + &said).unwrap();
        let (_, stream) = snapshot(&path, AgentKind::Codex, 1, None).unwrap();
        let progress = stream.facts.page_progress();
        progress.map(|progress| (progress.todos.is_some(), progress.todos_known))
    };
    assert_eq!(read(3), Some((true, Some(true))));
    assert_eq!(read(LOOKBACK_LINES * 3), None, "列過的在沒讀到的那一段");
}

#[test]
fn a_malformed_list_leaves_the_last_one() {
    let list = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"TodoWrite","input":{"todos":[{"content":"寫測試","status":"pending"}]}}]}}"#;
    let malformed = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"TodoWrite","input":{"todos":"寫測試"}}]}}"#;
    let (_, progress) = facts_after("claude", &[list, malformed]);
    assert_eq!(progress.unwrap().todos.unwrap()[0].text, "寫測試");
}

const CLAUDE_TASKS: &str = include_str!("../../../../fixtures/claude-2.1.358/tasks.jsonl");

/// 每讀一行之後的待辦,連續相同的只留一份;`None` 是主機沒有提供。
fn lists_along(lines: &[&str]) -> Vec<Option<Vec<(String, String)>>> {
    let mut facts = ConversationFacts::default();
    let mut lists = Vec::new();
    for line in lines {
        facts.apply(AgentKind::Claude, line);
        let todos = facts.progress().and_then(|progress| progress.todos);
        lists.push(todos.map(|todos| todos.into_iter().map(|todo| (todo.text, todo.status)).collect()));
    }
    lists.dedup();
    lists
}

fn listed(items: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
    Some(items.iter().map(|(text, status)| ((*text).to_owned(), (*status).to_owned())).collect())
}

/// 一次 Task 工具呼叫與它的結果,兩行。
fn task_call(name: &str, input: Value, result: Value) -> [String; 2] {
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = format!("call-{}", CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    [
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": call, "name": name, "input": input}]}}).to_string(),
        json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": "好"}]}, "toolUseResult": result})
            .to_string(),
    ]
}

fn created(id: &str, subject: &str) -> [String; 2] {
    task_call("TaskCreate", json!({"subject": subject}), json!({"task": {"id": id, "subject": subject}}))
}

fn updated(id: &str, status: &str) -> [String; 2] {
    task_call(
        "TaskUpdate",
        json!({"taskId": id, "status": status}),
        json!({"success": true, "taskId": id, "updatedFields": ["status"], "statusChange": {"from": "pending", "to": status}}),
    )
}

/// 先一起呼叫,再依序有結果。
fn together<const N: usize>(calls: [[String; 2]; N]) -> Vec<[String; 2]> {
    let (asked, answered): (Vec<_>, Vec<_>) = calls.into_iter().map(|[asked, answered]| (asked, answered)).unzip();
    let lines: Vec<String> = asked.into_iter().chain(answered).collect();
    lines.as_chunks::<2>().0.to_vec()
}

fn last_list(calls: &[[String; 2]]) -> Option<Vec<(String, String)>> {
    let lines: Vec<&str> = calls.iter().flatten().map(String::as_str).collect();
    lists_along(&lines).pop().flatten()
}

#[test]
fn recorded_claude_tasks_become_the_list_as_they_change() {
    let lines: Vec<&str> = CLAUDE_TASKS.lines().collect();
    assert_eq!(
        lists_along(&lines),
        [
            None,
            listed(&[("整理標籤", "pending")]),
            listed(&[("整理標籤", "pending"), ("更新說明", "pending")]),
            listed(&[("整理標籤", "pending"), ("更新說明", "pending"), ("發行", "pending")]),
            listed(&[("整理標籤", "in_progress"), ("更新說明", "pending"), ("發行", "pending")]),
            listed(&[("整理標籤", "completed"), ("更新說明", "pending"), ("發行", "pending")]),
            listed(&[("整理標籤", "completed"), ("更新說明文件", "in_progress"), ("發行", "pending")]),
            listed(&[("整理標籤", "completed"), ("更新說明文件", "in_progress")]),
            listed(&[("整理標籤", "completed"), ("更新說明文件", "in_progress"), ("接著做", "pending")]),
        ]
    );
}

#[test]
fn claude_tasks_read_from_the_middle_are_not_shown_until_the_whole_list_is_seen() {
    let lines: Vec<&str> = CLAUDE_TASKS.lines().skip(4).collect();
    assert_eq!(
        lists_along(&lines),
        [
            None,
            listed(&[("整理標籤", "completed"), ("更新說明文件", "in_progress")]),
            listed(&[("整理標籤", "completed"), ("更新說明文件", "in_progress"), ("接著做", "pending")]),
        ]
    );
}

#[test]
fn claude_tasks_someone_else_touched_are_not_shown() {
    let first = created("1", "一");
    assert_eq!(last_list(&[first.clone(), created("3", "三")]), None, "少了第 2 項");
    assert_eq!(last_list(&[first.clone(), updated("2", "completed")]), None, "改了沒看過的");
    let without_details = task_call("TaskUpdate", json!({"taskId": "1", "status": "completed"}), Value::Null);
    assert_eq!(last_list(&[first.clone(), without_details]), None, "看不出結果");
    assert_eq!(last_list(&[created("a", "一")]), None, "不認得的編號");
    assert_eq!(last_list(&[first.clone(), first]), listed(&[("一", "pending")]), "從 1 重新編");
}

#[test]
fn a_claude_task_that_was_changed_out_of_sight_is_not_shown() {
    let mut finished = updated("1", "completed");
    finished[1] = finished[1].replace(r#""from":"pending""#, r#""from":"in_progress""#);
    assert!(finished[1].contains("in_progress"));
    assert_eq!(last_list(&[created("1", "一"), finished]), None);
}

#[test]
fn numbers_are_still_checked_after_the_whole_list_was_seen() {
    let whole = |ids: &[&str]| {
        let tasks: Vec<_> = ids.iter().map(|id| json!({"id": id, "subject": id, "status": "pending"})).collect();
        task_call("TaskList", json!({}), json!({"tasks": tasks}))
    };
    let joined = |ids: &[&str]| listed(&ids.iter().map(|id| (*id, "pending")).collect::<Vec<_>>());
    assert_eq!(
        last_list(&[whole(&["2", "3"]), created("5", "5")]),
        joined(&["2", "3", "5"]),
        "第 4 項可能早就刪了"
    );
    assert_eq!(last_list(&[whole(&["2", "3"]), created("5", "5"), created("7", "7")]), None);
    assert_eq!(last_list(&[created("1", "1"), whole(&["1"]), created("3", "3")]), None);
    assert_eq!(last_list(&[whole(&["2", "3"]), created("1", "1")]), joined(&["1"]), "重新編號");
}

#[test]
fn a_whole_list_read_while_something_else_changed_is_not_used() {
    let [asked, answered] = task_call("TaskList", json!({}), json!({"tasks": [{"id": "1", "subject": "一", "status": "pending"}]}));
    let [finishing, finished] = updated("1", "completed");
    let lines = [created("1", "一"), [asked, finishing], [finished, answered]];
    assert_eq!(last_list(&lines), listed(&[("一", "completed")]));
}

#[test]
fn a_forked_claude_conversation_starts_its_own_list() {
    let forked: Vec<&str> = include_str!("../../../../fixtures/claude-2.1.358/tasks-forked.jsonl").lines().collect();
    let lists = lists_along(&forked);
    assert_eq!(lists[lists.len() - 2..], [None, listed(&[("分支", "pending")])]);
    let mut again = vec![created("1", "舊一"), created("2", "舊二")];
    again.extend(together([created("2", "新二"), created("1", "新一")]));
    assert_eq!(last_list(&again), listed(&[("新一", "pending"), ("新二", "pending")]), "接著列的");
    let from_the_middle = [created("3", "舊三"), created("1", "新一"), created("2", "新二")];
    assert_eq!(last_list(&from_the_middle), listed(&[("新一", "pending"), ("新二", "pending")]), "只讀到後半段");
    let after_a_change_out_of_sight = [updated("5", "completed"), created("6", "舊六"), created("1", "新一")];
    assert_eq!(last_list(&after_a_change_out_of_sight), listed(&[("新一", "pending")]));
}

#[test]
fn claude_tasks_asked_for_together_after_a_fork_are_all_kept() {
    for old in [vec!["1"], vec!["1", "2"], vec!["1", "2", "3"]] {
        let mut calls: Vec<_> = old.into_iter().map(|id| created(id, "舊")).collect();
        let ([first, first_done], [second, second_done]) = (created("1", "新一"), created("2", "新二"));
        calls.extend([[first, second], [second_done, first_done]]);
        assert_eq!(last_list(&calls), listed(&[("新一", "pending"), ("新二", "pending")]));
    }
}

#[test]
fn a_whole_list_may_arrive_before_the_task_it_already_has() {
    let [creating, done] = created("2", "二");
    let tasks = json!([{"id": "1", "subject": "一", "status": "pending"}, {"id": "2", "subject": "二", "status": "pending"}]);
    let [asked, answered] = task_call("TaskList", json!({}), json!({"tasks": tasks}));
    let lines = [created("1", "一"), [creating, asked], [answered, done]];
    assert_eq!(last_list(&lines), listed(&[("一", "pending"), ("二", "pending")]));
}

/// 互動模式第 `second` 秒的兩行。
fn typed_at(second: u32, lines: [String; 2]) -> [String; 2] {
    lines.map(|line| {
        let mut line: Value = serde_json::from_str(&line).unwrap();
        line["entrypoint"] = json!("cli");
        line["timestamp"] = json!(format!("2026-12-30T11:41:{second:02}.000Z"));
        line.to_string()
    })
}

#[test]
fn a_finished_list_stays_for_the_few_seconds_claude_keeps_it() {
    let next_after = |waited: u32| {
        last_list(&[
            typed_at(0, created("1", "一")),
            typed_at(1, updated("1", "completed")),
            typed_at(1 + waited, created("2", "二")),
        ])
    };
    assert_eq!(next_after(4), listed(&[("一", "completed"), ("二", "pending")]));
    assert_eq!(next_after(6), listed(&[("二", "pending")]));
}

#[test]
fn reopening_a_task_claude_already_cleared_does_not_hide_the_next_list() {
    let reopening = task_call(
        "TaskUpdate",
        json!({"taskId": "1", "status": "in_progress"}),
        json!({"success": false, "taskId": "1", "updatedFields": [], "error": "Task not found"}),
    );
    let calls = [
        typed_at(0, created("1", "一")),
        typed_at(1, updated("1", "completed")),
        typed_at(20, reopening),
        typed_at(21, created("2", "二")),
    ];
    assert_eq!(last_list(&calls[..3]), listed(&[]));
    assert_eq!(last_list(&calls), listed(&[("二", "pending")]));
}

#[test]
fn list_previews_leave_out_claude_tasks() {
    let mut facts = ConversationFacts::default();
    for line in created("1", "一") {
        facts.apply(AgentKind::Claude, &line);
    }
    assert!(facts.progress().is_some());
    assert_eq!(facts.preview_progress(), None);
}

#[test]
fn a_finished_list_claude_cleared_does_not_come_back_with_the_next_one() {
    let recorded = include_str!("../../../../fixtures/claude-2.1.358/tasks-all-done.jsonl");
    let done = listed(&[("甲", "completed"), ("乙", "completed")]);
    let lists = lists_along(&recorded.lines().collect::<Vec<_>>());
    assert_eq!(lists[lists.len() - 2..], [done, listed(&[("丙", "pending")])]);
    let not_interactive = recorded.replace(r#""entrypoint":"cli""#, r#""entrypoint":"sdk-cli""#);
    let until_created: Vec<&str> = not_interactive.lines().take_while(|line| !line.contains(r#""tasks":["#)).collect();
    assert_eq!(
        lists_along(&until_created).pop().flatten(),
        listed(&[("甲", "completed"), ("乙", "completed"), ("丙", "pending")])
    );
}

#[test]
fn claude_tasks_created_together_may_finish_out_of_order() {
    let tenth = together(["2", "1", "10", "3", "4", "5", "6", "7", "8", "9"].map(|id| created(id, id)));
    let ordered: Vec<_> = (1..=10).map(|id| (id.to_string(), "pending".to_owned())).collect();
    assert_eq!(last_list(&tenth), Some(ordered));
}

#[test]
fn a_failed_task_call_changes_nothing() {
    let mut failed = task_call("TaskUpdate", json!({"taskId": "1", "status": "completed"}), json!("Error: 擋下"));
    failed[1] = failed[1].replace(r#""type":"tool_result""#, r#""type":"tool_result","is_error":true"#);
    assert!(failed[1].contains("is_error"));
    assert_eq!(last_list(&[created("1", "一"), failed]), listed(&[("一", "pending")]));
}

#[test]
fn deleting_every_claude_task_leaves_an_empty_list() {
    assert_eq!(last_list(&[created("1", "一"), updated("1", "deleted")]), listed(&[]));
}

#[test]
fn claude_task_subjects_are_redacted() {
    let secret = "用 ghp_abcdefghijklmnopqrstuvwxyz0123456789 測";
    assert_eq!(last_list(&[created("1", secret)]), listed(&[("用 [REDACTED] 測", "pending")]));
}

#[test]
fn the_tasks_of_a_claude_subagent_are_not_the_conversations() {
    let inner = created("2", "子").map(|line| {
        let mut line: Value = serde_json::from_str(&line).unwrap();
        line["isSidechain"] = json!(true);
        line.to_string()
    });
    assert_eq!(last_list(&[created("1", "一"), inner]), listed(&[("一", "pending")]));
}

#[test]
fn the_list_claude_wrote_last_is_the_one_shown() {
    let written = task_call("TodoWrite", json!({"todos": [{"content": "寫測試", "status": "pending"}]}), json!({}));
    assert_eq!(last_list(&[created("1", "一"), written.clone()]), listed(&[("寫測試", "pending")]));
    assert_eq!(last_list(&[written, created("1", "一")]), listed(&[("一", "pending")]));
}

#[test]
fn recorded_codex_plans_are_listed_only_when_the_call_itself_is_recorded() {
    let progress = |recorded: &str| {
        let mut facts = ConversationFacts::default();
        fold_facts(&mut facts, AgentKind::Codex, &records_of(&recorded.lines().collect::<Vec<_>>()));
        serde_json::to_value(facts.page_progress()).unwrap()
    };
    assert_eq!(
        progress(include_str!("../../../../fixtures/codex-0.173.0/update-plan-direct.jsonl")),
        json!({"todos": [{"text": "寫測試", "status": "in_progress"}, {"text": "實作", "status": "pending"}], "todos_known": true})
    );
    assert_eq!(
        progress(include_str!("../../../../fixtures/codex-0.173.0/update-plan-in-exec.jsonl")),
        Value::Null
    );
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

// MARK: - 帶圖的 prompt 等註記(#241)

fn image_prompt_line(uuid: &str, parent: &str, prompt_id: &str) -> String {
    json!({
        "type": "user", "uuid": uuid, "parentUuid": parent, "promptId": prompt_id,
        "message": {"role": "user", "content": [
            {"type": "text", "text": "[Image #1] 這張圖是什麼"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
        ]},
    })
    .to_string()
        + "\n"
}

fn image_note_line(uuid: &str, parent: &str, prompt_id: &str) -> String {
    json!({
        "type": "user", "uuid": uuid, "parentUuid": parent, "promptId": prompt_id, "isMeta": true,
        "message": {"role": "user", "content": [{"type": "text", "text": "[Image: source: /cache/1.png]"}]},
    })
    .to_string()
        + "\n"
}

fn linked_user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "parentUuid": null, "message": {"role": "user", "content": text}}).to_string() + "\n"
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

/// 已經讀過第一行、游標停在它後面的串流(prompt 與註記接著才寫進檔案)。
fn stream_after_first_line(path: &Path) -> (ConversationPage, StreamState, u64) {
    std::fs::write(path, linked_user_line("u0", "之前的話")).unwrap();
    let offset = file_len(path);
    append(path, &image_prompt_line("p1", "u0", "pr1"));
    let (head, anchor) = identity_at(path, offset).unwrap();
    let (page, stream) = resume(path, AgentKind::Claude, 10, None, offset, head, anchor).unwrap();
    (page, stream, offset)
}

fn cursor_offset(page: &ConversationPage) -> u64 {
    decode_cursor(page.cursor.as_deref().unwrap()).unwrap().0
}

#[test]
fn a_held_prompt_keeps_the_sent_cursor_before_it_and_is_delivered_merged_once_its_note_lands() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (held, mut stream, before_prompt) = stream_after_first_line(&path);

    assert!(held.messages.is_empty(), "註記還沒到,prompt 不送");
    assert_eq!(cursor_offset(&held), before_prompt, "送給 app 的游標不能越過被扣住的 prompt");

    append(&path, &image_note_line("n1", "p1", "pr1"));
    let Advance::Page(page) = advance(&path, AgentKind::Claude, &mut stream) else {
        panic!("註記到了要送出合併後的 prompt");
    };

    assert_eq!(page.messages.len(), 1, "只送一則");
    assert!(
        page.messages[0].contains("[Image: source: /cache/1.png]"),
        "路徑併進 prompt:{}",
        page.messages[0]
    );
    // 上傳圖片由主機標出(#349):拿掉 [Image #N] 的文字、張數與路徑,app 不比對標記。
    let message: serde_json::Value = serde_json::from_str(&page.messages[0]).unwrap();
    assert_eq!(
        message["uploads"],
        json!({"state": "found", "text": "這張圖是什麼", "image_count": 1, "items": [{"kind": "image", "path": "/cache/1.png"}]}),
        "{message}"
    );
    assert_eq!(cursor_offset(&page), file_len(&path));
}

#[test]
fn reopening_with_the_cursor_that_stopped_before_a_held_prompt_merges_it_with_the_note_that_came_later() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (held, _stream, _) = stream_after_first_line(&path);
    append(&path, &image_note_line("n1", "p1", "pr1"));

    let (page, _) = open(&path, AgentKind::Claude, 10, None, held.cursor.as_deref()).unwrap();

    assert!(!page.reset);
    assert_eq!(page.messages.len(), 1);
    assert!(page.messages[0].contains("[Image: source: /cache/1.png]"));
}

#[test]
fn settling_releases_the_held_prompt_and_moves_the_sent_cursor_to_what_was_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (_held, mut stream, _) = stream_after_first_line(&path);

    let page = settle(&path, &mut stream).unwrap().expect("有被扣住的 prompt");

    assert_eq!(page.messages.len(), 1);
    assert!(!page.messages[0].contains("[Image: source:"));
    assert_eq!(cursor_offset(&page), file_len(&path));
    assert!(settle(&path, &mut stream).unwrap().is_none(), "放過就沒有第二次");
    assert!(matches!(advance(&path, AgentKind::Claude, &mut stream), Advance::Idle));
}

/// 快照(不是增量)讀到尾端時,帶圖的 prompt 的註記還沒寫進檔案(#388)。
fn snapshot_with_prompt_at_the_tail(path: &Path) -> (ConversationPage, StreamState, u64) {
    std::fs::write(path, linked_user_line("u0", "之前的話")).unwrap();
    let before_prompt = file_len(path);
    append(path, &image_prompt_line("p1", "u0", "pr1"));
    let (page, stream) = snapshot(path, AgentKind::Claude, 10, None).unwrap();
    (page, stream, before_prompt)
}

#[test]
fn a_snapshot_holds_a_tail_image_prompt_and_delivers_it_merged_once_the_note_lands() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (page, mut stream, before_prompt) = snapshot_with_prompt_at_the_tail(&path);

    assert_eq!(page.messages.len(), 1, "只有前一則,帶圖的 prompt 先不送");
    assert_eq!(cursor_offset(&page), before_prompt, "游標停在被扣住的 prompt 前面");

    append(&path, &image_note_line("n1", "p1", "pr1"));
    let Advance::Page(next) = advance(&path, AgentKind::Claude, &mut stream) else {
        panic!("註記到了要送出合併後的 prompt");
    };

    assert_eq!(next.messages.len(), 1);
    let message: serde_json::Value = serde_json::from_str(&next.messages[0]).unwrap();
    assert_eq!(message["uploads"]["items"][0]["path"], "/cache/1.png", "{message}");
    assert_eq!(cursor_offset(&next), file_len(&path));
}

#[test]
fn reopening_from_a_snapshot_cursor_that_stopped_before_the_prompt_merges_the_late_note() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (page, _stream, _) = snapshot_with_prompt_at_the_tail(&path);
    append(&path, &image_note_line("n1", "p1", "pr1"));

    let (reopened, _) = open(&path, AgentKind::Claude, 10, None, page.cursor.as_deref()).unwrap();

    assert_eq!(reopened.messages.len(), 1);
    assert!(reopened.messages[0].contains("[Image: source: /cache/1.png]"));
}

#[test]
fn a_snapshot_prompt_whose_note_never_comes_is_settled_without_getting_stuck() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (_page, mut stream, _) = snapshot_with_prompt_at_the_tail(&path);

    let page = settle(&path, &mut stream).unwrap().expect("快照扣住的 prompt 終究會放出");

    assert_eq!(page.messages.len(), 1);
    assert_eq!(cursor_offset(&page), file_len(&path));
}

#[test]
fn a_cursor_from_another_host_version_is_read_again_from_the_start_for_every_agent() {
    let folder = tempfile::tempdir().unwrap();
    let recorded: Value = serde_json::from_str(include_str!("../../../../protocol/agent-transcript-cases.json")).unwrap();
    for agent in AgentKind::ALL {
        let dialect = match agent {
            AgentKind::Claude => None,
            AgentKind::Codex => Some("codex"),
            AgentKind::Grok => Some("grok"),
            AgentKind::Antigravity => Some("antigravity"),
            AgentKind::Pi | AgentKind::Omp => Some("pi-journal"),
        };
        let content = dialect.map_or_else(
            || linked_user_line("u1", "第一句"),
            |dialect| {
                let cases = recorded["cases"].as_array().unwrap();
                lines_of(cases.iter().find(|case| case["agent"] == dialect).unwrap()).join("\n") + "\n"
            },
        );
        let path = folder.path().join(format!("{agent:?}.jsonl"));
        std::fs::write(&path, content).unwrap();
        let (first, _) = snapshot(&path, agent, 1_000, None).unwrap();
        assert!(!first.messages.is_empty(), "{agent:?}");
        let cursor = first.cursor.unwrap();

        let (same_version, _) = open(&path, agent, 1_000, None, Some(&cursor)).unwrap();
        assert_eq!((same_version.reset, same_version.messages.len()), (false, 0), "{agent:?}");

        let unversioned = cursor.rsplit('~').next().unwrap();
        for earlier in [unversioned.to_owned(), format!("0.31.0-beta.121~{unversioned}")] {
            let (opened, _) = open(&path, agent, 1_000, None, Some(&earlier)).unwrap();
            let older = older(&path, agent, &earlier, 1_000, None).unwrap();

            for page in [opened, older] {
                assert!(page.reset, "{agent:?} {earlier}");
                assert_eq!(page.messages, first.messages, "{agent:?} {earlier}");
            }
        }
    }
}

#[test]
fn an_older_page_never_holds_back_its_last_prompt() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    std::fs::write(&path, linked_user_line("u0", "之前的話")).unwrap();
    append(&path, &image_prompt_line("p1", "u0", "pr1"));
    let end = file_len(&path);
    append(&path, &linked_user_line("u1", "後來的話"));
    let cursor = cursor_at(&path, end, None).unwrap();

    let page = older(&path, AgentKind::Claude, &cursor, 10, None).unwrap();

    assert_eq!(page.messages.len(), 2, "往前翻的視窗尾端不等註記,一律放出");
}

#[test]
fn older_with_an_invalid_cursor_falls_back_to_a_snapshot_that_keeps_the_tail_prompt() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (_page, _stream, _) = snapshot_with_prompt_at_the_tail(&path);

    let page = older(&path, AgentKind::Claude, "not-a-cursor", 10, None).unwrap();

    assert!(page.reset);
    assert_eq!(page.messages.len(), 2, "沒有人會補送被扣住的 prompt,fallback 的 reset 頁要帶著它");
}

#[test]
fn the_follow_loop_settles_a_held_prompt_only_after_one_idle_tick() {
    use crate::follow::Source;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (_held, stream, _) = stream_after_first_line(&path);
    let mut source = ConversationSource::new(path.clone(), AgentKind::Claude, stream, 10, None);

    let first = source.check();
    let second = source.check();
    let third = source.check();

    assert!(matches!(first, Check::Quiet { caught_up: true }), "第一次 Idle 只是寬限");
    let Check::Push { message, .. } = second else {
        panic!("寬限一次之後放出 prompt");
    };
    assert!(format!("{message:?}").contains("這張圖是什麼"));
    assert!(matches!(third, Check::Quiet { .. }));
}

// MARK: - 分支追蹤穿過鏈尾之後的 system 行(#340)

fn chain_line(kind: &str, uuid: &str, parent: Option<&str>, text: &str) -> String {
    let content: Value = if kind == "assistant" {
        json!([{"type": "text", "text": text}])
    } else {
        json!(text)
    };
    json!({"type": kind, "uuid": uuid, "parentUuid": parent, "message": {"role": kind, "content": content}}).to_string() + "\n"
}

fn system_line(subtype: &str, uuid: &str, parent: &str) -> String {
    json!({"type": "system", "subtype": subtype, "uuid": uuid, "parentUuid": parent}).to_string() + "\n"
}

/// 鏈尾是 assistant,後面串著 turn_duration → away_summary。
fn session_ending_in_system_lines() -> String {
    chain_line("user", "u1", None, "第一句")
        + &chain_line("assistant", "a1", Some("u1"), "第一個回覆")
        + &system_line("turn_duration", "t1", "a1")
        + &system_line("away_summary", "s1", "t1")
}

/// 頁裡每則訊息是否含對應的文字(依序一一對應)。
fn carries_texts(page: &ConversationPage, texts: &[&str]) -> bool {
    page.messages.len() == texts.len() && page.messages.iter().zip(texts).all(|(message, text)| message.contains(text))
}

#[test]
fn a_prompt_after_trailing_system_lines_is_an_increment_not_a_rewind() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    std::fs::write(&path, session_ending_in_system_lines()).unwrap();
    let (_, mut stream) = snapshot(&path, AgentKind::Claude, 10, None).unwrap();
    append(
        &path,
        &(chain_line("user", "u2", Some("s1"), "接續的問題") + &chain_line("assistant", "a2", Some("u2"), "接續的回覆")),
    );

    let Advance::Page(page) = advance(&path, AgentKind::Claude, &mut stream) else {
        panic!("接在 away_summary 後的 prompt 被誤判成 rewind");
    };

    assert!(!page.reset);
    assert!(carries_texts(&page, &["接續的問題", "接續的回覆"]), "{:?}", page.messages);
}

#[test]
fn resuming_from_a_cursor_after_trailing_system_lines_does_not_reset() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    std::fs::write(&path, session_ending_in_system_lines()).unwrap();
    let offset = file_len(&path);
    append(
        &path,
        &(chain_line("user", "u2", Some("s1"), "接續的問題") + &chain_line("assistant", "a2", Some("u2"), "接續的回覆")),
    );
    let (head, anchor) = identity_at(&path, offset).unwrap();

    let (page, _) = resume(&path, AgentKind::Claude, 10, None, offset, head, anchor).unwrap();

    assert!(!page.reset, "帶游標接續時被誤判成 rewind");
    assert!(carries_texts(&page, &["接續的問題", "接續的回覆"]), "{:?}", page.messages);
}

#[test]
fn a_prompt_attached_to_an_earlier_line_still_restarts_after_trailing_system_lines() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    std::fs::write(
        &path,
        session_ending_in_system_lines()
            + &chain_line("user", "u2", Some("s1"), "第二句")
            + &chain_line("assistant", "a2", Some("u2"), "第二個回覆")
            + &system_line("turn_duration", "t2", "a2"),
    )
    .unwrap();
    let (_, mut stream) = snapshot(&path, AgentKind::Claude, 10, None).unwrap();
    append(&path, &chain_line("user", "u2b", Some("a1"), "改寫的第二句"));

    assert!(
        matches!(advance(&path, AgentKind::Claude, &mut stream), Advance::Restart),
        "真正的 rewind 要重設"
    );
}

// MARK: - 提問的結構化答案(raychiutw/purrdr.host#342):呼叫與結果分在不同頁、不同批次

fn call_line(uuid: &str, parent: &str, call_id: &str, tool: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "version": "2.1.348", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": call_id, "name": tool, "input": {"questions": []}}]}})
    .to_string()
        + "\n"
}

fn result_line(uuid: &str, parent: &str, call_id: &str, text: &str, tool_use_result: Value) -> String {
    json!({"type": "user", "uuid": uuid, "parentUuid": parent, "version": "2.1.348", "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": call_id, "content": text}]}, "toolUseResult": tool_use_result})
    .to_string()
        + "\n"
}

/// 結構化答案(只有 toolUseResult.answers,文字是未知措辭)。
fn answers_object() -> Value {
    json!({"questions": [{"question": "選哪個?", "header": "H", "multiSelect": false, "options": [{"label": "甲", "description": "d"}, {"label": "乙", "description": "d"}]}], "answers": {"選哪個?": "乙"}})
}

/// 一個提問的呼叫,接著 `gap` 行閒聊,再接它的結果;回傳 (檔案內容, 結果的 uuid, 最後一行的 uuid)。
fn session_with_question(tool: &str, gap: usize, text: &str, tool_use_result: Value) -> (String, String) {
    let mut content = chain_line("user", "u0", None, "開始");
    content += &call_line("c0", "u0", "toolu_q1", tool);
    let mut parent = "c0".to_owned();
    for index in 0..gap {
        let uuid = format!("f{index}");
        content += &chain_line(if index % 2 == 0 { "user" } else { "assistant" }, &uuid, Some(&parent), "閒聊");
        parent = uuid;
    }
    content += &result_line("r0", &parent, "toolu_q1", text, tool_use_result);
    (content, "r0".to_owned())
}

fn result_message(pages: &[&ConversationPage]) -> Option<Value> {
    pages
        .iter()
        .flat_map(|page| &page.messages)
        .map(|message| serde_json::from_str::<Value>(message).unwrap())
        .find(|message| {
            message["parts"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "toolResult"))
        })
}

#[test]
fn a_snapshot_starting_at_the_result_still_knows_the_call_was_a_question() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (content, _) = session_with_question("AskUserQuestion", 40, "Done. Carry on.", answers_object());
    std::fs::write(&path, content).unwrap();

    // 視窗最少 16 行,呼叫在第 2 行、結果在最後一行:呼叫不在這一頁。
    let (page, _) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();

    let message = result_message(&[&page]).expect("快照含結果");
    let part = message["parts"].as_array().unwrap().iter().find(|part| part["type"] == "toolResult").unwrap();
    assert_eq!(part["outcome"], "answered", "{part}");
    assert_eq!(part["answers"], json!([{"question": "選哪個?", "selected": ["乙"]}]));
}

#[test]
fn an_older_page_holding_the_result_still_knows_the_call_was_a_question() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    // 結果之前 40 行閒聊把呼叫擠到更早;結果之後再 40 行閒聊,讓結果落在往前翻的那一頁。
    let (mut content, last) = session_with_question("AskUserQuestion", 40, "Done. Carry on.", answers_object());
    let mut parent = last;
    for index in 0..40 {
        let uuid = format!("t{index}");
        content += &chain_line(if index % 2 == 0 { "assistant" } else { "user" }, &uuid, Some(&parent), "尾巴");
        parent = uuid;
    }
    std::fs::write(&path, content).unwrap();

    let (first, _) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();
    assert!(result_message(&[&first]).is_none(), "結果不該在最新一頁");
    let mut cursor = first.older_cursor.clone();
    let mut found = None;
    while let Some(next) = cursor {
        let page = older(&path, AgentKind::Claude, &next, 1, None).unwrap();
        found = result_message(&[&page]);
        if found.is_some() {
            break;
        }
        cursor = page.older_cursor.clone();
    }
    let message = found.expect("往前翻到含結果的那一頁");
    let part = message["parts"].as_array().unwrap().iter().find(|part| part["type"] == "toolResult").unwrap();
    assert_eq!(part["outcome"], "answered", "{part}");
}

#[test]
fn an_increment_carrying_the_result_knows_the_call_from_an_earlier_page() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    // 快照時結果還沒寫;呼叫在快照視窗之外(前面有 40 行閒聊)。
    let mut content = chain_line("user", "u0", None, "開始");
    content += &call_line("c0", "u0", "toolu_q1", "AskUserQuestion");
    let mut parent = "c0".to_owned();
    for index in 0..40 {
        let uuid = format!("f{index}");
        content += &chain_line(if index % 2 == 0 { "user" } else { "assistant" }, &uuid, Some(&parent), "閒聊");
        parent = uuid;
    }
    std::fs::write(&path, content).unwrap();
    let (_, mut stream) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();
    append(&path, &result_line("r0", &parent, "toolu_q1", "Done. Carry on.", answers_object()));

    let Advance::Page(page) = advance(&path, AgentKind::Claude, &mut stream) else {
        panic!("應該有增量");
    };

    let message = result_message(&[&page]).expect("增量含結果");
    let part = message["parts"].as_array().unwrap().iter().find(|part| part["type"] == "toolResult").unwrap();
    assert_eq!(part["outcome"], "answered", "{part}");
}

#[test]
fn results_of_other_tools_are_never_read_as_question_answers() {
    // Read 的結果文字剛好含提問結果的那句話,同一行還有 answers 物件:都不是提問,不帶 outcome 與 answers。
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (content, _) = session_with_question(
        "Read",
        40,
        "文件寫著:Your questions have been answered: \"Q\"=\"A\". You can now continue",
        answers_object(),
    );
    std::fs::write(&path, content).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();

    let message = result_message(&[&page]).expect("快照含結果");
    let part = message["parts"].as_array().unwrap().iter().find(|part| part["type"] == "toolResult").unwrap();
    assert!(part.get("outcome").is_none() && part.get("answers").is_none(), "{part}");
}

const LAUNCHED: &str = "Async agent launched successfully.\nagentId: ab12cd34 (internal ID)\nThe agent is working in the background.";

fn tool_result_part(page: &ConversationPage) -> Value {
    let message = result_message(&[page]).expect("快照含結果");
    message["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["type"] == "toolResult")
        .unwrap()
        .clone()
}

#[test]
fn a_snapshot_starting_at_the_result_still_knows_the_call_was_a_delegation() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (content, _) = session_with_question("Agent", 40, LAUNCHED, json!({}));
    std::fs::write(&path, content).unwrap();

    // 呼叫在第 2 行、不在這一頁:要回頭查工具名。
    let (page, _) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();

    let part = tool_result_part(&page);
    assert_eq!(part["delegation"]["outcome"], "async_launched", "{part}");
    assert_eq!(part["delegation"]["agentId"], "ab12cd34");
}

fn first_part_of_type(page: &ConversationPage, kind: &str) -> Value {
    page.messages
        .iter()
        .map(|message| serde_json::from_str::<Value>(message).unwrap())
        .flat_map(|message| message["parts"].as_array().cloned().unwrap_or_default())
        .find(|part| part["type"] == kind)
        .unwrap_or_else(|| panic!("沒有 {kind} 片段"))
}

#[test]
fn a_tool_call_carries_the_display_name_the_host_made() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (content, _) = session_with_question("mcp__github__create_issue", 0, "ok", json!({}));
    std::fs::write(&path, content).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Claude, 10, None).unwrap();

    let call = first_part_of_type(&page, "toolCall");
    assert_eq!(call["name"], "mcp__github__create_issue", "原本的名稱不變:{call}");
    assert_eq!(call["displayName"], "github create_issue", "{call}");
}

#[test]
fn a_delegation_card_carries_the_model_display_name() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let mut content = chain_line("user", "u0", None, "開始");
    content += &json!({"type": "assistant", "uuid": "c0", "parentUuid": "u0", "version": "2.1.348", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "toolu_d1", "name": "Agent", "input": {"description": "查", "subagent_type": "Explore", "model": "claude-sonnet-4-20250514", "prompt": "x"}}]}})
    .to_string();
    content += "\n";
    std::fs::write(&path, content).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Claude, 10, None).unwrap();

    let card = first_part_of_type(&page, "delegation");
    assert_eq!(card["model"], "claude-sonnet-4-20250514");
    assert_eq!(card["modelDisplay"], "Sonnet 4", "{card}");
}

#[test]
fn a_delegation_card_without_a_model_has_no_model_display() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let mut content = chain_line("user", "u0", None, "開始");
    content += &json!({"type": "assistant", "uuid": "c0", "parentUuid": "u0", "version": "2.1.348", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "toolu_d1", "name": "Agent", "input": {"description": "查", "prompt": "x"}}]}})
    .to_string();
    content += "\n";
    std::fs::write(&path, content).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Claude, 10, None).unwrap();

    assert!(first_part_of_type(&page, "delegation").get("modelDisplay").is_none());
}

#[test]
fn a_snapshot_starting_at_the_result_does_not_tag_another_tool_as_a_delegation() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.jsonl");
    let (content, _) = session_with_question("Bash", 40, LAUNCHED, json!({}));
    std::fs::write(&path, content).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Claude, 1, None).unwrap();

    assert!(tool_result_part(&page).get("delegation").is_none());
}

fn codex_line(payload: Value) -> String {
    format!(
        "{}\n",
        json!({"timestamp": "2026-12-19T14:46:00.000Z", "type": "response_item", "payload": payload})
    )
}

fn codex_question_session(filler: usize) -> String {
    let mut content = codex_line(json!({"type": "function_call", "name": "request_user_input_async", "call_id": "call_q1",
        "arguments": "{\"questions\":[{\"title\":\"Pick?\",\"options\":[\"A\",\"B\"]}]}"}));
    for index in 0..filler {
        content += &codex_line(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": format!("閒聊 {index}")}]}));
    }
    content
}

fn accepted_line() -> String {
    codex_line(json!({"type": "function_call_output", "call_id": "call_q1", "output": "{\"accepted\":true}"}))
}

fn reply_line() -> String {
    let body = json!([{"answer": "B", "question": "Pick?", "questionItemId": "[\"request_user_input_async\",\"call_q1\",0]"}]).to_string();
    codex_line(
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": format!("<send_user_message_question_reply>\n{body}\n</send_user_message_question_reply>")}]}),
    )
}

fn tool_results(page: &ConversationPage) -> Vec<Value> {
    page.messages
        .iter()
        .flat_map(|message| serde_json::from_str::<Value>(message).unwrap()["parts"].as_array().unwrap().clone())
        .filter(|part| part["type"] == "toolResult")
        .collect()
}

#[test]
fn a_codex_snapshot_without_the_call_still_drops_the_accepted_ack() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("rollout.jsonl");
    // 呼叫被 40 行閒聊擠出視窗,視窗裡有 accepted 與回覆。
    std::fs::write(&path, codex_question_session(3000) + &accepted_line() + &reply_line()).unwrap();

    let (page, _) = snapshot(&path, AgentKind::Codex, 2, None).unwrap();

    let results = tool_results(&page);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["answers"], json!([{"question": "Pick?", "selected": ["B"]}]));
}

#[test]
fn a_codex_increment_with_the_ack_and_no_call_in_hand_keeps_the_call_pending() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("rollout.jsonl");
    std::fs::write(&path, codex_question_session(40)).unwrap();
    let (_, mut stream) = snapshot(&path, AgentKind::Codex, 1, None).unwrap();
    append(&path, &accepted_line());

    // 只有 accepted:沒有任何 toolResult,呼叫維持進行中。
    if let Advance::Page(page) = advance(&path, AgentKind::Codex, &mut stream) {
        assert!(tool_results(&page).is_empty(), "{:?}", tool_results(&page));
    }
    append(&path, &reply_line());
    let Advance::Page(page) = advance(&path, AgentKind::Codex, &mut stream) else {
        panic!("應該有增量");
    };
    assert_eq!(tool_results(&page).len(), 1);
}

#[test]
fn a_codex_older_page_holding_the_reply_has_exactly_one_result_for_the_question() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("rollout.jsonl");
    // 呼叫在最前面,接著閒聊、accepted、回覆,最後再 40 行閒聊,讓回覆落在往前翻的頁。
    let mut content = codex_question_session(40) + &accepted_line() + &reply_line();
    for index in 0..40 {
        content += &codex_line(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": format!("尾巴 {index}")}]}));
    }
    std::fs::write(&path, content).unwrap();

    let (first, _) = snapshot(&path, AgentKind::Codex, 1, None).unwrap();
    let mut results = tool_results(&first);
    let mut cursor = first.older_cursor.clone();
    while let Some(next) = cursor {
        let page = older(&path, AgentKind::Codex, &next, 1, None).unwrap();
        results.extend(tool_results(&page));
        cursor = page.older_cursor.clone();
    }
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(
        results[0]["answers"],
        json!([{"question": "Pick?", "selected": ["B"]}]),
        "往前翻的頁看不到呼叫時維持所選"
    );
}

/// 閒置時切模型寫進紀錄的名稱帶反引號(2.1.356 實測);名稱裡不能留著。
#[test]
fn backticks_around_the_model_name_are_dropped() {
    assert_eq!(
        parse_command_output("Set model to `Sonnet 5.6` for this session only"),
        Some(CommandOutput::Model {
            name: "Sonnet 5.6".to_owned(),
            session_only: true
        })
    );
}

/// 子 Agent 的訊息不算:它安靜不代表主 Agent 沒有回覆,它說話也不代表主 Agent 有。
#[test]
fn only_the_main_agents_last_reply_says_there_is_nothing_to_say() {
    let reply = |kind: &str, is_sidechain: bool| json!({"role": "assistant", "isSidechain": is_sidechain, "parts": [{"type": kind, "text": "好"}]}).to_string();
    let is_quiet = |messages: &[String]| {
        ends_quietly(&ConversationPage {
            messages: messages.to_vec(),
            ..ended_page()
        })
    };

    assert!(is_quiet(&[reply("text", false), reply("quiet", false), reply("text", true)]));
    assert!(!is_quiet(&[reply("text", false), reply("quiet", true)]));
}

#[test]
fn a_page_never_separates_a_codex_command_from_its_output() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("rollout.jsonl");
    let ran = |second: u32, command: &str| {
        let item = json!({
            "type": "CommandExecution", "source": "user_shell", "command": ["/bin/zsh", "-lc", command],
            "aggregated_output": format!("{command} 的輸出"), "exit_code": 0,
        });
        json!({
            "timestamp": format!("2026-12-31T12:30:{second:02}.000Z"), "type": "event_msg",
            "payload": {"type": "item_completed", "item": item},
        })
        .to_string()
    };
    std::fs::write(&path, format!("{}\n{}\n", ran(1, "first"), ran(2, "second"))).unwrap();
    let kinds = |page: &ConversationPage| -> Vec<String> {
        let parts = page
            .messages
            .iter()
            .map(|message| serde_json::from_str::<Value>(message).unwrap()["parts"][0].clone());
        parts
            .map(|part| {
                format!(
                    "{} {}",
                    part["type"].as_str().unwrap(),
                    part["command"].as_str().or(part["stdout"].as_str()).unwrap()
                )
            })
            .collect()
    };

    let (latest, _) = snapshot(&path, AgentKind::Codex, 1, None).unwrap();
    assert_eq!(kinds(&latest), ["shellInput second", "shellOutput second 的輸出"]);

    let earlier = older(&path, AgentKind::Codex, latest.older_cursor.as_deref().unwrap(), 1, None).unwrap();
    assert_eq!(kinds(&earlier), ["shellInput first", "shellOutput first 的輸出"]);
}
