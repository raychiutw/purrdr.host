//! 啟用 Agent:這台裝置在主機上啟用或停用一種 Agent,以及每一項設定的狀態。要裝哪些、什麼時候還原都由主機決定。

use std::time::Duration;

use purrdr_protocol::{
    AgentActivation as Wire, AgentActivationDisable, AgentActivationEnable, AgentActivationItem, AgentActivationItemState, AgentActivationStatus,
    ClientMessage, ServerMessage,
};

use crate::capability::{Capability, ReleaseVersion};
use crate::chats::{agent_name, shown};
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::AgentKind;

/// 主機要問 herdr,herdr 忙的時候最多一分鐘。
const READ_TIMEOUT: Duration = Duration::from_secs(75);
/// 主機依序安裝或還原幾項設定,通常幾秒;herdr 卡住時可能更久,那就是結果不明。
const CHANGE_TIMEOUT: Duration = Duration::from_secs(150);

/// 一種 Agent 在主機上啟用了沒有。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AgentActivation {
    pub kind: AgentKind,
    /// 顯示名稱。
    pub name: String,
    /// 這台裝置有沒有啟用。設定裝好了沒有要看 `items`:啟用了也可能有一項沒裝成。
    pub is_enabled: bool,
    /// 另外有幾台裝置啟用;不是 0 時,這台停用不會動主機上的設定。
    pub other_devices: u64,
    /// 主機要裝的每一項設定。
    pub items: Vec<ActivationItem>,
    /// 剛裝好了設定,已經在跑的這種 Agent 要重開才生效。只在啟用的當下知道,之後再讀都是 `false`。
    pub needs_restart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActivationItem {
    pub kind: ActivationItemKind,
    pub state: ActivationItemState,
    /// 主機對失敗或擋住的說明,英文的一行。
    pub detail: Option<String>,
    /// 原因是 [`ActivationProblem::HerdrTooOld`] 時,herdr 至少要更新到哪一版;主機說不出來時是空的。
    pub needs_herdr: Option<ReleaseVersion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActivationItemKind {
    /// herdr 的 Agent 整合。
    Herdr,
    ClaudeHook,
    /// Codex 的視窗標題。
    CodexTitle,
    /// Antigravity 的遠端核准。
    AntigravityApprovals,
    /// Antigravity 的用量讀取。
    AntigravityUsage,
    /// 較新的主機才有的項目。
    Unrecognized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActivationItemState {
    Installed,
    NotInstalled,
    Installing,
    /// 主機現在用不到,例如沒有 herdr。
    NotApplicable,
    /// 沒有裝成;再啟用一次就會補裝。
    Failed(ActivationProblem),
    /// 被主機上使用者自己的設定擋住,主機不改它;要先處理好,重試沒有用。
    Blocked(ActivationProblem),
    /// 較新的主機才有的狀態,不要當成失敗。
    Unrecognized,
}

/// 需要處理的原因;是哪個工具的設定看 [`ActivationItem::kind`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActivationProblem {
    /// 主機上找不到 herdr。
    HerdrNotFound,
    /// herdr 太舊,沒有這項功能。
    HerdrTooOld,
    /// 主機上找不到這種 Agent 的設定,多半是還沒裝或沒開過。
    AgentNotFound,
    /// herdr 不支援這種 Agent。
    AgentUnsupported,
    /// 主機沒有權限寫入。
    PermissionDenied,
    /// Claude Code 的設定擋住:hook 被停用、被組織鎖住,或設定檔是唯讀的;是哪一個看 [`ActivationItem::detail`]。
    ClaudeSettings,
    /// 設定檔看不懂,主機不敢改。
    SettingsUnreadable,
    /// 設定檔是唯讀的。
    SettingsReadOnly,
    /// 其他原因;看 [`ActivationItem::detail`]。
    Other,
}

impl ActivationProblem {
    fn of(reason: Option<&str>) -> Self {
        match reason.unwrap_or_default() {
            "agent_integration_herdr_not_found" => ActivationProblem::HerdrNotFound,
            "agent_integration_herdr_too_old" => ActivationProblem::HerdrTooOld,
            "agent_integration_unsupported" => ActivationProblem::AgentUnsupported,
            "agent_integration_agent_not_found"
            | "claude_not_found"
            | "codex_pane_title_config_not_found"
            | "antigravity_approval_not_found"
            | "antigravity_usage_not_found" => ActivationProblem::AgentNotFound,
            "agent_integration_permission_denied" | "codex_pane_title_permission_denied" => ActivationProblem::PermissionDenied,
            "claude_settings_locked" => ActivationProblem::ClaudeSettings,
            "claude_settings_not_json"
            | "codex_pane_title_config_unsafe"
            | "antigravity_approval_settings_not_json"
            | "antigravity_usage_settings_not_json" => ActivationProblem::SettingsUnreadable,
            "codex_pane_title_settings_locked" | "antigravity_approval_settings_locked" | "antigravity_usage_settings_locked" => {
                ActivationProblem::SettingsReadOnly
            }
            _ => ActivationProblem::Other,
        }
    }
}

impl ActivationItem {
    fn of(item: AgentActivationItem) -> Self {
        let problem = ActivationProblem::of(item.reason.as_deref());
        ActivationItem {
            kind: match item.item.as_str() {
                "agent_integration" => ActivationItemKind::Herdr,
                "claude_hook" => ActivationItemKind::ClaudeHook,
                "codex_pane_title" => ActivationItemKind::CodexTitle,
                "antigravity_approval" => ActivationItemKind::AntigravityApprovals,
                "antigravity_usage" => ActivationItemKind::AntigravityUsage,
                _ => ActivationItemKind::Unrecognized,
            },
            state: match item.state {
                AgentActivationItemState::Installed => ActivationItemState::Installed,
                AgentActivationItemState::NotInstalled => ActivationItemState::NotInstalled,
                AgentActivationItemState::Installing => ActivationItemState::Installing,
                AgentActivationItemState::NotApplicable => ActivationItemState::NotApplicable,
                AgentActivationItemState::Failed => ActivationItemState::Failed(problem),
                AgentActivationItemState::Locked => ActivationItemState::Blocked(problem),
                AgentActivationItemState::Unrecognized => ActivationItemState::Unrecognized,
            },
            detail: shown(item.message),
            needs_herdr: item.minimum_herdr_version.as_deref().and_then(ReleaseVersion::of),
        }
    }
}

impl AgentActivation {
    fn of(activation: Wire) -> Self {
        let devices = u64::try_from(activation.device_count).unwrap_or_default();
        AgentActivation {
            name: agent_name(&activation.agent),
            kind: AgentKind::from(activation.agent),
            is_enabled: activation.enabled,
            other_devices: devices.saturating_sub(activation.enabled.into()),
            items: activation.items.into_iter().map(ActivationItem::of).collect(),
            needs_restart: activation.restart_required,
        }
    }
}

fn activations(activations: Vec<Wire>) -> Vec<AgentActivation> {
    activations.into_iter().map(AgentActivation::of).collect()
}

pub(crate) async fn read(host: &Host) -> Result<Vec<AgentActivation>, Error> {
    let ask = |request_id| ClientMessage::AgentActivationStatus(AgentActivationStatus { request_id });
    match host.read_within(READ_TIMEOUT, Capability::AgentActivation, Error::HostTooOld, ask).await? {
        ServerMessage::AgentActivationStatusResult(result) => Ok(activations(result.agents)),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn turn(host: &Host, kind: &AgentKind, on: bool) -> Result<Vec<AgentActivation>, Error> {
    let agent = kind.as_str().to_owned();
    let ask = |request_id| {
        if on {
            ClientMessage::AgentActivationEnable(AgentActivationEnable { request_id, agent })
        } else {
            ClientMessage::AgentActivationDisable(AgentActivationDisable { request_id, agent })
        }
    };
    match host.change(Capability::AgentActivation, CHANGE_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::AgentActivationEnableResult(result) => Ok(activations(result.agents)),
        ServerMessage::AgentActivationDisableResult(result) => Ok(activations(result.agents)),
        _ => Err(Error::OutcomeUnknown),
    }
}
