use crate::protocol::{AgentStopTarget, ClientMessage, ErrorCode, ServerMessage};

#[derive(Debug, PartialEq)]
pub(crate) struct MessageTraits<'a> {
    pub is_write: bool,
    pub write_audit: WriteAudit,
    pub hello: Hello,
    pub without_herdr: WithoutHerdr,
    pub lane: Lane<'a>,
    pub panes: PaneScope<'a>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum PaneScope<'a> {
    None,
    HerdrOnly(Vec<&'a str>),
    AnySource(&'a str),
    /// 其他來源的只給說過看得懂的 app。
    Controls(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WriteAudit {
    Every,
    RefusedOnly,
}

/// 要先送 hello 的訊息;不必的是 hello 本身、推播代裝，以及作用在 hello 後才開的串流、上傳與對話紀錄上的訊息。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Hello {
    Required,
    NotRequired,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WithoutHerdr {
    Unavailable,
    Handled,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Lane<'a> {
    Handshake,
    /// 彼此有先後關係、要照收到順序處理的訊息。
    Ordered,
    /// Pane 終端機的訊息：自己一條通道，不等 herdr 的請求。
    Terminal,
    Concurrent(ReadCost, PaneTurn<'a>, Retry<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ReadCost {
    /// 要讀大量檔案或跑子行程的請求。
    Heavy,
    Light,
}

/// 會寫進 Pane 的請求鎖住的 Pane;整個請求(含送出確認補的 Enter)做完才輪到下一個。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PaneTurn<'a> {
    None,
    Pane(&'a str),
    /// Antigravity 的提問由主機送鍵:整串期間鎖住這個 Pane。
    Question(&'a str),
    /// 畫面來源的核准請求也由主機送鍵:同樣鎖住這個 Pane。
    Permission(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Retry<'a> {
    Runs,
    /// 同 `Runs`,但開始之後斷線也做完:停在半途會把打開的畫面留在使用者的終端機上。還在排隊就斷線或被撤銷的不執行。
    RunsToTheEnd,
    /// 帶 idempotency_key 的請求(agent.prompt、agent.start)的 request_id 與識別碼。
    Once {
        request_id: &'a str,
        idempotency_key: Option<&'a str>,
    },
}

impl<'a> MessageTraits<'a> {
    pub fn of(message: &'a ClientMessage) -> MessageTraits<'a> {
        use ClientMessage as M;
        use Hello::{NotRequired, Required};
        use Lane::{Concurrent, Handshake, Ordered, Terminal};
        use ReadCost::{Heavy, Light};
        use Retry::{Once, Runs, RunsToTheEnd};
        use WithoutHerdr::{Handled, Unavailable};
        use WriteAudit::{Every, RefusedOnly};

        let (hello, without_herdr, write_audit, lane) = match message {
            M::Hello(_) => (NotRequired, Unavailable, Every, Handshake),

            M::TranscriptLocate(_) | M::EventsSubscribe(_) | M::FileStat(_) | M::FileRead(_) => (Required, Unavailable, Every, Ordered),
            M::AgentRequestsSubscribe(_)
            | M::AgentRequestsUnsubscribe(_)
            | M::DeviceApprovalsSubscribe(_)
            | M::FileUploadStart(_)
            | M::FolderUploadStart(_)
            | M::FolderReplaceStart(_)
            | M::FolderReplaceFinish(_)
            | M::FilesMkdir(_) => (Required, Handled, Every, Ordered),
            M::TranscriptWindow(_)
            | M::TranscriptFollow(_)
            | M::TranscriptUnfollow(_)
            | M::TranscriptPreviews(_)
            | M::TranscriptSubagent(_)
            | M::TranscriptWorkflow(_)
            | M::TranscriptWorkflowRun(_)
            | M::TranscriptDelegation(_)
            | M::ConversationOpen(_)
            | M::ConversationOlder(_)
            | M::ConversationClose(_)
            | M::ConversationPreviews(_)
            | M::ConversationSubagent(_)
            | M::ConversationAway(_)
            | M::ConversationToolOutput(_)
            | M::ConversationRunningOutput(_)
            | M::EventsUnsubscribe(_) => (NotRequired, Handled, Every, Ordered),
            M::FileUploadChunk(_) | M::FolderUploadChunk(_) => (NotRequired, Handled, RefusedOnly, Ordered),

            M::PaneTerminalOpen(_) => (Required, Unavailable, Every, Terminal),
            M::PaneTerminalReplay(_) => (Required, Handled, Every, Terminal),
            M::PaneTerminalInput(_) | M::PaneTerminalResize(_) | M::PaneTerminalScroll(_) | M::PaneTerminalClose(_) => (NotRequired, Handled, Every, Terminal),
            M::ShellOpen(_) | M::ShellAttach(_) | M::ShellClose(_) | M::ShellList(_) => (Required, Handled, RefusedOnly, Terminal),
            M::ShellDetach(_) | M::ShellInput(_) | M::ShellResize(_) => (NotRequired, Handled, RefusedOnly, Terminal),

            M::PaneSendKeys(request) => (Required, Unavailable, Every, Concurrent(Light, PaneTurn::Pane(&request.pane_id), Runs)),
            M::PaneSendText(request) => (Required, Unavailable, Every, Concurrent(Light, PaneTurn::Pane(&request.pane_id), Runs)),
            M::AgentControlsSwitch(request) => (Required, Unavailable, Every, Concurrent(Light, PaneTurn::Pane(&request.pane_id), RunsToTheEnd)),
            M::AgentStop(request) => {
                let is_one = matches!(request.target, AgentStopTarget::Agent | AgentStopTarget::Workflow);
                let retry = if is_one { RunsToTheEnd } else { Runs };
                (Required, Unavailable, Every, Concurrent(Light, PaneTurn::Pane(&request.pane_id), retry))
            }
            M::AgentPrompt(request) => {
                let retry = Once {
                    request_id: &request.request_id,
                    idempotency_key: request.idempotency_key.as_deref(),
                };
                (Required, Unavailable, Every, Concurrent(Light, PaneTurn::Pane(&request.pane_id), retry))
            }
            M::AgentStart(request) => {
                let retry = Once {
                    request_id: &request.request_id,
                    idempotency_key: request.idempotency_key.as_deref(),
                };
                (Required, Unavailable, Every, Concurrent(Light, PaneTurn::None, retry))
            }
            M::QuestionAnswer(request) => (Required, Handled, Every, Concurrent(Light, PaneTurn::Question(&request.agent_request_id), Runs)),
            M::PermissionAnswer(request) => (
                Required,
                Handled,
                Every,
                Concurrent(Light, PaneTurn::Permission(&request.agent_request_id), Runs),
            ),

            M::GitStatus(_) | M::GitDiff(_) | M::AgentControls(_) | M::AgentBackground(_) | M::PaneScreenState(_) => {
                (Required, Unavailable, Every, Concurrent(Heavy, PaneTurn::None, Runs))
            }
            M::SessionsList(_)
            | M::DirectoryList(_)
            | M::SlashList(_)
            | M::UsageClaude(_)
            | M::UsageSessionContext(_)
            | M::UsageCodex(_)
            | M::AgentLaunchOptions(_) => (Required, Handled, Every, Concurrent(Heavy, PaneTurn::None, Runs)),

            M::AgentsList(_)
            | M::PaneRead(_)
            | M::PaneReportPresence(_)
            | M::WorkspaceCreate(_)
            | M::WorkspaceRename(_)
            | M::WorkspaceClose(_)
            | M::TabCreate(_)
            | M::TabRename(_)
            | M::TabClose(_)
            | M::WorktreeCreate(_) => (Required, Unavailable, Every, Concurrent(Light, PaneTurn::None, Runs)),
            M::PushStatus(_) | M::PushInstall(_) | M::PushRemove(_) => (NotRequired, Unavailable, Every, Concurrent(Light, PaneTurn::None, Runs)),
            M::PushUpdateMuted(_) | M::PushTest(_) | M::RelayStatus(_) | M::RelayInstall(_) | M::RelayRemove(_) => {
                (NotRequired, Handled, Every, Concurrent(Light, PaneTurn::None, Runs))
            }
            M::RelayAccess(_)
            | M::FilesRoots(_)
            | M::FilesList(_)
            | M::FilesDownload(_)
            | M::FilesDelete(_)
            | M::FilesRename(_)
            | M::FilesMove(_)
            | M::FilesCopy(_)
            | M::FilesTextRead(_)
            | M::FilesTextWrite(_)
            | M::ClaudeUsageStatus(_)
            | M::ClaudeUsageInstall(_)
            | M::ClaudeUsageRemove(_)
            | M::UsageAntigravity(_)
            | M::AntigravityUsageStatus(_)
            | M::AntigravityUsageInstall(_)
            | M::AntigravityUsageRemove(_)
            | M::ClaudeHooksStatus(_)
            | M::ClaudeHooksInstall(_)
            | M::ClaudeHooksRemove(_)
            | M::AntigravityHooksStatus(_)
            | M::AntigravityHooksInstall(_)
            | M::AntigravityHooksRemove(_)
            | M::YouShouldKnowRead(_)
            | M::YouShouldKnowAddKnown(_)
            | M::YouShouldKnowRemoveKnown(_)
            | M::YouShouldKnowKnewIt(_)
            | M::YouShouldKnowDismiss(_)
            | M::YouShouldKnowLearnMore(_)
            | M::YouShouldKnowRestore(_)
            | M::AgentsInstalled(_)
            | M::ModelCatalogRead(_)
            | M::AgentIntegrationStatus(_)
            | M::AgentIntegrationInstall(_)
            | M::AgentIntegrationRestore(_)
            | M::AgentActivationStatus(_)
            | M::AgentActivationEnable(_)
            | M::AgentActivationDisable(_)
            | M::AgentActivationRegister(_)
            | M::CodexPaneTitleStatus(_)
            | M::CodexPaneTitleInstall(_)
            | M::CodexPaneTitleRestore(_)
            | M::HerdrThemeRead(_)
            | M::ThemeReferenceStatus(_)
            | M::ThemeReferenceInstall(_)
            | M::ThemeReferenceRemove(_)
            | M::CodexLauncherStatus(_)
            | M::CodexLauncherInstall(_)
            | M::CodexLauncherRemove(_)
            | M::AuthorizedKeyRestore(_)
            | M::DevicesList(_)
            | M::DevicesRevoke(_)
            | M::DeviceRevokeSelf(_)
            | M::DeviceApprovalAnswer(_)
            | M::HostServiceStatus(_)
            | M::HostServiceUpdate(_)
            | M::HostServiceSetAutoUpdate(_)
            | M::HostServiceSetChannel(_)
            | M::QueueList(_)
            | M::QueueAdd(_)
            | M::QueueRemove(_)
            | M::QueueReorder(_)
            | M::HerdrSetup(_)
            | M::HerdrSetupStatus(_)
            | M::HerdrUpdateCheck(_)
            | M::HerdrUpdate(_)
            | M::HerdrUpdateStatus(_)
            | M::AdeStatus(_)
            | M::AgentSourceProjects(_)
            | M::AgentSourceCreateOptions(_)
            | M::AgentSourceAddProject(_) => (Required, Handled, Every, Concurrent(Light, PaneTurn::None, Runs)),
            M::AgentSourceCreate(request) => {
                let retry = Once {
                    request_id: &request.request_id,
                    idempotency_key: Some(&request.idempotency_key),
                };
                (Required, Handled, Every, Concurrent(Light, PaneTurn::None, retry))
            }
        };
        MessageTraits {
            is_write: message.is_write(),
            write_audit,
            hello,
            without_herdr,
            lane,
            panes: PaneScope::of(message),
        }
    }
}

impl<'a> PaneScope<'a> {
    fn of(message: &'a ClientMessage) -> Self {
        use ClientMessage as M;
        let herdr_only = |pane_id: &'a str| PaneScope::HerdrOnly(vec![pane_id]);
        match message {
            M::AgentPrompt(request) => PaneScope::AnySource(&request.pane_id),
            M::AgentStop(request) => PaneScope::AnySource(&request.pane_id),
            M::QueueAdd(request) => PaneScope::AnySource(&request.pane_id),
            M::QueueRemove(request) => PaneScope::AnySource(&request.pane_id),
            M::QueueReorder(request) => PaneScope::AnySource(&request.pane_id),
            M::QueueList(request) => request.pane_id.as_deref().map_or(PaneScope::None, PaneScope::AnySource),
            M::PaneSendKeys(request) => PaneScope::AnySource(&request.pane_id),
            M::PaneSendText(request) => PaneScope::AnySource(&request.pane_id),
            M::PaneRead(request) => herdr_only(&request.pane_id),
            M::PaneScreenState(request) => herdr_only(&request.pane_id),
            M::PaneReportPresence(request) => herdr_only(&request.pane_id),
            M::PaneTerminalOpen(request) => PaneScope::AnySource(&request.target),
            M::PaneTerminalReplay(request) => PaneScope::AnySource(&request.target),
            M::AgentControls(request) => PaneScope::Controls(&request.pane_id),
            M::AgentBackground(request) => PaneScope::AnySource(&request.pane_id),
            M::AgentControlsSwitch(request) => PaneScope::Controls(&request.pane_id),
            M::AgentStart(request) => herdr_only(&request.pane_id),
            M::UsageClaude(request) => request.pane_id.as_deref().map_or(PaneScope::None, PaneScope::AnySource),
            M::UsageCodex(request) => request.pane_id.as_deref().map_or(PaneScope::None, PaneScope::AnySource),
            M::SlashList(request) => request.pane_id.as_deref().map_or(PaneScope::None, PaneScope::AnySource),
            M::EventsSubscribe(request) => PaneScope::HerdrOnly(
                request
                    .subscriptions
                    .iter()
                    .filter_map(|subscription| subscription.pane_id.as_deref())
                    .collect(),
            ),
            M::Hello(_)
            | M::TranscriptLocate(_)
            | M::FileStat(_)
            | M::FileRead(_)
            | M::AgentRequestsSubscribe(_)
            | M::AgentRequestsUnsubscribe(_)
            | M::DeviceApprovalsSubscribe(_)
            | M::FileUploadStart(_)
            | M::FolderUploadStart(_)
            | M::FolderReplaceStart(_)
            | M::FolderReplaceFinish(_)
            | M::TranscriptWindow(_)
            | M::TranscriptFollow(_)
            | M::TranscriptUnfollow(_)
            | M::TranscriptPreviews(_)
            | M::TranscriptSubagent(_)
            | M::TranscriptWorkflow(_)
            | M::TranscriptWorkflowRun(_)
            | M::TranscriptDelegation(_)
            | M::ConversationOpen(_)
            | M::ConversationOlder(_)
            | M::ConversationClose(_)
            | M::ConversationPreviews(_)
            | M::ConversationSubagent(_)
            | M::ConversationAway(_)
            | M::ConversationToolOutput(_)
            | M::ConversationRunningOutput(_)
            | M::EventsUnsubscribe(_)
            | M::FileUploadChunk(_)
            | M::FolderUploadChunk(_)
            | M::PaneTerminalInput(_)
            | M::PaneTerminalResize(_)
            | M::PaneTerminalScroll(_)
            | M::PaneTerminalClose(_)
            | M::ShellOpen(_)
            | M::ShellAttach(_)
            | M::ShellClose(_)
            | M::ShellList(_)
            | M::ShellDetach(_)
            | M::ShellInput(_)
            | M::ShellResize(_)
            | M::QuestionAnswer(_)
            | M::PermissionAnswer(_)
            | M::GitStatus(_)
            | M::GitDiff(_)
            | M::SessionsList(_)
            | M::DirectoryList(_)
            | M::UsageSessionContext(_)
            | M::AgentLaunchOptions(_)
            | M::AgentsList(_)
            | M::WorkspaceCreate(_)
            | M::WorkspaceRename(_)
            | M::WorkspaceClose(_)
            | M::TabCreate(_)
            | M::TabRename(_)
            | M::TabClose(_)
            | M::WorktreeCreate(_)
            | M::PushStatus(_)
            | M::PushInstall(_)
            | M::PushRemove(_)
            | M::PushUpdateMuted(_)
            | M::PushTest(_)
            | M::RelayStatus(_)
            | M::RelayInstall(_)
            | M::RelayRemove(_)
            | M::RelayAccess(_)
            | M::FilesRoots(_)
            | M::FilesList(_)
            | M::FilesDownload(_)
            | M::FilesDelete(_)
            | M::FilesRename(_)
            | M::FilesMkdir(_)
            | M::FilesMove(_)
            | M::FilesCopy(_)
            | M::FilesTextRead(_)
            | M::FilesTextWrite(_)
            | M::ClaudeUsageStatus(_)
            | M::ClaudeUsageInstall(_)
            | M::ClaudeUsageRemove(_)
            | M::UsageAntigravity(_)
            | M::AntigravityUsageStatus(_)
            | M::AntigravityUsageInstall(_)
            | M::AntigravityUsageRemove(_)
            | M::ClaudeHooksStatus(_)
            | M::ClaudeHooksInstall(_)
            | M::ClaudeHooksRemove(_)
            | M::AntigravityHooksStatus(_)
            | M::AntigravityHooksInstall(_)
            | M::AntigravityHooksRemove(_)
            | M::YouShouldKnowRead(_)
            | M::YouShouldKnowAddKnown(_)
            | M::YouShouldKnowRemoveKnown(_)
            | M::YouShouldKnowKnewIt(_)
            | M::YouShouldKnowDismiss(_)
            | M::YouShouldKnowLearnMore(_)
            | M::YouShouldKnowRestore(_)
            | M::AgentsInstalled(_)
            | M::ModelCatalogRead(_)
            | M::AgentIntegrationStatus(_)
            | M::AgentIntegrationInstall(_)
            | M::AgentIntegrationRestore(_)
            | M::AgentActivationStatus(_)
            | M::AgentActivationEnable(_)
            | M::AgentActivationDisable(_)
            | M::AgentActivationRegister(_)
            | M::CodexPaneTitleStatus(_)
            | M::CodexPaneTitleInstall(_)
            | M::CodexPaneTitleRestore(_)
            | M::HerdrThemeRead(_)
            | M::ThemeReferenceStatus(_)
            | M::ThemeReferenceInstall(_)
            | M::ThemeReferenceRemove(_)
            | M::CodexLauncherStatus(_)
            | M::CodexLauncherInstall(_)
            | M::CodexLauncherRemove(_)
            | M::AuthorizedKeyRestore(_)
            | M::DevicesList(_)
            | M::DevicesRevoke(_)
            | M::DeviceRevokeSelf(_)
            | M::DeviceApprovalAnswer(_)
            | M::HostServiceStatus(_)
            | M::HostServiceUpdate(_)
            | M::HostServiceSetAutoUpdate(_)
            | M::HostServiceSetChannel(_)
            | M::HerdrSetup(_)
            | M::HerdrSetupStatus(_)
            | M::HerdrUpdateCheck(_)
            | M::HerdrUpdate(_)
            | M::HerdrUpdateStatus(_)
            | M::AdeStatus(_)
            | M::AgentSourceProjects(_)
            | M::AgentSourceCreateOptions(_)
            | M::AgentSourceAddProject(_)
            | M::AgentSourceCreate(_) => PaneScope::None,
        }
    }
}

impl WithoutHerdr {
    pub fn check_reply(self, reply: &ServerMessage) {
        debug_assert!(
            self == WithoutHerdr::Unavailable || !matches!(reply, ServerMessage::ErrorMessage(error) if error.code == ErrorCode::HerdrUnavailable),
            "宣告為 Handled 的訊息回了 herdr_unavailable"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use serde_json::{Value, json};

    use super::*;

    fn client_examples() -> Vec<Value> {
        std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/examples"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("client."))
            .map(|path| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
            .collect()
    }

    fn describe(traits: &MessageTraits, example: &Value) -> Value {
        let (lane, heavy_read, pane_turn, idempotent) = match traits.lane {
            Lane::Handshake => ("hello", false, "none", false),
            Lane::Ordered => ("ordered", false, "none", false),
            Lane::Terminal => ("terminal", false, "none", false),
            Lane::Concurrent(read_cost, pane_turn, retry) => {
                let pane_turn = match pane_turn {
                    PaneTurn::None => "none",
                    PaneTurn::Pane(pane_id) => {
                        assert_eq!(example["pane_id"], pane_id);
                        "pane_id"
                    }
                    PaneTurn::Question(agent_request_id) => {
                        assert_eq!(example["agent_request_id"], agent_request_id);
                        "question"
                    }
                    PaneTurn::Permission(agent_request_id) => {
                        assert_eq!(example["agent_request_id"], agent_request_id);
                        "permission"
                    }
                };
                let idempotent = match retry {
                    Retry::Runs | Retry::RunsToTheEnd => false,
                    Retry::Once { request_id, idempotency_key } => {
                        assert_eq!(example["request_id"], request_id);
                        assert_eq!(example["idempotency_key"].as_str(), idempotency_key);
                        true
                    }
                };
                ("concurrent", read_cost == ReadCost::Heavy, pane_turn, idempotent)
            }
        };
        json!({
            "write": traits.is_write,
            "write_audit": match traits.write_audit {
                WriteAudit::Every => "every",
                WriteAudit::RefusedOnly => "refused_only",
            },
            "requires_hello": traits.hello == Hello::Required,
            "without_herdr": match traits.without_herdr {
                WithoutHerdr::Unavailable => "unavailable",
                WithoutHerdr::Handled => "handled",
            },
            "lane": lane,
            "heavy_read": heavy_read,
            "pane_turn": pane_turn,
            "idempotent": idempotent,
        })
    }

    #[test]
    fn every_message_keeps_the_traits_it_had_before_they_were_declared_in_one_place() {
        let baseline: BTreeMap<String, Value> = serde_json::from_str(include_str!("message_traits/baseline.json")).unwrap();
        let mut compared = BTreeSet::new();

        for example in client_examples() {
            let kind = example["type"].as_str().unwrap().to_owned();
            let Some(expected) = baseline.get(&kind) else { continue };
            let message: ClientMessage = serde_json::from_value(example.clone()).unwrap();

            assert_eq!(&describe(&MessageTraits::of(&message), &example), expected, "{kind}");
            compared.insert(kind);
        }

        assert_eq!(compared, baseline.into_keys().collect());
    }

    #[test]
    fn every_message_that_names_a_pane_declares_which_sources_it_works_on() {
        for example in client_examples() {
            let message: ClientMessage = serde_json::from_value(example.clone()).unwrap();
            let is_terminal = example["type"].as_str().unwrap().starts_with("pane.terminal.");
            let named: Vec<&str> = [example["pane_id"].as_str(), example["target"].as_str().filter(|_| is_terminal)]
                .into_iter()
                .flatten()
                .chain(
                    example["subscriptions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| entry["pane_id"].as_str()),
                )
                .collect();

            let declared = match MessageTraits::of(&message).panes {
                PaneScope::None => Vec::new(),
                PaneScope::HerdrOnly(panes) => panes,
                PaneScope::AnySource(pane) | PaneScope::Controls(pane) => vec![pane],
            };

            assert_eq!(declared, named, "{example}");
        }
    }
}
