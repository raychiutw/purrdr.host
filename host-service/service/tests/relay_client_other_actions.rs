//! 以 client 對 herdr 以外來源的聊天送出、停止與回答。對面是行程內真的主機服務,herdr 是假的,來源是虛構的工具。

use std::sync::Arc;

use purrdr_host_service::agent_source::{
    Action, Answer, BackgroundWork, Outcome, QuestionReply as SourceReply, RequestContent as SourceContent, SourceActivity, SourceOption, SourceQuestion,
    SourceQuestionOption, SourceRequest, SourceSession, Unavailable,
};
use purrdr_host_service::protocol::{AgentCapability, AgentSession, AgentStatus, PermissionOptionSemantic};
use purrdr_relay_client::{
    Ability, AgentRequest, AnswerOutcome, Capability, CloseReason, Connection, Decision, Delivery, Error, OptionEffect, OtherChat, OtherStopOutcome,
    OutgoingMessage, QuestionReply, Reply, RequestChange, RequestContent, Requests,
};
use serde_json::json;

use crate::relay_client_other_sources::{host_with, updated};
use crate::support::memory_source::{MemorySource, session};
use crate::support::relay_host::{RelayHost, Way, within};

const TOOLS: [(&str, &str); 2] = [("seedling", "Seedling 2"), ("later-tool", "Later")];

fn chat(capabilities: &[AgentCapability]) -> SourceSession {
    in_session("s-1", capabilities)
}

fn in_session(value: &str, capabilities: &[AgentCapability]) -> SourceSession {
    SourceSession {
        session: Some(AgentSession {
            source: "made-up".to_owned(),
            agent: "claude".to_owned(),
            kind: "id".to_owned(),
            value: value.to_owned(),
        }),
        capabilities: capabilities.to_vec(),
        ..session("chat-1")
    }
}

const EVERYTHING: &[AgentCapability] = &[AgentCapability::Send, AgentCapability::Stop, AgentCapability::Answer];

struct Fixture {
    tool: Arc<MemorySource>,
    host: RelayHost,
    connection: Connection,
}

impl Fixture {
    async fn start(way: Way, (id, name): (&'static str, &'static str), session: SourceSession) -> Self {
        let tool = MemorySource::new(id, name, vec![session]);
        let host = host_with(&[&tool]).await;
        let connection = host.connect_including_other_sources(way).await;
        Fixture { tool, host, connection }
    }

    async fn chat(&self) -> OtherChat {
        self.chat_when(|_| true).await
    }

    async fn chat_when(&self, expected: impl Fn(&OtherChat) -> bool) -> OtherChat {
        let mut updates = self.connection.watch_other_chats();
        updated(&mut updates, |listed| listed.chats.first().is_some_and(&expected))
            .await
            .chats
            .remove(0)
    }

    fn nothing_reached_herdr(&self) {
        let asked = self.host.herdr.requests();
        let acted = asked
            .iter()
            .filter(|request| ["agent.prompt", "pane.send_keys"].iter().any(|method| request["method"] == *method));
        assert_eq!(acted.count(), 0, "{asked:?}");
    }
}

fn sent(text: &str) -> Action {
    Action::Send { text: text.to_owned() }
}

async fn a_message_and_a_stop_reach_the_tool_and_say_how_sure_it_is(way: Way) {
    for tool in TOOLS {
        let fixture = Fixture::start(way, tool, chat(EVERYTHING)).await;
        let chat = fixture.chat().await;
        for (outcome, delivered, stopped) in [
            (Outcome::Confirmed, Ok(Delivery::Confirmed), Ok(OtherStopOutcome::Stopped)),
            (Outcome::Accepted, Ok(Delivery::Sent), Ok(OtherStopOutcome::Requested)),
            (Outcome::Unproven, Err(Error::OutcomeUnknown), Err(Error::OutcomeUnknown)),
        ] {
            fixture.tool.act_with(outcome);
            let message = OutgoingMessage::to_other(&chat, "繼續").unwrap();
            assert_eq!(within(fixture.connection.send(&message)).await, delivered, "{outcome:?}");
            assert_eq!(within(fixture.connection.send(&message)).await, delivered, "同一則不會再做一次");
            assert_eq!(within(fixture.connection.stop_other(&chat)).await, stopped, "{outcome:?}");
        }
        assert_eq!(
            fixture.tool.done(),
            [sent("繼續"), Action::Stop, sent("繼續"), Action::Stop, sent("繼續"), Action::Stop]
        );
        fixture.nothing_reached_herdr();
    }
}

async fn background_work_and_what_stopped_with_the_turn_are_told_apart_from_unknown(way: Way) {
    let fixture = Fixture::start(way, TOOLS[0], chat(EVERYTHING)).await;
    assert!(fixture.connection.supports(Capability::OtherBackgroundWork));
    let unknown = fixture.chat().await;
    assert_eq!((unknown.background, unknown.activity.as_ref(), unknown.group_members), (None, None, None));

    fixture.tool.change(SourceSession {
        background_work: Some(BackgroundWork::default()),
        ..chat(EVERYTHING)
    });
    let none = fixture.chat_when(|chat| chat.background.is_some()).await;
    assert_eq!(none.background.unwrap().total(), 0);

    let work = BackgroundWork {
        agents: 2,
        shells: 1,
        others: 3,
    };
    fixture.tool.change(SourceSession {
        background_work: Some(work),
        activity: Some(SourceActivity {
            tool: "Bash".to_owned(),
            detail: Some("cargo\ntest".to_owned()),
        }),
        ..chat(EVERYTHING)
    });
    let busy = fixture.chat_when(|chat| chat.activity.is_some()).await;
    let background = busy.background.unwrap();
    assert_eq!((background.agents, background.commands, background.others, background.total()), (2, 1, 3, 6));
    let activity = busy.activity.clone().unwrap();
    assert_eq!((activity.tool.as_str(), activity.detail.as_deref()), ("Bash", Some("cargotest")));

    fixture.tool.act_with(Outcome::StoppedWith(work));
    let stopped = within(fixture.connection.stop_other_and_report(&busy)).await.unwrap();
    assert_eq!((stopped.outcome, stopped.stopped_background), (OtherStopOutcome::Stopped, Some(background)));
    fixture.tool.act_with(Outcome::Confirmed);
    let stopped = within(fixture.connection.stop_other_and_report(&busy)).await.unwrap();
    assert_eq!((stopped.outcome, stopped.stopped_background), (OtherStopOutcome::Stopped, None));
}

async fn what_a_chat_cannot_do_is_not_sent(way: Way) {
    let fixture = Fixture::start(way, TOOLS[0], chat(&[AgentCapability::Read])).await;
    let looked = fixture.chat().await;
    assert_eq!(OutgoingMessage::to_other(&looked, "繼續").unwrap_err(), Error::ActionUnsupported);
    assert_eq!(OutgoingMessage::to_group_of(&looked, "大家好").unwrap_err(), Error::ActionUnsupported);
    assert_eq!(within(fixture.connection.stop_other(&looked)).await, Err(Error::ActionUnsupported));

    fixture.tool.change(chat(EVERYTHING));
    let before = fixture.chat_when(|chat| chat.can(Ability::Send)).await;
    fixture.tool.change(chat(&[AgentCapability::Read]));
    fixture.chat_when(|chat| !chat.can(Ability::Send)).await;
    let message = OutgoingMessage::to_other(&before, "繼續").unwrap();
    assert_eq!(
        within(fixture.connection.send(&message)).await,
        Err(Error::ActionUnsupported),
        "之後才沒有的由主機擋"
    );
    assert_eq!(within(fixture.connection.stop_other(&before)).await, Err(Error::ActionUnsupported));
    assert_eq!(fixture.tool.done(), []);
}

async fn a_group_is_named_and_posting_to_it_is_not_sending(way: Way) {
    let member = SourceSession {
        group_name: Some("園藝".to_owned()),
        group_member_count: Some(3),
        ..chat(&[AgentCapability::PostToGroup])
    };
    let fixture = Fixture::start(way, TOOLS[0], member).await;
    let chat = fixture.chat().await;
    assert_eq!(
        (chat.group.as_deref(), chat.can(Ability::PostToGroup), chat.can(Ability::Send)),
        (Some("園藝"), true, false)
    );
    assert_eq!(chat.group_members, Some(3));

    assert_eq!(OutgoingMessage::to_other(&chat, "只給你").unwrap_err(), Error::ActionUnsupported);
    let post = OutgoingMessage::to_group_of(&chat, "大家好").unwrap();
    assert_eq!(within(fixture.connection.send(&post)).await, Ok(Delivery::Confirmed));
    assert_eq!(fixture.tool.done(), [sent("大家好")]);
}

async fn what_was_not_done_says_why(way: Way) {
    let fixture = Fixture::start(way, TOOLS[0], chat(EVERYTHING)).await;
    let chat = fixture.chat().await;
    let message = || OutgoingMessage::to_other(&chat, "繼續").unwrap();
    let both = async || {
        (
            within(fixture.connection.send(&message())).await,
            within(fixture.connection.stop_other(&chat)).await,
        )
    };

    let read_only = fixture.host.connect_read_only(way).await;
    assert_eq!(within(read_only.send(&message())).await, Err(Error::ReadOnly));
    assert_eq!(within(read_only.stop_other(&chat)).await, Err(Error::ReadOnly));
    let plain = fixture.host.connect(way).await;
    assert_eq!(within(plain.send(&message())).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.stop_other(&chat)).await, Err(Error::HostTooOld));

    fixture.tool.change(in_session("s-2", EVERYTHING));
    let mut updates = fixture.connection.watch_other_chats();
    updated(&mut updates, |listed| listed.chats.first().is_some_and(|now| *now != chat)).await;
    assert_eq!(both().await, (Err(Error::ChatChanged), Err(Error::ChatChanged)));

    fixture.tool.change(in_session("s-1", EVERYTHING));
    updated(&mut updates, |listed| listed.chats.first() == Some(&chat)).await;
    fixture.tool.refuse("busy");
    assert_eq!(both().await, (Err(Error::ActionRefused), Err(Error::ActionRefused)));

    fixture.tool.unavailable(Unavailable::NotRunning);
    let now = updated(&mut updates, |listed| listed.chats.first().is_some_and(|now| now.abilities.is_empty())).await;
    assert_eq!(both().await, (Err(Error::SourceUnavailable), Err(Error::SourceUnavailable)));
    assert_eq!(OutgoingMessage::to_other(&now.chats[0], "繼續").unwrap_err(), Error::SourceUnavailable);
    assert_eq!(within(fixture.connection.stop_other(&now.chats[0])).await, Err(Error::SourceUnavailable));
    assert_eq!(within(read_only.stop_other(&now.chats[0])).await, Err(Error::ReadOnly));
    assert_eq!(within(plain.stop_other(&now.chats[0])).await, Err(Error::HostTooOld));
    assert_eq!(fixture.tool.done(), []);
}

fn option(id: &str, label: &str, semantic: PermissionOptionSemantic) -> SourceOption {
    SourceOption {
        id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        semantic,
        persistent: false,
        accepts_text: semantic == PermissionOptionSemantic::Deny,
    }
}

fn approval(key: &str) -> SourceSession {
    asking(SourceRequest {
        key: key.to_owned(),
        revision: "7".to_owned(),
        content: SourceContent::Permission {
            tool_name: "Bash".to_owned(),
            tool_input_json: json!({"command": "touch secret-file"}).to_string(),
            options: vec![
                option("allow", "Allow", PermissionOptionSemantic::Allow),
                option("deny", "Deny", PermissionOptionSemantic::Deny),
            ],
        },
    })
}

fn questions(key: &str) -> SourceSession {
    let choice = |id: &str, label: &str| SourceQuestionOption {
        id: id.to_owned(),
        label: label.to_owned(),
        description: Some(format!("{label} 的說明")),
        preview: None,
        recommended: false,
    };
    asking(SourceRequest {
        key: key.to_owned(),
        revision: "1".to_owned(),
        content: SourceContent::Question {
            questions: vec![SourceQuestion {
                id: "color".to_owned(),
                question: "選一個顏色".to_owned(),
                header: Some("顏色".to_owned()),
                options: vec![choice("r", "紅"), choice("b", "藍")],
                multi_select: false,
                allow_other: true,
            }],
        },
    })
}

fn asking(request: SourceRequest) -> SourceSession {
    SourceSession {
        status: AgentStatus::Blocked,
        requests: vec![request],
        ..chat(EVERYTHING)
    }
}

async fn opened(requests: &mut Requests) -> AgentRequest {
    within(async {
        loop {
            match requests.next().await.expect("還連著").unwrap() {
                RequestChange::All(mut waiting) if !waiting.is_empty() => return waiting.remove(0),
                RequestChange::Opened(request) => return request,
                _ => {}
            }
        }
    })
    .await
}

async fn closed(requests: &mut Requests) -> CloseReason {
    within(async {
        loop {
            if let RequestChange::Closed { reason, .. } = requests.next().await.expect("還連著").unwrap() {
                return reason;
            }
        }
    })
    .await
}

fn picked(id: &str, message: Option<&str>) -> Answer {
    Answer::Option {
        id: id.to_owned(),
        message: message.map(str::to_owned),
    }
}

async fn an_approval_is_shown_whole_and_only_answered_by_the_user(way: Way) {
    for tool in TOOLS {
        let fixture = Fixture::start(way, tool, approval("a-1")).await;
        let mut requests = fixture.connection.requests();
        let asked = opened(&mut requests).await;
        assert_eq!(asked.chat, fixture.chat().await.id);
        let RequestContent::Approval(shown) = &asked.content else {
            panic!("{asked:?}")
        };
        assert_eq!(
            (shown.tool.as_str(), shown.preview.as_ref().unwrap().text.as_str()),
            ("Bash", "touch secret-file")
        );
        let options: Vec<_> = shown
            .options
            .iter()
            .map(|option| (option.label.as_deref(), option.effect, option.accepts_text))
            .collect();
        assert_eq!(options, [(Some("Allow"), OptionEffect::Allow, false), (Some("Deny"), OptionEffect::Deny, true)]);
        assert!(shown.has_only_options);
        for decision in [Decision::AllowOnce, Decision::Deny { reason: None }] {
            assert_eq!(within(fixture.connection.answer_approval(&asked.id, decision)).await, Err(Error::InvalidAnswer));
        }
        assert_eq!(fixture.tool.done(), [], "套件不代答");

        let deny = Decision::Choose {
            option: shown.options[1].number,
            text: Some("先跑測試".to_owned()),
        };
        assert_eq!(within(fixture.connection.answer_approval(&asked.id, deny)).await, Ok(AnswerOutcome::Delivered));
        assert_eq!(closed(&mut requests).await, CloseReason::Answered);
        let answer = Action::Answer {
            request: "a-1".to_owned(),
            revision: "7".to_owned(),
            answer: picked("deny", Some("先跑測試")),
        };
        assert_eq!(fixture.tool.done(), [answer]);
        fixture.nothing_reached_herdr();
    }
}

async fn questions_are_shown_whole_and_answered(way: Way) {
    let fixture = Fixture::start(way, TOOLS[0], questions("q-1")).await;
    let asked = opened(&mut fixture.connection.requests()).await;
    let RequestContent::Questions(shown) = &asked.content else {
        panic!("{asked:?}")
    };
    let question = &shown.questions[0];
    let options: Vec<_> = question
        .options
        .iter()
        .map(|option| (option.label.as_str(), option.description.as_deref()))
        .collect();
    assert_eq!((question.text.as_str(), question.title.as_deref()), ("選一個顏色", Some("顏色")));
    assert_eq!(options, [("紅", Some("紅 的說明")), ("藍", Some("藍 的說明"))]);
    assert_eq!((question.accepts_text, question.multiple), (true, false));
    assert_eq!((shown.can_discuss, shown.can_cancel), (false, false));
    assert_eq!(
        within(fixture.connection.answer_question(&asked.id, Reply::Cancel)).await,
        Err(Error::InvalidAnswer)
    );

    let blue = Reply::Answer(vec![QuestionReply {
        selected: vec!["藍".to_owned()],
        text: None,
    }]);
    assert_eq!(within(fixture.connection.answer_question(&asked.id, blue)).await, Ok(AnswerOutcome::Delivered));
    let reply = SourceReply {
        question: "color".to_owned(),
        options: vec!["b".to_owned()],
        text: None,
    };
    let answer = Action::Answer {
        request: "q-1".to_owned(),
        revision: "1".to_owned(),
        answer: Answer::Questions(vec![reply]),
    };
    assert_eq!(fixture.tool.done(), [answer]);
}

async fn an_answer_that_is_not_confirmed_or_came_too_late_says_so(way: Way) {
    for (outcome, expected) in [(Outcome::Accepted, AnswerOutcome::Accepted), (Outcome::Unproven, AnswerOutcome::Unconfirmed)] {
        for session in [approval("a-1"), questions("q-1")] {
            let fixture = Fixture::start(way, TOOLS[0], session).await;
            fixture.tool.act_with(outcome);
            let asked = opened(&mut fixture.connection.requests()).await;
            assert_eq!(within(answer(&fixture.connection, &asked)).await, Ok(expected));
        }
    }
    for (session, key, elsewhere) in [
        (approval("a-1"), "a-1", picked("allow", None)),
        (questions("q-1"), "q-1", Answer::Questions(Vec::new())),
    ] {
        let fixture = Fixture::start(way, TOOLS[0], session.clone()).await;
        let mut requests = fixture.connection.requests();
        let asked = opened(&mut requests).await;
        fixture.tool.answer_on_computer("chat-1", key, elsewhere);
        assert_eq!(closed(&mut requests).await, CloseReason::AnsweredInTerminal);
        assert_eq!(within(answer(&fixture.connection, &asked)).await, Ok(AnswerOutcome::AnsweredElsewhere));

        let fixture = Fixture::start(way, TOOLS[0], session).await;
        let mut requests = fixture.connection.requests();
        let asked = opened(&mut requests).await;
        fixture.tool.withdraw_request("chat-1", key);
        assert_eq!(closed(&mut requests).await, CloseReason::Gone);
        assert_eq!(within(answer(&fixture.connection, &asked)).await, Ok(AnswerOutcome::Gone));
        assert_eq!(fixture.tool.done(), []);
    }
}

async fn answer(connection: &Connection, asked: &AgentRequest) -> Result<AnswerOutcome, Error> {
    match &asked.content {
        RequestContent::Approval(approval) => {
            let allow = Decision::Choose {
                option: approval.options[0].number,
                text: None,
            };
            connection.answer_approval(&asked.id, allow).await
        }
        _ => {
            let red = QuestionReply {
                selected: vec!["紅".to_owned()],
                text: None,
            };
            connection.answer_question(&asked.id, Reply::Answer(vec![red])).await
        }
    }
}

crate::each_way! {
    a_message_and_a_stop_reach_the_tool_and_say_how_sure_it_is
    background_work_and_what_stopped_with_the_turn_are_told_apart_from_unknown
    what_a_chat_cannot_do_is_not_sent
    a_group_is_named_and_posting_to_it_is_not_sending
    what_was_not_done_says_why
    an_approval_is_shown_whole_and_only_answered_by_the_user
    questions_are_shown_whole_and_answered
    an_answer_that_is_not_confirmed_or_came_too_late_says_so
}
