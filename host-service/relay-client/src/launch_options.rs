//! 啟動 Agent 時可以選的模型與推理強度。清單只來自主機,這裡不補也不猜。

use std::time::Duration;

use purrdr_protocol::{AgentLaunchOptions, ClientMessage, ServerMessage};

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

pub(crate) async fn read(host: &Host, kind: &AgentKind) -> Result<LaunchOptions, Error> {
    let ask = |request_id| {
        ClientMessage::AgentLaunchOptions(AgentLaunchOptions {
            request_id,
            kind: kind.as_str().to_owned(),
        })
    };
    let answer = host.read_within(OPTIONS_TIMEOUT, Capability::LaunchOptions, Error::OptionsUnavailable, ask);
    let ServerMessage::AgentLaunchOptionsResult(options) = answer.await? else {
        return Err(Error::ConnectionFailed);
    };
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
