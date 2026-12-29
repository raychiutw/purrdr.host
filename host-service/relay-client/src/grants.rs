//! 沒有文字的核准選項會放寬什麼。只認得看得懂的形狀;有一點看不懂就整個當作不知道。

use serde::Deserialize;

/// 選了之後會放寬的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grants {
    pub what: Vec<Grant>,
    pub lasts: Lasts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Grant {
    /// 這個工具不再問;`content` 是限定的範圍,沒有就是全部。
    Rule { tool: String, content: Option<String> },
    /// 換成這個權限模式。
    Mode(String),
    /// 可以使用這個資料夾。
    Directory(String),
}

/// 放寬到什麼時候、哪些地方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lasts {
    /// 只有這個聊天。
    Chat,
    /// 這個專案,以後也算。
    Project,
    /// 所有專案,以後也算。
    Everywhere,
}

/// Claude Code 的 `PermissionUpdate`;多出來的欄位可能改變意思,所以也當作看不懂。
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Suggestion {
    AddRules {
        rules: Vec<Rule>,
        behavior: Behavior,
        destination: Destination,
    },
    SetMode {
        mode: String,
        destination: Destination,
    },
    AddDirectories {
        directories: Vec<String>,
        destination: Destination,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    tool_name: String,
    rule_content: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Behavior {
    Allow,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Destination {
    Session,
    LocalSettings,
    ProjectSettings,
    UserSettings,
}

impl Grants {
    pub(crate) fn read(suggestion: &str) -> Option<Self> {
        let (what, destination): (Vec<_>, _) = match serde_json::from_str(suggestion).ok()? {
            Suggestion::AddRules {
                rules,
                behavior: Behavior::Allow,
                destination,
            } => (rules.into_iter().map(Grant::from).collect(), destination),
            Suggestion::SetMode { mode, destination } => (vec![Grant::Mode(mode)], destination),
            Suggestion::AddDirectories { directories, destination } => (directories.into_iter().map(Grant::Directory).collect(), destination),
        };
        let lasts = match destination {
            Destination::Session => Lasts::Chat,
            Destination::LocalSettings | Destination::ProjectSettings => Lasts::Project,
            Destination::UserSettings => Lasts::Everywhere,
        };
        let is_told = !what.is_empty() && what.iter().all(Grant::is_named);
        is_told.then_some(Self { what, lasts })
    }
}

impl Grant {
    fn is_named(&self) -> bool {
        let (Self::Rule { tool: name, .. } | Self::Mode(name) | Self::Directory(name)) = self;
        !name.trim().is_empty()
    }
}

impl From<Rule> for Grant {
    fn from(rule: Rule) -> Self {
        Self::Rule {
            tool: rule.tool_name,
            content: rule.rule_content.filter(|content| !content.is_empty()),
        }
    }
}

#[cfg(test)]
mod tests {
    use purrdr_protocol::ServerMessage;

    use super::*;
    use crate::requests::{OptionEffect, RequestContent, request};

    fn rule(tool: &str, content: Option<&str>) -> Grant {
        Grant::Rule {
            tool: tool.to_owned(),
            content: content.map(str::to_owned),
        }
    }

    #[test]
    fn what_a_choice_allows_and_for_how_long_is_told() {
        let cases = [
            (
                r#"{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"cargo test:*"},{"toolName":"Read"}],"behavior":"allow","destination":"session"}"#,
                vec![rule("Bash", Some("cargo test:*")), rule("Read", None)],
                Lasts::Chat,
            ),
            (
                r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"localSettings"}"#,
                vec![rule("Bash", None)],
                Lasts::Project,
            ),
            (
                r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"projectSettings"}"#,
                vec![rule("Bash", None)],
                Lasts::Project,
            ),
            (
                r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"userSettings"}"#,
                vec![rule("Bash", None)],
                Lasts::Everywhere,
            ),
            (
                r#"{"type":"setMode","mode":"acceptEdits","destination":"session"}"#,
                vec![Grant::Mode("acceptEdits".to_owned())],
                Lasts::Chat,
            ),
            (
                r#"{"type":"addDirectories","directories":["/work/a","/work/b"],"destination":"session"}"#,
                vec![Grant::Directory("/work/a".to_owned()), Grant::Directory("/work/b".to_owned())],
                Lasts::Chat,
            ),
        ];
        for (suggestion, what, lasts) in cases {
            assert_eq!(Grants::read(suggestion), Some(Grants { what, lasts }), "{suggestion}");
        }
    }

    #[test]
    fn a_choice_that_is_not_understood_tells_nothing() {
        let cases = [
            "",
            "{}",
            "[]",
            r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"deny","destination":"session"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"destination":"session"}"#,
            r#"{"type":"addRules","rules":[],"behavior":"allow","destination":"session"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash"},{"toolName":""}],"behavior":"allow","destination":"session"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":7}],"behavior":"allow","destination":"session"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash","except":"rm"}],"behavior":"allow","destination":"session"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"cliArg"}"#,
            r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow"}"#,
            r#"{"type":"replaceRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"session"}"#,
            r#"{"type":"setMode","mode":"","destination":"session"}"#,
            r#"{"type":"addDirectories","directories":[],"destination":"session"}"#,
        ];
        for suggestion in cases {
            assert_eq!(Grants::read(suggestion), None, "{suggestion}");
        }
    }

    #[test]
    fn only_a_choice_without_words_carries_what_it_allows() {
        let option = |example: &str| {
            let ServerMessage::AgentRequestOpened(opened) = serde_json::from_str(example).expect("範例讀得懂") else {
                panic!("不是請求");
            };
            let RequestContent::Approval(approval) = request(opened.agent_request, true).content else {
                panic!("不是核准");
            };
            approval.options.into_iter().next().expect("有選項")
        };
        let unnamed = option(include_str!("../../../protocol/examples/server.agent-request-opened.json"));
        let grants = Grants {
            what: vec![rule("Bash", Some("cargo test:*"))],
            lasts: Lasts::Project,
        };
        assert_eq!((unnamed.label, unnamed.grants), (None, Some(grants)));
        assert_eq!((unnamed.effect, unnamed.remembered), (OptionEffect::Allow, true));

        let named = option(include_str!("../../../protocol/examples/server.agent-request-opened-screen-permission.json"));
        assert_eq!((named.label.as_deref(), named.grants), (Some("Yes"), None));
        assert!(!named.remembered);
    }
}
