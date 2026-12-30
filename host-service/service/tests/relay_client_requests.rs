//! 中繼 client 接收與回答核准和提問:只用 client 的公開介面,對面是行程內真的主機服務加假中繼。
//! hook 由測試扮演;沒有 hook 的那些由主機讀假 herdr 的畫面判讀。

use crate::question_answer::{HookCall, answered_line, fruit_and_tea_answers, hook_decision, two_questions};
use crate::relay_client_operations::herdr_with;
use crate::screen_requests::{CLAUDE_BASH, CLAUDE_MULTI, CLAUDE_OTHER, GatedPacing, options, pane_read};
use crate::support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::claude_hook::input_digest;
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::screen_requests::Pause;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{
    AgentRequest, AnswerOutcome, Approval, Capability, CloseReason, Completeness, Connection, Decision, Error, OptionEffect, PreviewKind, QuestionReply,
    Questions, Reply, RequestChange, RequestContent, RequestId, Requests,
};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};
use tempfile::TempDir;

const SESSION: &str = "00000000-0000-0000-0000-000000000001";

/// 主機與它的家目錄;hook 由測試扮演。
struct Hooks {
    host: RelayHost,
    home: TempDir,
}

impl Hooks {
    async fn start() -> Hooks {
        Hooks::start_with(|config| config).await
    }

    async fn start_with(configure: impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static) -> Hooks {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let directory = home.path().to_owned();
        let host = RelayHost::start_with(herdr, move |config| {
            configure(HostServiceConfig {
                transcripts: TranscriptEnvironment {
                    home: Some(directory.clone()),
                    ..TranscriptEnvironment::default()
                },
                ..config
            })
        })
        .await;
        Hooks { host, home }
    }

    fn transcript(&self) -> PathBuf {
        self.home
            .path()
            .join(format!(".claude/projects/-Users-demo-Projects-garden-journal/{SESSION}.jsonl"))
    }

    fn write_transcript(&self, line: &Value) {
        std::fs::create_dir_all(self.transcript().parent().unwrap()).unwrap();
        std::fs::write(self.transcript(), format!("{line}\n")).unwrap();
    }

    async fn call(&self, path: &str, body: Value) -> HookCall {
        let mut message = json!({"session_id": SESSION, "transcript_path": self.transcript().to_string_lossy(), "pane_id": "w1:p6",
                                 "cwd": "/Users/demo/Projects/garden-journal"});
        message.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        let token = std::fs::read_to_string(self.host.service.state_path.join("hook-token")).unwrap();
        HookCall::start(&self.host.service, Some(token.trim()), path, &message).await
    }

    async fn ask(&self, tool: &str, input: &Value, suggestions: Value) -> HookCall {
        self.call(
            "/v1/hook/permission",
            json!({"event": "PermissionRequest", "tool_name": tool, "tool_input": input, "permission_suggestions": suggestions}),
        )
        .await
    }

    async fn approval(&self, command: &str) -> HookCall {
        self.ask("Bash", &json!({"command": command}), json!([])).await
    }

    /// 工具開始與結束;結束代表使用者在終端機回答了。
    async fn event(&self, event: &str, tool: &str, input: &Value) {
        let body = json!({"event": event, "tool_name": tool, "tool_use_id": "toolu_1", "tool_input_digest": input_digest(input)});
        assert_eq!(self.call("/v1/hook", body).await.response().await.0, 204);
    }
}

async fn next_change(requests: &mut Requests) -> RequestChange {
    within(requests.next()).await.expect("還連著").unwrap()
}

/// 開始收;現在沒有等著的。
async fn watching(connection: &Connection) -> Requests {
    let mut requests = connection.requests();
    assert_eq!(next_change(&mut requests).await, RequestChange::All(Vec::new()));
    requests
}

async fn opened(requests: &mut Requests) -> AgentRequest {
    match next_change(requests).await {
        RequestChange::Opened(request) => request,
        other => panic!("應該有新的請求:{other:?}"),
    }
}

/// 沒有接回時重新收到全部;新的請求可能在那之前,也可能在那之後。
async fn waiting_after_starting_over(requests: &mut Requests) -> AgentRequest {
    loop {
        match next_change(requests).await {
            RequestChange::All(waiting) if waiting.is_empty() => {}
            RequestChange::All(mut waiting) => return waiting.remove(0),
            RequestChange::Opened(request) => return request,
            other => panic!("應該有新的請求:{other:?}"),
        }
    }
}

async fn closed(requests: &mut Requests, id: &RequestId) -> CloseReason {
    match next_change(requests).await {
        RequestChange::Closed { id: closed, reason } if closed == *id => reason,
        other => panic!("應該結束:{other:?}"),
    }
}

fn approval(request: &AgentRequest) -> &Approval {
    match &request.content {
        RequestContent::Approval(approval) => approval,
        other => panic!("應該是核准:{other:?}"),
    }
}

fn questions(request: &AgentRequest) -> &Questions {
    match &request.content {
        RequestContent::Questions(questions) => questions,
        other => panic!("應該是提問:{other:?}"),
    }
}

fn fruit_and_tea() -> Reply {
    let picks = |labels: &[&str]| QuestionReply {
        selected: labels.iter().map(|label| (*label).to_owned()).collect(),
        text: None,
    };
    Reply::Answer(vec![picks(&["Apple", "Cherry"]), picks(&["Tea"])])
}

async fn an_approval_arrives_with_what_the_host_prepared_and_the_answer_reaches_the_agent(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;

    let hook = hooks.approval("rm -rf build").await;
    let request = opened(&mut requests).await;
    let shown = approval(&request);
    assert_eq!(shown.tool, "Bash");
    let preview = shown.preview.as_ref().unwrap();
    assert_eq!((preview.kind, preview.text.as_str()), (PreviewKind::Command, "rm -rf build"));
    let chats = within(connection.chats()).await.unwrap();
    assert!(chats.iter().any(|chat| chat.id == request.chat), "看得出是哪一筆聊天");

    let answer = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(answer, Ok(AnswerOutcome::Delivered));
    assert_eq!(hook_decision(&hook.response().await.1), json!({"behavior": "allow"}));
    assert_eq!(closed(&mut requests, &request.id).await, CloseReason::Answered);
    let again = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(again, Ok(AnswerOutcome::Gone));
}

async fn an_approval_can_be_denied_with_a_reason_or_answered_with_one_of_its_options(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;

    let hook = hooks.approval("rm -rf build").await;
    let request = opened(&mut requests).await;
    let too_long = Decision::Deny {
        reason: Some("長".repeat(2001)),
    };
    assert_eq!(within(connection.answer_approval(&request.id, too_long)).await, Err(Error::InvalidAnswer));
    let deny = Decision::Deny {
        reason: Some("先跑測試".to_owned()),
    };
    assert_eq!(within(connection.answer_approval(&request.id, deny)).await, Ok(AnswerOutcome::Delivered));
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!((&decision["behavior"], &decision["message"]), (&json!("deny"), &json!("先跑測試")));
    assert_eq!(closed(&mut requests, &request.id).await, CloseReason::Answered);

    let suggestion = json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"});
    let hook = hooks.ask("Bash", &json!({"command": "ls"}), json!([suggestion])).await;
    let request = opened(&mut requests).await;
    let option = approval(&request).options[0].number;
    let choose = Decision::Choose { option, text: None };
    assert_eq!(within(connection.answer_approval(&request.id, choose)).await, Ok(AnswerOutcome::Delivered));
    assert_eq!(hook_decision(&hook.response().await.1)["updatedPermissions"], json!([suggestion]));
}

async fn a_request_says_when_it_was_answered_elsewhere_or_is_no_longer_waiting(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let watcher = hooks.host.connect_read_only(way).await;
    let mut requests = watching(&connection).await;
    let mut watched = watching(&watcher).await;

    let _hook = hooks.approval("ls").await;
    let request = opened(&mut watched).await;
    assert_eq!(opened(&mut requests).await, request);
    let refused = within(watcher.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(refused, Err(Error::ReadOnly));
    within(connection.answer_approval(&request.id, Decision::AllowOnce)).await.unwrap();
    assert_eq!(closed(&mut watched, &request.id).await, CloseReason::Answered);

    let input = json!({"command": "ls -la"});
    hooks.event("PreToolUse", "Bash", &input).await;
    let _hook = hooks.ask("Bash", &input, json!([])).await;
    let request = opened(&mut watched).await;
    hooks.event("PostToolUse", "Bash", &input).await;
    assert_eq!(closed(&mut watched, &request.id).await, CloseReason::AnsweredInTerminal);

    let hook = hooks.approval("pwd").await;
    let request = opened(&mut watched).await;
    drop(hook);
    assert_eq!(closed(&mut watched, &request.id).await, CloseReason::Gone);
}

async fn a_request_nobody_answers_in_time_says_so(way: Way) {
    let hooks = Hooks::start_with(|config| HostServiceConfig {
        approval_wait: Duration::from_millis(400),
        ..config
    })
    .await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;

    let _hook = hooks.approval("ls").await;
    let request = opened(&mut requests).await;

    assert_eq!(closed(&mut requests, &request.id).await, CloseReason::TimedOut);
}

async fn requests_catch_up_after_a_drop_and_start_over_when_the_host_restarted(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;

    hooks.host.drop_client().await;
    let _hook = hooks.approval("ls").await;
    let missed = match way {
        Way::Relay => opened(&mut requests).await,
        _ => waiting_after_starting_over(&mut requests).await,
    };
    let mut later = connection.requests();
    assert_eq!(next_change(&mut later).await, RequestChange::All(vec![missed]), "已經等著的也看得到");

    let Hooks { host, home: _home } = hooks;
    let _host = host.restart().await;

    let after = within(async {
        loop {
            if let Ok(change) = requests.next().await.expect("還連著") {
                break change;
            }
        }
    })
    .await;
    assert_eq!(after, RequestChange::All(Vec::new()), "重新啟動後不在等的不留著");
}

async fn questions_arrive_whole_and_the_answer_is_confirmed_by_the_conversation(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;
    let input = two_questions();

    hooks.event("PreToolUse", "AskUserQuestion", &input).await;
    let hook = hooks.ask("AskUserQuestion", &input, json!([])).await;
    let request = opened(&mut requests).await;
    let shown = questions(&request);
    assert!(shown.can_discuss && !shown.only_in_terminal);
    let [fruit, drink] = shown.questions.as_slice() else {
        panic!("兩題:{shown:?}")
    };
    assert_eq!((fruit.text.as_str(), fruit.title.as_deref()), ("Which fruits?", Some("Fruit")));
    assert!(fruit.multiple && !drink.multiple && drink.accepts_text);
    let banana = &fruit.options[1];
    assert_eq!((banana.label.as_str(), banana.description.as_deref()), ("Banana", Some("yellow")));
    assert_eq!(banana.preview.as_deref(), Some("```\nbanana\n```"));

    let incomplete = Reply::Answer(vec![QuestionReply::default()]);
    assert_eq!(within(connection.answer_question(&request.id, incomplete)).await, Err(Error::InvalidAnswer));
    hooks.write_transcript(&answered_line("toolu_1", &fruit_and_tea_answers()));
    let answer = within(connection.answer_question(&request.id, fruit_and_tea())).await;
    assert_eq!(answer, Ok(AnswerOutcome::Delivered));
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!(decision["updatedInput"]["answers"], fruit_and_tea_answers());
}

async fn an_answer_that_lost_to_another_one_or_could_not_be_confirmed_says_so(way: Way) {
    let hooks = Hooks::start_with(|config| HostServiceConfig {
        question_confirmation_wait: Duration::from_millis(500),
        ..config
    })
    .await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;
    let input = two_questions();

    let _hook = hooks.ask("AskUserQuestion", &input, json!([])).await;
    let request = opened(&mut requests).await;
    let answer = within(connection.answer_question(&request.id, fruit_and_tea())).await;
    assert_eq!(answer, Ok(AnswerOutcome::Unconfirmed));
    closed(&mut requests, &request.id).await;

    hooks.event("PreToolUse", "AskUserQuestion", &input).await;
    let _hook = hooks.ask("AskUserQuestion", &input, json!([])).await;
    let request = opened(&mut requests).await;
    hooks.write_transcript(&answered_line("toolu_1", &json!({"Which fruits?": "Banana", "Which drink?": "Coffee"})));
    let answer = within(connection.answer_question(&request.id, fruit_and_tea())).await;
    assert_eq!(answer, Ok(AnswerOutcome::AnsweredElsewhere));
}

async fn a_question_can_be_discussed_or_cancelled(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;
    let note = "先說明差別";

    for reply in [Reply::Discuss { note: Some(note.to_owned()) }, Reply::Cancel] {
        let hook = hooks.ask("AskUserQuestion", &two_questions(), json!([])).await;
        let request = opened(&mut requests).await;
        let discussing = reply != Reply::Cancel;
        let answering = tokio::join!(within(connection.answer_question(&request.id, reply)), hook.response());
        let decision = hook_decision(&answering.1.1);
        assert_eq!(decision["behavior"], "deny");
        assert_eq!(decision["message"].as_str().unwrap().contains(note), discussing);
        assert!(answering.0.is_ok(), "{:?}", answering.0);
        closed(&mut requests, &request.id).await;
    }
}

async fn an_answer_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let hooks = Hooks::start().await;
    let connection = Arc::new(hooks.host.connect(way).await);
    let mut requests = watching(&connection).await;
    let hook = hooks.ask("AskUserQuestion", &two_questions(), json!([])).await;
    let request = opened(&mut requests).await;
    let answering = tokio::spawn({
        let (connection, id) = (connection.clone(), request.id.clone());
        async move { connection.answer_question(&id, fruit_and_tea()).await }
    });
    assert_eq!(hook.response().await.0, 200, "主機送出了,在等對話紀錄確認");

    let Hooks { host, home: _home } = hooks;
    let _host = host.restart().await;

    assert_eq!(within(answering).await.unwrap(), Err(Error::OutcomeUnknown));
}

/// 沒有 hook、停在 `screen` 的 Agent。
async fn asking_on_screen(screen: &str) -> (RelayHost, GatedPacing) {
    let herdr = herdr_with(&[("w1:p1", "blocked")]).await;
    for method in ["pane.send_keys", "pane.send_text"] {
        herdr.set_reply(method, json!({"id": "", "result": {"type": "ok"}}));
    }
    herdr.set_reply("pane.read", pane_read(screen));
    let pacing = GatedPacing::default();
    let observing = pacing.clone();
    let host = RelayHost::start_with(herdr, move |config| HostServiceConfig {
        observer: Some(options(&observing)),
        herdr_cli: HerdrCli::at_path("/usr/bin/true".into(), Vec::new()),
        ..config
    })
    .await;
    pacing.waiting(Pause::Settle).await;
    pacing.release(Pause::Settle, 1);
    (host, pacing)
}

/// 等著的那一個,不管它在開始收之前還是之後才有。
async fn waiting(requests: &mut Requests) -> AgentRequest {
    match next_change(requests).await {
        RequestChange::All(mut waiting) if !waiting.is_empty() => waiting.remove(0),
        _ => opened(requests).await,
    }
}

async fn an_approval_read_from_the_screen_names_its_options_and_refuses_an_answer_once_the_screen_changed(way: Way) {
    let (host, _pacing) = asking_on_screen(CLAUDE_BASH).await;
    let connection = host.connect(way).await;
    let mut requests = connection.requests();
    let request = waiting(&mut requests).await;

    let on_screen = approval(&request).on_screen.as_ref().unwrap();
    assert_eq!(on_screen.question.as_deref(), Some("Do you want to proceed?"));
    assert!(on_screen.content[0].starts_with("npm test"));
    assert!(!on_screen.is_cut);
    let options = &approval(&request).options;
    let remembered = options.iter().find(|option| option.remembered).unwrap();
    assert_eq!(remembered.effect, OptionEffect::Allow);
    assert_eq!(
        remembered.label.as_deref(),
        Some("Yes, and don't ask again for npm test commands in /Users/demo/weather-app")
    );
    let two_lines = Decision::Deny {
        reason: Some("one\ntwo".to_owned()),
    };
    assert_eq!(within(connection.answer_approval(&request.id, two_lines)).await, Err(Error::InvalidAnswer));

    host.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));
    let answer = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(answer, Ok(AnswerOutcome::ScreenChanged));
    assert_eq!(host.herdr.count("pane.send_keys"), 0);
}

/// `protocol/approval-completeness-cases.json` 裡從畫面讀的案例。
fn screen_case(name: &str) -> Value {
    let file: Value = serde_json::from_str(include_str!("../../../protocol/approval-completeness-cases.json")).unwrap();
    let cases = file["cases"].as_array().unwrap();
    cases.iter().find(|case| case["name"] == name && case["source"] == "screen").unwrap().clone()
}

async fn an_approval_read_from_the_screen_says_whether_it_is_everything(way: Way) {
    for (name, completeness) in [
        ("screen-command", Completeness::Complete),
        ("screen-collapsed-by-the-agent", Completeness::Truncated),
        ("screen-details-offscreen", Completeness::PartlyOffscreen),
        ("screen-title-only", Completeness::Unreadable),
    ] {
        let case = screen_case(name);
        let (host, _pacing) = asking_on_screen(case["screen"].as_str().unwrap()).await;
        let connection = host.connect(way).await;
        assert!(connection.supports(Capability::ApprovalCompleteness));
        let request = waiting(&mut connection.requests()).await;
        let approval = approval(&request);

        assert_eq!(approval.completeness, completeness, "{name}");
        let shown = approval.on_screen.as_ref().unwrap();
        let details = &case["expected"]["screen_details"];
        assert_eq!(shown.question.as_deref(), details["question"].as_str(), "{name}");
        assert_eq!(shown.summary.as_deref(), details["summary"].as_str(), "{name}");
        assert_eq!(shown.note.as_deref(), details["note"].as_str(), "{name}");
        assert_eq!(shown.content.join("\n"), details["content"].as_str().unwrap_or_default(), "{name}");
    }
}

async fn an_approval_from_a_hook_says_whether_it_is_everything(way: Way) {
    let hooks = Hooks::start().await;
    let connection = hooks.host.connect(way).await;
    let mut requests = watching(&connection).await;
    for (command, completeness) in [
        ("echo waiting…".to_owned(), Completeness::Complete),
        ("x".repeat(2001), Completeness::Truncated),
        (String::new(), Completeness::Unreadable),
    ] {
        let _hook = hooks.approval(&command).await;
        let request = opened(&mut requests).await;
        assert_eq!(approval(&request).completeness, completeness);
        let denied = Decision::Deny { reason: None };
        assert_eq!(
            within(connection.answer_approval(&request.id, denied)).await,
            Ok(AnswerOutcome::Delivered),
            "client 不擋回答"
        );
        assert_eq!(closed(&mut requests, &request.id).await, CloseReason::Answered);
    }
}

async fn an_answer_the_host_could_not_see_take_effect_times_out(way: Way) {
    let (host, pacing) = asking_on_screen(CLAUDE_BASH).await;
    let connection = Arc::new(host.connect(way).await);
    let mut requests = connection.requests();
    let request = waiting(&mut requests).await;
    let answering = tokio::spawn({
        let (connection, id) = (connection.clone(), request.id.clone());
        async move { connection.answer_approval(&id, Decision::AllowOnce).await }
    });
    pacing.waiting(Pause::Confirm).await;
    pacing.release(Pause::AnswerDeadline, 1);

    assert_eq!(within(answering).await.unwrap(), Ok(AnswerOutcome::TimedOut));
    assert_eq!(closed(&mut requests, &request.id).await, CloseReason::Unconfirmed);
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

async fn an_answer_herdr_may_have_received_has_an_unknown_outcome_and_is_not_repeated(way: Way) {
    let (host, _pacing) = asking_on_screen(CLAUDE_BASH).await;
    let connection = host.connect(way).await;
    let request = waiting(&mut connection.requests()).await;
    host.herdr.drops("pane.send_keys");

    let answer = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;

    assert_eq!(answer, Err(Error::OutcomeUnknown));
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

#[cfg(unix)]
async fn an_answer_that_never_reached_herdr_says_why_and_the_request_keeps_waiting(way: Way) {
    let (host, _pacing) = asking_on_screen(CLAUDE_BASH).await;
    let connection = host.connect(way).await;
    let request = waiting(&mut connection.requests()).await;
    host.herdr.stop_listening();

    let answer = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(answer, Err(Error::HerdrStopped));
    assert_eq!(host.herdr.count("pane.send_keys"), 0);

    host.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));
    host.herdr.listen_again();
    let answer = within(connection.answer_approval(&request.id, Decision::AllowOnce)).await;
    assert_eq!(answer, Ok(AnswerOutcome::ScreenChanged), "請求還在等");
}

#[cfg(unix)]
async fn an_answer_of_which_herdr_got_the_first_part_has_an_unknown_outcome(way: Way) {
    let (host, _pacing) = asking_on_screen(CLAUDE_BASH).await;
    let connection = Arc::new(host.connect(way).await);
    let request = waiting(&mut connection.requests()).await;
    let selecting = host.herdr.hold_next("pane.send_keys");
    let answering = tokio::spawn({
        let (connection, id) = (connection.clone(), request.id.clone());
        let denied = Decision::Deny {
            reason: Some("use pnpm instead".to_owned()),
        };
        async move { connection.answer_approval(&id, denied).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_keys") == 1).await;
    host.herdr.stop_listening();
    selecting.release();

    assert_eq!(within(answering).await.unwrap(), Err(Error::OutcomeUnknown), "選項送到了,文字沒有");
    assert_eq!(host.herdr.count("pane.send_text"), 0);
}

async fn a_question_the_host_cannot_answer_is_left_to_the_terminal(way: Way) {
    let (host, _pacing) = asking_on_screen(CLAUDE_MULTI).await;
    let connection = host.connect(way).await;
    let mut requests = connection.requests();
    let request = waiting(&mut requests).await;

    assert!(questions(&request).only_in_terminal);
    let answer = within(connection.answer_question(&request.id, Reply::Cancel)).await;
    assert_eq!(answer, Ok(AnswerOutcome::OnlyInTerminal));
    assert_eq!(host.herdr.count("pane.send_keys"), 0);
}

crate::each_way! {
    an_approval_arrives_with_what_the_host_prepared_and_the_answer_reaches_the_agent
    an_approval_can_be_denied_with_a_reason_or_answered_with_one_of_its_options
    a_request_says_when_it_was_answered_elsewhere_or_is_no_longer_waiting
    a_request_nobody_answers_in_time_says_so
    requests_catch_up_after_a_drop_and_start_over_when_the_host_restarted
    questions_arrive_whole_and_the_answer_is_confirmed_by_the_conversation
    an_answer_that_lost_to_another_one_or_could_not_be_confirmed_says_so
    a_question_can_be_discussed_or_cancelled
    an_answer_whose_outcome_is_unknown_is_not_repeated
    an_approval_read_from_the_screen_names_its_options_and_refuses_an_answer_once_the_screen_changed
    an_approval_read_from_the_screen_says_whether_it_is_everything
    an_approval_from_a_hook_says_whether_it_is_everything
    an_answer_herdr_may_have_received_has_an_unknown_outcome_and_is_not_repeated
    an_answer_the_host_could_not_see_take_effect_times_out
    a_question_the_host_cannot_answer_is_left_to_the_terminal
}

#[cfg(unix)]
mod when_herdr_stops {
    use super::{
        an_answer_of_which_herdr_got_the_first_part_has_an_unknown_outcome, an_answer_that_never_reached_herdr_says_why_and_the_request_keeps_waiting,
    };

    crate::each_way! {
        an_answer_that_never_reached_herdr_says_why_and_the_request_keeps_waiting
        an_answer_of_which_herdr_got_the_first_part_has_an_unknown_outcome
    }
}
