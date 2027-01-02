//! Agent 等使用者回答的核准與提問。內容由主機排好,這裡不解讀 Agent 的文字;回答不自動重送。

use std::time::Duration;

use purrdr_protocol::{
    AgentRequest as WireRequest, AgentRequestKind, AgentRequestOutcome, AgentRequestSource, AgentRequestsSubscribe, AgentRequestsUnsubscribe,
    ApprovalCompleteness, ApprovalPreviewKind, ApprovalScreenDetails, ClientMessage, ErrorCode, ErrorMessage, PermissionAnswer, PermissionAnswerOutcome,
    PermissionContent, PermissionDecision, PermissionOptionSemantic, QuestionAction, QuestionAnswer, QuestionAnswerItem, QuestionContent, QuestionOutcome,
    ServerMessage, StructuredReadingState,
};
use serde::Deserialize;

use crate::capability::Capability;
use crate::chats::ChatId;
use crate::error::Error;
use crate::grants::Grants;
use crate::host::{Feed, Follow, Host, Outlet, Stream};

/// 回答的上限;主機送出之後還會等 Agent 的結果。
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(String);

/// Agent 等使用者回答的一件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    pub id: RequestId,
    pub chat: ChatId,
    /// 主機收到的時間(Unix 秒)。
    pub opened_at: i64,
    pub content: RequestContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RequestContent {
    Approval(Approval),
    Questions(Questions),
    /// 較新版本才有的種類,只能到終端機回答。
    Unsupported,
}

/// 要不要讓 Agent 做一件事。多半固定可以允許一次或拒絕,不行的時候看 [`Approval::has_only_options`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// 工具的原名。
    pub tool: String,
    pub preview: Option<Preview>,
    /// 主機說這個工具沒有參數,工具名稱就是全部。`preview` 與 `on_screen` 都是空的而這裡也不是,就是主機沒說要做什麼。
    pub has_no_input: bool,
    /// 請求是從終端機畫面讀出來的,這是畫面上寫的;這時沒有 `preview`。
    pub on_screen: Option<Box<OnScreen>>,
    /// 上面這些是不是要核准的全部。
    pub completeness: Completeness,
    /// 允許一次與拒絕以外的選擇;`has_only_options` 時就是全部的選擇。
    pub options: Vec<ApprovalOption>,
    /// 只能以 [`Decision::Choose`] 選 `options` 裡的,不要另外給允許與拒絕;herdr 以外的聊天都是這樣。
    pub has_only_options: bool,
}

/// 看得到的核准內容是不是全部,由主機判斷。能不能允許由使用端決定,這裡不擋回答。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Completeness {
    /// 主機說是全部。寫檔與套用修改的預覽只有路徑、沒有改了什麼,主機仍說是全部;這種要提醒使用者先到電腦上確認。
    Complete,
    /// 太長被截短,或 Agent 在畫面上收合了一段。
    Truncated,
    /// 一部分在終端機畫面外。
    PartlyOffscreen,
    /// 主機讀不到要核准什麼,或沒辦法確定讀到了每一行。
    Unreadable,
    /// 主機說了這個版本的 client 不認得的程度。
    Unrecognized,
    /// 主機會判斷,但這一筆沒有說。
    NotStated,
    /// 主機服務太舊,不會判斷([`Capability::ApprovalCompleteness`])。
    HostTooOld,
}

impl Completeness {
    /// 只有主機明說是全部才是;沒有說、不認得與主機太舊都不是。
    pub fn is_complete(self) -> bool {
        self == Completeness::Complete
    }
}

/// 主機從終端機畫面整理出來的核准內容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct OnScreen {
    pub question: Option<String>,
    pub summary: Option<String>,
    /// 一行一個。
    pub content: Vec<String>,
    pub note: Option<String>,
    /// 還有內容在畫面外,這裡不是全部。不是的話也可能被截短或讀不到,是不是全部看 [`Approval::completeness`]。
    #[serde(rename = "details_offscreen")]
    pub is_cut: bool,
}

/// 主機排好的內容預覽。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub kind: PreviewKind,
    pub text: String,
    pub working_directory: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PreviewKind {
    Command,
    Path,
    /// 一行一個。
    Paths,
    Url,
    /// 原文。
    Raw,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOption {
    /// 回答時指定它;不一定連續。
    pub number: i64,
    /// 主機給的文字;主機沒有說明這個選項時是空的。
    pub label: Option<String>,
    pub description: Option<String>,
    pub effect: OptionEffect,
    /// 會被記住,之後不再問。
    pub remembered: bool,
    /// 選它可以再附一段文字。
    pub accepts_text: bool,
    /// 沒有 `label` 時,選了會放寬什麼;看不懂時是空的,這時不要讓使用者直接選。
    pub grants: Option<Grants>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionEffect {
    Allow,
    Deny,
    /// 都不是,或主機沒有說。
    Other,
}

/// 一組題目,要一次答完。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Questions {
    pub questions: Vec<Question>,
    /// 可以先討論再回答。
    pub can_discuss: bool,
    /// 可以取消提問;herdr 以外的聊天不行,要停下來用 [`Connection::stop_other`](crate::Connection::stop_other)。
    pub can_cancel: bool,
    /// 只能到終端機回答。
    pub only_in_terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub title: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multiple: bool,
    /// 可以自己寫答案。
    pub accepts_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
    /// Markdown 或程式碼。
    pub preview: Option<String>,
    /// Agent 建議的選項。
    pub recommended: bool,
}

/// 等待中的請求的變化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestChange {
    /// 現在等著的全部;不在裡面的都已經結束。
    All(Vec<AgentRequest>),
    /// 多了一個,或同一個換了內容。
    Opened(AgentRequest),
    Closed {
        id: RequestId,
        reason: CloseReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// 某一台裝置回答了,可能是這一台。
    Answered,
    AnsweredInTerminal,
    /// Agent 不再等了。
    Gone,
    TimedOut,
    /// 主機送出回答時沒辦法確認結果;到終端機看。
    Unconfirmed,
}

/// 對核准的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// [`Approval::has_only_options`] 時這個與 `Deny` 都是 [`Error::InvalidAnswer`],什麼都沒做。
    AllowOnce,
    /// 理由會交給 Agent,要主機有 [`Capability::DenyReason`]。
    Deny { reason: Option<String> },
    /// 選 [`Approval::options`] 裡的一個;只有收文字的選項可以附文字。
    Choose { option: i64, text: Option<String> },
}

/// 對一組題目的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// 照題目順序,一題一個。
    Answer(Vec<QuestionReply>),
    /// 先討論,Agent 會繼續這一輪。
    Discuss { note: Option<String> },
    /// 取消提問,Agent 會停下這一輪。
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestionReply {
    /// 選項的 `label`。
    pub selected: Vec<String>,
    pub text: Option<String>,
}

/// 回答的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    Delivered,
    /// Agent 所在的工具收下了,但主機沒看到生效。只有 herdr 以外的聊天會有。
    Accepted,
    /// 回答送到了,但附的理由或文字沒有。
    TextNotDelivered,
    /// 別的地方先回答了,這次沒有生效。
    AnsweredElsewhere,
    /// 主機在期限內沒看到結果;到終端機看。
    TimedOut,
    /// 不知道有沒有生效;到終端機看。
    Unconfirmed,
    /// 請求已經結束,這次沒有生效。
    Gone,
    /// 畫面或內容已經變了,沒有送出;等新的請求。
    ScreenChanged,
    /// 只能到終端機回答,沒有送出。
    OnlyInTerminal,
}

/// 等待中的請求;放掉就停止。
pub struct Requests(Feed<RequestChange>);

impl Requests {
    pub(crate) fn start(host: Host) -> Self {
        Requests(Feed::start(host, Watch))
    }

    /// 下一個變化:先是現在等著的全部,重新同步之後也會再給一次全部。錯誤表示暫時收不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<RequestChange, Error>> {
        self.0.next().await
    }
}

struct Watch;

impl Follow for Watch {
    type Update = RequestChange;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<RequestChange>) -> Result<(), Error> {
        host.require(Capability::Approvals)?;
        let (pending, mut pushes) = subscribe(host).await?;
        let request = |wire| request(wire, host.greeting.supports(Capability::ApprovalCompleteness));
        outlet.publish(RequestChange::All(pending.into_iter().map(request).collect())).await;
        while let Some(push) = pushes.next().await {
            match push {
                ServerMessage::AgentRequestOpened(opened) => outlet.publish(RequestChange::Opened(request(opened.agent_request))).await,
                ServerMessage::AgentRequestClosed(closed) => {
                    let id = RequestId(closed.agent_request_id);
                    let reason = reason(closed.outcome);
                    outlet.publish(RequestChange::Closed { id, reason }).await;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

async fn subscribe(host: &Host) -> Result<(Vec<WireRequest>, Stream), Error> {
    let kinds = host
        .greeting
        .supports(Capability::Questions)
        .then(|| vec![AgentRequestKind::Permission, AgentRequestKind::Question]);
    let subscribe = |request_id, stream_id| ClientMessage::AgentRequestsSubscribe(AgentRequestsSubscribe { request_id, stream_id, kinds });
    let unsubscribe = |request_id, stream_id| ClientMessage::AgentRequestsUnsubscribe(AgentRequestsUnsubscribe { request_id, stream_id });
    match host.open(subscribe, unsubscribe).await? {
        (ServerMessage::AgentRequestsSubscribeResult(result), pushes) => Ok((result.pending, pushes)),
        (ServerMessage::ErrorMessage(error), _) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

fn reason(outcome: AgentRequestOutcome) -> CloseReason {
    match outcome {
        AgentRequestOutcome::Answered => CloseReason::Answered,
        AgentRequestOutcome::AnsweredOnTerminal => CloseReason::AnsweredInTerminal,
        AgentRequestOutcome::Gone => CloseReason::Gone,
        AgentRequestOutcome::TimedOut => CloseReason::TimedOut,
        AgentRequestOutcome::Unconfirmed | AgentRequestOutcome::Unrecognized => CloseReason::Unconfirmed,
    }
}

pub(crate) fn request(wire: WireRequest, judges_completeness: bool) -> AgentRequest {
    let content = match (wire.kind, wire.permission, wire.question) {
        (AgentRequestKind::Permission, Some(permission), _) => RequestContent::Approval(approval(permission, wire.source, judges_completeness)),
        (AgentRequestKind::Question, _, Some(question)) => RequestContent::Questions(questions(question, wire.source)),
        _ => RequestContent::Unsupported,
    };
    AgentRequest {
        id: RequestId(wire.agent_request_id),
        chat: ChatId(wire.pane_id),
        opened_at: wire.opened_at,
        content,
    }
}

fn approval(wire: PermissionContent, source: Option<AgentRequestSource>, judges_completeness: bool) -> Approval {
    let has_only_options = source == Some(AgentRequestSource::AgentSource);
    let has_no_input = wire.preview.as_ref().is_some_and(|preview| preview.state == StructuredReadingState::None);
    let is_from_screen = source == Some(AgentRequestSource::Screen);
    let completeness = completeness(wire.completeness, judges_completeness);
    let from_input: Option<OnScreen> = is_from_screen.then(|| serde_json::from_str(&wire.tool_input_json).ok()).flatten();
    let on_screen = match wire.screen_details {
        Some(details) => {
            let is_cut = completeness == Completeness::PartlyOffscreen || from_input.is_some_and(|input| input.is_cut);
            Some(on_screen(details, is_cut))
        }
        None => from_input,
    };
    let preview = wire.preview.and_then(|preview| {
        Some(Preview {
            kind: match preview.kind? {
                ApprovalPreviewKind::Command => PreviewKind::Command,
                ApprovalPreviewKind::Path => PreviewKind::Path,
                ApprovalPreviewKind::Paths => PreviewKind::Paths,
                ApprovalPreviewKind::Url => PreviewKind::Url,
                ApprovalPreviewKind::Raw | ApprovalPreviewKind::Unrecognized => PreviewKind::Raw,
            },
            text: preview.text?,
            working_directory: preview.working_directory,
        })
    });
    let options = wire.options.into_iter().map(|option| {
        let grants = option.label.is_none().then(|| Grants::read(&option.suggestion_json)).flatten();
        ApprovalOption {
            number: option.index,
            label: option.label,
            description: option.description,
            effect: match option.semantic {
                Some(PermissionOptionSemantic::Allow) => OptionEffect::Allow,
                Some(PermissionOptionSemantic::Deny) => OptionEffect::Deny,
                _ if grants.is_some() => OptionEffect::Allow,
                _ => OptionEffect::Other,
            },
            remembered: option.persistent == Some(true) || grants.is_some(),
            accepts_text: option.accepts_text == Some(true),
            grants,
        }
    });
    Approval {
        tool: wire.tool_name,
        preview,
        has_no_input,
        on_screen: on_screen.map(Box::new),
        completeness,
        options: options.collect(),
        has_only_options,
    }
}

fn completeness(says: Option<ApprovalCompleteness>, judges_completeness: bool) -> Completeness {
    match says {
        Some(ApprovalCompleteness::Complete) => Completeness::Complete,
        Some(ApprovalCompleteness::Truncated) => Completeness::Truncated,
        Some(ApprovalCompleteness::Offscreen) => Completeness::PartlyOffscreen,
        Some(ApprovalCompleteness::Missing) => Completeness::Unreadable,
        Some(ApprovalCompleteness::Unrecognized) => Completeness::Unrecognized,
        None if judges_completeness => Completeness::NotStated,
        None => Completeness::HostTooOld,
    }
}

fn on_screen(details: ApprovalScreenDetails, is_cut: bool) -> OnScreen {
    OnScreen {
        question: details.question,
        summary: details.summary,
        content: details
            .content
            .map(|content| content.split('\n').map(str::to_owned).collect())
            .unwrap_or_default(),
        note: details.note,
        is_cut,
    }
}

fn questions(wire: QuestionContent, source: Option<AgentRequestSource>) -> Questions {
    let questions = wire.questions.into_iter().map(|question| Question {
        text: question.question,
        title: question.header,
        options: question
            .options
            .into_iter()
            .map(|option| QuestionOption {
                label: option.label,
                description: option.description,
                preview: option.preview,
                recommended: option.recommended == Some(true),
            })
            .collect(),
        multiple: question.multi_select,
        accepts_text: question.allow_other != Some(false),
    });
    Questions {
        questions: questions.collect(),
        can_discuss: wire.discuss_available != Some(false),
        can_cancel: source != Some(AgentRequestSource::AgentSource),
        only_in_terminal: wire.terminal_only == Some(true),
    }
}

pub(crate) async fn answer_approval(host: &Host, id: &RequestId, decision: Decision) -> Result<AnswerOutcome, Error> {
    host.may_write()?;
    host.require(Capability::Approvals)?;
    let (decision, option_index, message) = match decision {
        Decision::AllowOnce => (PermissionDecision::AllowOnce, None, None),
        Decision::Deny { reason } => (PermissionDecision::Deny, None, reason),
        Decision::Choose { option, text } => (PermissionDecision::ClaudeOption, Some(option), text),
    };
    if message.is_some() {
        host.require(Capability::DenyReason)?;
    }
    let answer = |request_id| {
        ClientMessage::PermissionAnswer(PermissionAnswer {
            request_id,
            agent_request_id: id.0.clone(),
            decision,
            option_index,
            message,
        })
    };
    let result = match host.ask(ANSWER_TIMEOUT, &Default::default(), answer).await? {
        ServerMessage::PermissionAnswerResult(result) => result,
        ServerMessage::ErrorMessage(error) => return refused(&error),
        _ => return Err(Error::OutcomeUnknown),
    };
    Ok(match result.outcome {
        None | Some(PermissionAnswerOutcome::Delivered | PermissionAnswerOutcome::Accepted) if result.message_delivered == Some(false) => {
            AnswerOutcome::TextNotDelivered
        }
        None | Some(PermissionAnswerOutcome::Delivered) => AnswerOutcome::Delivered,
        Some(PermissionAnswerOutcome::TimedOut) => AnswerOutcome::TimedOut,
        Some(PermissionAnswerOutcome::AnsweredElsewhere) => AnswerOutcome::AnsweredElsewhere,
        Some(PermissionAnswerOutcome::Accepted) => AnswerOutcome::Accepted,
        Some(PermissionAnswerOutcome::Unconfirmed | PermissionAnswerOutcome::Unrecognized) => AnswerOutcome::Unconfirmed,
    })
}

pub(crate) async fn answer_question(host: &Host, id: &RequestId, reply: Reply) -> Result<AnswerOutcome, Error> {
    host.may_write()?;
    host.require(Capability::Questions)?;
    let (action, answers, note) = match reply {
        Reply::Answer(answers) => (QuestionAction::Answer, answers, None),
        Reply::Discuss { note } => (QuestionAction::Discuss, Vec::new(), note),
        Reply::Cancel => (QuestionAction::Cancel, Vec::new(), None),
    };
    let answers = answers.into_iter().map(|answer| QuestionAnswerItem {
        selected: (!answer.selected.is_empty()).then_some(answer.selected),
        text: answer.text,
    });
    let answer = |request_id| {
        ClientMessage::QuestionAnswer(QuestionAnswer {
            request_id,
            agent_request_id: id.0.clone(),
            action,
            answers: answers.collect(),
            note,
        })
    };
    let result = match host.ask(ANSWER_TIMEOUT, &Default::default(), answer).await? {
        ServerMessage::QuestionAnswerResult(result) => result,
        ServerMessage::ErrorMessage(error) => return refused(&error),
        _ => return Err(Error::OutcomeUnknown),
    };
    Ok(match result.outcome {
        QuestionOutcome::Adopted => AnswerOutcome::Delivered,
        QuestionOutcome::AnsweredElsewhere => AnswerOutcome::AnsweredElsewhere,
        QuestionOutcome::Gone => AnswerOutcome::Gone,
        QuestionOutcome::TimedOut => AnswerOutcome::TimedOut,
        QuestionOutcome::Accepted => AnswerOutcome::Accepted,
        QuestionOutcome::Unconfirmed | QuestionOutcome::Unrecognized => AnswerOutcome::Unconfirmed,
    })
}

fn refused(error: &ErrorMessage) -> Result<AnswerOutcome, Error> {
    match error.code {
        ErrorCode::AgentRequestUnknown => Ok(AnswerOutcome::Gone),
        ErrorCode::PaneChanged | ErrorCode::AgentRequestChanged => Ok(AnswerOutcome::ScreenChanged),
        ErrorCode::AgentRequestTerminalOnly => Ok(AnswerOutcome::OnlyInTerminal),
        ErrorCode::InvalidMessage => Err(Error::InvalidAnswer),
        _ => Err(Error::of_change(error, Error::of_host)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(source: &str, tool_input: &str) -> Approval {
        let request = json!({
            "agent_request_id": "r1", "kind": "permission", "pane_id": "p1", "session_id": "s1", "opened_at": 0, "source": source,
            "permission": {"tool_name": "Bash command", "tool_input_json": tool_input, "options": []},
        });
        let RequestContent::Approval(approval) = request_of(request) else {
            panic!("不是核准")
        };
        approval
    }

    fn request_of(wire: serde_json::Value) -> RequestContent {
        request(serde_json::from_value(wire).expect("請求"), true).content
    }

    #[test]
    fn an_approval_read_from_the_screen_says_what_the_screen_says() {
        let input = r#"{"question":"Do you want to proceed?","summary":"List the files","content":["ls -la","in /work"],"note":"Careful"}"#;
        let shown = OnScreen {
            question: Some("Do you want to proceed?".to_owned()),
            summary: Some("List the files".to_owned()),
            content: vec!["ls -la".to_owned(), "in /work".to_owned()],
            note: Some("Careful".to_owned()),
            is_cut: false,
        };
        assert_eq!(read("screen", input).on_screen, Some(Box::new(shown)));
    }

    #[test]
    fn details_outside_the_screen_are_told() {
        let shown = read("screen", r#"{"question":"Proceed?","details_offscreen":true}"#)
            .on_screen
            .expect("畫面上的內容");
        assert!(shown.is_cut);
    }

    #[test]
    fn only_a_request_from_the_screen_has_what_the_screen_says() {
        assert_eq!(read("hook", r#"{"question":"ls"}"#).on_screen, None);
        assert_eq!(read("screen", "ls").on_screen, None);
    }

    #[test]
    fn a_tool_without_input_is_told_apart_from_a_host_that_did_not_say() {
        let has_no_input = |preview: serde_json::Value| {
            let mut permission = json!({"tool_name": "Bash", "tool_input_json": "{}", "options": []});
            if !preview.is_null() {
                permission["preview"] = preview;
            }
            let request = json!({
                "agent_request_id": "r1", "kind": "permission", "pane_id": "p1", "session_id": "s1", "opened_at": 0, "permission": permission,
            });
            let RequestContent::Approval(approval) = request_of(request) else {
                panic!("不是核准")
            };
            assert_eq!(approval.preview, None);
            approval.has_no_input
        };
        assert!(has_no_input(json!({"state": "none"})));
        assert!(!has_no_input(json!(null)));
        assert!(!has_no_input(json!({"state": "unknown"})));
        assert!(!has_no_input(json!({"state": "found", "kind": "command"})));
    }

    fn judged(permission: &serde_json::Value, source: &str, judges_completeness: bool) -> Approval {
        let request_from_host = json!({
            "agent_request_id": "r1", "kind": "permission", "pane_id": "p1", "session_id": "s1", "opened_at": 0, "source": source, "permission": permission,
        });
        let request = request(serde_json::from_value(request_from_host).expect("請求"), judges_completeness);
        let RequestContent::Approval(approval) = request.content else {
            panic!("不是核准")
        };
        approval
    }

    #[test]
    fn every_shared_case_is_passed_on_as_the_host_judged_it() {
        let file: serde_json::Value = serde_json::from_str(include_str!("../../../protocol/approval-completeness-cases.json")).expect("案例");
        let cases = file["cases"].as_array().expect("案例");
        for case in cases {
            let is_from_screen = case["source"] == "screen";
            let mut permission = case["expected"].clone();
            permission["tool_name"] = json!("Bash");
            permission["tool_input_json"] = json!("{}");
            permission["options"] = json!([{"index": 0, "suggestion_json": "{}", "label": "  Yes, and don't ask again… ", "semantic": "allow"}]);

            let approval = judged(&permission, if is_from_screen { "screen" } else { "hook" }, true);

            let expected = match case["expected"]["completeness"].as_str().expect("程度") {
                "complete" => Completeness::Complete,
                "truncated" => Completeness::Truncated,
                "offscreen" => Completeness::PartlyOffscreen,
                "missing" => Completeness::Unreadable,
                other => panic!("沒見過的程度:{other}"),
            };
            assert_eq!(approval.completeness, expected, "{}", case["name"]);
            assert_eq!(approval.options[0].label.as_deref(), Some("  Yes, and don't ask again… "));
            let details = &case["expected"]["screen_details"];
            let shown = approval.on_screen.map(|shown| *shown);
            assert_eq!(shown.is_some(), is_from_screen, "{}", case["name"]);
            let shown = shown.unwrap_or_default();
            let content = (!shown.content.is_empty()).then(|| shown.content.join("\n"));
            assert_eq!(
                [&shown.question, &shown.summary, &content, &shown.note].map(|text| json!(text)),
                ["question", "summary", "content", "note"].map(|field| details[field].clone()),
                "{}",
                case["name"]
            );
            assert_eq!(shown.is_cut, is_from_screen && expected == Completeness::PartlyOffscreen, "{}", case["name"]);
        }
    }

    #[test]
    fn what_the_screen_showed_is_kept_whatever_the_host_calls_its_source() {
        let mut permission = json!({
            "tool_name": "Bash",
            "tool_input_json": r#"{"details_offscreen": true}"#,
            "options": [],
            "completeness": "complete",
            "screen_details": {"content": "rm -rf build"},
        });
        let shown = judged(&permission, "from_a_newer_host", true).on_screen.expect("畫面上的內容");
        assert_eq!(shown.content, ["rm -rf build"]);

        permission["completeness"] = json!("from_a_newer_host");
        assert!(judged(&permission, "screen", true).on_screen.expect("畫面上的內容").is_cut);
    }

    #[test]
    fn only_a_host_that_says_complete_counts_as_complete() {
        let says = |completeness: Option<&str>, judges_completeness| {
            let mut permission = json!({"tool_name": "Bash", "tool_input_json": "{}", "options": []});
            if let Some(completeness) = completeness {
                permission["completeness"] = json!(completeness);
            }
            judged(&permission, "hook", judges_completeness).completeness
        };
        assert_eq!(says(None, true), Completeness::NotStated);
        assert_eq!(says(None, false), Completeness::HostTooOld);
        assert_eq!(says(Some("from_a_newer_host"), true), Completeness::Unrecognized);
        assert_eq!(says(Some("complete"), true), Completeness::Complete);
        let others = [
            Completeness::Truncated,
            Completeness::PartlyOffscreen,
            Completeness::Unreadable,
            Completeness::Unrecognized,
            Completeness::NotStated,
            Completeness::HostTooOld,
        ];
        assert!(Completeness::Complete.is_complete() && !others.into_iter().any(Completeness::is_complete));
    }
}
