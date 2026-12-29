//! 停止 Agent 這一輪,與強制結束。不自動重送:結果不明時由使用者看過再決定。

use purrdr_protocol::{Agent, AgentStatus, AgentStop, AgentStopOutcome, AgentStopResult, AgentStopTarget, ClientMessage, PaneSendKeys, ServerMessage};

use crate::capability::Capability;
use crate::chats::{self, Chat, ChatId};
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};
use crate::other_sources::{Ability, OtherChat};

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
    let mut report = match host.request(asking(&chat.id, chat.session(), AgentStopTarget::Turn)).await? {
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
    host.may_write()?;
    host.require(Capability::Stop)?;
    if chat.session().is_none() {
        same_conversation(chat, &current(host, chat).await?)?;
    }
    match host
        .change(
            Capability::Stop,
            REQUEST_TIMEOUT,
            Error::HostTooOld,
            asking(&chat.id, chat.session(), AgentStopTarget::Background),
        )
        .await?
    {
        ServerMessage::AgentStopResult(result) => Ok(report(&result)),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn stop_other(host: &Host, chat: &OtherChat) -> Result<OtherStopOutcome, Error> {
    host.may_write()?;
    host.require(Capability::OtherSources)?;
    chat.require(Ability::Stop)?;
    let ask = asking(&chat.id, chat.session.clone(), AgentStopTarget::Turn);
    match host.change(Capability::OtherSources, REQUEST_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::AgentStopResult(result) => match result.outcome {
            AgentStopOutcome::Stopped => Ok(OtherStopOutcome::Stopped),
            AgentStopOutcome::Accepted => Ok(OtherStopOutcome::Requested),
            _ => Err(Error::OutcomeUnknown),
        },
        _ => Err(Error::OutcomeUnknown),
    }
}

fn asking(chat: &ChatId, expected_session: Option<String>, target: AgentStopTarget) -> impl FnOnce(String) -> ClientMessage {
    let pane_id = chat.0.clone();
    move |request_id| {
        ClientMessage::AgentStop(AgentStop {
            request_id,
            pane_id,
            target,
            agent_id: None,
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
