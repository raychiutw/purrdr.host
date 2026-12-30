//! 啟動 Agent 時可以選的模型、推理強度與權限模式。清單只來自主機,這裡不補也不猜。

use std::time::Duration;

use purrdr_protocol::{AgentLaunchOptions, AgentLaunchOptionsResult, ClaudePermissionMode, ClientMessage, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::AgentKind;

/// 主機執行 Agent 取得清單最多 20 秒。
const OPTIONS_TIMEOUT: Duration = Duration::from_secs(40);

/// 名稱都是一行,已去掉控制字元。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LaunchOptions {
    pub models: Vec<LaunchModel>,
    /// 沒有選時會用的模型的 [`LaunchModel::id`];主機不確定時是空的。
    pub default_model: Option<String>,
    /// 接續舊的 session 時指定模型有效。
    pub resume_with_model: bool,
    /// 接續舊的 session 時指定推理強度有效。
    pub resume_with_effort: bool,
    /// 主機上的設定可能蓋過選的推理強度。
    pub effort_may_be_ignored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchModel {
    pub id: String,
    pub name: String,
    /// 這個模型可以選的推理強度;沒有可選的時是空的。
    pub efforts: Vec<LaunchEffort>,
    /// 沒有選時會用的推理強度的 [`LaunchEffort::id`];主機不確定時是空的。
    pub default_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEffort {
    pub id: String,
    pub name: String,
    /// 目錄附的標註,例如 Recommended。
    pub badge: Option<String>,
}

/// Agent 做事之前要不要先問。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PermissionMode {
    /// 每次都問。
    Manual,
    /// 改檔案不問。
    AcceptEdits,
    /// 只規劃,不動手。
    Plan,
    /// 由 Agent 自己判斷要不要問。
    Auto,
    /// 什麼都不問。
    BypassPermissions,
    /// 不問,沒有事先允許的一律不做。只能由主機上的指令指定,不能從這裡選。
    DontAsk,
}

impl PermissionMode {
    /// 不認得的是 `None`。
    fn from_host(value: &str) -> Option<Self> {
        Some(match serde_json::from_value(value.into()).ok()? {
            ClaudePermissionMode::Manual => PermissionMode::Manual,
            ClaudePermissionMode::AcceptEdits => PermissionMode::AcceptEdits,
            ClaudePermissionMode::Plan => PermissionMode::Plan,
            ClaudePermissionMode::Auto => PermissionMode::Auto,
            ClaudePermissionMode::BypassPermissions => PermissionMode::BypassPermissions,
            ClaudePermissionMode::Unrecognized => return None,
        })
    }

    /// 啟動時不能指定的是 `None`。
    pub(crate) fn to_host(self) -> Option<ClaudePermissionMode> {
        Some(match self {
            PermissionMode::Manual => ClaudePermissionMode::Manual,
            PermissionMode::AcceptEdits => ClaudePermissionMode::AcceptEdits,
            PermissionMode::Plan => ClaudePermissionMode::Plan,
            PermissionMode::Auto => ClaudePermissionMode::Auto,
            PermissionMode::BypassPermissions => ClaudePermissionMode::BypassPermissions,
            PermissionMode::DontAsk => return None,
        })
    }

    /// 讀取與切換執行中的 Agent 時的寫法;不認得的是 `None`。
    pub(crate) fn from_controls(value: &str) -> Option<Self> {
        match value {
            "normal" => Some(PermissionMode::Manual),
            "dontAsk" => Some(PermissionMode::DontAsk),
            _ => PermissionMode::from_host(value),
        }
    }

    pub(crate) fn in_controls(self) -> &'static str {
        match self {
            PermissionMode::Manual => "normal",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::Auto => "auto",
            PermissionMode::BypassPermissions => "bypassPermissions",
            PermissionMode::DontAsk => "dontAsk",
        }
    }
}

/// 啟動一種 Agent 時可以選的權限模式。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PermissionModes {
    /// 照主機給的順序;主機不允許的與這個版本不認得的不在裡面。
    pub modes: Vec<PermissionMode>,
    /// 沒有選時會用的;主機不確定時是空的。可能不在 `modes` 裡:使用者在主機上設定了裝置不能指定的模式。啟動資料夾自己的設定可能蓋過它。
    pub default: Option<PermissionMode>,
}

pub(crate) async fn read_permission_modes(host: &Host, kind: &AgentKind) -> Result<Option<PermissionModes>, Error> {
    let options = ask(host, Capability::PermissionModes, kind).await?;
    Ok(options.permission_modes.map(|modes| PermissionModes {
        modes: modes.iter().filter_map(|mode| PermissionMode::from_host(mode)).collect(),
        default: options.default_permission_mode.as_deref().and_then(PermissionMode::from_host),
    }))
}

async fn ask(host: &Host, needs: Capability, kind: &AgentKind) -> Result<AgentLaunchOptionsResult, Error> {
    let ask = |request_id| {
        ClientMessage::AgentLaunchOptions(AgentLaunchOptions {
            request_id,
            kind: kind.as_str().to_owned(),
        })
    };
    match host.read_within(OPTIONS_TIMEOUT, needs, Error::OptionsUnavailable, ask).await? {
        ServerMessage::AgentLaunchOptionsResult(options) => Ok(options),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn read(host: &Host, kind: &AgentKind) -> Result<LaunchOptions, Error> {
    let options = ask(host, Capability::LaunchOptions, kind).await?;
    if options.support != "supported" {
        return Err(Error::OptionsUnavailable);
    }
    let models = options.models.into_iter().map(|model| LaunchModel {
        id: model.value,
        name: printable(&model.display),
        default_effort: model.default_effort,
        efforts: model
            .effort_options
            .into_iter()
            .map(|effort| LaunchEffort {
                id: effort.value,
                name: printable(&effort.display),
                badge: effort.badge.map(|badge| printable(&badge)),
            })
            .collect(),
    });
    Ok(LaunchOptions {
        models: models.collect(),
        default_model: options.default_model,
        resume_with_model: options.resume.model,
        resume_with_effort: options.resume.effort,
        effort_may_be_ignored: options.effort_may_be_ignored,
    })
}
