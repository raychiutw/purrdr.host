//! `Transcript` 的單元測試:從公開介面(`feed`／`settle`)觀察圖片註記併回與分支重啟。

use serde_json::json;

use super::*;

const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEElEQVR4nGNgqPiPHQ0tCQBiJF3BTx0fIwAAAABJRU5ErkJggg==";
const NOTE_PATH: &str = "/cache/1.png";
const NOTE_TEXT: &str = "[Image: source: /cache/1.png]";
const PROMPT_TEXT: &str = "[Image #1] 這張圖是什麼";

fn text_line(kind: &str, uuid: &str, parent: Option<&str>, text: &str) -> String {
    let message = if kind == "assistant" {
        json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
    } else {
        json!({"role": "user", "content": text})
    };
    json!({"type": kind, "uuid": uuid, "parentUuid": parent, "message": message}).to_string()
}

fn image_prompt(uuid: &str, parent: Option<&str>, prompt_id: &str) -> String {
    json!({
        "type": "user", "uuid": uuid, "parentUuid": parent, "promptId": prompt_id,
        "message": {"role": "user", "content": [
            {"type": "text", "text": PROMPT_TEXT},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PIXEL}},
        ]},
    })
    .to_string()
}

fn image_note(uuid: &str, parent: &str, prompt_id: &str, path: &str) -> String {
    json!({
        "type": "user", "uuid": uuid, "parentUuid": parent, "promptId": prompt_id, "isMeta": true,
        "message": {"role": "user", "content": [{"type": "text", "text": format!("[Image: source: {path}]")}]},
    })
    .to_string()
}

fn progress_line(uuid: &str, parent: &str) -> String {
    json!({"type": "progress", "uuid": uuid, "parentUuid": parent}).to_string()
}

fn refs(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

fn claude() -> Transcript {
    Transcript::new(AgentKind::Claude, Options::default())
}

fn ids(feed: &Feed) -> Vec<&str> {
    feed.messages.iter().map(|(_, message)| message.id.as_str()).collect()
}

fn texts(message: &TranscriptMessage) -> Vec<String> {
    message
        .parts
        .iter()
        .map(|part| match part {
            TranscriptPart::Text { text } => text.clone(),
            TranscriptPart::Images { count } => format!("images:{count}"),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_note_in_the_same_batch_is_merged_before_the_images_part() {
    let lines = [image_prompt("p1", None, "pr1"), image_note("n1", "p1", "pr1", NOTE_PATH)];
    let mut transcript = claude();

    let feed = transcript.feed(Span::Append, &refs(&lines));

    assert_eq!(ids(&feed), ["p1"]);
    assert_eq!(texts(&feed.messages[0].1), [PROMPT_TEXT, NOTE_TEXT, "images:1"]);
    assert_eq!(feed.resume, Resume::End);
}

#[test]
fn a_prompt_is_held_back_until_its_note_arrives_in_a_later_batch() {
    let mut transcript = claude();
    let first = [image_prompt("p1", None, "pr1")];
    let second = [image_note("n1", "p1", "pr1", NOTE_PATH)];

    let held = transcript.feed(Span::Append, &refs(&first));
    let released = transcript.feed(Span::Append, &refs(&second));

    assert!(held.messages.is_empty(), "note 還沒到,prompt 先不送");
    assert_eq!(ids(&released), ["p1"], "只送一次,而且是合併後的那一則");
    assert_eq!(texts(&released.messages[0].1), [PROMPT_TEXT, NOTE_TEXT, "images:1"]);
    assert_eq!(released.resume, Resume::End);
}

#[test]
fn the_resume_line_is_the_held_prompt_and_stays_put_while_it_is_still_held() {
    let mut transcript = claude();
    let first = [text_line("user", "u0", None, "之前的話"), image_prompt("p1", Some("u0"), "pr1")];
    let quiet = [progress_line("g1", "p1")];

    let held = transcript.feed(Span::Append, &refs(&first));
    let still = transcript.feed(Span::Append, &refs(&quiet));

    assert_eq!(ids(&held), ["u0"]);
    assert_eq!(held.resume, Resume::Line(1), "重讀要從 prompt 那行開始");
    assert!(still.messages.is_empty());
    assert_eq!(still.resume, Resume::Unmoved, "prompt 在更早的批次:已送出的位置不能動");
}

#[test]
fn the_next_user_or_assistant_line_releases_the_prompt_before_itself() {
    let mut transcript = claude();
    let first = [image_prompt("p1", None, "pr1")];
    let second = [text_line("assistant", "a1", Some("p1"), "看不到圖")];

    transcript.feed(Span::Append, &refs(&first));
    let feed = transcript.feed(Span::Append, &refs(&second));

    assert_eq!(ids(&feed), ["p1", "a1"], "順序維持");
    assert_eq!(texts(&feed.messages[0].1), [PROMPT_TEXT, "images:1"]);
    assert_eq!(feed.resume, Resume::End);
}

#[test]
fn settle_releases_an_unmatched_prompt_and_a_later_note_is_dropped() {
    let mut transcript = claude();
    let first = [image_prompt("p1", None, "pr1")];
    let late = [image_note("n1", "p1", "pr1", NOTE_PATH)];

    transcript.feed(Span::Append, &refs(&first));
    let settled = transcript.settle();
    let after = transcript.feed(Span::Append, &refs(&late));

    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].1.id, "p1");
    assert_eq!(texts(&settled[0].1), [PROMPT_TEXT, "images:1"]);
    assert!(transcript.settle().is_empty(), "放出去的不再放第二次");
    assert!(after.messages.is_empty(), "settle 之後才到的 note 照舊丟掉");
}

#[test]
fn a_rewind_while_a_prompt_is_held_restarts() {
    let mut transcript = claude();
    let seed = [text_line("user", "u1", None, "第一句"), text_line("assistant", "a1", Some("u1"), "回覆")];
    let held = [image_prompt("p1", Some("a1"), "pr1")];
    let rewind = [text_line("user", "u2", Some("u1"), "改問別的")];

    transcript.feed(Span::Window, &refs(&seed));
    transcript.feed(Span::Append, &refs(&held));
    let feed = transcript.feed(Span::Append, &refs(&rewind));

    assert!(feed.restart);
    assert!(feed.messages.is_empty());
}

#[test]
fn a_window_holds_its_last_prompt_until_the_note_or_settle() {
    let lines = [image_prompt("p1", None, "pr1")];
    let mut transcript = claude();

    let feed = transcript.feed(Span::Window, &refs(&lines));

    assert!(feed.messages.is_empty(), "註記可能還沒寫進檔案,視窗尾端的 prompt 要扣住");
    assert_eq!(feed.resume, Resume::Line(0));
    let settled = transcript.settle();
    assert_eq!(settled.len(), 1, "註記永遠不來也終究會放出");
    assert_eq!(settled[0].1.id, "p1");
}

#[test]
fn feed_complete_releases_the_trailing_prompt() {
    let lines = [image_prompt("p1", None, "pr1")];
    let mut transcript = claude();

    let messages = transcript.feed_complete(&refs(&lines));

    assert_eq!(messages.len(), 1);
    assert!(!transcript.has_held());
}

#[test]
fn a_window_prompt_followed_by_its_note_in_the_same_window_is_merged() {
    let lines = [image_prompt("p1", None, "pr1"), image_note("n1", "p1", "pr1", NOTE_PATH)];
    let mut transcript = claude();

    let feed = transcript.feed(Span::Window, &refs(&lines));

    assert_eq!(ids(&feed), ["p1"]);
    assert_eq!(texts(&feed.messages[0].1), [PROMPT_TEXT, NOTE_TEXT, "images:1"]);
    assert_eq!(feed.resume, Resume::End);
}

#[test]
fn other_agents_are_parsed_line_by_line_without_holding_or_restarting() {
    let line = json!({"type": "message", "message": {"role": "user", "content": "hi"}}).to_string();
    let mut transcript = Transcript::new(AgentKind::Pi, Options::default());

    let feed = transcript.feed(Span::Append, &[line.as_str()]);

    assert_eq!(feed.messages.len(), 1);
    assert!(!feed.restart);
    assert_eq!(feed.resume, Resume::End);
    assert!(transcript.settle().is_empty());
}

/// 共用案例(`protocol/claude-transcript-cases.json`)裡帶 `batches` 的:lines 依批次一批一批追加(`Span::Append`),
/// 涵蓋 prompt 被扣住、註記在後一批才到(#241);`settle` 為真時最後再放出還在等的 prompt。
#[test]
fn the_shared_cases_with_batches_hold_back_and_merge_like_the_expected_messages() {
    let file: serde_json::Value = serde_json::from_str(include_str!("../../../../protocol/claude-transcript-cases.json")).unwrap();
    let cases: Vec<&serde_json::Value> = file["cases"].as_array().unwrap().iter().filter(|case| case.get("batches").is_some()).collect();
    assert!(cases.len() >= 2, "共用案例要有分批到達的案例(#241)");
    for case in cases {
        let batches: Vec<Vec<&str>> = case["batches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|batch| batch.as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect())
            .collect();
        let flattened: Vec<&str> = batches.iter().flatten().copied().collect();
        let lines: Vec<&str> = case["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect();
        assert_eq!(flattened, lines, "{}: batches 接起來要等於 lines", case["name"]);

        let mut transcript = claude();
        let mut messages = Vec::new();
        for batch in &batches {
            messages.extend(transcript.feed(Span::Append, batch).messages.into_iter().map(|(_, message)| message));
        }
        if case["settle"].as_bool().unwrap_or(false) {
            messages.extend(transcript.settle().into_iter().map(|(_, message)| message));
        }
        let wire: Vec<serde_json::Value> = messages.iter().map(crate::message_text::with_display_fields).collect();
        assert_eq!(serde_json::Value::Array(wire), case["messages"], "{}", case["name"]);
    }
}

#[test]
fn declined_question_is_recognized_when_call_and_result_arrive_in_different_batches() {
    // 提問的呼叫在快照裡、拒絕結果在之後的增量裡:呼叫 id 要跨批次記得(raychiutw/purrdr.host#342)。
    let call = json!({"type": "assistant", "uuid": "a1", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "q1", "name": "AskUserQuestion", "input": {"questions": []}}]}})
    .to_string();
    let rejection = json!({"type": "user", "uuid": "u1", "parentUuid": "a1", "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "q1", "is_error": true, "content": "The user doesn't want to proceed with this tool use."}]}})
    .to_string();
    let mut transcript = Transcript::new(AgentKind::Claude, Options::default());
    transcript.feed(Span::Window, &[call.as_str()]);
    let feed = transcript.feed(Span::Append, &[rejection.as_str()]);
    let outcome = feed.messages.iter().flat_map(|(_, message)| &message.parts).find_map(|part| match part {
        TranscriptPart::ToolResult { outcome, .. } => *outcome,
        _ => None,
    });
    assert_eq!(outcome, Some(question_result::QuestionOutcome::Declined));
}

/// 實機 Claude Code 2.1.352 出問題那則(prompt 行加 isMeta 來源註記行,`/指令` 開頭)原樣重放。
const REAL_IMAGE_PROMPT: &str = include_str!("fixtures/claude-2.1.352-image-prompt.jsonl");

fn replayed_wire(hold: bool) -> Vec<serde_json::Value> {
    let lines: Vec<&str> = REAL_IMAGE_PROMPT.lines().collect();
    let mut transcript = claude();
    let span = Span::Append;
    let mut feed = transcript.feed(span, &lines);
    if hold {
        feed.messages.extend(transcript.feed(Span::Append, &[]).messages);
    }
    feed.messages
        .iter()
        .map(|(_, message)| crate::message_text::with_display_fields(message))
        .collect()
}

#[test]
fn real_claude_image_prompt_gets_the_path_in_uploads() {
    let wire = replayed_wire(false);
    assert_eq!(wire.len(), 1, "prompt 與註記應併成一則: {wire:#?}");
    let uploads = &wire[0]["uploads"];
    assert_eq!(uploads["state"], "found", "{wire:#?}");
    assert_eq!(
        uploads["items"][0]["path"], "/var/folders/v1/f5qymxhn70nggfvsppgwhnnh0000gn/T/purrdr-uploads-501/mxu9kkug-rq6k896f.jpg",
        "{wire:#?}"
    );
    assert_eq!(uploads["text"], "/mattpocock-skills:to-spec 聊天訊息常壓增加選單 複製 選擇 分享", "{wire:#?}");
}

fn wire_of(feeds: Vec<Feed>) -> Vec<serde_json::Value> {
    feeds
        .iter()
        .flat_map(|feed| feed.messages.iter())
        .map(|(_, message)| crate::message_text::with_display_fields(message))
        .collect()
}

#[test]
fn real_prompt_and_note_split_across_append_batches() {
    let lines: Vec<&str> = REAL_IMAGE_PROMPT.lines().collect();
    let mut transcript = claude();
    let first = transcript.feed(Span::Append, &lines[..1]);
    let second = transcript.feed(Span::Append, &lines[1..]);
    let wire = wire_of(vec![first, second]);
    assert_eq!(wire.len(), 1, "{wire:#?}");
    assert_eq!(wire[0]["uploads"]["state"], "found", "{wire:#?}");
    assert_eq!(wire[0]["uploads"]["items"][0]["kind"], "image", "{wire:#?}");
}

#[test]
fn real_prompt_alone_in_a_window_snapshot_is_settled_without_note() {
    // 快照(Window)只讀到 prompt、註記還沒寫進檔案:prompt 被放出,uploads 是什麼?
    let lines: Vec<&str> = REAL_IMAGE_PROMPT.lines().collect();
    let mut transcript = claude();
    let mut feeds = vec![transcript.feed(Span::Window, &lines[..1])];
    feeds.push(transcript.feed(Span::Append, &lines[1..]));
    let wire = wire_of(feeds);
    eprintln!("{wire:#?}");
    assert!(
        wire.iter().any(|m| m["uploads"]["items"][0]["path"].is_string()),
        "註記晚到後,沒有任何訊息帶到圖片路徑: {wire:#?}"
    );
}

#[test]
fn real_window_with_both_lines() {
    let lines: Vec<&str> = REAL_IMAGE_PROMPT.lines().collect();
    let mut transcript = claude();
    let wire = wire_of(vec![transcript.feed(Span::Window, &lines)]);
    assert_eq!(wire[0]["uploads"]["items"][0]["kind"], "image", "{wire:#?}");
}
