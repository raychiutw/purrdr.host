//! 聊天的 Agent 現在的模型、推理強度、權限模式與 Ultracode,與切換。目前的值、可選項與切換的結果都由主機說。

use std::time::Duration;

use purrdr_protocol::{
    AgentControlValue, AgentControls as ReadControls, AgentControlsState, AgentControlsSwitch, AgentModelOption, AgentSwitchControl, AgentSwitchOutcome,
    AgentSwitchReason, ClientMessage, ServerMessage,
};

use crate::capability::Capability;
use crate::chats::{Chat, ChatId, printable};
use crate::error::Error;
use crate::host::Host;
use crate::launch_options::PermissionMode;
use crate::new_chat::AgentKind;
use crate::other_sources::OtherChat;
use crate::stop;

/// 主機按鍵之後要讀畫面確認,有的要輪好幾次。
const SWITCH_TIMEOUT: Duration = Duration::from_secs(60);
const ON: &str = "on";
const OFF: &str = "off";

/// 一項設定現在的值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting<T> {
    Known(T),
    /// 有這項設定,但主機讀不出來,或是這個版本不認得的值。
    Unknown,
    /// 這種 Agent 沒有這項設定,或主機太舊。
    Unsupported,
}

impl<T> Setting<T> {
    fn of(value: AgentControlValue, read: impl FnOnce(&str, Option<&str>) -> Option<T>) -> Self {
        let known = value.value.as_deref().filter(|_| value.state == "known");
        match known.and_then(|text| read(text, value.display.as_deref())) {
            Some(known) => Setting::Known(known),
            None if value.state == "unsupported" => Setting::Unsupported,
            None => Setting::Unknown,
        }
    }
}

/// 目前的模型。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CurrentModel {
    /// 主機讀到的原文,沒有去掉控制字元;多半是 [`LaunchModel::id`](crate::LaunchModel::id) 那種識別碼,也可能只有名稱。
    pub id: String,
    /// 顯示名稱,一行,已去掉控制字元。
    pub name: String,
}

/// 可以切換過去的模型。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ModelChoice {
    /// 交給 [`Switch::Model`] 的原文。
    pub id: String,
    /// 顯示名稱,一行,已去掉控制字元。
    pub name: String,
}

/// 聊天的 Agent 現在的設定。主機不說哪幾項能切換:讀得到、列得出選項的也可能切換時才回 [`SwitchOutcome::Unsupported`]。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AgentControls {
    /// Agent 的種類,可以用來讀 [`Connection::launch_options`](crate::Connection::launch_options) 的模型清單;主機不認得時是空的。
    pub kind: Option<AgentKind>,
    pub model: Setting<CurrentModel>,
    /// 這段聊天可以切換到的模型,照主機的順序,目前的不一定在裡面;空的是現在沒有可以選的。只有 [`Connection::other_controls`](crate::Connection::other_controls) 讀的會有,
    /// `None` 是沒有清單:herdr 的聊天從 [`Connection::launch_options`](crate::Connection::launch_options) 拿,其他的是主機這次不知道有哪些。
    pub models: Option<Vec<ModelChoice>>,
    /// 推理強度的原文,例如 `high`。
    pub effort: Setting<String>,
    pub permission_mode: Setting<PermissionMode>,
    /// 只有 Claude Code 有。
    pub ultracode: Setting<bool>,
    /// 這個模型有的推理強度,由低到高,主機的原文;沒有可以選的是空的。
    pub efforts: Vec<String>,
    /// 主機查不到這個模型支援哪些推理強度,`efforts` 是常見的那幾級,選了可能沒有。
    pub efforts_are_guessed: bool,
    /// 這個 Agent 有的權限模式,照輪替的順序;沒有可以選的是空的。目前的模式可能不在裡面。
    pub permission_modes: Vec<PermissionMode>,
    /// Codex 的核准政策原文,只能看。
    pub approval_policy: Option<String>,
}

impl AgentControls {
    fn of(state: AgentControlsState) -> Self {
        AgentControls {
            kind: state.agent.filter(|agent| !agent.is_empty()).map(AgentKind::from),
            model: Setting::of(state.model, |id, name| {
                Some(CurrentModel {
                    id: id.to_owned(),
                    name: printable(name.unwrap_or(id)),
                })
            }),
            effort: Setting::of(state.effort, |effort, _| Some(printable(effort))),
            permission_mode: Setting::of(state.permission_mode, |mode, _| PermissionMode::from_controls(mode)),
            ultracode: state.ultracode.map_or(Setting::Unsupported, |value| {
                Setting::of(value, |value, _| match value {
                    ON => Some(true),
                    OFF => Some(false),
                    _ => None,
                })
            }),
            models: state.model_options.map(|models| {
                let choice = |model: AgentModelOption| ModelChoice {
                    name: printable(&model.display),
                    id: model.value,
                };
                models.into_iter().map(choice).collect()
            }),
            efforts_are_guessed: state.effort_options_source.as_deref() != Some("catalog") && !state.effort_options.is_empty(),
            efforts: state.effort_options,
            permission_modes: state
                .permission_mode_options
                .iter()
                .filter_map(|mode| PermissionMode::from_controls(mode))
                .collect(),
            approval_policy: state.approval_policy.map(|policy| printable(&policy)).filter(|policy| !policy.is_empty()),
        }
    }
}

/// 要切換到什麼;只影響目前這個 session,不改預設值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Switch {
    /// [`LaunchModel::id`](crate::LaunchModel::id) 或模型的名稱;herdr 以外的聊天是 [`AgentControls::models`] 其中一個的 `id`。
    Model(String),
    /// [`AgentControls::efforts`] 其中一個。
    Effort(String),
    /// [`AgentControls::permission_modes`] 其中一個。
    PermissionMode(PermissionMode),
    /// herdr 的聊天需要 [`Capability::Ultracode`]。
    Ultracode(bool),
}

/// 切換的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchReport {
    pub outcome: SwitchOutcome,
    /// 主機在切換之後讀到的設定。
    pub controls: AgentControls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SwitchOutcome {
    /// 主機確認已經是要的值。
    Switched,
    /// 改好了,Agent 從下一輪開始用;`controls` 是這一輪還在用的。只有 herdr 以外的聊天會有。
    NextTurn,
    /// 這種 Agent 不能切換這一項;什麼都沒改。
    Unsupported,
    /// 現在沒有這個選項;什麼都沒改。
    NotOffered,
    /// Agent 在等使用者回答;什麼都沒送。
    NeedsAnswer,
    /// Agent 在工作,停下來才能切換;什麼都沒送。
    Working,
    /// 終端機的輸入框裡有還沒送出的文字,沒有切換。
    InputNotEmpty,
    /// Agent 所在的工具這次不接受;什麼都沒改。只有 herdr 以外的聊天會有。
    Refused,
    /// 主機讀不出畫面,或沒有確認到生效;可能已經送出按鍵。看 `controls`,或到終端機處理。
    NotConfirmed,
}

impl SwitchOutcome {
    fn of(outcome: AgentSwitchOutcome, reason: Option<AgentSwitchReason>) -> Self {
        match (outcome, reason) {
            (AgentSwitchOutcome::Switched, _) => SwitchOutcome::Switched,
            (AgentSwitchOutcome::Unsupported, Some(AgentSwitchReason::ValueNotOffered)) => SwitchOutcome::NotOffered,
            (AgentSwitchOutcome::Unsupported, _) => SwitchOutcome::Unsupported,
            (AgentSwitchOutcome::Busy, Some(AgentSwitchReason::WaitingForAnswer)) => SwitchOutcome::NeedsAnswer,
            (AgentSwitchOutcome::Busy, _) => SwitchOutcome::Working,
            (AgentSwitchOutcome::NextTurn, _) => SwitchOutcome::NextTurn,
            (_, Some(AgentSwitchReason::InputNotEmpty)) => SwitchOutcome::InputNotEmpty,
            (AgentSwitchOutcome::NotApplied, Some(AgentSwitchReason::Refused)) => SwitchOutcome::Refused,
            (AgentSwitchOutcome::NotApplied | AgentSwitchOutcome::Unrecognized, _) => SwitchOutcome::NotConfirmed,
        }
    }
}

pub(crate) async fn read(host: &Host, chat: &Chat) -> Result<AgentControls, Error> {
    read_pane(host, Capability::Controls, &chat.id).await
}

pub(crate) async fn read_other(host: &Host, chat: &OtherChat) -> Result<AgentControls, Error> {
    host.require(Capability::OtherControls)?;
    chat.require_source()?;
    read_pane(host, Capability::OtherControls, &chat.id).await
}

async fn read_pane(host: &Host, needs: Capability, chat: &ChatId) -> Result<AgentControls, Error> {
    let ask = |request_id| {
        ClientMessage::AgentControls(ReadControls {
            request_id,
            pane_id: chat.0.clone(),
        })
    };
    match host.read(needs, Error::HostTooOld, ask).await? {
        ServerMessage::AgentControlsResult(result) => Ok(AgentControls::of(AgentControlsState {
            agent: result.agent,
            agent_version: result.agent_version,
            model: result.model,
            effort: result.effort,
            permission_mode: result.permission_mode,
            approval_policy: result.approval_policy,
            permission_mode_options: result.permission_mode_options,
            effort_options: result.effort_options,
            effort_options_source: result.effort_options_source,
            model_options: result.model_options,
            ultracode: result.ultracode,
        })),
        _ => Err(Error::ConnectionFailed),
    }
}

impl Switch {
    fn on_the_wire(&self) -> (AgentSwitchControl, String) {
        match self {
            Switch::Model(model) => (AgentSwitchControl::Model, model.clone()),
            Switch::Effort(effort) => (AgentSwitchControl::Effort, effort.clone()),
            Switch::PermissionMode(mode) => (AgentSwitchControl::PermissionMode, mode.in_controls().to_owned()),
            Switch::Ultracode(on) => (AgentSwitchControl::Ultracode, if *on { ON } else { OFF }.to_owned()),
        }
    }
}

pub(crate) async fn switch(host: &Host, chat: &Chat, to: &Switch) -> Result<SwitchReport, Error> {
    let needs = match to {
        Switch::Ultracode(_) => Capability::Ultracode,
        _ => Capability::SwitchControls,
    };
    host.may_write()?;
    host.require(needs)?;
    if chat.session().is_none() {
        stop::same_conversation(chat, &stop::current(host, chat).await?)?;
    }
    switch_pane(host, needs, &chat.id, chat.session(), to).await
}

pub(crate) async fn switch_other(host: &Host, chat: &OtherChat, to: &Switch) -> Result<SwitchReport, Error> {
    host.may_write()?;
    host.require(Capability::OtherControls)?;
    chat.require_source()?;
    switch_pane(host, Capability::OtherControls, &chat.id, chat.session.clone(), to).await
}

async fn switch_pane(host: &Host, needs: Capability, chat: &ChatId, expected_session: Option<String>, to: &Switch) -> Result<SwitchReport, Error> {
    let (control, value) = to.on_the_wire();
    let ask = |request_id| {
        ClientMessage::AgentControlsSwitch(AgentControlsSwitch {
            request_id,
            pane_id: chat.0.clone(),
            control,
            value,
            expected_session,
        })
    };
    match host.change(needs, SWITCH_TIMEOUT, Error::OptionNotOffered, ask).await? {
        ServerMessage::AgentControlsSwitchResult(result) if result.reason == Some(AgentSwitchReason::Unconfirmed) => Err(Error::OutcomeUnknown),
        ServerMessage::AgentControlsSwitchResult(result) => Ok(SwitchReport {
            outcome: SwitchOutcome::of(result.outcome, result.reason),
            controls: AgentControls::of(result.controls),
        }),
        _ => Err(Error::OutcomeUnknown),
    }
}
