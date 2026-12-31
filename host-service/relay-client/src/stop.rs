//! 停止 Agent 這一輪,與強制結束。不自動重送:結果不明時由使用者看過再決定。

use std::time::Duration;

use purrdr_protocol::{
    Agent, AgentBackground, AgentStatus, AgentStop, AgentStopOutcome, AgentStopResult, AgentStopTarget, ClientMessage, PaneSendKeys, ServerMessage,
};

use crate::capability::Capability;
use crate::chats::{self, Chat, ChatId};
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};
use crate::message::{TaskId, WorkflowId};
use crate::other_sources::{Ability, BackgroundWork, OtherChat};

/// 主機要在 Agent 的清單裡一步一步找到它,每一步都等畫面。
const STOP_ONE_TIMEOUT: Duration = Duration::from_secs(60);

/// 要求停止的結果;除了 `outcome` 說的,主機沒有做別的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopReport {
    pub outcome: StopOutcome,
    /// 還在跑的背景 Agent 數;不知道時是空的。
    pub background_agents: Option<u64>,
    /// 還在跑的背景指令數;不知道時是空的。
    pub background_commands: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// 確認這一輪停了。
    Stopped,
    /// 送出停止了,但沒有辦法確認。
    Requested,
    NothingRunning,
    /// 這一輪沒有在跑,只剩背景 Agent。
    OnlyBackground,
    /// Agent 在等使用者回答,沒有停它。
    NeedsAnswer,
    /// 沒有停下來,或主機看不出它在做什麼;到終端機處理。
    NotStopped,
    /// 主機不會停這種 Agent 的背景工作,什麼都沒送。只有 [`Connection::stop_background`](crate::Connection::stop_background) 會有。
    Unsupported,
}

/// 一個還在跑的背景 Agent。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackgroundAgent {
    /// 拿來停止這一個;和對話裡交代它的那個 [`DelegationResult::Started`](crate::DelegationResult::Started) 相同。空的就是不能單獨停:主機分不出是哪一個(例如同時有兩個同名的),或它在等自己開的背景指令。這兩種停止全部都停得掉。
    pub task: Option<TaskId>,
    /// 交代它時給的說明。
    pub name: String,
    /// Agent 自己取的種類名;主機不知道時是空的。
    pub kind: Option<String>,
}

/// 要求只停一個背景 Agent 的結果。除了 `Stopped`、`StoppedLeavingCommands` 與 `TerminalLeftOnIt`,什麼都沒停。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopOneOutcome {
    /// 確認它停了。
    Stopped,
    /// 確認它停了,但它開的背景指令還在跑這麼多個,主機停不掉;空的是主機看不出還有沒有。只有 Codex 的背景 Agent 會這樣。
    StoppedLeavingCommands(Option<u64>),
    /// 終端機還停在它那一段對話,它可能停了也可能沒有。之後送的訊息可能進不去,請使用者到終端機以 `/subagents` 切回主對話。只有 Codex 會這樣。
    TerminalLeftOnIt,
    /// 它已經不在跑了。
    Gone,
    /// 主機不會只停這種 Agent 的一個。要不要改成全部停止由使用者決定。
    Unsupported,
    /// 主機分不出是哪一個,例如同時有兩個同名的。
    CannotTellApart,
    /// 終端機的輸入框裡有還沒送出的字;送出或清掉之後再試。
    HasDraft,
    /// Agent 在等使用者回答。
    NeedsAnswer,
    /// 主機在終端機上找不到它;到終端機處理。
    NotStopped,
}

/// 要求停止 herdr 以外的聊天的結果,連同一起停了什麼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct OtherStopReport {
    pub outcome: OtherStopOutcome,
    /// 跟著停掉的背景工作;主機不知道或太舊時是空的,不要當成沒有。
    pub stopped_background: Option<BackgroundWork>,
}

/// 要求停止 herdr 以外的聊天的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OtherStopOutcome {
    /// 確認停了。
    Stopped,
    /// 它所在的工具收下了,但沒有辦法確認。
    Requested,
}

pub(crate) async fn stop(host: &Host, chat: &Chat) -> Result<StopReport, Error> {
    host.may_write()?;
    host.require(Capability::Stop)?;
    let mut report = match host.request(asking(&chat.id, chat.session(), AgentStopTarget::Turn, None)).await? {
        ServerMessage::AgentStopResult(result) => report(&result),
        ServerMessage::ErrorMessage(error) => return Err(Error::of_change(&error, Error::of_host)),
        _ => return Err(Error::OutcomeUnknown),
    };
    if report.outcome == StopOutcome::Unsupported {
        report.outcome = interrupt(host, chat).await?;
    }
    Ok(report)
}

pub(crate) async fn stop_background(host: &Host, chat: &Chat) -> Result<StopReport, Error> {
    let ask = asking(&chat.id, chat.session(), AgentStopTarget::Background, None);
    Ok(report(&stop_behind(host, chat, Capability::Stop, REQUEST_TIMEOUT, ask).await?))
}

async fn stop_behind(
    host: &Host,
    chat: &Chat,
    capability: Capability,
    limit: Duration,
    ask: impl FnOnce(String) -> ClientMessage,
) -> Result<AgentStopResult, Error> {
    host.may_write()?;
    host.require(capability)?;
    if chat.session().is_none() {
        same_conversation(chat, &current(host, chat).await?)?;
    }
    match host.change(capability, limit, Error::HostTooOld, ask).await? {
        ServerMessage::AgentStopResult(result) => Ok(result),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn background_agents(host: &Host, chat: &Chat) -> Result<Option<Vec<BackgroundAgent>>, Error> {
    let pane_id = chat.id.0.clone();
    let ask = |request_id| ClientMessage::AgentBackground(AgentBackground { request_id, pane_id });
    let ServerMessage::AgentBackgroundResult(result) = host.read(Capability::StopOne, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let agents = result.agents.into_iter().map(|agent| BackgroundAgent {
        task: agent.agent_id.map(TaskId),
        name: agent.name,
        kind: agent.kind,
    });
    Ok(result.can_stop_one.then(|| agents.collect()))
}

pub(crate) async fn stop_one(host: &Host, chat: &Chat, task: &TaskId) -> Result<StopOneOutcome, Error> {
    let ask = asking(&chat.id, chat.session(), AgentStopTarget::Agent, Some(task.0.clone()));
    let result = stop_behind(host, chat, Capability::StopOne, STOP_ONE_TIMEOUT, ask).await?;
    if result.is_left_on_agent == Some(true) {
        return Ok(StopOneOutcome::TerminalLeftOnIt);
    }
    if result.outcome == AgentStopOutcome::Stopped && result.leaves_shells == Some(true) {
        return Ok(match report(&result).background_commands {
            Some(0) => StopOneOutcome::Stopped,
            left => StopOneOutcome::StoppedLeavingCommands(left),
        });
    }
    outcome_of_one(result.outcome)
}

pub(crate) async fn stop_workflow(host: &Host, chat: &Chat, workflow: &WorkflowId) -> Result<StopOneOutcome, Error> {
    let ask = asking(&chat.id, chat.session(), AgentStopTarget::Workflow, Some(workflow.0.clone()));
    let result = stop_behind(host, chat, Capability::StopWorkflow, STOP_ONE_TIMEOUT, ask).await?;
    outcome_of_one(result.outcome)
}

fn outcome_of_one(outcome: AgentStopOutcome) -> Result<StopOneOutcome, Error> {
    match outcome {
        AgentStopOutcome::Stopped => Ok(StopOneOutcome::Stopped),
        AgentStopOutcome::Gone => Ok(StopOneOutcome::Gone),
        AgentStopOutcome::Unsupported => Ok(StopOneOutcome::Unsupported),
        AgentStopOutcome::Ambiguous => Ok(StopOneOutcome::CannotTellApart),
        AgentStopOutcome::InputNotEmpty => Ok(StopOneOutcome::HasDraft),
        AgentStopOutcome::Blocked => Ok(StopOneOutcome::NeedsAnswer),
        AgentStopOutcome::Unreadable => Ok(StopOneOutcome::NotStopped),
        AgentStopOutcome::NotStopped
        | AgentStopOutcome::Accepted
        | AgentStopOutcome::NothingRunning
        | AgentStopOutcome::BackgroundOnly
        | AgentStopOutcome::Unrecognized => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn stop_other(host: &Host, chat: &OtherChat) -> Result<OtherStopReport, Error> {
    host.may_write()?;
    host.require(Capability::OtherSources)?;
    chat.require(Ability::Stop)?;
    let ask = asking(&chat.id, chat.session.clone(), AgentStopTarget::Turn, None);
    match host.change(Capability::OtherSources, REQUEST_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::AgentStopResult(result) => {
            let outcome = match result.outcome {
                AgentStopOutcome::Stopped => OtherStopOutcome::Stopped,
                AgentStopOutcome::Accepted => OtherStopOutcome::Requested,
                _ => return Err(Error::OutcomeUnknown),
            };
            Ok(OtherStopReport {
                outcome,
                stopped_background: result.stopped_background.as_ref().and_then(BackgroundWork::of),
            })
        }
        _ => Err(Error::OutcomeUnknown),
    }
}

fn asking(chat: &ChatId, expected_session: Option<String>, target: AgentStopTarget, which: Option<String>) -> impl FnOnce(String) -> ClientMessage {
    let pane_id = chat.0.clone();
    let (agent_id, run_id) = match target {
        AgentStopTarget::Workflow => (None, which),
        _ => (which, None),
    };
    move |request_id| {
        ClientMessage::AgentStop(AgentStop {
            request_id,
            pane_id,
            target,
            agent_id,
            run_id,
            expected_session,
        })
    }
}

fn report(result: &AgentStopResult) -> StopReport {
    let count = |count: Option<i64>| count.and_then(|count| u64::try_from(count).ok());
    let outcome = match result.outcome {
        AgentStopOutcome::Stopped => StopOutcome::Stopped,
        AgentStopOutcome::Accepted => StopOutcome::Requested,
        AgentStopOutcome::NothingRunning => StopOutcome::NothingRunning,
        AgentStopOutcome::BackgroundOnly => StopOutcome::OnlyBackground,
        AgentStopOutcome::Blocked => StopOutcome::NeedsAnswer,
        AgentStopOutcome::NotStopped
        | AgentStopOutcome::Unreadable
        | AgentStopOutcome::Gone
        | AgentStopOutcome::Ambiguous
        | AgentStopOutcome::InputNotEmpty
        | AgentStopOutcome::Unrecognized => StopOutcome::NotStopped,
        AgentStopOutcome::Unsupported => StopOutcome::Unsupported,
    };
    StopReport {
        outcome,
        background_agents: count(result.background_agents),
        background_commands: count(result.background_shells),
    }
}

/// 主機不會停這種 Agent,由 client 送 Esc;只在它正在工作時送,不然會變成取消別的東西。
async fn interrupt(host: &Host, chat: &Chat) -> Result<StopOutcome, Error> {
    match current(host, chat).await?.status {
        AgentStatus::Working => {}
        AgentStatus::Blocked => return Ok(StopOutcome::NeedsAnswer),
        _ => return Ok(StopOutcome::NothingRunning),
    }
    match host.request(keys(chat, "esc", chat.session())).await? {
        ServerMessage::PaneSendKeysResult(_) => Ok(StopOutcome::Requested),
        ServerMessage::ErrorMessage(error) => Err(Error::of_change(&error, Error::of_host)),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// 要求強制結束的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ForceStopOutcome {
    /// 送出 Ctrl-C 了;主機不確認結果,看聊天的狀態。
    Requested,
    /// Agent 已經停下來,沒有送。
    NothingRunning,
    /// Agent 在等使用者回答,沒有送。
    NeedsAnswer,
    /// 主機看不出 Agent 在做什麼,或不知道它是哪一段對話,沒有送;到終端機處理。
    Unclear,
}

pub(crate) async fn force_stop(host: &Host, chat: &Chat) -> Result<ForceStopOutcome, Error> {
    host.may_write()?;
    host.require(Capability::ForceStop)?;
    let agent = current(host, chat).await?;
    if agent.source.is_some() {
        return Err(Error::ActionUnsupported);
    }
    same_conversation(chat, &agent)?;
    let session = agent.session.map(|session| session.value);
    match agent.status {
        AgentStatus::Working => {}
        AgentStatus::Blocked => return Ok(ForceStopOutcome::NeedsAnswer),
        AgentStatus::Idle | AgentStatus::Done => return Ok(ForceStopOutcome::NothingRunning),
        AgentStatus::Unknown | AgentStatus::Unrecognized => return Ok(ForceStopOutcome::Unclear),
    }
    if session.is_none() {
        return Ok(ForceStopOutcome::Unclear);
    }
    let press = keys(chat, "ctrl+c", session);
    match host.change(Capability::ForceStop, REQUEST_TIMEOUT, Error::HostTooOld, press).await? {
        ServerMessage::PaneSendKeysResult(_) => Ok(ForceStopOutcome::Requested),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// `agent` 是主機現在說的;跟看到 `chat` 時不是同一種 Agent 或同一段對話就是 [`Error::ChatChanged`]。
pub(crate) fn same_conversation(chat: &Chat, agent: &Agent) -> Result<(), Error> {
    let is_another = chat.agent.is_some() && chat.agent != agent.agent.as_deref().map(chats::agent_name);
    if is_another || chat.session().as_deref() != agent.session.as_ref().map(|session| session.value.as_str()) {
        return Err(Error::ChatChanged);
    }
    Ok(())
}

/// 聊天的 Agent 現在的樣子;不在了是 [`Error::ChatChanged`]。
pub(crate) async fn current(host: &Host, chat: &Chat) -> Result<Agent, Error> {
    let listed = chats::list(host).await?;
    listed.agents.into_iter().find(|agent| agent.pane_id == chat.id.0).ok_or(Error::ChatChanged)
}

/// 按一次鍵;Pane 裡已經不是 `session` 時主機不送。
fn keys(chat: &Chat, key: &str, session: Option<String>) -> impl FnOnce(String) -> ClientMessage {
    let pane_id = chat.id.0.clone();
    let keys = vec![key.to_owned()];
    move |request_id| {
        ClientMessage::PaneSendKeys(PaneSendKeys {
            request_id,
            pane_id,
            keys,
            expected_session: session,
            expected_screen: None,
        })
    }
}
