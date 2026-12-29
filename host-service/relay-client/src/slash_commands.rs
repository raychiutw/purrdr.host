//! 一個聊天可用的 slash 指令與 skill,由主機從檔案與對話紀錄找出來。Agent 內建的指令不在裡面。

use purrdr_protocol::{ClientMessage, ServerMessage, SlashCommandEntry, SlashList, SlashListResult};

use crate::capability::Capability;
use crate::chats::{self, Chat, ChatId, printable, shown};
use crate::error::Error;
use crate::host::Host;
use crate::other_sources::OtherChat;
use crate::stop;

/// 主機列得出清單的 Agent:herdr 的名稱,與主機在清單裡用的名稱。
const LISTED_AGENTS: [(&str, &str); 3] = [("claude", "claude_code"), ("codex", "codex"), ("agy", "antigravity")];

/// 依專案、使用者、plugin、session 的順序,各組內依名稱排序。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlashCommands {
    pub commands: Vec<SlashCommand>,
    /// 安裝了但關掉的 plugin;它們的指令不在 `commands`。
    pub disabled_plugins: Vec<String>,
    /// 太多了,這裡只有一部分。
    pub truncated: bool,
}

/// 一個指令或 skill。送出的是 `prefix` 接著 `name`。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlashCommand {
    /// 觸發它的字元。`$`(Codex 的 skill)可以放在文字中間;`/` 只能在訊息開頭。
    pub prefix: char,
    /// 不含 `prefix`。
    pub name: String,
    /// 一行;沒有說明時是空的。
    pub summary: Option<String>,
    /// 後面可以接什麼,一行。
    pub argument_hint: Option<String>,
    pub source: CommandSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandSource {
    /// 聊天的工作資料夾裡的。
    Project,
    /// 主機使用者自己的。
    User,
    Plugin {
        name: Option<String>,
    },
    /// 只在這段對話裡出現,主機上找不到檔案。
    Session,
    /// 這個版本不認得的。
    Unrecognized,
}

impl SlashCommand {
    /// 送不出去的(名稱有控制字元,或觸發它的不是一個字元)是 `None`。
    fn of(entry: SlashCommandEntry) -> Option<Self> {
        let mut prefix = entry.prefix.as_deref().unwrap_or("/").chars();
        let (Some(prefix), None) = (prefix.next(), prefix.next()) else {
            return None;
        };
        if entry.name.is_empty() || printable(&entry.name) != entry.name {
            return None;
        }
        Some(SlashCommand {
            prefix,
            name: entry.name,
            summary: shown(Some(entry.summary)),
            argument_hint: shown(entry.argument_hint),
            source: match entry.source.as_str() {
                "project" => CommandSource::Project,
                "user" => CommandSource::User,
                "plugin" => CommandSource::Plugin { name: shown(entry.plugin) },
                "session" => CommandSource::Session,
                _ => CommandSource::Unrecognized,
            },
        })
    }
}

impl From<SlashListResult> for SlashCommands {
    fn from(listed: SlashListResult) -> Self {
        SlashCommands {
            commands: listed.commands.into_iter().filter_map(SlashCommand::of).collect(),
            disabled_plugins: listed.disabled_plugins.iter().map(|name| printable(name)).collect(),
            truncated: listed.truncated,
        }
    }
}

async fn ask(host: &Host, chat: &ChatId, needs: Capability) -> Result<SlashListResult, Error> {
    let list = |request_id| {
        ClientMessage::SlashList(SlashList {
            request_id,
            pane_id: Some(chat.0.clone()),
            per_agent: Some(true),
        })
    };
    match host.read(needs, Error::HostTooOld, list).await? {
        ServerMessage::SlashListResult(listed) => Ok(listed),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 主機對不認得的 Agent 與已經不在的 Pane 都回 Claude Code 的清單,所以先看 Pane 裡現在是哪一種。
pub(crate) async fn of_chat(host: &Host, chat: &Chat) -> Result<Option<SlashCommands>, Error> {
    host.require(Capability::SlashCommands)?;
    let agent = stop::current(host, chat).await?.agent;
    let name = agent.as_deref().map(chats::agent_name);
    if chat.agent.is_some() && chat.agent != name {
        return Err(Error::ChatChanged);
    }
    let named = |(kind, _): &&(&str, &str)| name.as_deref() == Some(chats::agent_name(kind).as_str());
    let Some((_, expected)) = LISTED_AGENTS.iter().find(named) else {
        return Ok(None);
    };
    let listed = ask(host, &chat.id, Capability::SlashCommands).await?;
    if listed.agent.as_deref() != Some(expected) {
        return Err(Error::ChatChanged);
    }
    Ok(Some(listed.into()))
}

pub(crate) async fn of_other_chat(host: &Host, chat: &OtherChat) -> Result<Option<SlashCommands>, Error> {
    match ask(host, &chat.id, Capability::OtherSlashCommands).await {
        Ok(listed) => Ok(Some(listed.into())),
        Err(Error::ActionUnsupported) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn what_cannot_be_sent_is_left_out_and_a_source_this_version_does_not_know_is_kept() {
        let entry = |name: &str, prefix: Option<&str>, source: &str| {
            let mut entry = json!({"name": name, "summary": "一行\n兩行", "source": source});
            if let Some(prefix) = prefix {
                entry["prefix"] = json!(prefix);
            }
            entry
        };
        let listed = json!({"request_id": "r", "disabled_plugins": [], "truncated": false, "commands": [
            entry("kept", None, "later"), entry("a\nb", None, "user"), entry("", None, "user"), entry("long", Some("//"), "user"),
            entry("skill", Some("$"), "user")
        ]});
        let listed: SlashListResult = serde_json::from_value(listed).unwrap();

        let commands = SlashCommands::from(listed).commands;

        let kept: Vec<_> = commands
            .iter()
            .map(|command| (command.prefix, command.name.as_str(), &command.source))
            .collect();
        assert_eq!(kept, [('/', "kept", &CommandSource::Unrecognized), ('$', "skill", &CommandSource::User)]);
        assert_eq!(commands[0].summary.as_deref(), Some("一行兩行"));
    }
}
