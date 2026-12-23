use std::future::Future;
use std::io::Write;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;

use super::*;
use crate::agent_kind::AgentKind;
use crate::agent_requests::{Change, Resolution, Seed, Waiting};
use crate::herdr_client::HerdrClient;
use crate::herdr_socket::{HerdrSocket, Platform};
use crate::herdr_state::SNAPSHOT_METHOD;
use crate::permission_request::{AntigravityHookRequest, PermissionHookRequest};
use crate::protocol::{AgentRequestKind, PermissionDecision, QuestionAction, QuestionAnswerItem, QuestionContent};
use crate::question_request::{self, AskedQuestion};
use crate::screen_prompt;
use crate::screen_requests::{Pacing, Pause, ScreenPacing};

const PANE: &str = "w1:p1";
const SESSION: &str = "s1";
const DRINK: &str = "Which drink?";
const APPROVAL_MENU: &str = "────────────────────────────────────────────────────────────────────────────────\n Bash command\n\n   rm -rf build\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n";
const QUESTION_MENU: &str = "────────────────────────────────────────────────────────────────────────────────\n ☐ Drink\n\n│ Which drink?\n\n❯ 1. Tea\n  2. Coffee\n  3. Type something.\n────────────────────────────────────────────────────────────────────────────────\n  4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel\n";
const NO_MENU: &str = "✻ Thinking about what to do next…\n\n> \n";
const TEA_BOX: &str = " Question 1/1: Which drink?\n\n > 1. Tea\n   2. Coffee\n   3. Write-in...\n";
const COFFEE_BOX: &str = " Question 1/1: Which drink?\n\n   1. Tea\n > 2. Coffee\n   3. Write-in...\n";

#[derive(Default)]
struct Pane {
    screens: Vec<&'static str>,
    sent: Vec<Value>,
}

impl Pane {
    fn reply(&mut self, request: &Value) -> Value {
        let params = &request["params"];
        match request["method"].as_str().unwrap() {
            SNAPSHOT_METHOD => json!({"snapshot": {"agents": [{"pane_id": PANE, "agent": "agy", "agent_status": "blocked",
                "agent_session": {"source": "herdr:agy", "agent": "agy", "kind": "id", "value": SESSION}}]}}),
            "pane.read" => json!({"read": {"text": self.screens[self.sent.len().min(self.screens.len() - 1)]}}),
            "pane.send_keys" => {
                self.sent.push(params["keys"].clone());
                json!({"type": "ok"})
            }
            "pane.send_text" => {
                self.sent.push(params["text"].clone());
                json!({"type": "ok"})
            }
            other => panic!("沒預期的 herdr 請求 {other}"),
        }
    }
}

async fn serve(stream: impl AsyncRead + AsyncWrite + Unpin, pane: Arc<Mutex<Pane>>) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let request: Value = serde_json::from_str(&line).unwrap();
    let result = pane.lock().unwrap().reply(&request);
    let _ = stream
        .write_all(format!("{}\n", json!({"id": request["id"], "result": result})).as_bytes())
        .await;
}

#[cfg(unix)]
fn listen(directory: &TempDir, pane: Arc<Mutex<Pane>>) -> HerdrSocket {
    let path = directory.path().join("herdr.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, pane.clone()));
        }
    });
    HerdrSocket::at_path(Platform::Unix, path.to_string_lossy())
}

#[cfg(windows)]
fn listen(_directory: &TempDir, pane: Arc<Mutex<Pane>>) -> HerdrSocket {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::windows::named_pipe::ServerOptions;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let socket = HerdrSocket::at_path(
        Platform::Windows,
        format!("purrdr-agent-answers-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)),
    );
    let name = socket.native_name();
    let mut server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
    tokio::spawn(async move {
        while server.connect().await.is_ok() {
            let connected = std::mem::replace(&mut server, ServerOptions::new().create(&name).unwrap());
            tokio::spawn(serve(connected, pane.clone()));
        }
    });
    socket
}

struct Pace {
    expires: bool,
    confirming: watch::Sender<bool>,
}

impl Pacing for Pace {
    fn pause(&self, pause: Pause) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (expires, confirming) = (self.expires, self.confirming.clone());
        Box::pin(async move {
            match pause {
                Pause::Confirm if expires => {
                    confirming.send_replace(true);
                    std::future::pending::<()>().await;
                }
                Pause::AnswerDeadline if expires => {
                    confirming.subscribe().wait_for(|confirming| *confirming).await.unwrap();
                }
                Pause::AnswerDeadline => std::future::pending::<()>().await,
                _ => tokio::task::yield_now().await,
            }
        })
    }
}

struct Fixture {
    directory: TempDir,
    pane: Arc<Mutex<Pane>>,
    requests: AgentRequests,
    changes: tokio::sync::broadcast::Receiver<Change>,
    answers: AgentAnswers,
}

impl Fixture {
    fn new() -> Self {
        Fixture::with(false, Duration::from_secs(30))
    }

    fn with(expires: bool, confirmation_wait: Duration) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let pane = Arc::new(Mutex::new(Pane::default()));
        let state = HerdrState::new(HerdrClient::new(listen(&directory, pane.clone())));
        let requests = AgentRequests::default();
        let pace = Pace {
            expires,
            confirming: watch::channel(false).0,
        };
        let screen_requests = ScreenRequests::new(state.clone(), requests.clone(), ScreenPacing::new(pace));
        std::fs::write(directory.path().join("transcript.jsonl"), "").unwrap();
        Fixture {
            answers: AgentAnswers::new(state, requests.clone(), screen_requests, confirmation_wait),
            changes: requests.subscribe(),
            directory,
            pane,
            requests,
        }
    }

    fn transcript(&self) -> String {
        self.directory.path().join("transcript.jsonl").to_string_lossy().into_owned()
    }

    fn record(&self, line: &Value) {
        writeln!(std::fs::OpenOptions::new().append(true).open(self.transcript()).unwrap(), "{line}").unwrap();
    }

    fn screens(&self, screens: &[&'static str]) {
        self.pane.lock().unwrap().screens = screens.to_vec();
    }

    fn sent(&self) -> Vec<Value> {
        self.pane.lock().unwrap().sent.clone()
    }

    fn closed_as(&mut self) -> Option<AgentRequestOutcome> {
        std::iter::from_fn(|| self.changes.try_recv().ok()).find_map(|change| match change {
            Change::Closed { outcome, .. } => Some(outcome),
            Change::Opened(_) => None,
        })
    }

    fn hook(&self, tool_name: &str, tool_input: Value) -> PermissionHookRequest {
        serde_json::from_value(json!({"session_id": SESSION, "transcript_path": self.transcript(), "pane_id": PANE,
            "tool_name": tool_name, "tool_input": tool_input, "permission_suggestions": [{"type": "addRules"}]}))
        .unwrap()
    }

    fn open(&self, kind: Kind) -> Opened {
        let waiting = match kind {
            Kind::ClaudePermission => self.requests.open(self.hook("Bash", json!({"command": "ls"})).into_seed()).unwrap(),
            Kind::ClaudeQuestion => {
                let input = json!({"questions": [{"question": DRINK, "options": [{"label": "Tea"}, {"label": "Coffee"}]}]});
                self.requests
                    .open(question_request::seed(&self.hook("AskUserQuestion", input)).unwrap())
                    .unwrap()
            }
            Kind::AntigravityPermission => {
                let hook: AntigravityHookRequest = serde_json::from_value(json!({"session_id": SESSION, "transcript_path": self.transcript(),
                    "pane_id": PANE, "tool_name": "run_command", "tool_input": {}}))
                .unwrap();
                self.requests.open(hook.into_seed()).unwrap()
            }
            Kind::CodexApproval(delivered) => self
                .requests
                .open(self.seed(
                    AgentRequestKind::Permission,
                    Content::CodexApproval {
                        delivered: watch::channel(delivered).1,
                    },
                ))
                .unwrap(),
            Kind::CodexQuestion { allow_other } => self
                .requests
                .open(self.seed(
                    AgentRequestKind::Question,
                    Content::CodexQuestion {
                        questions: drink(),
                        ids: vec!["q".to_owned()],
                        allow_other: vec![allow_other],
                        call_id: "c1".to_owned(),
                    },
                ))
                .unwrap(),
            Kind::AntigravityQuestion => {
                let content = Content::TerminalQuestion {
                    questions: drink(),
                    call_step: 15,
                };
                let id = self.requests.open_observed(self.seed(AgentRequestKind::Question, content)).unwrap();
                return Opened { id, waiting: None };
            }
            Kind::ScreenPermission => return self.open_screen(APPROVAL_MENU),
            Kind::ScreenQuestion => return self.open_screen(QUESTION_MENU),
        };
        Opened {
            id: waiting.agent_request_id().to_owned(),
            waiting: Some(waiting),
        }
    }

    fn seed(&self, kind: AgentRequestKind, content: Content) -> Seed {
        Seed {
            kind,
            pane_id: PANE.to_owned(),
            session_id: SESSION.to_owned(),
            tool_name: String::new(),
            input_digest: String::new(),
            permission: None,
            question: (kind == AgentRequestKind::Question).then(|| QuestionContent {
                questions: Vec::new(),
                discuss_available: Some(false),
                terminal_only: None,
            }),
            transcript_path: self.transcript(),
            content,
        }
    }

    fn open_screen(&self, screen: &'static str) -> Opened {
        self.screens(&[screen, NO_MENU]);
        let interpretation = screen_prompt::interpret(screen, Some(AgentKind::Claude));
        assert!(!interpretation.is_unknown());
        Opened {
            id: self.requests.open_screen(PANE, SESSION, interpretation).unwrap(),
            waiting: None,
        }
    }

    async fn answer(&self, kind: Kind, id: &str) -> Result<(), AnswerError> {
        if kind.is_permission() {
            self.answers.permission(&decide(id, PermissionDecision::AllowOnce, None)).await.map(|_| ())
        } else {
            self.answers.question(&pick(id, "Coffee")).await.map(|_| ())
        }
    }
}

struct Opened {
    id: String,
    waiting: Option<Waiting>,
}

impl Opened {
    async fn handed_over(self) -> Option<Value> {
        match self.waiting.unwrap().wait(Duration::from_secs(30)).await {
            Resolution::Answered(output) => Some(output),
            Resolution::Closed => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    ClaudePermission,
    ClaudeQuestion,
    AntigravityPermission,
    CodexApproval(Option<bool>),
    CodexQuestion { allow_other: bool },
    AntigravityQuestion,
    ScreenPermission,
    ScreenQuestion,
}

const EVERY_KIND: [Kind; 8] = [
    Kind::ClaudePermission,
    Kind::ClaudeQuestion,
    Kind::AntigravityPermission,
    Kind::CodexApproval(None),
    Kind::CodexQuestion { allow_other: true },
    Kind::AntigravityQuestion,
    Kind::ScreenPermission,
    Kind::ScreenQuestion,
];

impl Kind {
    fn is_permission(self) -> bool {
        matches!(
            self,
            Kind::ClaudePermission | Kind::AntigravityPermission | Kind::CodexApproval(_) | Kind::ScreenPermission
        )
    }

    fn is_typed(self) -> bool {
        matches!(self, Kind::AntigravityQuestion | Kind::ScreenPermission | Kind::ScreenQuestion)
    }
}

fn drink() -> Vec<AskedQuestion> {
    vec![AskedQuestion {
        question: DRINK.to_owned(),
        multi_select: false,
        labels: vec!["Tea".to_owned(), "Coffee".to_owned()],
    }]
}

fn decide(id: &str, decision: PermissionDecision, message: Option<&str>) -> PermissionAnswer {
    PermissionAnswer {
        request_id: "r".to_owned(),
        agent_request_id: id.to_owned(),
        decision,
        option_index: None,
        message: message.map(str::to_owned),
    }
}

fn reply(id: &str, selected: Option<&str>, text: Option<&str>) -> QuestionAnswer {
    QuestionAnswer {
        request_id: "r".to_owned(),
        agent_request_id: id.to_owned(),
        action: QuestionAction::Answer,
        answers: vec![QuestionAnswerItem {
            selected: selected.map(|label| vec![label.to_owned()]),
            text: text.map(str::to_owned),
        }],
        note: None,
    }
}

fn pick(id: &str, label: &str) -> QuestionAnswer {
    reply(id, Some(label), None)
}

fn claude_result(answer: &str) -> Value {
    json!({"message": {"content": [{"type": "tool_result", "tool_use_id": "t1"}]},
        "toolUseResult": {"questions": [{"question": DRINK}], "answers": {DRINK: answer}}})
}

fn codex_result(answer: &str) -> Value {
    json!({"payload": {"type": "function_call_output", "call_id": "c1", "output": json!({"answers": {"q": {"answers": [answer]}}}).to_string()}})
}

fn antigravity_result(answer: &str) -> Value {
    json!({"step_index": 16, "type": "GENERIC", "content": format!("A1: {answer}")})
}

fn elsewhere(answer: &str) -> QuestionAnswered {
    QuestionAnswered {
        actual_answers: Some(vec![QuestionActualAnswer {
            question: DRINK.to_owned(),
            answer: answer.to_owned(),
        }]),
        ..QuestionAnswered::new(QuestionOutcome::AnsweredElsewhere)
    }
}

#[tokio::test]
async fn a_hook_receives_the_decision_in_its_agents_own_format() {
    let fixture = Fixture::new();
    for (kind, expected) in [
        (
            Kind::ClaudePermission,
            json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}}),
        ),
        (Kind::AntigravityPermission, json!({"decision": "auto_approve"})),
    ] {
        let opened = fixture.open(kind);
        let answered = fixture.answers.permission(&decide(&opened.id, PermissionDecision::AllowOnce, None)).await;

        let without_proof = PermissionAnswered {
            outcome: None,
            message_delivered: None,
        };
        assert_eq!(answered, Ok(without_proof), "{kind:?}");
        assert_eq!(opened.handed_over().await, Some(expected), "{kind:?}");
    }
}

#[tokio::test]
async fn a_codex_denial_reports_whether_the_reason_was_delivered() {
    let fixture = Fixture::new();
    for delivered in [true, false] {
        let opened = fixture.open(Kind::CodexApproval(Some(delivered)));
        let answered = fixture
            .answers
            .permission(&decide(&opened.id, PermissionDecision::Deny, Some(" 先別動 ")))
            .await
            .unwrap();

        assert_eq!(answered.message_delivered, Some(delivered));
        assert_eq!(opened.handed_over().await, Some(json!({"result": {"decision": "decline"}, "reason": "先別動"})));
    }
}

#[tokio::test]
async fn a_question_is_only_adopted_when_the_agents_own_record_shows_the_same_answer() {
    for (kind, result) in [
        (Kind::ClaudeQuestion, claude_result as fn(&str) -> Value),
        (Kind::CodexQuestion { allow_other: false }, codex_result),
        (Kind::AntigravityQuestion, antigravity_result),
    ] {
        for (recorded, expected) in [("Coffee", QuestionAnswered::new(QuestionOutcome::Adopted)), ("Tea", elsewhere("Tea"))] {
            let fixture = Fixture::new();
            fixture.screens(&[TEA_BOX, COFFEE_BOX]);
            let opened = fixture.open(kind);
            fixture.record(&result(recorded));

            assert_eq!(
                fixture.answers.question(&pick(&opened.id, "Coffee")).await,
                Ok(expected),
                "{kind:?} 紀錄是 {recorded}"
            );
        }
    }
}

#[tokio::test]
async fn an_answer_nobody_recorded_is_unconfirmed() {
    for kind in [Kind::ClaudeQuestion, Kind::CodexQuestion { allow_other: false }, Kind::AntigravityQuestion] {
        let fixture = Fixture::with(false, Duration::from_millis(50));
        fixture.screens(&[TEA_BOX, COFFEE_BOX]);
        let opened = fixture.open(kind);

        assert_eq!(
            fixture.answers.question(&pick(&opened.id, "Coffee")).await,
            Ok(QuestionAnswered::new(QuestionOutcome::Unconfirmed)),
            "{kind:?}"
        );
    }
}

#[tokio::test]
async fn codex_takes_custom_text_only_when_the_question_allows_it() {
    let fixture = Fixture::new();
    let refused = fixture.open(Kind::CodexQuestion { allow_other: false });
    let failure = fixture.answers.question(&reply(&refused.id, None, Some("其他"))).await.unwrap_err();
    assert!(matches!(failure, AnswerError::Rejected(AnswerFailure::Invalid(_))), "{failure:?}");
    assert!(fixture.requests.is_open(&refused.id));

    let accepted = fixture.open(Kind::CodexQuestion { allow_other: true });
    fixture.record(&codex_result("其他"));
    let answered = fixture.answers.question(&reply(&accepted.id, None, Some("其他"))).await;
    assert_eq!(answered, Ok(QuestionAnswered::new(QuestionOutcome::Adopted)));
    assert_eq!(accepted.handed_over().await, Some(json!({"result": {"answers": {"q": {"answers": ["其他"]}}}})));
}

#[tokio::test]
async fn an_antigravity_question_is_typed_and_stops_when_the_screen_differs() {
    let mut fixture = Fixture::with(false, Duration::from_millis(50));
    fixture.screens(&[TEA_BOX, COFFEE_BOX]);
    let typed = fixture.open(Kind::AntigravityQuestion);
    fixture.answers.question(&pick(&typed.id, "Coffee")).await.unwrap();
    assert_eq!(fixture.sent(), [json!(["down"]), json!(["enter"])]);
    assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Answered));

    for (screens, sent, leftover_input) in [(vec![NO_MENU], vec![], None), (vec![TEA_BOX, NO_MENU], vec![json!(["down"])], Some(true))] {
        let mut fixture = Fixture::new();
        fixture.screens(&screens);
        let stopped = fixture.open(Kind::AntigravityQuestion);

        let expected = QuestionAnswered {
            leftover_input,
            ..QuestionAnswered::new(QuestionOutcome::Unconfirmed)
        };
        assert_eq!(fixture.answers.question(&pick(&stopped.id, "Coffee")).await, Ok(expected));
        assert_eq!(fixture.sent(), sent);
        assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Unconfirmed));
    }
}

#[tokio::test]
async fn a_screen_request_is_delivered_once_the_menu_leaves_the_screen() {
    let mut fixture = Fixture::new();
    let permission = fixture.open(Kind::ScreenPermission);
    let answered = fixture.answers.permission(&decide(&permission.id, PermissionDecision::Deny, None)).await;
    let delivered = PermissionAnswered {
        outcome: Some(PermissionAnswerOutcome::Delivered),
        message_delivered: None,
    };
    assert_eq!(answered, Ok(delivered));
    assert_eq!(fixture.sent()[0], json!(["2"]));
    assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Answered));

    let mut fixture = Fixture::new();
    let question = fixture.open(Kind::ScreenQuestion);
    let answered = fixture.answers.question(&pick(&question.id, "Coffee")).await;
    assert_eq!(answered, Ok(QuestionAnswered::new(QuestionOutcome::Adopted)));
    assert_eq!(fixture.sent(), [json!(["2"])]);
    assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Answered));
}

#[tokio::test]
async fn a_screen_answer_without_proof_times_out() {
    let mut fixture = Fixture::with(true, Duration::ZERO);
    let permission = fixture.open(Kind::ScreenPermission);
    let answered = fixture
        .answers
        .permission(&decide(&permission.id, PermissionDecision::AllowOnce, None))
        .await
        .unwrap();
    assert_eq!(answered.outcome, Some(PermissionAnswerOutcome::TimedOut));
    assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Unconfirmed));

    let mut fixture = Fixture::with(true, Duration::ZERO);
    let question = fixture.open(Kind::ScreenQuestion);
    let answered = fixture.answers.question(&pick(&question.id, "Coffee")).await;
    assert_eq!(answered, Ok(QuestionAnswered::new(QuestionOutcome::TimedOut)));
    assert_eq!(fixture.closed_as(), Some(AgentRequestOutcome::Unconfirmed));
}

#[tokio::test]
async fn a_screen_that_moved_on_gets_no_keys_and_the_request_keeps_waiting() {
    for kind in [Kind::ScreenPermission, Kind::ScreenQuestion] {
        let fixture = Fixture::new();
        let opened = fixture.open(kind);
        fixture.screens(&[NO_MENU]);

        let failure = fixture.answer(kind, &opened.id).await.unwrap_err();
        assert!(matches!(failure, AnswerError::PaneChanged(_)), "{kind:?} {failure:?}");
        assert_eq!(fixture.sent(), Vec::<Value>::new(), "{kind:?}");
        assert!(fixture.requests.is_open(&opened.id), "{kind:?}");
    }
}

#[tokio::test]
async fn a_request_that_ended_is_refused_however_it_would_have_been_answered() {
    for kind in EVERY_KIND {
        let fixture = Fixture::with(false, Duration::from_millis(50));
        let opened = fixture.open(kind);
        fixture.requests.close(&opened.id, AgentRequestOutcome::AnsweredOnTerminal);

        assert_eq!(
            fixture.answer(kind, &opened.id).await,
            Err(AnswerError::Rejected(AnswerFailure::Unknown)),
            "{kind:?}"
        );
        assert_eq!(fixture.sent(), Vec::<Value>::new(), "{kind:?}");
    }
}

#[tokio::test]
async fn a_second_answer_is_refused_and_nothing_is_sent_again() {
    for kind in EVERY_KIND {
        let fixture = Fixture::with(false, Duration::from_millis(50));
        let opened = fixture.open(kind);
        if matches!(kind, Kind::AntigravityQuestion) {
            fixture.screens(&[TEA_BOX, COFFEE_BOX]);
        }
        assert_eq!(fixture.answer(kind, &opened.id).await, Ok(()), "{kind:?}");
        let sent = fixture.sent();

        assert_eq!(
            fixture.answer(kind, &opened.id).await,
            Err(AnswerError::Rejected(AnswerFailure::Unknown)),
            "{kind:?}"
        );
        assert_eq!(fixture.sent(), sent, "{kind:?}");
    }
}

#[tokio::test]
async fn an_answer_of_the_other_kind_is_refused_and_the_request_keeps_waiting() {
    for kind in EVERY_KIND {
        let fixture = Fixture::new();
        let opened = fixture.open(kind);
        let failure = if kind.is_permission() {
            fixture.answers.question(&pick(&opened.id, "Coffee")).await.unwrap_err()
        } else {
            fixture
                .answers
                .permission(&decide(&opened.id, PermissionDecision::AllowOnce, None))
                .await
                .unwrap_err()
        };

        assert!(matches!(failure, AnswerError::Rejected(AnswerFailure::Invalid(_))), "{kind:?} {failure:?}");
        assert!(fixture.requests.is_open(&opened.id), "{kind:?}");
        assert_eq!(fixture.sent(), Vec::<Value>::new(), "{kind:?}");
    }
}

#[tokio::test]
async fn without_an_answer_from_a_device_nothing_reaches_the_agent() {
    for kind in EVERY_KIND {
        for outcome in [
            AgentRequestOutcome::TimedOut,
            AgentRequestOutcome::Gone,
            AgentRequestOutcome::AnsweredOnTerminal,
        ] {
            let fixture = Fixture::new();
            let opened = fixture.open(kind);
            fixture.requests.close(&opened.id, outcome);

            if opened.waiting.is_some() {
                assert_eq!(opened.handed_over().await, None, "{kind:?} {outcome:?}");
            }
            assert_eq!(fixture.sent(), Vec::<Value>::new(), "{kind:?} {outcome:?}");
        }
    }
}

#[tokio::test]
async fn only_answers_the_host_types_take_the_panes_turn() {
    let fixture = Fixture::new();
    for kind in EVERY_KIND {
        let opened = fixture.open(kind);
        let expected = kind.is_typed().then(|| PANE.to_owned());
        assert_eq!(fixture.answers.typing_pane(&opened.id), expected, "{kind:?}");
    }
    assert_eq!(fixture.answers.typing_pane("unknown"), None);
}
