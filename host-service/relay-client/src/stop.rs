//! 停止 Agent 這一輪。不自動重送:結果不明時由使用者看過再決定。

use purrdr_protocol::{AgentStatus, AgentStop, AgentStopOutcome, AgentStopResult, AgentStopTarget, ClientMessage, PaneSendKeys, ServerMessage};

use crate::capability::Capability;
use crate::chats::{self, Chat};
use crate::error::Error;
use crate::host::Host;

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
}

pub(crate) async fn stop(host: &Host, chat: &Chat) -> Result<StopReport, Error> {
    host.may_write()?;
    host.require(Capability::Stop)?;
    let stop = |request_id| {
        ClientMessage::AgentStop(AgentStop {
            request_id,
            pane_id: chat.id.0.clone(),
            target: AgentStopTarget::Turn,
            expected_session: expected_session(chat),
        })
    };
    let result = match host.request(stop).await? {
        ServerMessage::AgentStopResult(result) => result,
        ServerMessage::ErrorMessage(error) => return Err(Error::of_change(&error, Error::of_host)),
        _ => return Err(Error::OutcomeUnknown),
    };
    let outcome = match result.outcome {
        AgentStopOutcome::Stopped => StopOutcome::Stopped,
        AgentStopOutcome::Accepted => StopOutcome::Requested,
        AgentStopOutcome::NothingRunning => StopOutcome::NothingRunning,
        AgentStopOutcome::BackgroundOnly => StopOutcome::OnlyBackground,
        AgentStopOutcome::Blocked => StopOutcome::NeedsAnswer,
        AgentStopOutcome::NotStopped | AgentStopOutcome::Unreadable | AgentStopOutcome::Unrecognized => StopOutcome::NotStopped,
        AgentStopOutcome::Unsupported => interrupt(host, chat).await?,
    };
    Ok(report(outcome, &result))
}

fn report(outcome: StopOutcome, result: &AgentStopResult) -> StopReport {
    let count = |count: Option<i64>| count.and_then(|count| u64::try_from(count).ok());
    StopReport {
        outcome,
        background_agents: count(result.background_agents),
        background_commands: count(result.background_shells),
    }
}

/// 主機不會停這種 Agent,由 client 送 Esc;只在它正在工作時送,不然會變成取消別的東西。
async fn interrupt(host: &Host, chat: &Chat) -> Result<StopOutcome, Error> {
    let listed = chats::list(host).await?;
    let agent = listed.agents.iter().find(|agent| agent.pane_id == chat.id.0).ok_or(Error::ChatChanged)?;
    match agent.status {
        AgentStatus::Working => {}
        AgentStatus::Blocked => return Ok(StopOutcome::NeedsAnswer),
        _ => return Ok(StopOutcome::NothingRunning),
    }
    let escape = |request_id| {
        ClientMessage::PaneSendKeys(PaneSendKeys {
            request_id,
            pane_id: chat.id.0.clone(),
            keys: vec!["esc".to_owned()],
            expected_session: expected_session(chat),
            expected_screen: None,
        })
    };
    match host.request(escape).await? {
        ServerMessage::PaneSendKeysResult(_) => Ok(StopOutcome::Requested),
        ServerMessage::ErrorMessage(error) => Err(Error::of_change(&error, Error::of_host)),
        _ => Err(Error::OutcomeUnknown),
    }
}

fn expected_session(chat: &Chat) -> Option<String> {
    chat.conversation.as_ref().map(|conversation| conversation.value.clone())
}
