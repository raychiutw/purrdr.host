// 由 protocol/host-service.schema.json 產生，不要手動修改。重新產生:cd host-service && cargo run -p protocol-codegen

import Foundation

/// 主機服務協定(ADR-0010)的訊息型別。
public enum HostServiceProtocol {
    /// 協定版本(schema 的 `x-protocol-version`)。
    public static let version = 1
    /// 主機取檔的排除清單(schema 的 `x-excluded-file-locations`)。
    public static let excludedFileLocations = [".ssh", ".gnupg", ".aws", ".azure", ".config/gcloud", ".kube", ".docker", ".netrc", ".npmrc", ".pypirc", ".git-credentials", ".config/gh", ".cargo/credentials", ".cargo/credentials.toml", ".password-store", ".local/share/keyrings", "Library/Keychains", ".codex/auth.json", ".claude/.credentials.json", ".claude.json", ".purrdr/host-service", ".purrdr/push-*", ".env", ".env.*", ".vault-token", ".terraform.d", ".m2/settings.xml", ".git/config", ".bash_history", ".zsh_history", "ConsoleHost_history.txt", "Library/Application Support/Google/Chrome", "Library/Application Support/Microsoft Edge", "Library/Application Support/BraveSoftware", "Library/Application Support/Firefox", "Library/Cookies", "Library/Safari", ".mozilla", ".config/google-chrome", ".config/chromium", ".config/microsoft-edge", ".config/BraveSoftware", "AppData/Local/Google/Chrome/User Data", "AppData/Local/Microsoft/Edge/User Data", "AppData/Local/BraveSoftware", "AppData/Roaming/Mozilla/Firefox", "AppData/Roaming/Microsoft/Credentials", "AppData/Roaming/Microsoft/Protect"]
    /// 主機取檔在工作目錄以外可放行的系統暫存目錄(schema 的 `x-temporary-file-locations`)。
    public static let temporaryFileLocations = ["/tmp", "/private/tmp", "/var/folders", "/private/var/folders"]
    /// 暫存目錄底下的上傳資料夾名稱(schema 的 `x-upload-folder`;Unix 之後接 `-<uid>`)。
    public static let uploadFolder = "purrdr-uploads"
    /// 主機取檔的大小上限(schema 的 `x-maximum-file-size`)。
    public static let maximumFileSize = 26214400
    /// 主機取檔一次讀取最多回傳的 bytes(schema 的 `x-maximum-file-chunk`)。
    public static let maximumFileChunk = 1048576
}

extension HostServiceProtocol {
    /// app 送給主機服務的訊息，以 type 區分。標 x-write 的是寫入類操作，唯讀裝置送出時被拒絕(read_only_device)。
    public enum ClientMessage: Codable, Sendable, Equatable {
        case hello(Hello)
        case agentsList(AgentsList)
        case paneSendKeys(PaneSendKeys)
        case transcriptLocate(TranscriptLocate)
        case transcriptWindow(TranscriptWindow)
        case transcriptFollow(TranscriptFollow)
        case transcriptUnfollow(TranscriptUnfollow)
        case transcriptPreviews(TranscriptPreviews)
        case transcriptSubagent(TranscriptSubagent)
        case transcriptWorkflow(TranscriptWorkflow)
        case transcriptWorkflowRun(TranscriptWorkflowRun)
        case transcriptDelegation(TranscriptDelegation)
        case conversationOpen(ConversationOpen)
        case conversationOlder(ConversationOlder)
        case conversationClose(ConversationClose)
        case conversationPreviews(ConversationPreviews)
        case conversationSubagent(ConversationSubagent)
        case conversationAway(ConversationAway)
        case conversationToolOutput(ConversationToolOutput)
        case conversationRunningOutput(ConversationRunningOutput)
        case agentControls(AgentControls)
        case paneScreenState(PaneScreenState)
        case agentControlsSwitch(AgentControlsSwitch)
        case agentStop(AgentStop)
        case agentBackground(AgentBackground)
        case adeStatus(AdeStatus)
        case agentSourceProjects(AgentSourceProjects)
        case agentSourceCreateOptions(AgentSourceCreateOptions)
        case agentSourceAddProject(AgentSourceAddProject)
        case agentSourceCreate(AgentSourceCreate)
        case paneSendText(PaneSendText)
        case agentPrompt(AgentPrompt)
        case eventsSubscribe(EventsSubscribe)
        case eventsUnsubscribe(EventsUnsubscribe)
        case paneTerminalOpen(PaneTerminalOpen)
        case paneTerminalInput(PaneTerminalInput)
        case paneTerminalResize(PaneTerminalResize)
        case paneTerminalScroll(PaneTerminalScroll)
        case paneTerminalClose(PaneTerminalClose)
        case paneTerminalReplay(PaneTerminalReplay)
        case shellOpen(ShellOpen)
        case shellAttach(ShellAttach)
        case shellDetach(ShellDetach)
        case shellInput(ShellInput)
        case shellResize(ShellResize)
        case shellClose(ShellClose)
        case shellList(ShellList)
        case fileStat(FileStat)
        case fileRead(FileRead)
        case directoryList(DirectoryList)
        case filesRoots(FilesRoots)
        case filesList(FilesList)
        case filesDownload(FilesDownload)
        case filesDelete(FilesDelete)
        case filesRename(FilesRename)
        case filesMkdir(FilesMkdir)
        case filesMove(FilesMove)
        case filesCopy(FilesCopy)
        case filesTextRead(FilesTextRead)
        case filesTextWrite(FilesTextWrite)
        case slashList(SlashList)
        case pushStatus(PushStatus)
        case pushInstall(PushInstall)
        case pushRemove(PushRemove)
        case relayStatus(RelayStatus)
        case relayInstall(RelayInstall)
        case relayRemove(RelayRemove)
        case relayAccess(RelayAccess)
        case pushUpdateMuted(PushUpdateMuted)
        case pushTest(PushTest)
        case usageCodex(UsageCodex)
        case usageClaude(UsageClaude)
        case usageSessionContext(UsageSessionContext)
        case claudeUsageStatus(ClaudeUsageStatus)
        case claudeUsageInstall(ClaudeUsageInstall)
        case claudeUsageRemove(ClaudeUsageRemove)
        case usageAntigravity(UsageAntigravity)
        case antigravityUsageStatus(AntigravityUsageStatus)
        case antigravityUsageInstall(AntigravityUsageInstall)
        case antigravityUsageRemove(AntigravityUsageRemove)
        case claudeHooksStatus(ClaudeHooksStatus)
        case claudeHooksInstall(ClaudeHooksInstall)
        case claudeHooksRemove(ClaudeHooksRemove)
        case antigravityHooksStatus(AntigravityHooksStatus)
        case antigravityHooksInstall(AntigravityHooksInstall)
        case antigravityHooksRemove(AntigravityHooksRemove)
        case youShouldKnowRead(YouShouldKnowRead)
        case youShouldKnowAddKnown(YouShouldKnowAddKnown)
        case youShouldKnowRemoveKnown(YouShouldKnowRemoveKnown)
        case youShouldKnowKnewIt(YouShouldKnowKnewIt)
        case youShouldKnowDismiss(YouShouldKnowDismiss)
        case youShouldKnowLearnMore(YouShouldKnowLearnMore)
        case youShouldKnowRestore(YouShouldKnowRestore)
        case agentsInstalled(AgentsInstalled)
        case modelCatalogRead(ModelCatalogRead)
        case agentIntegrationStatus(AgentIntegrationStatus)
        case agentIntegrationInstall(AgentIntegrationInstall)
        case agentIntegrationRestore(AgentIntegrationRestore)
        case agentActivationStatus(AgentActivationStatus)
        case agentActivationEnable(AgentActivationEnable)
        case agentActivationDisable(AgentActivationDisable)
        case agentActivationRegister(AgentActivationRegister)
        case codexPaneTitleStatus(CodexPaneTitleStatus)
        case codexPaneTitleInstall(CodexPaneTitleInstall)
        case codexPaneTitleRestore(CodexPaneTitleRestore)
        case herdrThemeRead(HerdrThemeRead)
        case themeReferenceStatus(ThemeReferenceStatus)
        case themeReferenceInstall(ThemeReferenceInstall)
        case themeReferenceRemove(ThemeReferenceRemove)
        case codexLauncherStatus(CodexLauncherStatus)
        case codexLauncherInstall(CodexLauncherInstall)
        case codexLauncherRemove(CodexLauncherRemove)
        case authorizedKeyRestore(AuthorizedKeyRestore)
        case agentRequestsSubscribe(AgentRequestsSubscribe)
        case agentRequestsUnsubscribe(AgentRequestsUnsubscribe)
        case permissionAnswer(PermissionAnswer)
        case questionAnswer(QuestionAnswer)
        case workspaceCreate(WorkspaceCreate)
        case workspaceRename(WorkspaceRename)
        case tabRename(TabRename)
        case tabCreate(TabCreate)
        case tabClose(TabClose)
        case workspaceClose(WorkspaceClose)
        case worktreeCreate(WorktreeCreate)
        case agentStart(AgentStart)
        case fileUploadStart(FileUploadStart)
        case fileUploadChunk(FileUploadChunk)
        case folderUploadStart(FolderUploadStart)
        case folderUploadChunk(FolderUploadChunk)
        case folderReplaceStart(FolderReplaceStart)
        case folderReplaceFinish(FolderReplaceFinish)
        case paneReportPresence(PaneReportPresence)
        case devicesList(DevicesList)
        case devicesRevoke(DevicesRevoke)
        case deviceRevokeSelf(DeviceRevokeSelf)
        case deviceApprovalsSubscribe(DeviceApprovalsSubscribe)
        case deviceApprovalAnswer(DeviceApprovalAnswer)
        case hostServiceStatus(HostServiceStatus)
        case hostServiceUpdate(HostServiceUpdate)
        case hostServiceSetAutoUpdate(HostServiceSetAutoUpdate)
        case hostServiceSetChannel(HostServiceSetChannel)
        case paneRead(PaneRead)
        case sessionsList(SessionsList)
        case agentLaunchOptions(AgentLaunchOptions)
        case gitStatus(GitStatus)
        case gitDiff(GitDiff)
        case queueList(QueueList)
        case queueAdd(QueueAdd)
        case queueRemove(QueueRemove)
        case queueReorder(QueueReorder)
        case herdrSetup(HerdrSetup)
        case herdrSetupStatus(HerdrSetupStatus)
        case herdrUpdateCheck(HerdrUpdateCheck)
        case herdrUpdate(HerdrUpdate)
        case herdrUpdateStatus(HerdrUpdateStatus)

        private enum TypeKey: String, CodingKey {
            case type
        }

        public init(from decoder: any Decoder) throws {
            let container = try decoder.container(keyedBy: TypeKey.self)
            let type = try container.decode(String.self, forKey: .type)
            switch type {
            case "hello": self = .hello(try Hello(from: decoder))
            case "agents.list": self = .agentsList(try AgentsList(from: decoder))
            case "pane.send_keys": self = .paneSendKeys(try PaneSendKeys(from: decoder))
            case "transcript.locate": self = .transcriptLocate(try TranscriptLocate(from: decoder))
            case "transcript.window": self = .transcriptWindow(try TranscriptWindow(from: decoder))
            case "transcript.follow": self = .transcriptFollow(try TranscriptFollow(from: decoder))
            case "transcript.unfollow": self = .transcriptUnfollow(try TranscriptUnfollow(from: decoder))
            case "transcript.previews": self = .transcriptPreviews(try TranscriptPreviews(from: decoder))
            case "transcript.subagent": self = .transcriptSubagent(try TranscriptSubagent(from: decoder))
            case "transcript.workflow": self = .transcriptWorkflow(try TranscriptWorkflow(from: decoder))
            case "transcript.workflow_run": self = .transcriptWorkflowRun(try TranscriptWorkflowRun(from: decoder))
            case "transcript.delegation": self = .transcriptDelegation(try TranscriptDelegation(from: decoder))
            case "conversation.open": self = .conversationOpen(try ConversationOpen(from: decoder))
            case "conversation.older": self = .conversationOlder(try ConversationOlder(from: decoder))
            case "conversation.close": self = .conversationClose(try ConversationClose(from: decoder))
            case "conversation.previews": self = .conversationPreviews(try ConversationPreviews(from: decoder))
            case "conversation.subagent": self = .conversationSubagent(try ConversationSubagent(from: decoder))
            case "conversation.away": self = .conversationAway(try ConversationAway(from: decoder))
            case "conversation.tool_output": self = .conversationToolOutput(try ConversationToolOutput(from: decoder))
            case "conversation.running_output": self = .conversationRunningOutput(try ConversationRunningOutput(from: decoder))
            case "agent.controls": self = .agentControls(try AgentControls(from: decoder))
            case "pane.screen_state": self = .paneScreenState(try PaneScreenState(from: decoder))
            case "agent.controls.switch": self = .agentControlsSwitch(try AgentControlsSwitch(from: decoder))
            case "agent.stop": self = .agentStop(try AgentStop(from: decoder))
            case "agent.background": self = .agentBackground(try AgentBackground(from: decoder))
            case "ade.status": self = .adeStatus(try AdeStatus(from: decoder))
            case "agent_source.projects": self = .agentSourceProjects(try AgentSourceProjects(from: decoder))
            case "agent_source.create_options": self = .agentSourceCreateOptions(try AgentSourceCreateOptions(from: decoder))
            case "agent_source.add_project": self = .agentSourceAddProject(try AgentSourceAddProject(from: decoder))
            case "agent_source.create": self = .agentSourceCreate(try AgentSourceCreate(from: decoder))
            case "pane.send_text": self = .paneSendText(try PaneSendText(from: decoder))
            case "agent.prompt": self = .agentPrompt(try AgentPrompt(from: decoder))
            case "events.subscribe": self = .eventsSubscribe(try EventsSubscribe(from: decoder))
            case "events.unsubscribe": self = .eventsUnsubscribe(try EventsUnsubscribe(from: decoder))
            case "pane.terminal.open": self = .paneTerminalOpen(try PaneTerminalOpen(from: decoder))
            case "pane.terminal.input": self = .paneTerminalInput(try PaneTerminalInput(from: decoder))
            case "pane.terminal.resize": self = .paneTerminalResize(try PaneTerminalResize(from: decoder))
            case "pane.terminal.scroll": self = .paneTerminalScroll(try PaneTerminalScroll(from: decoder))
            case "pane.terminal.close": self = .paneTerminalClose(try PaneTerminalClose(from: decoder))
            case "pane.terminal.replay": self = .paneTerminalReplay(try PaneTerminalReplay(from: decoder))
            case "shell.open": self = .shellOpen(try ShellOpen(from: decoder))
            case "shell.attach": self = .shellAttach(try ShellAttach(from: decoder))
            case "shell.detach": self = .shellDetach(try ShellDetach(from: decoder))
            case "shell.input": self = .shellInput(try ShellInput(from: decoder))
            case "shell.resize": self = .shellResize(try ShellResize(from: decoder))
            case "shell.close": self = .shellClose(try ShellClose(from: decoder))
            case "shell.list": self = .shellList(try ShellList(from: decoder))
            case "file.stat": self = .fileStat(try FileStat(from: decoder))
            case "file.read": self = .fileRead(try FileRead(from: decoder))
            case "directory.list": self = .directoryList(try DirectoryList(from: decoder))
            case "files.roots": self = .filesRoots(try FilesRoots(from: decoder))
            case "files.list": self = .filesList(try FilesList(from: decoder))
            case "files.download": self = .filesDownload(try FilesDownload(from: decoder))
            case "files.delete": self = .filesDelete(try FilesDelete(from: decoder))
            case "files.rename": self = .filesRename(try FilesRename(from: decoder))
            case "files.mkdir": self = .filesMkdir(try FilesMkdir(from: decoder))
            case "files.move": self = .filesMove(try FilesMove(from: decoder))
            case "files.copy": self = .filesCopy(try FilesCopy(from: decoder))
            case "files.text.read": self = .filesTextRead(try FilesTextRead(from: decoder))
            case "files.text.write": self = .filesTextWrite(try FilesTextWrite(from: decoder))
            case "slash.list": self = .slashList(try SlashList(from: decoder))
            case "push.status": self = .pushStatus(try PushStatus(from: decoder))
            case "push.install": self = .pushInstall(try PushInstall(from: decoder))
            case "push.remove": self = .pushRemove(try PushRemove(from: decoder))
            case "relay.status": self = .relayStatus(try RelayStatus(from: decoder))
            case "relay.install": self = .relayInstall(try RelayInstall(from: decoder))
            case "relay.remove": self = .relayRemove(try RelayRemove(from: decoder))
            case "relay.access": self = .relayAccess(try RelayAccess(from: decoder))
            case "push.update_muted": self = .pushUpdateMuted(try PushUpdateMuted(from: decoder))
            case "push.test": self = .pushTest(try PushTest(from: decoder))
            case "usage.codex": self = .usageCodex(try UsageCodex(from: decoder))
            case "usage.claude": self = .usageClaude(try UsageClaude(from: decoder))
            case "usage.session_context": self = .usageSessionContext(try UsageSessionContext(from: decoder))
            case "claude_usage.status": self = .claudeUsageStatus(try ClaudeUsageStatus(from: decoder))
            case "claude_usage.install": self = .claudeUsageInstall(try ClaudeUsageInstall(from: decoder))
            case "claude_usage.remove": self = .claudeUsageRemove(try ClaudeUsageRemove(from: decoder))
            case "usage.antigravity": self = .usageAntigravity(try UsageAntigravity(from: decoder))
            case "antigravity_usage.status": self = .antigravityUsageStatus(try AntigravityUsageStatus(from: decoder))
            case "antigravity_usage.install": self = .antigravityUsageInstall(try AntigravityUsageInstall(from: decoder))
            case "antigravity_usage.remove": self = .antigravityUsageRemove(try AntigravityUsageRemove(from: decoder))
            case "claude_hooks.status": self = .claudeHooksStatus(try ClaudeHooksStatus(from: decoder))
            case "claude_hooks.install": self = .claudeHooksInstall(try ClaudeHooksInstall(from: decoder))
            case "claude_hooks.remove": self = .claudeHooksRemove(try ClaudeHooksRemove(from: decoder))
            case "antigravity_hooks.status": self = .antigravityHooksStatus(try AntigravityHooksStatus(from: decoder))
            case "antigravity_hooks.install": self = .antigravityHooksInstall(try AntigravityHooksInstall(from: decoder))
            case "antigravity_hooks.remove": self = .antigravityHooksRemove(try AntigravityHooksRemove(from: decoder))
            case "you_should_know.read": self = .youShouldKnowRead(try YouShouldKnowRead(from: decoder))
            case "you_should_know.add_known": self = .youShouldKnowAddKnown(try YouShouldKnowAddKnown(from: decoder))
            case "you_should_know.remove_known": self = .youShouldKnowRemoveKnown(try YouShouldKnowRemoveKnown(from: decoder))
            case "you_should_know.knew_it": self = .youShouldKnowKnewIt(try YouShouldKnowKnewIt(from: decoder))
            case "you_should_know.dismiss": self = .youShouldKnowDismiss(try YouShouldKnowDismiss(from: decoder))
            case "you_should_know.learn_more": self = .youShouldKnowLearnMore(try YouShouldKnowLearnMore(from: decoder))
            case "you_should_know.restore": self = .youShouldKnowRestore(try YouShouldKnowRestore(from: decoder))
            case "agents.installed": self = .agentsInstalled(try AgentsInstalled(from: decoder))
            case "model_catalog.read": self = .modelCatalogRead(try ModelCatalogRead(from: decoder))
            case "agent_integration.status": self = .agentIntegrationStatus(try AgentIntegrationStatus(from: decoder))
            case "agent_integration.install": self = .agentIntegrationInstall(try AgentIntegrationInstall(from: decoder))
            case "agent_integration.restore": self = .agentIntegrationRestore(try AgentIntegrationRestore(from: decoder))
            case "agent_activation.status": self = .agentActivationStatus(try AgentActivationStatus(from: decoder))
            case "agent_activation.enable": self = .agentActivationEnable(try AgentActivationEnable(from: decoder))
            case "agent_activation.disable": self = .agentActivationDisable(try AgentActivationDisable(from: decoder))
            case "agent_activation.register": self = .agentActivationRegister(try AgentActivationRegister(from: decoder))
            case "codex_pane_title.status": self = .codexPaneTitleStatus(try CodexPaneTitleStatus(from: decoder))
            case "codex_pane_title.install": self = .codexPaneTitleInstall(try CodexPaneTitleInstall(from: decoder))
            case "codex_pane_title.restore": self = .codexPaneTitleRestore(try CodexPaneTitleRestore(from: decoder))
            case "herdr_theme.read": self = .herdrThemeRead(try HerdrThemeRead(from: decoder))
            case "theme_reference.status": self = .themeReferenceStatus(try ThemeReferenceStatus(from: decoder))
            case "theme_reference.install": self = .themeReferenceInstall(try ThemeReferenceInstall(from: decoder))
            case "theme_reference.remove": self = .themeReferenceRemove(try ThemeReferenceRemove(from: decoder))
            case "codex_launcher.status": self = .codexLauncherStatus(try CodexLauncherStatus(from: decoder))
            case "codex_launcher.install": self = .codexLauncherInstall(try CodexLauncherInstall(from: decoder))
            case "codex_launcher.remove": self = .codexLauncherRemove(try CodexLauncherRemove(from: decoder))
            case "authorized_key.restore": self = .authorizedKeyRestore(try AuthorizedKeyRestore(from: decoder))
            case "agent_requests.subscribe": self = .agentRequestsSubscribe(try AgentRequestsSubscribe(from: decoder))
            case "agent_requests.unsubscribe": self = .agentRequestsUnsubscribe(try AgentRequestsUnsubscribe(from: decoder))
            case "permission.answer": self = .permissionAnswer(try PermissionAnswer(from: decoder))
            case "question.answer": self = .questionAnswer(try QuestionAnswer(from: decoder))
            case "workspace.create": self = .workspaceCreate(try WorkspaceCreate(from: decoder))
            case "workspace.rename": self = .workspaceRename(try WorkspaceRename(from: decoder))
            case "tab.rename": self = .tabRename(try TabRename(from: decoder))
            case "tab.create": self = .tabCreate(try TabCreate(from: decoder))
            case "tab.close": self = .tabClose(try TabClose(from: decoder))
            case "workspace.close": self = .workspaceClose(try WorkspaceClose(from: decoder))
            case "worktree.create": self = .worktreeCreate(try WorktreeCreate(from: decoder))
            case "agent.start": self = .agentStart(try AgentStart(from: decoder))
            case "file.upload.start": self = .fileUploadStart(try FileUploadStart(from: decoder))
            case "file.upload.chunk": self = .fileUploadChunk(try FileUploadChunk(from: decoder))
            case "folder.upload.start": self = .folderUploadStart(try FolderUploadStart(from: decoder))
            case "folder.upload.chunk": self = .folderUploadChunk(try FolderUploadChunk(from: decoder))
            case "folder.replace.start": self = .folderReplaceStart(try FolderReplaceStart(from: decoder))
            case "folder.replace.finish": self = .folderReplaceFinish(try FolderReplaceFinish(from: decoder))
            case "pane.report_presence": self = .paneReportPresence(try PaneReportPresence(from: decoder))
            case "devices.list": self = .devicesList(try DevicesList(from: decoder))
            case "devices.revoke": self = .devicesRevoke(try DevicesRevoke(from: decoder))
            case "device.revoke_self": self = .deviceRevokeSelf(try DeviceRevokeSelf(from: decoder))
            case "device_approvals.subscribe": self = .deviceApprovalsSubscribe(try DeviceApprovalsSubscribe(from: decoder))
            case "device_approval.answer": self = .deviceApprovalAnswer(try DeviceApprovalAnswer(from: decoder))
            case "host_service.status": self = .hostServiceStatus(try HostServiceStatus(from: decoder))
            case "host_service.update": self = .hostServiceUpdate(try HostServiceUpdate(from: decoder))
            case "host_service.set_auto_update": self = .hostServiceSetAutoUpdate(try HostServiceSetAutoUpdate(from: decoder))
            case "host_service.set_channel": self = .hostServiceSetChannel(try HostServiceSetChannel(from: decoder))
            case "pane.read": self = .paneRead(try PaneRead(from: decoder))
            case "sessions.list": self = .sessionsList(try SessionsList(from: decoder))
            case "agent.launch_options": self = .agentLaunchOptions(try AgentLaunchOptions(from: decoder))
            case "git.status": self = .gitStatus(try GitStatus(from: decoder))
            case "git.diff": self = .gitDiff(try GitDiff(from: decoder))
            case "queue.list": self = .queueList(try QueueList(from: decoder))
            case "queue.add": self = .queueAdd(try QueueAdd(from: decoder))
            case "queue.remove": self = .queueRemove(try QueueRemove(from: decoder))
            case "queue.reorder": self = .queueReorder(try QueueReorder(from: decoder))
            case "herdr.setup": self = .herdrSetup(try HerdrSetup(from: decoder))
            case "herdr.setup.status": self = .herdrSetupStatus(try HerdrSetupStatus(from: decoder))
            case "herdr.update.check": self = .herdrUpdateCheck(try HerdrUpdateCheck(from: decoder))
            case "herdr.update": self = .herdrUpdate(try HerdrUpdate(from: decoder))
            case "herdr.update.status": self = .herdrUpdateStatus(try HerdrUpdateStatus(from: decoder))
            default:
                throw DecodingError.dataCorruptedError(forKey: .type, in: container, debugDescription: "unknown message type \(type)")
            }
        }

        public func encode(to encoder: any Encoder) throws {
            var container = encoder.container(keyedBy: TypeKey.self)
            switch self {
            case .hello(let message):
                try container.encode("hello", forKey: .type)
                try message.encode(to: encoder)
            case .agentsList(let message):
                try container.encode("agents.list", forKey: .type)
                try message.encode(to: encoder)
            case .paneSendKeys(let message):
                try container.encode("pane.send_keys", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptLocate(let message):
                try container.encode("transcript.locate", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWindow(let message):
                try container.encode("transcript.window", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptFollow(let message):
                try container.encode("transcript.follow", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptUnfollow(let message):
                try container.encode("transcript.unfollow", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptPreviews(let message):
                try container.encode("transcript.previews", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptSubagent(let message):
                try container.encode("transcript.subagent", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWorkflow(let message):
                try container.encode("transcript.workflow", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWorkflowRun(let message):
                try container.encode("transcript.workflow_run", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptDelegation(let message):
                try container.encode("transcript.delegation", forKey: .type)
                try message.encode(to: encoder)
            case .conversationOpen(let message):
                try container.encode("conversation.open", forKey: .type)
                try message.encode(to: encoder)
            case .conversationOlder(let message):
                try container.encode("conversation.older", forKey: .type)
                try message.encode(to: encoder)
            case .conversationClose(let message):
                try container.encode("conversation.close", forKey: .type)
                try message.encode(to: encoder)
            case .conversationPreviews(let message):
                try container.encode("conversation.previews", forKey: .type)
                try message.encode(to: encoder)
            case .conversationSubagent(let message):
                try container.encode("conversation.subagent", forKey: .type)
                try message.encode(to: encoder)
            case .conversationAway(let message):
                try container.encode("conversation.away", forKey: .type)
                try message.encode(to: encoder)
            case .conversationToolOutput(let message):
                try container.encode("conversation.tool_output", forKey: .type)
                try message.encode(to: encoder)
            case .conversationRunningOutput(let message):
                try container.encode("conversation.running_output", forKey: .type)
                try message.encode(to: encoder)
            case .agentControls(let message):
                try container.encode("agent.controls", forKey: .type)
                try message.encode(to: encoder)
            case .paneScreenState(let message):
                try container.encode("pane.screen_state", forKey: .type)
                try message.encode(to: encoder)
            case .agentControlsSwitch(let message):
                try container.encode("agent.controls.switch", forKey: .type)
                try message.encode(to: encoder)
            case .agentStop(let message):
                try container.encode("agent.stop", forKey: .type)
                try message.encode(to: encoder)
            case .agentBackground(let message):
                try container.encode("agent.background", forKey: .type)
                try message.encode(to: encoder)
            case .adeStatus(let message):
                try container.encode("ade.status", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceProjects(let message):
                try container.encode("agent_source.projects", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceCreateOptions(let message):
                try container.encode("agent_source.create_options", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceAddProject(let message):
                try container.encode("agent_source.add_project", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceCreate(let message):
                try container.encode("agent_source.create", forKey: .type)
                try message.encode(to: encoder)
            case .paneSendText(let message):
                try container.encode("pane.send_text", forKey: .type)
                try message.encode(to: encoder)
            case .agentPrompt(let message):
                try container.encode("agent.prompt", forKey: .type)
                try message.encode(to: encoder)
            case .eventsSubscribe(let message):
                try container.encode("events.subscribe", forKey: .type)
                try message.encode(to: encoder)
            case .eventsUnsubscribe(let message):
                try container.encode("events.unsubscribe", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalOpen(let message):
                try container.encode("pane.terminal.open", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalInput(let message):
                try container.encode("pane.terminal.input", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalResize(let message):
                try container.encode("pane.terminal.resize", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalScroll(let message):
                try container.encode("pane.terminal.scroll", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalClose(let message):
                try container.encode("pane.terminal.close", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalReplay(let message):
                try container.encode("pane.terminal.replay", forKey: .type)
                try message.encode(to: encoder)
            case .shellOpen(let message):
                try container.encode("shell.open", forKey: .type)
                try message.encode(to: encoder)
            case .shellAttach(let message):
                try container.encode("shell.attach", forKey: .type)
                try message.encode(to: encoder)
            case .shellDetach(let message):
                try container.encode("shell.detach", forKey: .type)
                try message.encode(to: encoder)
            case .shellInput(let message):
                try container.encode("shell.input", forKey: .type)
                try message.encode(to: encoder)
            case .shellResize(let message):
                try container.encode("shell.resize", forKey: .type)
                try message.encode(to: encoder)
            case .shellClose(let message):
                try container.encode("shell.close", forKey: .type)
                try message.encode(to: encoder)
            case .shellList(let message):
                try container.encode("shell.list", forKey: .type)
                try message.encode(to: encoder)
            case .fileStat(let message):
                try container.encode("file.stat", forKey: .type)
                try message.encode(to: encoder)
            case .fileRead(let message):
                try container.encode("file.read", forKey: .type)
                try message.encode(to: encoder)
            case .directoryList(let message):
                try container.encode("directory.list", forKey: .type)
                try message.encode(to: encoder)
            case .filesRoots(let message):
                try container.encode("files.roots", forKey: .type)
                try message.encode(to: encoder)
            case .filesList(let message):
                try container.encode("files.list", forKey: .type)
                try message.encode(to: encoder)
            case .filesDownload(let message):
                try container.encode("files.download", forKey: .type)
                try message.encode(to: encoder)
            case .filesDelete(let message):
                try container.encode("files.delete", forKey: .type)
                try message.encode(to: encoder)
            case .filesRename(let message):
                try container.encode("files.rename", forKey: .type)
                try message.encode(to: encoder)
            case .filesMkdir(let message):
                try container.encode("files.mkdir", forKey: .type)
                try message.encode(to: encoder)
            case .filesMove(let message):
                try container.encode("files.move", forKey: .type)
                try message.encode(to: encoder)
            case .filesCopy(let message):
                try container.encode("files.copy", forKey: .type)
                try message.encode(to: encoder)
            case .filesTextRead(let message):
                try container.encode("files.text.read", forKey: .type)
                try message.encode(to: encoder)
            case .filesTextWrite(let message):
                try container.encode("files.text.write", forKey: .type)
                try message.encode(to: encoder)
            case .slashList(let message):
                try container.encode("slash.list", forKey: .type)
                try message.encode(to: encoder)
            case .pushStatus(let message):
                try container.encode("push.status", forKey: .type)
                try message.encode(to: encoder)
            case .pushInstall(let message):
                try container.encode("push.install", forKey: .type)
                try message.encode(to: encoder)
            case .pushRemove(let message):
                try container.encode("push.remove", forKey: .type)
                try message.encode(to: encoder)
            case .relayStatus(let message):
                try container.encode("relay.status", forKey: .type)
                try message.encode(to: encoder)
            case .relayInstall(let message):
                try container.encode("relay.install", forKey: .type)
                try message.encode(to: encoder)
            case .relayRemove(let message):
                try container.encode("relay.remove", forKey: .type)
                try message.encode(to: encoder)
            case .relayAccess(let message):
                try container.encode("relay.access", forKey: .type)
                try message.encode(to: encoder)
            case .pushUpdateMuted(let message):
                try container.encode("push.update_muted", forKey: .type)
                try message.encode(to: encoder)
            case .pushTest(let message):
                try container.encode("push.test", forKey: .type)
                try message.encode(to: encoder)
            case .usageCodex(let message):
                try container.encode("usage.codex", forKey: .type)
                try message.encode(to: encoder)
            case .usageClaude(let message):
                try container.encode("usage.claude", forKey: .type)
                try message.encode(to: encoder)
            case .usageSessionContext(let message):
                try container.encode("usage.session_context", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageStatus(let message):
                try container.encode("claude_usage.status", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageInstall(let message):
                try container.encode("claude_usage.install", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageRemove(let message):
                try container.encode("claude_usage.remove", forKey: .type)
                try message.encode(to: encoder)
            case .usageAntigravity(let message):
                try container.encode("usage.antigravity", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageStatus(let message):
                try container.encode("antigravity_usage.status", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageInstall(let message):
                try container.encode("antigravity_usage.install", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageRemove(let message):
                try container.encode("antigravity_usage.remove", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksStatus(let message):
                try container.encode("claude_hooks.status", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksInstall(let message):
                try container.encode("claude_hooks.install", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksRemove(let message):
                try container.encode("claude_hooks.remove", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksStatus(let message):
                try container.encode("antigravity_hooks.status", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksInstall(let message):
                try container.encode("antigravity_hooks.install", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksRemove(let message):
                try container.encode("antigravity_hooks.remove", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowRead(let message):
                try container.encode("you_should_know.read", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowAddKnown(let message):
                try container.encode("you_should_know.add_known", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowRemoveKnown(let message):
                try container.encode("you_should_know.remove_known", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowKnewIt(let message):
                try container.encode("you_should_know.knew_it", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowDismiss(let message):
                try container.encode("you_should_know.dismiss", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowLearnMore(let message):
                try container.encode("you_should_know.learn_more", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowRestore(let message):
                try container.encode("you_should_know.restore", forKey: .type)
                try message.encode(to: encoder)
            case .agentsInstalled(let message):
                try container.encode("agents.installed", forKey: .type)
                try message.encode(to: encoder)
            case .modelCatalogRead(let message):
                try container.encode("model_catalog.read", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationStatus(let message):
                try container.encode("agent_integration.status", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationInstall(let message):
                try container.encode("agent_integration.install", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationRestore(let message):
                try container.encode("agent_integration.restore", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationStatus(let message):
                try container.encode("agent_activation.status", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationEnable(let message):
                try container.encode("agent_activation.enable", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationDisable(let message):
                try container.encode("agent_activation.disable", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationRegister(let message):
                try container.encode("agent_activation.register", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleStatus(let message):
                try container.encode("codex_pane_title.status", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleInstall(let message):
                try container.encode("codex_pane_title.install", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleRestore(let message):
                try container.encode("codex_pane_title.restore", forKey: .type)
                try message.encode(to: encoder)
            case .herdrThemeRead(let message):
                try container.encode("herdr_theme.read", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceStatus(let message):
                try container.encode("theme_reference.status", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceInstall(let message):
                try container.encode("theme_reference.install", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceRemove(let message):
                try container.encode("theme_reference.remove", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherStatus(let message):
                try container.encode("codex_launcher.status", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherInstall(let message):
                try container.encode("codex_launcher.install", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherRemove(let message):
                try container.encode("codex_launcher.remove", forKey: .type)
                try message.encode(to: encoder)
            case .authorizedKeyRestore(let message):
                try container.encode("authorized_key.restore", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestsSubscribe(let message):
                try container.encode("agent_requests.subscribe", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestsUnsubscribe(let message):
                try container.encode("agent_requests.unsubscribe", forKey: .type)
                try message.encode(to: encoder)
            case .permissionAnswer(let message):
                try container.encode("permission.answer", forKey: .type)
                try message.encode(to: encoder)
            case .questionAnswer(let message):
                try container.encode("question.answer", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceCreate(let message):
                try container.encode("workspace.create", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceRename(let message):
                try container.encode("workspace.rename", forKey: .type)
                try message.encode(to: encoder)
            case .tabRename(let message):
                try container.encode("tab.rename", forKey: .type)
                try message.encode(to: encoder)
            case .tabCreate(let message):
                try container.encode("tab.create", forKey: .type)
                try message.encode(to: encoder)
            case .tabClose(let message):
                try container.encode("tab.close", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceClose(let message):
                try container.encode("workspace.close", forKey: .type)
                try message.encode(to: encoder)
            case .worktreeCreate(let message):
                try container.encode("worktree.create", forKey: .type)
                try message.encode(to: encoder)
            case .agentStart(let message):
                try container.encode("agent.start", forKey: .type)
                try message.encode(to: encoder)
            case .fileUploadStart(let message):
                try container.encode("file.upload.start", forKey: .type)
                try message.encode(to: encoder)
            case .fileUploadChunk(let message):
                try container.encode("file.upload.chunk", forKey: .type)
                try message.encode(to: encoder)
            case .folderUploadStart(let message):
                try container.encode("folder.upload.start", forKey: .type)
                try message.encode(to: encoder)
            case .folderUploadChunk(let message):
                try container.encode("folder.upload.chunk", forKey: .type)
                try message.encode(to: encoder)
            case .folderReplaceStart(let message):
                try container.encode("folder.replace.start", forKey: .type)
                try message.encode(to: encoder)
            case .folderReplaceFinish(let message):
                try container.encode("folder.replace.finish", forKey: .type)
                try message.encode(to: encoder)
            case .paneReportPresence(let message):
                try container.encode("pane.report_presence", forKey: .type)
                try message.encode(to: encoder)
            case .devicesList(let message):
                try container.encode("devices.list", forKey: .type)
                try message.encode(to: encoder)
            case .devicesRevoke(let message):
                try container.encode("devices.revoke", forKey: .type)
                try message.encode(to: encoder)
            case .deviceRevokeSelf(let message):
                try container.encode("device.revoke_self", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalsSubscribe(let message):
                try container.encode("device_approvals.subscribe", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalAnswer(let message):
                try container.encode("device_approval.answer", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceStatus(let message):
                try container.encode("host_service.status", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceUpdate(let message):
                try container.encode("host_service.update", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceSetAutoUpdate(let message):
                try container.encode("host_service.set_auto_update", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceSetChannel(let message):
                try container.encode("host_service.set_channel", forKey: .type)
                try message.encode(to: encoder)
            case .paneRead(let message):
                try container.encode("pane.read", forKey: .type)
                try message.encode(to: encoder)
            case .sessionsList(let message):
                try container.encode("sessions.list", forKey: .type)
                try message.encode(to: encoder)
            case .agentLaunchOptions(let message):
                try container.encode("agent.launch_options", forKey: .type)
                try message.encode(to: encoder)
            case .gitStatus(let message):
                try container.encode("git.status", forKey: .type)
                try message.encode(to: encoder)
            case .gitDiff(let message):
                try container.encode("git.diff", forKey: .type)
                try message.encode(to: encoder)
            case .queueList(let message):
                try container.encode("queue.list", forKey: .type)
                try message.encode(to: encoder)
            case .queueAdd(let message):
                try container.encode("queue.add", forKey: .type)
                try message.encode(to: encoder)
            case .queueRemove(let message):
                try container.encode("queue.remove", forKey: .type)
                try message.encode(to: encoder)
            case .queueReorder(let message):
                try container.encode("queue.reorder", forKey: .type)
                try message.encode(to: encoder)
            case .herdrSetup(let message):
                try container.encode("herdr.setup", forKey: .type)
                try message.encode(to: encoder)
            case .herdrSetupStatus(let message):
                try container.encode("herdr.setup.status", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdateCheck(let message):
                try container.encode("herdr.update.check", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdate(let message):
                try container.encode("herdr.update", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdateStatus(let message):
                try container.encode("herdr.update.status", forKey: .type)
                try message.encode(to: encoder)
            }
        }

        /// 寫入類訊息(schema 的 `x-write`);唯讀裝置送出時被拒絕。
        public var isWrite: Bool {
            switch self {
            case .paneSendKeys, .agentControlsSwitch, .agentStop, .agentSourceAddProject, .agentSourceCreate, .paneSendText, .agentPrompt, .paneTerminalInput, .paneTerminalResize, .paneTerminalScroll, .shellOpen, .shellAttach, .shellDetach, .shellInput, .shellResize, .shellClose, .filesDelete, .filesRename, .filesMkdir, .filesMove, .filesCopy, .filesTextWrite, .pushInstall, .pushRemove, .relayInstall, .relayRemove, .relayAccess, .pushUpdateMuted, .pushTest, .claudeUsageInstall, .claudeUsageRemove, .antigravityUsageInstall, .antigravityUsageRemove, .claudeHooksInstall, .claudeHooksRemove, .antigravityHooksInstall, .antigravityHooksRemove, .youShouldKnowAddKnown, .youShouldKnowRemoveKnown, .youShouldKnowKnewIt, .youShouldKnowDismiss, .youShouldKnowLearnMore, .youShouldKnowRestore, .agentIntegrationInstall, .agentIntegrationRestore, .agentActivationEnable, .agentActivationDisable, .agentActivationRegister, .codexPaneTitleInstall, .codexPaneTitleRestore, .themeReferenceInstall, .themeReferenceRemove, .codexLauncherInstall, .codexLauncherRemove, .authorizedKeyRestore, .permissionAnswer, .questionAnswer, .workspaceCreate, .workspaceRename, .tabRename, .tabCreate, .tabClose, .workspaceClose, .worktreeCreate, .agentStart, .fileUploadStart, .fileUploadChunk, .folderUploadStart, .folderUploadChunk, .folderReplaceStart, .folderReplaceFinish, .devicesRevoke, .deviceApprovalAnswer, .hostServiceUpdate, .hostServiceSetAutoUpdate, .hostServiceSetChannel, .queueAdd, .queueRemove, .queueReorder, .herdrSetup, .herdrUpdate: return true
            default: return false
            }
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務送給 app 的訊息，以 type 區分。
    public enum ServerMessage: Codable, Sendable, Equatable {
        case welcome(Welcome)
        case agentsListResult(AgentsListResult)
        case paneSendKeysResult(PaneSendKeysResult)
        case transcriptLocateResult(TranscriptLocateResult)
        case transcriptWindowResult(TranscriptWindowResult)
        case transcriptFollowResult(TranscriptFollowResult)
        case transcriptUpdate(TranscriptUpdate)
        case transcriptUnfollowResult(TranscriptUnfollowResult)
        case transcriptPreviewsResult(TranscriptPreviewsResult)
        case transcriptSubagentResult(TranscriptSubagentResult)
        case transcriptWorkflowResult(TranscriptWorkflowResult)
        case transcriptWorkflowRunResult(TranscriptWorkflowRunResult)
        case transcriptDelegationResult(TranscriptDelegationResult)
        case conversationOpenResult(ConversationOpenResult)
        case conversationUpdate(ConversationUpdate)
        case conversationLive(ConversationLive)
        case conversationOlderResult(ConversationOlderResult)
        case conversationCloseResult(ConversationCloseResult)
        case conversationPreviewsResult(ConversationPreviewsResult)
        case conversationSubagentResult(ConversationSubagentResult)
        case conversationAwayResult(ConversationAwayResult)
        case conversationToolOutputResult(ConversationToolOutputResult)
        case conversationRunningOutputResult(ConversationRunningOutputResult)
        case agentControlsResult(AgentControlsResult)
        case paneScreenStateResult(PaneScreenStateResult)
        case agentControlsSwitchResult(AgentControlsSwitchResult)
        case agentStopResult(AgentStopResult)
        case agentBackgroundResult(AgentBackgroundResult)
        case adeStatusResult(AdeStatusResult)
        case agentSourceProjectsResult(AgentSourceProjectsResult)
        case agentSourceCreateOptionsResult(AgentSourceCreateOptionsResult)
        case agentSourceAddProjectResult(AgentSourceAddProjectResult)
        case agentSourceCreateResult(AgentSourceCreateResult)
        case paneSendTextResult(PaneSendTextResult)
        case agentPromptResult(AgentPromptResult)
        case eventsSubscribeResult(EventsSubscribeResult)
        case subscribedEvent(SubscribedEvent)
        case eventsEnded(EventsEnded)
        case eventsUnsubscribeResult(EventsUnsubscribeResult)
        case paneTerminalOpenResult(PaneTerminalOpenResult)
        case paneTerminalFrame(PaneTerminalFrame)
        case paneTerminalClosed(PaneTerminalClosed)
        case paneTerminalReplayChunk(PaneTerminalReplayChunk)
        case paneTerminalReplayEnd(PaneTerminalReplayEnd)
        case shellOpenResult(ShellOpenResult)
        case shellAttachResult(ShellAttachResult)
        case shellOutput(ShellOutput)
        case shellInputModes(ShellInputModes)
        case shellDetached(ShellDetached)
        case shellClosed(ShellClosed)
        case shellCloseResult(ShellCloseResult)
        case shellListResult(ShellListResult)
        case fileStatResult(FileStatResult)
        case directoryListResult(DirectoryListResult)
        case filesRootsResult(FilesRootsResult)
        case filesListResult(FilesListResult)
        case filesDownloadResult(FilesDownloadResult)
        case filesDeleteResult(FilesDeleteResult)
        case filesRenameResult(FilesRenameResult)
        case filesMkdirResult(FilesMkdirResult)
        case filesMoveResult(FilesMoveResult)
        case filesCopyResult(FilesCopyResult)
        case filesTextReadResult(FilesTextReadResult)
        case filesTextWriteResult(FilesTextWriteResult)
        case slashListResult(SlashListResult)
        case fileReadResult(FileReadResult)
        case pushStatusResult(PushStatusResult)
        case pushInstallResult(PushInstallResult)
        case pushRemoveResult(PushRemoveResult)
        case relayStatusResult(RelayStatusResult)
        case relayInstallResult(RelayInstallResult)
        case relayRemoveResult(RelayRemoveResult)
        case relayAccessResult(RelayAccessResult)
        case pushUpdateMutedResult(PushUpdateMutedResult)
        case pushTestResult(PushTestResult)
        case usageCodexResult(UsageCodexResult)
        case usageClaudeResult(UsageClaudeResult)
        case usageSessionContextResult(UsageSessionContextResult)
        case claudeUsageStatusResult(ClaudeUsageStatusResult)
        case claudeUsageInstallResult(ClaudeUsageInstallResult)
        case claudeUsageRemoveResult(ClaudeUsageRemoveResult)
        case usageAntigravityResult(UsageAntigravityResult)
        case antigravityUsageStatusResult(AntigravityUsageStatusResult)
        case antigravityUsageInstallResult(AntigravityUsageInstallResult)
        case antigravityUsageRemoveResult(AntigravityUsageRemoveResult)
        case claudeHooksStatusResult(ClaudeHooksStatusResult)
        case claudeHooksInstallResult(ClaudeHooksInstallResult)
        case claudeHooksRemoveResult(ClaudeHooksRemoveResult)
        case antigravityHooksStatusResult(AntigravityHooksStatusResult)
        case antigravityHooksInstallResult(AntigravityHooksInstallResult)
        case antigravityHooksRemoveResult(AntigravityHooksRemoveResult)
        case youShouldKnowReadResult(YouShouldKnowReadResult)
        case youShouldKnowAddKnownResult(YouShouldKnowAddKnownResult)
        case youShouldKnowRemoveKnownResult(YouShouldKnowRemoveKnownResult)
        case youShouldKnowKnewItResult(YouShouldKnowKnewItResult)
        case youShouldKnowDismissResult(YouShouldKnowDismissResult)
        case youShouldKnowLearnMoreResult(YouShouldKnowLearnMoreResult)
        case youShouldKnowRestoreResult(YouShouldKnowRestoreResult)
        case agentsInstalledResult(AgentsInstalledResult)
        case modelCatalogReadResult(ModelCatalogReadResult)
        case agentIntegrationStatusResult(AgentIntegrationStatusResult)
        case agentIntegrationInstallResult(AgentIntegrationInstallResult)
        case agentIntegrationRestoreResult(AgentIntegrationRestoreResult)
        case agentActivationStatusResult(AgentActivationStatusResult)
        case agentActivationEnableResult(AgentActivationEnableResult)
        case agentActivationDisableResult(AgentActivationDisableResult)
        case agentActivationRegisterResult(AgentActivationRegisterResult)
        case codexPaneTitleStatusResult(CodexPaneTitleStatusResult)
        case codexPaneTitleInstallResult(CodexPaneTitleInstallResult)
        case codexPaneTitleRestoreResult(CodexPaneTitleRestoreResult)
        case herdrThemeReadResult(HerdrThemeReadResult)
        case themeReferenceStatusResult(ThemeReferenceStatusResult)
        case themeReferenceInstallResult(ThemeReferenceInstallResult)
        case themeReferenceRemoveResult(ThemeReferenceRemoveResult)
        case codexLauncherStatusResult(CodexLauncherStatusResult)
        case codexLauncherInstallResult(CodexLauncherInstallResult)
        case codexLauncherRemoveResult(CodexLauncherRemoveResult)
        case authorizedKeyRestoreResult(AuthorizedKeyRestoreResult)
        case agentRequestsSubscribeResult(AgentRequestsSubscribeResult)
        case agentRequestsUnsubscribeResult(AgentRequestsUnsubscribeResult)
        case permissionAnswerResult(PermissionAnswerResult)
        case questionAnswerResult(QuestionAnswerResult)
        case agentRequestOpened(AgentRequestOpened)
        case agentRequestClosed(AgentRequestClosed)
        case workspaceCreateResult(WorkspaceCreateResult)
        case workspaceRenameResult(WorkspaceRenameResult)
        case tabRenameResult(TabRenameResult)
        case tabCreateResult(TabCreateResult)
        case tabCloseResult(TabCloseResult)
        case workspaceCloseResult(WorkspaceCloseResult)
        case worktreeCreateResult(WorktreeCreateResult)
        case agentStartResult(AgentStartResult)
        case requestAccepted(RequestAccepted)
        case fileUploadStartResult(FileUploadStartResult)
        case fileUploadChunkResult(FileUploadChunkResult)
        case folderUploadStartResult(FolderUploadStartResult)
        case folderUploadChunkResult(FolderUploadChunkResult)
        case folderReplaceStartResult(FolderReplaceStartResult)
        case folderReplaceFinishResult(FolderReplaceFinishResult)
        case paneReportPresenceResult(PaneReportPresenceResult)
        case devicesListResult(DevicesListResult)
        case devicesRevokeResult(DevicesRevokeResult)
        case deviceRevokeSelfResult(DeviceRevokeSelfResult)
        case deviceApprovalsSubscribeResult(DeviceApprovalsSubscribeResult)
        case deviceApprovalAnswerResult(DeviceApprovalAnswerResult)
        case deviceApprovalOpened(DeviceApprovalOpened)
        case deviceApprovalClosed(DeviceApprovalClosed)
        case hostServiceStatusResult(HostServiceStatusResult)
        case hostServiceUpdateResult(HostServiceUpdateResult)
        case hostServiceSetAutoUpdateResult(HostServiceSetAutoUpdateResult)
        case hostServiceSetChannelResult(HostServiceSetChannelResult)
        case errorMessage(ErrorMessage)
        case paneReadResult(PaneReadResult)
        case sessionsListResult(SessionsListResult)
        case agentLaunchOptionsResult(AgentLaunchOptionsResult)
        case gitStatusResult(GitStatusResult)
        case gitDiffResult(GitDiffResult)
        case queueListResult(QueueListResult)
        case queueAddResult(QueueAddResult)
        case queueRemoveResult(QueueRemoveResult)
        case queueReorderResult(QueueReorderResult)
        case queueChanged(QueueChanged)
        case herdrSetupResult(HerdrSetupResult)
        case herdrSetupStatusResult(HerdrSetupStatusResult)
        case herdrUpdateCheckResult(HerdrUpdateCheckResult)
        case herdrUpdateResult(HerdrUpdateResult)
        case herdrUpdateStatusResult(HerdrUpdateStatusResult)

        private enum TypeKey: String, CodingKey {
            case type
        }

        public init(from decoder: any Decoder) throws {
            let container = try decoder.container(keyedBy: TypeKey.self)
            let type = try container.decode(String.self, forKey: .type)
            switch type {
            case "welcome": self = .welcome(try Welcome(from: decoder))
            case "agents.list.result": self = .agentsListResult(try AgentsListResult(from: decoder))
            case "pane.send_keys.result": self = .paneSendKeysResult(try PaneSendKeysResult(from: decoder))
            case "transcript.locate.result": self = .transcriptLocateResult(try TranscriptLocateResult(from: decoder))
            case "transcript.window.result": self = .transcriptWindowResult(try TranscriptWindowResult(from: decoder))
            case "transcript.follow.result": self = .transcriptFollowResult(try TranscriptFollowResult(from: decoder))
            case "transcript.update": self = .transcriptUpdate(try TranscriptUpdate(from: decoder))
            case "transcript.unfollow.result": self = .transcriptUnfollowResult(try TranscriptUnfollowResult(from: decoder))
            case "transcript.previews.result": self = .transcriptPreviewsResult(try TranscriptPreviewsResult(from: decoder))
            case "transcript.subagent.result": self = .transcriptSubagentResult(try TranscriptSubagentResult(from: decoder))
            case "transcript.workflow.result": self = .transcriptWorkflowResult(try TranscriptWorkflowResult(from: decoder))
            case "transcript.workflow_run.result": self = .transcriptWorkflowRunResult(try TranscriptWorkflowRunResult(from: decoder))
            case "transcript.delegation.result": self = .transcriptDelegationResult(try TranscriptDelegationResult(from: decoder))
            case "conversation.open.result": self = .conversationOpenResult(try ConversationOpenResult(from: decoder))
            case "conversation.update": self = .conversationUpdate(try ConversationUpdate(from: decoder))
            case "conversation.live": self = .conversationLive(try ConversationLive(from: decoder))
            case "conversation.older.result": self = .conversationOlderResult(try ConversationOlderResult(from: decoder))
            case "conversation.close.result": self = .conversationCloseResult(try ConversationCloseResult(from: decoder))
            case "conversation.previews.result": self = .conversationPreviewsResult(try ConversationPreviewsResult(from: decoder))
            case "conversation.subagent.result": self = .conversationSubagentResult(try ConversationSubagentResult(from: decoder))
            case "conversation.away.result": self = .conversationAwayResult(try ConversationAwayResult(from: decoder))
            case "conversation.tool_output.result": self = .conversationToolOutputResult(try ConversationToolOutputResult(from: decoder))
            case "conversation.running_output.result": self = .conversationRunningOutputResult(try ConversationRunningOutputResult(from: decoder))
            case "agent.controls.result": self = .agentControlsResult(try AgentControlsResult(from: decoder))
            case "pane.screen_state.result": self = .paneScreenStateResult(try PaneScreenStateResult(from: decoder))
            case "agent.controls.switch.result": self = .agentControlsSwitchResult(try AgentControlsSwitchResult(from: decoder))
            case "agent.stop.result": self = .agentStopResult(try AgentStopResult(from: decoder))
            case "agent.background.result": self = .agentBackgroundResult(try AgentBackgroundResult(from: decoder))
            case "ade.status.result": self = .adeStatusResult(try AdeStatusResult(from: decoder))
            case "agent_source.projects.result": self = .agentSourceProjectsResult(try AgentSourceProjectsResult(from: decoder))
            case "agent_source.create_options.result": self = .agentSourceCreateOptionsResult(try AgentSourceCreateOptionsResult(from: decoder))
            case "agent_source.add_project.result": self = .agentSourceAddProjectResult(try AgentSourceAddProjectResult(from: decoder))
            case "agent_source.create.result": self = .agentSourceCreateResult(try AgentSourceCreateResult(from: decoder))
            case "pane.send_text.result": self = .paneSendTextResult(try PaneSendTextResult(from: decoder))
            case "agent.prompt.result": self = .agentPromptResult(try AgentPromptResult(from: decoder))
            case "events.subscribe.result": self = .eventsSubscribeResult(try EventsSubscribeResult(from: decoder))
            case "events.event": self = .subscribedEvent(try SubscribedEvent(from: decoder))
            case "events.ended": self = .eventsEnded(try EventsEnded(from: decoder))
            case "events.unsubscribe.result": self = .eventsUnsubscribeResult(try EventsUnsubscribeResult(from: decoder))
            case "pane.terminal.open.result": self = .paneTerminalOpenResult(try PaneTerminalOpenResult(from: decoder))
            case "pane.terminal.frame": self = .paneTerminalFrame(try PaneTerminalFrame(from: decoder))
            case "pane.terminal.closed": self = .paneTerminalClosed(try PaneTerminalClosed(from: decoder))
            case "pane.terminal.replay.chunk": self = .paneTerminalReplayChunk(try PaneTerminalReplayChunk(from: decoder))
            case "pane.terminal.replay.end": self = .paneTerminalReplayEnd(try PaneTerminalReplayEnd(from: decoder))
            case "shell.open.result": self = .shellOpenResult(try ShellOpenResult(from: decoder))
            case "shell.attach.result": self = .shellAttachResult(try ShellAttachResult(from: decoder))
            case "shell.output": self = .shellOutput(try ShellOutput(from: decoder))
            case "shell.input_modes": self = .shellInputModes(try ShellInputModes(from: decoder))
            case "shell.detached": self = .shellDetached(try ShellDetached(from: decoder))
            case "shell.closed": self = .shellClosed(try ShellClosed(from: decoder))
            case "shell.close.result": self = .shellCloseResult(try ShellCloseResult(from: decoder))
            case "shell.list.result": self = .shellListResult(try ShellListResult(from: decoder))
            case "file.stat.result": self = .fileStatResult(try FileStatResult(from: decoder))
            case "directory.list.result": self = .directoryListResult(try DirectoryListResult(from: decoder))
            case "files.roots.result": self = .filesRootsResult(try FilesRootsResult(from: decoder))
            case "files.list.result": self = .filesListResult(try FilesListResult(from: decoder))
            case "files.download.result": self = .filesDownloadResult(try FilesDownloadResult(from: decoder))
            case "files.delete.result": self = .filesDeleteResult(try FilesDeleteResult(from: decoder))
            case "files.rename.result": self = .filesRenameResult(try FilesRenameResult(from: decoder))
            case "files.mkdir.result": self = .filesMkdirResult(try FilesMkdirResult(from: decoder))
            case "files.move.result": self = .filesMoveResult(try FilesMoveResult(from: decoder))
            case "files.copy.result": self = .filesCopyResult(try FilesCopyResult(from: decoder))
            case "files.text.read.result": self = .filesTextReadResult(try FilesTextReadResult(from: decoder))
            case "files.text.write.result": self = .filesTextWriteResult(try FilesTextWriteResult(from: decoder))
            case "slash.list.result": self = .slashListResult(try SlashListResult(from: decoder))
            case "file.read.result": self = .fileReadResult(try FileReadResult(from: decoder))
            case "push.status.result": self = .pushStatusResult(try PushStatusResult(from: decoder))
            case "push.install.result": self = .pushInstallResult(try PushInstallResult(from: decoder))
            case "push.remove.result": self = .pushRemoveResult(try PushRemoveResult(from: decoder))
            case "relay.status.result": self = .relayStatusResult(try RelayStatusResult(from: decoder))
            case "relay.install.result": self = .relayInstallResult(try RelayInstallResult(from: decoder))
            case "relay.remove.result": self = .relayRemoveResult(try RelayRemoveResult(from: decoder))
            case "relay.access.result": self = .relayAccessResult(try RelayAccessResult(from: decoder))
            case "push.update_muted.result": self = .pushUpdateMutedResult(try PushUpdateMutedResult(from: decoder))
            case "push.test.result": self = .pushTestResult(try PushTestResult(from: decoder))
            case "usage.codex.result": self = .usageCodexResult(try UsageCodexResult(from: decoder))
            case "usage.claude.result": self = .usageClaudeResult(try UsageClaudeResult(from: decoder))
            case "usage.session_context.result": self = .usageSessionContextResult(try UsageSessionContextResult(from: decoder))
            case "claude_usage.status.result": self = .claudeUsageStatusResult(try ClaudeUsageStatusResult(from: decoder))
            case "claude_usage.install.result": self = .claudeUsageInstallResult(try ClaudeUsageInstallResult(from: decoder))
            case "claude_usage.remove.result": self = .claudeUsageRemoveResult(try ClaudeUsageRemoveResult(from: decoder))
            case "usage.antigravity.result": self = .usageAntigravityResult(try UsageAntigravityResult(from: decoder))
            case "antigravity_usage.status.result": self = .antigravityUsageStatusResult(try AntigravityUsageStatusResult(from: decoder))
            case "antigravity_usage.install.result": self = .antigravityUsageInstallResult(try AntigravityUsageInstallResult(from: decoder))
            case "antigravity_usage.remove.result": self = .antigravityUsageRemoveResult(try AntigravityUsageRemoveResult(from: decoder))
            case "claude_hooks.status.result": self = .claudeHooksStatusResult(try ClaudeHooksStatusResult(from: decoder))
            case "claude_hooks.install.result": self = .claudeHooksInstallResult(try ClaudeHooksInstallResult(from: decoder))
            case "claude_hooks.remove.result": self = .claudeHooksRemoveResult(try ClaudeHooksRemoveResult(from: decoder))
            case "antigravity_hooks.status.result": self = .antigravityHooksStatusResult(try AntigravityHooksStatusResult(from: decoder))
            case "antigravity_hooks.install.result": self = .antigravityHooksInstallResult(try AntigravityHooksInstallResult(from: decoder))
            case "antigravity_hooks.remove.result": self = .antigravityHooksRemoveResult(try AntigravityHooksRemoveResult(from: decoder))
            case "you_should_know.read.result": self = .youShouldKnowReadResult(try YouShouldKnowReadResult(from: decoder))
            case "you_should_know.add_known.result": self = .youShouldKnowAddKnownResult(try YouShouldKnowAddKnownResult(from: decoder))
            case "you_should_know.remove_known.result": self = .youShouldKnowRemoveKnownResult(try YouShouldKnowRemoveKnownResult(from: decoder))
            case "you_should_know.knew_it.result": self = .youShouldKnowKnewItResult(try YouShouldKnowKnewItResult(from: decoder))
            case "you_should_know.dismiss.result": self = .youShouldKnowDismissResult(try YouShouldKnowDismissResult(from: decoder))
            case "you_should_know.learn_more.result": self = .youShouldKnowLearnMoreResult(try YouShouldKnowLearnMoreResult(from: decoder))
            case "you_should_know.restore.result": self = .youShouldKnowRestoreResult(try YouShouldKnowRestoreResult(from: decoder))
            case "agents.installed.result": self = .agentsInstalledResult(try AgentsInstalledResult(from: decoder))
            case "model_catalog.read.result": self = .modelCatalogReadResult(try ModelCatalogReadResult(from: decoder))
            case "agent_integration.status.result": self = .agentIntegrationStatusResult(try AgentIntegrationStatusResult(from: decoder))
            case "agent_integration.install.result": self = .agentIntegrationInstallResult(try AgentIntegrationInstallResult(from: decoder))
            case "agent_integration.restore.result": self = .agentIntegrationRestoreResult(try AgentIntegrationRestoreResult(from: decoder))
            case "agent_activation.status.result": self = .agentActivationStatusResult(try AgentActivationStatusResult(from: decoder))
            case "agent_activation.enable.result": self = .agentActivationEnableResult(try AgentActivationEnableResult(from: decoder))
            case "agent_activation.disable.result": self = .agentActivationDisableResult(try AgentActivationDisableResult(from: decoder))
            case "agent_activation.register.result": self = .agentActivationRegisterResult(try AgentActivationRegisterResult(from: decoder))
            case "codex_pane_title.status.result": self = .codexPaneTitleStatusResult(try CodexPaneTitleStatusResult(from: decoder))
            case "codex_pane_title.install.result": self = .codexPaneTitleInstallResult(try CodexPaneTitleInstallResult(from: decoder))
            case "codex_pane_title.restore.result": self = .codexPaneTitleRestoreResult(try CodexPaneTitleRestoreResult(from: decoder))
            case "herdr_theme.read.result": self = .herdrThemeReadResult(try HerdrThemeReadResult(from: decoder))
            case "theme_reference.status.result": self = .themeReferenceStatusResult(try ThemeReferenceStatusResult(from: decoder))
            case "theme_reference.install.result": self = .themeReferenceInstallResult(try ThemeReferenceInstallResult(from: decoder))
            case "theme_reference.remove.result": self = .themeReferenceRemoveResult(try ThemeReferenceRemoveResult(from: decoder))
            case "codex_launcher.status.result": self = .codexLauncherStatusResult(try CodexLauncherStatusResult(from: decoder))
            case "codex_launcher.install.result": self = .codexLauncherInstallResult(try CodexLauncherInstallResult(from: decoder))
            case "codex_launcher.remove.result": self = .codexLauncherRemoveResult(try CodexLauncherRemoveResult(from: decoder))
            case "authorized_key.restore.result": self = .authorizedKeyRestoreResult(try AuthorizedKeyRestoreResult(from: decoder))
            case "agent_requests.subscribe.result": self = .agentRequestsSubscribeResult(try AgentRequestsSubscribeResult(from: decoder))
            case "agent_requests.unsubscribe.result": self = .agentRequestsUnsubscribeResult(try AgentRequestsUnsubscribeResult(from: decoder))
            case "permission.answer.result": self = .permissionAnswerResult(try PermissionAnswerResult(from: decoder))
            case "question.answer.result": self = .questionAnswerResult(try QuestionAnswerResult(from: decoder))
            case "agent_request.opened": self = .agentRequestOpened(try AgentRequestOpened(from: decoder))
            case "agent_request.closed": self = .agentRequestClosed(try AgentRequestClosed(from: decoder))
            case "workspace.create.result": self = .workspaceCreateResult(try WorkspaceCreateResult(from: decoder))
            case "workspace.rename.result": self = .workspaceRenameResult(try WorkspaceRenameResult(from: decoder))
            case "tab.rename.result": self = .tabRenameResult(try TabRenameResult(from: decoder))
            case "tab.create.result": self = .tabCreateResult(try TabCreateResult(from: decoder))
            case "tab.close.result": self = .tabCloseResult(try TabCloseResult(from: decoder))
            case "workspace.close.result": self = .workspaceCloseResult(try WorkspaceCloseResult(from: decoder))
            case "worktree.create.result": self = .worktreeCreateResult(try WorktreeCreateResult(from: decoder))
            case "agent.start.result": self = .agentStartResult(try AgentStartResult(from: decoder))
            case "request.accepted": self = .requestAccepted(try RequestAccepted(from: decoder))
            case "file.upload.start.result": self = .fileUploadStartResult(try FileUploadStartResult(from: decoder))
            case "file.upload.chunk.result": self = .fileUploadChunkResult(try FileUploadChunkResult(from: decoder))
            case "folder.upload.start.result": self = .folderUploadStartResult(try FolderUploadStartResult(from: decoder))
            case "folder.upload.chunk.result": self = .folderUploadChunkResult(try FolderUploadChunkResult(from: decoder))
            case "folder.replace.start.result": self = .folderReplaceStartResult(try FolderReplaceStartResult(from: decoder))
            case "folder.replace.finish.result": self = .folderReplaceFinishResult(try FolderReplaceFinishResult(from: decoder))
            case "pane.report_presence.result": self = .paneReportPresenceResult(try PaneReportPresenceResult(from: decoder))
            case "devices.list.result": self = .devicesListResult(try DevicesListResult(from: decoder))
            case "devices.revoke.result": self = .devicesRevokeResult(try DevicesRevokeResult(from: decoder))
            case "device.revoke_self.result": self = .deviceRevokeSelfResult(try DeviceRevokeSelfResult(from: decoder))
            case "device_approvals.subscribe.result": self = .deviceApprovalsSubscribeResult(try DeviceApprovalsSubscribeResult(from: decoder))
            case "device_approval.answer.result": self = .deviceApprovalAnswerResult(try DeviceApprovalAnswerResult(from: decoder))
            case "device_approval.opened": self = .deviceApprovalOpened(try DeviceApprovalOpened(from: decoder))
            case "device_approval.closed": self = .deviceApprovalClosed(try DeviceApprovalClosed(from: decoder))
            case "host_service.status.result": self = .hostServiceStatusResult(try HostServiceStatusResult(from: decoder))
            case "host_service.update.result": self = .hostServiceUpdateResult(try HostServiceUpdateResult(from: decoder))
            case "host_service.set_auto_update.result": self = .hostServiceSetAutoUpdateResult(try HostServiceSetAutoUpdateResult(from: decoder))
            case "host_service.set_channel.result": self = .hostServiceSetChannelResult(try HostServiceSetChannelResult(from: decoder))
            case "error": self = .errorMessage(try ErrorMessage(from: decoder))
            case "pane.read.result": self = .paneReadResult(try PaneReadResult(from: decoder))
            case "sessions.list.result": self = .sessionsListResult(try SessionsListResult(from: decoder))
            case "agent.launch_options.result": self = .agentLaunchOptionsResult(try AgentLaunchOptionsResult(from: decoder))
            case "git.status.result": self = .gitStatusResult(try GitStatusResult(from: decoder))
            case "git.diff.result": self = .gitDiffResult(try GitDiffResult(from: decoder))
            case "queue.list.result": self = .queueListResult(try QueueListResult(from: decoder))
            case "queue.add.result": self = .queueAddResult(try QueueAddResult(from: decoder))
            case "queue.remove.result": self = .queueRemoveResult(try QueueRemoveResult(from: decoder))
            case "queue.reorder.result": self = .queueReorderResult(try QueueReorderResult(from: decoder))
            case "queue.changed": self = .queueChanged(try QueueChanged(from: decoder))
            case "herdr.setup.result": self = .herdrSetupResult(try HerdrSetupResult(from: decoder))
            case "herdr.setup.status.result": self = .herdrSetupStatusResult(try HerdrSetupStatusResult(from: decoder))
            case "herdr.update.check.result": self = .herdrUpdateCheckResult(try HerdrUpdateCheckResult(from: decoder))
            case "herdr.update.result": self = .herdrUpdateResult(try HerdrUpdateResult(from: decoder))
            case "herdr.update.status.result": self = .herdrUpdateStatusResult(try HerdrUpdateStatusResult(from: decoder))
            default:
                throw DecodingError.dataCorruptedError(forKey: .type, in: container, debugDescription: "unknown message type \(type)")
            }
        }

        public func encode(to encoder: any Encoder) throws {
            var container = encoder.container(keyedBy: TypeKey.self)
            switch self {
            case .welcome(let message):
                try container.encode("welcome", forKey: .type)
                try message.encode(to: encoder)
            case .agentsListResult(let message):
                try container.encode("agents.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneSendKeysResult(let message):
                try container.encode("pane.send_keys.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptLocateResult(let message):
                try container.encode("transcript.locate.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWindowResult(let message):
                try container.encode("transcript.window.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptFollowResult(let message):
                try container.encode("transcript.follow.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptUpdate(let message):
                try container.encode("transcript.update", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptUnfollowResult(let message):
                try container.encode("transcript.unfollow.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptPreviewsResult(let message):
                try container.encode("transcript.previews.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptSubagentResult(let message):
                try container.encode("transcript.subagent.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWorkflowResult(let message):
                try container.encode("transcript.workflow.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptWorkflowRunResult(let message):
                try container.encode("transcript.workflow_run.result", forKey: .type)
                try message.encode(to: encoder)
            case .transcriptDelegationResult(let message):
                try container.encode("transcript.delegation.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationOpenResult(let message):
                try container.encode("conversation.open.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationUpdate(let message):
                try container.encode("conversation.update", forKey: .type)
                try message.encode(to: encoder)
            case .conversationLive(let message):
                try container.encode("conversation.live", forKey: .type)
                try message.encode(to: encoder)
            case .conversationOlderResult(let message):
                try container.encode("conversation.older.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationCloseResult(let message):
                try container.encode("conversation.close.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationPreviewsResult(let message):
                try container.encode("conversation.previews.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationSubagentResult(let message):
                try container.encode("conversation.subagent.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationAwayResult(let message):
                try container.encode("conversation.away.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationToolOutputResult(let message):
                try container.encode("conversation.tool_output.result", forKey: .type)
                try message.encode(to: encoder)
            case .conversationRunningOutputResult(let message):
                try container.encode("conversation.running_output.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentControlsResult(let message):
                try container.encode("agent.controls.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneScreenStateResult(let message):
                try container.encode("pane.screen_state.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentControlsSwitchResult(let message):
                try container.encode("agent.controls.switch.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentStopResult(let message):
                try container.encode("agent.stop.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentBackgroundResult(let message):
                try container.encode("agent.background.result", forKey: .type)
                try message.encode(to: encoder)
            case .adeStatusResult(let message):
                try container.encode("ade.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceProjectsResult(let message):
                try container.encode("agent_source.projects.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceCreateOptionsResult(let message):
                try container.encode("agent_source.create_options.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceAddProjectResult(let message):
                try container.encode("agent_source.add_project.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentSourceCreateResult(let message):
                try container.encode("agent_source.create.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneSendTextResult(let message):
                try container.encode("pane.send_text.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentPromptResult(let message):
                try container.encode("agent.prompt.result", forKey: .type)
                try message.encode(to: encoder)
            case .eventsSubscribeResult(let message):
                try container.encode("events.subscribe.result", forKey: .type)
                try message.encode(to: encoder)
            case .subscribedEvent(let message):
                try container.encode("events.event", forKey: .type)
                try message.encode(to: encoder)
            case .eventsEnded(let message):
                try container.encode("events.ended", forKey: .type)
                try message.encode(to: encoder)
            case .eventsUnsubscribeResult(let message):
                try container.encode("events.unsubscribe.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalOpenResult(let message):
                try container.encode("pane.terminal.open.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalFrame(let message):
                try container.encode("pane.terminal.frame", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalClosed(let message):
                try container.encode("pane.terminal.closed", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalReplayChunk(let message):
                try container.encode("pane.terminal.replay.chunk", forKey: .type)
                try message.encode(to: encoder)
            case .paneTerminalReplayEnd(let message):
                try container.encode("pane.terminal.replay.end", forKey: .type)
                try message.encode(to: encoder)
            case .shellOpenResult(let message):
                try container.encode("shell.open.result", forKey: .type)
                try message.encode(to: encoder)
            case .shellAttachResult(let message):
                try container.encode("shell.attach.result", forKey: .type)
                try message.encode(to: encoder)
            case .shellOutput(let message):
                try container.encode("shell.output", forKey: .type)
                try message.encode(to: encoder)
            case .shellInputModes(let message):
                try container.encode("shell.input_modes", forKey: .type)
                try message.encode(to: encoder)
            case .shellDetached(let message):
                try container.encode("shell.detached", forKey: .type)
                try message.encode(to: encoder)
            case .shellClosed(let message):
                try container.encode("shell.closed", forKey: .type)
                try message.encode(to: encoder)
            case .shellCloseResult(let message):
                try container.encode("shell.close.result", forKey: .type)
                try message.encode(to: encoder)
            case .shellListResult(let message):
                try container.encode("shell.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .fileStatResult(let message):
                try container.encode("file.stat.result", forKey: .type)
                try message.encode(to: encoder)
            case .directoryListResult(let message):
                try container.encode("directory.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesRootsResult(let message):
                try container.encode("files.roots.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesListResult(let message):
                try container.encode("files.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesDownloadResult(let message):
                try container.encode("files.download.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesDeleteResult(let message):
                try container.encode("files.delete.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesRenameResult(let message):
                try container.encode("files.rename.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesMkdirResult(let message):
                try container.encode("files.mkdir.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesMoveResult(let message):
                try container.encode("files.move.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesCopyResult(let message):
                try container.encode("files.copy.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesTextReadResult(let message):
                try container.encode("files.text.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .filesTextWriteResult(let message):
                try container.encode("files.text.write.result", forKey: .type)
                try message.encode(to: encoder)
            case .slashListResult(let message):
                try container.encode("slash.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .fileReadResult(let message):
                try container.encode("file.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .pushStatusResult(let message):
                try container.encode("push.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .pushInstallResult(let message):
                try container.encode("push.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .pushRemoveResult(let message):
                try container.encode("push.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .relayStatusResult(let message):
                try container.encode("relay.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .relayInstallResult(let message):
                try container.encode("relay.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .relayRemoveResult(let message):
                try container.encode("relay.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .relayAccessResult(let message):
                try container.encode("relay.access.result", forKey: .type)
                try message.encode(to: encoder)
            case .pushUpdateMutedResult(let message):
                try container.encode("push.update_muted.result", forKey: .type)
                try message.encode(to: encoder)
            case .pushTestResult(let message):
                try container.encode("push.test.result", forKey: .type)
                try message.encode(to: encoder)
            case .usageCodexResult(let message):
                try container.encode("usage.codex.result", forKey: .type)
                try message.encode(to: encoder)
            case .usageClaudeResult(let message):
                try container.encode("usage.claude.result", forKey: .type)
                try message.encode(to: encoder)
            case .usageSessionContextResult(let message):
                try container.encode("usage.session_context.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageStatusResult(let message):
                try container.encode("claude_usage.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageInstallResult(let message):
                try container.encode("claude_usage.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeUsageRemoveResult(let message):
                try container.encode("claude_usage.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .usageAntigravityResult(let message):
                try container.encode("usage.antigravity.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageStatusResult(let message):
                try container.encode("antigravity_usage.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageInstallResult(let message):
                try container.encode("antigravity_usage.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityUsageRemoveResult(let message):
                try container.encode("antigravity_usage.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksStatusResult(let message):
                try container.encode("claude_hooks.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksInstallResult(let message):
                try container.encode("claude_hooks.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .claudeHooksRemoveResult(let message):
                try container.encode("claude_hooks.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksStatusResult(let message):
                try container.encode("antigravity_hooks.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksInstallResult(let message):
                try container.encode("antigravity_hooks.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .antigravityHooksRemoveResult(let message):
                try container.encode("antigravity_hooks.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowReadResult(let message):
                try container.encode("you_should_know.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowAddKnownResult(let message):
                try container.encode("you_should_know.add_known.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowRemoveKnownResult(let message):
                try container.encode("you_should_know.remove_known.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowKnewItResult(let message):
                try container.encode("you_should_know.knew_it.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowDismissResult(let message):
                try container.encode("you_should_know.dismiss.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowLearnMoreResult(let message):
                try container.encode("you_should_know.learn_more.result", forKey: .type)
                try message.encode(to: encoder)
            case .youShouldKnowRestoreResult(let message):
                try container.encode("you_should_know.restore.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentsInstalledResult(let message):
                try container.encode("agents.installed.result", forKey: .type)
                try message.encode(to: encoder)
            case .modelCatalogReadResult(let message):
                try container.encode("model_catalog.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationStatusResult(let message):
                try container.encode("agent_integration.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationInstallResult(let message):
                try container.encode("agent_integration.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentIntegrationRestoreResult(let message):
                try container.encode("agent_integration.restore.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationStatusResult(let message):
                try container.encode("agent_activation.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationEnableResult(let message):
                try container.encode("agent_activation.enable.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationDisableResult(let message):
                try container.encode("agent_activation.disable.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentActivationRegisterResult(let message):
                try container.encode("agent_activation.register.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleStatusResult(let message):
                try container.encode("codex_pane_title.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleInstallResult(let message):
                try container.encode("codex_pane_title.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexPaneTitleRestoreResult(let message):
                try container.encode("codex_pane_title.restore.result", forKey: .type)
                try message.encode(to: encoder)
            case .herdrThemeReadResult(let message):
                try container.encode("herdr_theme.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceStatusResult(let message):
                try container.encode("theme_reference.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceInstallResult(let message):
                try container.encode("theme_reference.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .themeReferenceRemoveResult(let message):
                try container.encode("theme_reference.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherStatusResult(let message):
                try container.encode("codex_launcher.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherInstallResult(let message):
                try container.encode("codex_launcher.install.result", forKey: .type)
                try message.encode(to: encoder)
            case .codexLauncherRemoveResult(let message):
                try container.encode("codex_launcher.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .authorizedKeyRestoreResult(let message):
                try container.encode("authorized_key.restore.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestsSubscribeResult(let message):
                try container.encode("agent_requests.subscribe.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestsUnsubscribeResult(let message):
                try container.encode("agent_requests.unsubscribe.result", forKey: .type)
                try message.encode(to: encoder)
            case .permissionAnswerResult(let message):
                try container.encode("permission.answer.result", forKey: .type)
                try message.encode(to: encoder)
            case .questionAnswerResult(let message):
                try container.encode("question.answer.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestOpened(let message):
                try container.encode("agent_request.opened", forKey: .type)
                try message.encode(to: encoder)
            case .agentRequestClosed(let message):
                try container.encode("agent_request.closed", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceCreateResult(let message):
                try container.encode("workspace.create.result", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceRenameResult(let message):
                try container.encode("workspace.rename.result", forKey: .type)
                try message.encode(to: encoder)
            case .tabRenameResult(let message):
                try container.encode("tab.rename.result", forKey: .type)
                try message.encode(to: encoder)
            case .tabCreateResult(let message):
                try container.encode("tab.create.result", forKey: .type)
                try message.encode(to: encoder)
            case .tabCloseResult(let message):
                try container.encode("tab.close.result", forKey: .type)
                try message.encode(to: encoder)
            case .workspaceCloseResult(let message):
                try container.encode("workspace.close.result", forKey: .type)
                try message.encode(to: encoder)
            case .worktreeCreateResult(let message):
                try container.encode("worktree.create.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentStartResult(let message):
                try container.encode("agent.start.result", forKey: .type)
                try message.encode(to: encoder)
            case .requestAccepted(let message):
                try container.encode("request.accepted", forKey: .type)
                try message.encode(to: encoder)
            case .fileUploadStartResult(let message):
                try container.encode("file.upload.start.result", forKey: .type)
                try message.encode(to: encoder)
            case .fileUploadChunkResult(let message):
                try container.encode("file.upload.chunk.result", forKey: .type)
                try message.encode(to: encoder)
            case .folderUploadStartResult(let message):
                try container.encode("folder.upload.start.result", forKey: .type)
                try message.encode(to: encoder)
            case .folderUploadChunkResult(let message):
                try container.encode("folder.upload.chunk.result", forKey: .type)
                try message.encode(to: encoder)
            case .folderReplaceStartResult(let message):
                try container.encode("folder.replace.start.result", forKey: .type)
                try message.encode(to: encoder)
            case .folderReplaceFinishResult(let message):
                try container.encode("folder.replace.finish.result", forKey: .type)
                try message.encode(to: encoder)
            case .paneReportPresenceResult(let message):
                try container.encode("pane.report_presence.result", forKey: .type)
                try message.encode(to: encoder)
            case .devicesListResult(let message):
                try container.encode("devices.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .devicesRevokeResult(let message):
                try container.encode("devices.revoke.result", forKey: .type)
                try message.encode(to: encoder)
            case .deviceRevokeSelfResult(let message):
                try container.encode("device.revoke_self.result", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalsSubscribeResult(let message):
                try container.encode("device_approvals.subscribe.result", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalAnswerResult(let message):
                try container.encode("device_approval.answer.result", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalOpened(let message):
                try container.encode("device_approval.opened", forKey: .type)
                try message.encode(to: encoder)
            case .deviceApprovalClosed(let message):
                try container.encode("device_approval.closed", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceStatusResult(let message):
                try container.encode("host_service.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceUpdateResult(let message):
                try container.encode("host_service.update.result", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceSetAutoUpdateResult(let message):
                try container.encode("host_service.set_auto_update.result", forKey: .type)
                try message.encode(to: encoder)
            case .hostServiceSetChannelResult(let message):
                try container.encode("host_service.set_channel.result", forKey: .type)
                try message.encode(to: encoder)
            case .errorMessage(let message):
                try container.encode("error", forKey: .type)
                try message.encode(to: encoder)
            case .paneReadResult(let message):
                try container.encode("pane.read.result", forKey: .type)
                try message.encode(to: encoder)
            case .sessionsListResult(let message):
                try container.encode("sessions.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .agentLaunchOptionsResult(let message):
                try container.encode("agent.launch_options.result", forKey: .type)
                try message.encode(to: encoder)
            case .gitStatusResult(let message):
                try container.encode("git.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .gitDiffResult(let message):
                try container.encode("git.diff.result", forKey: .type)
                try message.encode(to: encoder)
            case .queueListResult(let message):
                try container.encode("queue.list.result", forKey: .type)
                try message.encode(to: encoder)
            case .queueAddResult(let message):
                try container.encode("queue.add.result", forKey: .type)
                try message.encode(to: encoder)
            case .queueRemoveResult(let message):
                try container.encode("queue.remove.result", forKey: .type)
                try message.encode(to: encoder)
            case .queueReorderResult(let message):
                try container.encode("queue.reorder.result", forKey: .type)
                try message.encode(to: encoder)
            case .queueChanged(let message):
                try container.encode("queue.changed", forKey: .type)
                try message.encode(to: encoder)
            case .herdrSetupResult(let message):
                try container.encode("herdr.setup.result", forKey: .type)
                try message.encode(to: encoder)
            case .herdrSetupStatusResult(let message):
                try container.encode("herdr.setup.status.result", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdateCheckResult(let message):
                try container.encode("herdr.update.check.result", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdateResult(let message):
                try container.encode("herdr.update.result", forKey: .type)
                try message.encode(to: encoder)
            case .herdrUpdateStatusResult(let message):
                try container.encode("herdr.update.status.result", forKey: .type)
                try message.encode(to: encoder)
            }
        }
    }
}

extension HostServiceProtocol {
    /// 握手：連線後第一個請求，帶 app 使用的協定版本。
    public struct Hello: Codable, Sendable, Equatable {
        /// 請求識別碼，回應帶回同一個值。
        public var requestId: String
        public var protocolVersion: Int
        /// app 版本(主.次.修訂開頭)。比 0.56.0 舊或沒給時，主機服務只送 0.55.x 認得的錯誤碼(見 ErrorCode);另用於診斷。
        public var appVersion: String?
        /// 身分挑戰(0.58.0 起,raychiutw/purrdr.host#204;app 可一律送，不認得的舊主機會忽略):app 每次連線產生的隨機值，小寫十六進位，16 到 64 位元組。有帶，welcome.host_identity 就帶主機對它的簽章;格式不合回 invalid_message。選填，舊 app 不送。
        public var challenge: String?
        /// app 看得懂「沒有 herdr 的 welcome」(raychiutw/purrdr.host#432、ADR-0040;不認得的舊主機會忽略)。為 true 時,herdr 連不上也照常回 welcome(welcome.herdr_state 說明狀態,welcome.herdr 是空值),之後的 herdr_unavailable 錯誤帶 herdr_state;沒給或 false 時照舊回 herdr_unavailable。選填,舊 app 不送。
        public var acceptsHerdrState: Bool?
        /// app 看得懂多個 Agent 來源(raychiutw/purrdr.host#446、ADR-0042;不認得的舊主機會忽略)。為 true 時 welcome.features 才會有 agent_sources,agents.list 才會帶 herdr 以外來源的 Agent;沒給或 false 時只有 herdr,回應與事件都和以前相同。要在沒有 herdr 的主機上使用其他來源,請同時帶 accepts_herdr_state。選填,舊 app 不送。
        public var acceptsAgentSources: Bool?
        /// app 看得懂其他 Agent 來源的設定:agent.controls.switch 的 next_turn 結果與 model_options(不認得的舊主機會忽略)。和 accepts_agent_sources 一起為 true 時,welcome.features 才會有 agent_source_controls;沒給或 false 時,對其他來源的對話送 agent.controls 與 agent.controls.switch 都回 agent_action_unsupported,什麼都不做。選填,舊 app 不送。
        public var acceptsAgentSourceControls: Bool?
        /// app 看得懂訊息裡的 agentMessages 與 quiet 片段(不認得的舊主機會忽略)。沒給或 false 時,Agent 互相寄的訊息改用 note 片段(名稱、主旨、內文,不含信封),quiet 整則不送。選填,舊 app 不送。
        public var acceptsAgentMessages: Bool?
        /// 這支裝置現在的名稱(raychiutw/purrdr.host#480;不認得的舊主機會忽略)。握手成功時,主機以它更新這支裝置自己在已配對裝置清單上的名稱,唯讀裝置也可以;清理規則和配對時相同(去掉控制字元與頭尾空白、限制長度),清理後是空的或和現在相同就不改。選填,沒帶時名稱不變。
        public var deviceName: String?

        public init(requestId: String, protocolVersion: Int, appVersion: String? = nil, challenge: String? = nil, acceptsHerdrState: Bool? = nil, acceptsAgentSources: Bool? = nil, acceptsAgentSourceControls: Bool? = nil, acceptsAgentMessages: Bool? = nil, deviceName: String? = nil) {
            self.requestId = requestId
            self.protocolVersion = protocolVersion
            self.appVersion = appVersion
            self.challenge = challenge
            self.acceptsHerdrState = acceptsHerdrState
            self.acceptsAgentSources = acceptsAgentSources
            self.acceptsAgentSourceControls = acceptsAgentSourceControls
            self.acceptsAgentMessages = acceptsAgentMessages
            self.deviceName = deviceName
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case protocolVersion = "protocol_version"
            case appVersion = "app_version"
            case challenge
            case acceptsHerdrState = "accepts_herdr_state"
            case acceptsAgentSources = "accepts_agent_sources"
            case acceptsAgentSourceControls = "accepts_agent_source_controls"
            case acceptsAgentMessages = "accepts_agent_messages"
            case deviceName = "device_name"
        }
    }
}

extension HostServiceProtocol {
    /// 主機身分的公開部分(0.58.0 起,raychiutw/purrdr.host#204)。私鑰只存在主機服務資料夾，不會送出。
    public struct HostIdentity: Codable, Sendable, Equatable {
        /// Noise 靜態公鑰(X25519，32 位元組，小寫十六進位):Relay Mode 的 Noise NK 響應端靜態金鑰。
        public var noisePublicKey: String
        /// 簽章公鑰(Ed25519，32 位元組，小寫十六進位)。
        public var signingPublicKey: String
        /// 對挑戰的簽章(Ed25519，64 位元組，小寫十六進位):簽的訊息是 `purrdr-host-identity-v1` 加一個 NUL 位元組，再接挑戰位元組與 Noise 公鑰位元組。hello 沒帶 challenge 時省略。
        public var challengeSignature: String?

        public init(noisePublicKey: String, signingPublicKey: String, challengeSignature: String? = nil) {
            self.noisePublicKey = noisePublicKey
            self.signingPublicKey = signingPublicKey
            self.challengeSignature = challengeSignature
        }

        private enum CodingKeys: String, CodingKey {
            case noisePublicKey = "noise_public_key"
            case signingPublicKey = "signing_public_key"
            case challengeSignature = "challenge_signature"
        }
    }
}

extension HostServiceProtocol {
    /// 握手成功：主機服務的協定版本、版本，herdr 伺服器 ping 回報的版本與能力，以及這支裝置是否唯讀。
    public struct Welcome: Codable, Sendable, Equatable {
        public var requestId: String
        public var protocolVersion: Int
        /// 只在 hello 帶 accepts_herdr_state 時給。不是 ready 時 herdr 欄位是空值(version 空字串、protocol 0、capabilities 空陣列),不要使用。
        public var herdrState: HerdrReadiness?
        /// 主機作業系統:macos、linux 或 windows。只在 hello 帶 accepts_herdr_state 時給。
        public var hostOs: String?
        public var hostServiceVersion: String
        public var herdr: HerdrServer
        /// 這支裝置配對成唯讀：寫入類操作會被拒絕(read_only_device),app 停用輸入。
        public var readOnly: Bool
        /// 這台主機使用者家目錄的絕對路徑(0.12.0 起);主機找不到家目錄時省略。app 用它把 ~ 換成路徑、當作 directory.list 的起點;舊版主機沒有這個欄位。
        public var homeDirectory: String?
        /// 主機 ID(0.56.0 起,raychiutw/purrdr.host#120):主機服務第一次啟動產生的隨機值，更新後不變，不論 HTTPS 或 SSH 都相同，app 用它認出同一台主機。不是權杖，不能拿來登入;存不了時省略，舊版主機也沒有這個欄位。
        public var hostId: String?
        /// workflow_stop(agent.stop 的 target 可以是 workflow,transcript.workflow_run.result 帶 can_stop);running_tool_output(conversation.running_output);agent_background_work(其他 Agent 來源的對話在 agents.list 帶 background_work 與 activity,agent.stop 的結果帶 stopped_background);agent_source_create_chat(ade.status 的 creates 有 chat 的其他來源可以用 agent_source.create 的 chat 新增一般聊天);slash_list_sources(slash.list 的 pane_id 也接受其他 Agent 來源的對話,Agent 種類與工作資料夾取自那個來源,#511);herdr_setup(herdr.setup／herdr.setup.status,#432);herdr_update(herdr.update.check／herdr.update／herdr.update.status);主機服務支援的功能(0.56.0 起,raychiutw/purrdr.host#129):app 只在名稱出現時才用對應的新訊息。目前有 conversation_channel(0.56.0 起,raychiutw/purrdr.host#158、ADR-0024:conversation.open／update／older／close／previews／subagent／away,主機服務直接讀對話紀錄送已解析的訊息,不另存對話副本)、codex_launcher(0.56.0 起,raychiutw/purrdr.host#147:codex_launcher.*)、herdr_theme(0.56.0 起,raychiutw/purrdr.host#155:herdr_theme.read 與 theme_reference.*)、agent_requests(agent_requests.subscribe、permission.answer;Claude 的權限請求經 hook 送到裝置)與 agent_questions(0.56.0 起,raychiutw/purrdr.host#151:kind question 的請求與 question.answer;訂閱時以 kinds 要求才會收到)、workflow_parsed(0.56.0 起,raychiutw/purrdr.host#162:transcript.workflow_run 回主機解析好的 workflow 進度)、agent_integration(0.56.0 起,raychiutw/purrdr.host#169:agent_integration.status／install／restore)、directory_list_files(0.56.0 起,raychiutw/purrdr.host#171:directory.list 支援 include_files 與 entries)、you_should_know_actions(0.56.0 起,raychiutw/purrdr.host#172:you_should_know.dismiss／learn_more)。folder_upload(0.56.0 起,raychiutw/purrdr.host#174:folder.upload.start／chunk,上傳到任意資料夾)、pane_presence(0.56.0 起,#174:pane.report_presence)、slash_list_context(0.56.0 起,raychiutw/purrdr.host#176:slash.list 的 pane_id,多回專案層與 session 層的指令)、authorized_key_restore(0.56.0 起,raychiutw/purrdr.host#177:authorized_key.restore)。device_revoke_self(0.56.0 起,raychiutw/purrdr.host#182:device.revoke_self,裝置撤銷自己的權杖,SSH 橋接也能用)。update_channel(0.23.0 起,raychiutw/purrdr.host#190、ADR-0001:host_service.status.result 帶 channel,host_service.set_channel 切換更新頻道)。deny_reason(0.58.0 起,raychiutw/purrdr.host#199:permission.answer 的選填 message,decision 為 deny 時當作 Agent 收到的拒絕理由)。terminal_replay(0.58.0 起,raychiutw/purrdr.host#202:pane.terminal.replay,主機服務替開過的 Pane 終端機保留最近 10,000 行歷史與目前畫面，重連時以 pane.terminal.replay.chunk／end 取回)。host_identity(0.58.0 起,raychiutw/purrdr.host#204:welcome.host_identity 帶主機身分公鑰,hello 的選填 challenge 換簽章)。paged_tool_output(0.58.0 起,raychiutw/purrdr.host#200:截斷的工具結果帶 truncated 與 source,conversation.tool_output 以 source 分頁讀全文,單頁上限 1 MiB、照樣遮蔽機密)。login_shell(0.58.0 起,raychiutw/purrdr.host#208、ADR-0010:shell.open／attach／detach／input／resize／close／list,主機服務以 PTY 持有主機使用者的登入 Shell，app 只送按鍵 bytes，不能指定要執行的程式)。shell_activity(0.58.0 起,raychiutw/purrdr.host#203:agents.list 的 panes[].shell_activity 帶純終端機 Pane 的工作中／閒置,指令在前景跑完時沿用既有的完成推播)。device_approval(0.58.0 起，raychiutw/purrdr.host#205、ADR-0026:新裝置待核准——帶 device_approval 配對的裝置權杖先是待核准，由已核准且非唯讀的裝置以 device_approvals.subscribe 收請求、device_approval.answer 核准或拒絕;驗證碼只顯示在新裝置上，由核准的人輸入，見 DeviceApprovalAnswer)。push_status_key_hash(0.58.0 起，raychiutw/purrdr.host#214:push.status.result 在這支裝置已有推播配對時多回 key_hash，app 重裝後可據此先撤銷後台的舊配對)。push_preview(0.58.0 起，raychiutw/purrdr.host#215:push.install 的 pairing 與 push.update_muted 可帶 include_preview，開了才讓「完成」「需要你」的推播多帶最後回覆的開頭;push.status.result 回目前設定)。shell_input_modes(0.58.0 起，raychiutw/purrdr.host#209:登入 Shell 的輸入模式(DECCKM、Kitty 鍵盤協定等)變動時送 shell.input_modes，pane.terminal.replay.end 多帶 kitty_keyboard_flags;herdr Pane 拿不到程式設定的模式，不送)。codex_live(0.58.0 起，raychiutw/purrdr.host#206:conversation.open 的 live 與 conversation.live,主機服務接上 Codex TUI 所用的共用 app-server daemon，推送正在生成的回覆與即時層狀態;不支援時回報原因，對話照常從對話紀錄讀)。codex_approval(0.58.0 起,raychiutw/purrdr.host#211:Codex 共用 daemon 的核准與提問以 agent_requests 送到裝置;旗標只代表這個主機服務版本會處理，不保證請求會來——Codex 卡片只在 TUI 連到共用 daemon 時才出現，--no-daemon 不會產生,Windows 只在非提升權限且標題設定含 thread-id 時連 daemon(ADR-0028)，沒有卡片不是錯誤，Codex 照常在終端機詢問)。antigravity_approval(0.58.0 起，raychiutw/purrdr.host#207:antigravity_hooks.status／install／remove,Antigravity 的指令經 PreToolUse hook 送到裝置核准，以 permission.answer 的 allow_once／deny 回答)。relay_mode(0.58.0 起，raychiutw/purrdr.host#219:relay.status／install／remove 與經中繼服務連線;只有主機服務啟用中繼模式時才宣告)。relay_access(raychiutw/purrdr.host#334、ADR-0032:relay.access 讓已核准裝置讀自己的中繼資訊並換新 app 金鑰;與 relay_mode 同條件宣告)。push_shell_done(raychiutw/purrdr.host#246:push.install 的 pairing 與 push.update_muted 可帶 notify_shell_done，關閉後這支裝置收不到純 shell Pane 指令跑完的完成推播，Agent 的 done／blocked 不受影響;push.status.result 回目前設定)。codex_pane_title(raychiutw/purrdr.host#229、ADR-0028:codex_pane_title.status／install／restore，在 Codex 的 config.toml 標題設定加上 thread ID，主機服務才能把 Codex 的 Pane 對到正確的 thread)。file_management(0.58.0 起，raychiutw/purrdr.host#295、ADR-0031:files.roots／list／download／delete／rename／mkdir／move／copy／text.read／text.write 全部可用才宣告，主機服務一律宣告;沒有旗標的主機服務不認得 files.*，app 自行降級)。question_answers(raychiutw/purrdr.host#342、purrdr.ios spec #1401:conversation.* 訊息裡 AskUserQuestion 的 toolResult 片段多帶 outcome 與 answers,主機解析新舊兩種結果措辭,app 不比對結果文字;見 protocol/question-answer-cases.json)。delegation_info(raychiutw/purrdr.host#343、purrdr.ios#1401:conversation.* 訊息中委派工具(Agent／Task／Workflow、SendMessage)的 toolResult 片段一律多帶 delegation(其他工具不帶){outcome,agentId?,runId?,resumedAgentId?,tokens?,toolUses?,durationMs?,report?},依呼叫 id 對到工具名判斷,取代 app 比對 Async agent launched、agentId:、<usage>、The report follows: 等文字,格式見 protocol/claude-transcript-cases.json 的 messageFormat;看不懂回 outcome unknown)。pane_terminal_close_codes(raychiutw/purrdr.host#350、purrdr.ios#1401:pane.terminal.closed 多帶 code,ending 是 closed 時主機把 herdr terminal.closed 的原文分類成 detached／taken_over／already_attached／not_found／exited,ending 是 failed 時分類成 herdr_not_installed(主機上找不到 herdr),其他沒跑起來的原因是 unknown,認不得的是 unknown 並記診斷,app 不比對 reason 與 message 的文字,見 protocol/terminal-close-cases.json)。agent_messages(hello 可帶 accepts_agent_messages,其他 Agent 來源的對話裡 Agent 互相寄的訊息是 agentMessages 片段、只回 NO_REPLY 的回覆是 quiet 片段,見 protocol/agent-message-cases.json)。conversation_suggestion(其他 Agent 來源的對話頁可以帶 suggestion,也就是 Agent 建議的下一句提示詞;herdr 的聊天照舊用 pane.screen_state)。舊版主機沒有這個欄位，等於沒有任何功能。、agent_controls(raychiutw/purrdr.host#344、purrdr.ios#1401:agent.controls 讀一個 Pane 的目前模型、effort、權限模式與可選項，來源優先序(status line、對話紀錄 metadata、畫面判讀)只在主機;看不懂回 state unknown 並記診斷，app 不讀畫面狀態列)、agent_controls_switch(raychiutw/purrdr.host#345、purrdr.ios#1401:agent.controls.switch 由主機切換模型、effort、權限模式,主機送按鍵並讀畫面確認,回報 switched／unsupported／busy／not_applied 與切換後的狀態;與 agent_controls 同時宣告)、screen_requests(raychiutw/purrdr.host#346、purrdr.ios#1401:沒有 hook 的 Agent 等你回覆時，主機讀 Pane 畫面判讀選單，開 source 為 screen 的 permission 或 question 請求，同一個 agent_requests 形狀，以 permission.answer／question.answer 回答;主機重讀畫面比對後才送按鍵，送鍵與確認有期限，逾時回 timed_out;看不懂的畫面開 terminal_only 的 question 並記診斷)、pane_screen_state(raychiutw/purrdr.host#347、purrdr.ios#1401:pane.screen_state 由主機判讀 Pane 畫面上的即時預覽與 Claude Code 的建議提示詞，app 不讀畫面文字;看不懂回 state unknown 並記診斷，Agent 沒有這項回 unsupported，見 protocol/screen-preview-cases.json)。pane_screen_agents_status(raychiutw/purrdr.host#348、purrdr.ios#1401:pane.screen_state 的 agents_pane 與 status_bar 項目,由主機判讀 Claude Code 的背景 agents 窗格(列、狀態、token 數)與輸入框下方的狀態列警告,app 不讀畫面文字;看不懂回 state unknown 並記診斷,Agent 沒有這項回 unsupported,見 protocol/screen-agents-status-cases.json)。uploads(raychiutw/purrdr.host#349、purrdr.ios#1401:conversation.* 的使用者訊息多帶 uploads{state,text?,image_count?,items?[{kind:image|file,path}]},主機認出 Claude 的 [Image #N] 標記、[Image: source: 路徑] 註記與上傳資料夾底下的路徑行(圖片或檔案),給拿掉這些之後的使用者文字、圖片張數與上傳清單,app 不比對 [Image #N] 與上傳路徑行;格式見 protocol/claude-transcript-cases.json 的 messageFormat 與 protocol/upload-list-cases.json,看不懂回 state unknown 並記診斷)。tool_display_name(raychiutw/purrdr.host#349、purrdr.ios#1401:conversation.* 的 toolCall 片段多帶 displayName,mcp__X__Y 顯示為「X Y」,見 protocol/tool-display-name-cases.json)。model_display(raychiutw/purrdr.host#349、purrdr.ios#1401:有模型 id 的地方一律帶顯示名稱:agent.controls 的 model.display(來源是對話紀錄時)與委派片段的 modelDisplay,只在主機的一個函式產生,查不到原樣,見 protocol/model-display-cases.json)。title_is_default(raychiutw/purrdr.host#349、purrdr.ios#1401:agents.list 的 agents[] 與 panes[] 多帶 title_is_default 與 session_title,主機判斷終端機標題是不是 Agent 的預設標題(Claude Code、Codex、resume 指令、session id 片段),Codex 另去掉結尾的「 | 資料夾」;app 不比對預設標題字串,見 protocol/session-title-cases.json)。approval_preview(raychiutw/purrdr.host#349、purrdr.ios#1401:agent_requests 的 permission 多帶 preview{state,kind?,text?,working_directory?},主機把工具輸入排成預覽(指令、路徑、網址、套用修改的檔案清單、原文),app 不自行排版 tool_input_json,見 protocol/approval-preview-cases.json)。slash_list_agents(raychiutw/purrdr.host#385、purrdr.ios#1509:slash.list 的請求帶 per_agent: true 且帶 pane_id、那個 Pane 是 Codex 或 Antigravity(agy)時,回那個 Agent 自己的 skill(不再回 Claude 的清單),結果多帶 agent,Codex 的項目 prefix 是 $;沒帶 per_agent(舊版 app)一律維持回 Claude 的清單;plugin 的 skill 尚無真實錄製,先不列;見 protocol/slash-list-agents-cases.json 與 fixtures 的 slash-menu 錄製)。agent_activation(raychiutw/purrdr.host#378、spec #377、ADR-0033:agent_activation.status／enable／disable／register,啟用 Agent 由主機記錄啟用裝置,第一支啟用才裝設定、最後一支停用或撤銷才還原)。agent_stop(raychiutw/purrdr.host#429、purrdr.ios#1577:agent.stop 由主機判斷並停止主回合或背景 Agent,見 AgentStop)。agent_stop_one(agent.background 列出還在跑的背景 Agent,agent.stop 的 target 可以是 agent,只停一個)。agent_controls_switch_working(raychiutw/purrdr.host#428:Claude Code 工作中也能以 agent.controls.switch 切 model、effort、ultracode)。agent_sources(raychiutw/purrdr.host#446、ADR-0042:agents.list 帶其他 Agent 來源的對話、能力清單與來源狀態,conversation.open／older／previews 可用 conversation 讀,events.subscribe 可訂 agent_sources.changed;只在 hello 帶 accepts_agent_sources 時出現)。paired_device_details(raychiutw/purrdr.host#480:devices.list 每筆的 last_connected_at 與 authorized_transport,以及 hello 的選填 device_name;有旗標而沒有 last_connected_at 就是從未連線)。git_renames(git.status 與 git.diff 的檔案帶 renamed_from)、ade_status(raychiutw/purrdr.host#509:ade.status 一次回報 herdr 與其他 ADE 的狀態與版本)。approval_completeness(raychiutw/purrdr.host#520:agent_requests 的 permission 多帶 completeness,畫面來源另帶 screen_details{question?,summary?,content?,note?},見 protocol/approval-completeness-cases.json)。launch_permission_modes(agent.launch_options.result 多帶 permission_modes 與 default_permission_mode)。agent_terminal_fit(raychiutw/purrdr.host#521:其他 Agent 來源的終端機,可輸入的 pane.terminal.open 與 pane.terminal.resize 的格數會讓終端機排成那個大小,全部離開後還原,唯讀裝置不改;pane.terminal.scroll 在程式處理捲動時(alternate screen 或開了滑鼠回報)傳給它,其他情況由 app 自己捲;只在 hello 帶 accepts_agent_sources 時出現)。agent_source_usage(raychiutw/purrdr.host#522:usage.claude 與 usage.codex 可帶 pane_id 問其他 Agent 來源的對話所用帳號的方案用量,來源的對話也有 context 用量;只在 hello 帶 accepts_agent_sources 時出現)。ade_creates(ade.status.result 的每個 ADE 帶 setup,能用的另外帶 creates 與 cannot_create)。agent_source_controls(agent.controls 與 agent.controls.switch 也接受其他 Agent 來源的 Pane,切換結果可能是 next_turn;只在 hello 帶 accepts_agent_sources 與 accepts_agent_source_controls 時出現)。agent_source_create(agent_source.projects／create_options／add_project／create,在其他 Agent 來源新增專案對話、Bot 與 Bot 群組;能新增哪些種類看 ade.status 的 creates;只在 hello 帶 accepts_agent_sources 時出現)。file_conflicts(files.move、files.copy、files.rename 與 folder.upload.start 收 on_conflict,也有 folder.replace.*;沒有這個旗標的主機會忽略 on_conflict,照原本的規則)、large_folder_upload(folder.upload.start 一個檔案最多 200 MiB;沒有這個旗標的主機最多 25 MiB)、folder_upload_staging(folder.replace.start 與 folder.replace.finish 收 on_conflict;沒有這個旗標的主機會忽略它、一律取代,所以不可以送)。舊版主機沒有這個欄位，等於沒有任何功能。
        public var features: [String]?
        public var hostIdentity: HostIdentity?

        public init(requestId: String, protocolVersion: Int, herdrState: HerdrReadiness? = nil, hostOs: String? = nil, hostServiceVersion: String, herdr: HerdrServer, readOnly: Bool, homeDirectory: String? = nil, hostId: String? = nil, features: [String]? = nil, hostIdentity: HostIdentity? = nil) {
            self.requestId = requestId
            self.protocolVersion = protocolVersion
            self.herdrState = herdrState
            self.hostOs = hostOs
            self.hostServiceVersion = hostServiceVersion
            self.herdr = herdr
            self.readOnly = readOnly
            self.homeDirectory = homeDirectory
            self.hostId = hostId
            self.features = features
            self.hostIdentity = hostIdentity
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case protocolVersion = "protocol_version"
            case herdrState = "herdr_state"
            case hostOs = "host_os"
            case hostServiceVersion = "host_service_version"
            case herdr
            case readOnly = "read_only"
            case homeDirectory = "home_directory"
            case hostId = "host_id"
            case features
            case hostIdentity = "host_identity"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 伺服器(不是 CLI)的版本與能力。
    public struct HerdrServer: Codable, Sendable, Equatable {
        public var version: String
        public var `protocol`: Int
        /// ping 的 capabilities 裡值為 true 的名稱。
        public var capabilities: [String]

        public init(version: String, `protocol`: Int, capabilities: [String]) {
            self.version = version
            self.`protocol` = `protocol`
            self.capabilities = capabilities
        }

        private enum CodingKeys: String, CodingKey {
            case version
            case `protocol`
            case capabilities
        }
    }
}

extension HostServiceProtocol {
    /// 取得 Agent 列表(herdr session.snapshot)。
    public struct AgentsList: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Agent 列表與它們所在的 workspace、Tab(0.17.0 起帶 tabs)。
    public struct AgentsListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaces: [Workspace]
        /// herdr session.snapshot 的每個 Tab(順序同 herdr)。tab.rename 之後下一次 agents.list 反映新名稱;要即時得知可訂閱 herdr 的 tab.renamed、tab.created、tab.closed 事件(events.subscribe),收到後重讀 agents.list。舊版主機服務沒有這個欄位;snapshot 沒有 tabs 時為空陣列。
        public var tabs: [Tab]?
        /// herdr session.snapshot 的每個 Pane(含沒有 Agent 的純終端機 Pane,順序同 herdr)。舊版主機服務沒有這個欄位;snapshot 沒有 panes 時為空陣列。
        public var panes: [Pane]?
        /// herdr session.snapshot 的每個 Tab 的版面(Pane 排列與分割,順序同 herdr)。舊版主機服務沒有這個欄位;snapshot 沒有 layouts 時為空陣列。
        public var layouts: [Layout]?
        /// herdr 的 Agent 在前,其他來源的 Agent(帶 source)依 agent_sources 的順序接在後面。其他來源的只給 hello 帶 accepts_agent_sources 的連線。
        public var agents: [Agent]
        /// herdr 以外、已設定的 Agent 來源與目前的狀態(raychiutw/purrdr.host#446)。只在 hello 帶 accepts_agent_sources、而且至少設定了一個其他來源時給。herdr 自己的狀態看 herdr_state。
        public var agentSources: [AgentSourceStatus]?
        /// 只在有 agent_sources、而且這次讀不到 herdr 時給:此時 workspaces、tabs、panes、layouts 是空的、agents 只有其他來源的,不代表 herdr 上沒有 Agent。沒有 agent_sources 時照舊整個請求回錯誤。
        public var herdrState: HerdrReadiness?
        /// 回覆當下正在跑的 herdr 伺服器,與 welcome.herdr 同型別、同一個來源(herdr 的 ping);主機服務不記住它,握手之後才啟動、更新或重啟的 herdr,同一條連線的下一份清單就是新值,app 以它取代 welcome.herdr。問版本不拖慢清單(清單讀到後只再等很短的時間);欄位省略表示這次沒問到(舊版主機服務也沒有),app 沿用已知的值,不清空。
        public var herdr: HerdrServer?

        public init(requestId: String, workspaces: [Workspace], tabs: [Tab]? = nil, panes: [Pane]? = nil, layouts: [Layout]? = nil, agents: [Agent], agentSources: [AgentSourceStatus]? = nil, herdrState: HerdrReadiness? = nil, herdr: HerdrServer? = nil) {
            self.requestId = requestId
            self.workspaces = workspaces
            self.tabs = tabs
            self.panes = panes
            self.layouts = layouts
            self.agents = agents
            self.agentSources = agentSources
            self.herdrState = herdrState
            self.herdr = herdr
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaces
            case tabs
            case panes
            case layouts
            case agents
            case agentSources = "agent_sources"
            case herdrState = "herdr_state"
            case herdr
        }
    }
}

extension HostServiceProtocol {
    /// herdr session.snapshot 的 Pane(欄位名照 herdr 原樣)。純終端機 Pane 沒有 agent 與 agent_session,agent_status 為 unknown。
    public struct Pane: Codable, Sendable, Equatable {
        public var paneId: String
        public var terminalId: String?
        public var workspaceId: String
        public var tabId: String
        public var focused: Bool
        public var cwd: String?
        public var foregroundCwd: String?
        /// herdr 的 agent 名稱，例如 claude、codex;純終端機 Pane 省略。
        public var agent: String?
        public var agentStatus: AgentStatus
        /// 終端機標題原文(含狀態符號)。
        public var terminalTitle: String?
        /// 去掉狀態符號的終端機標題。
        public var terminalTitleStripped: String?
        /// terminal_title_stripped 是不是沒有使用者取的名字(#349,規則同 Agent.title_is_default);只有認得 Agent 的 Pane 才帶。
        public var titleIsDefault: Bool?
        /// 使用者取的 session 標題(#349,規則同 Agent.session_title);title_is_default 為 false 時才有。
        public var sessionTitle: String?
        public var agentSession: AgentSession?
        /// 純終端機 Pane 的 shell 活動(0.58.0 起,raychiutw/purrdr.host#203;welcome.features 有 shell_activity 才會帶):主機服務定期以 herdr pane.process_info 查前景程序群組，shell 自己在前景是 idle，有別的指令在前景是 working。有 Agent 的 Pane、還沒查到或查不到(herdr 不回前景程序資訊)時省略。
        public var shellActivity: ShellActivity?

        public init(paneId: String, terminalId: String? = nil, workspaceId: String, tabId: String, focused: Bool, cwd: String? = nil, foregroundCwd: String? = nil, agent: String? = nil, agentStatus: AgentStatus, terminalTitle: String? = nil, terminalTitleStripped: String? = nil, titleIsDefault: Bool? = nil, sessionTitle: String? = nil, agentSession: AgentSession? = nil, shellActivity: ShellActivity? = nil) {
            self.paneId = paneId
            self.terminalId = terminalId
            self.workspaceId = workspaceId
            self.tabId = tabId
            self.focused = focused
            self.cwd = cwd
            self.foregroundCwd = foregroundCwd
            self.agent = agent
            self.agentStatus = agentStatus
            self.terminalTitle = terminalTitle
            self.terminalTitleStripped = terminalTitleStripped
            self.titleIsDefault = titleIsDefault
            self.sessionTitle = sessionTitle
            self.agentSession = agentSession
            self.shellActivity = shellActivity
        }

        private enum CodingKeys: String, CodingKey {
            case paneId = "pane_id"
            case terminalId = "terminal_id"
            case workspaceId = "workspace_id"
            case tabId = "tab_id"
            case focused
            case cwd
            case foregroundCwd = "foreground_cwd"
            case agent
            case agentStatus = "agent_status"
            case terminalTitle = "terminal_title"
            case terminalTitleStripped = "terminal_title_stripped"
            case titleIsDefault = "title_is_default"
            case sessionTitle = "session_title"
            case agentSession = "agent_session"
            case shellActivity = "shell_activity"
        }
    }
}

extension HostServiceProtocol {
    /// herdr session.snapshot 的 Tab 版面(座標單位為終端機儲存格)。
    public struct Layout: Codable, Sendable, Equatable {
        public var workspaceId: String
        public var tabId: String
        public var zoomed: Bool
        public var area: LayoutRect
        public var focusedPaneId: String?
        public var panes: [LayoutPane]
        /// Tab 內的分割(由外而內,沒分割時為空陣列)。
        public var splits: [LayoutSplit]

        public init(workspaceId: String, tabId: String, zoomed: Bool, area: LayoutRect, focusedPaneId: String? = nil, panes: [LayoutPane], splits: [LayoutSplit]) {
            self.workspaceId = workspaceId
            self.tabId = tabId
            self.zoomed = zoomed
            self.area = area
            self.focusedPaneId = focusedPaneId
            self.panes = panes
            self.splits = splits
        }

        private enum CodingKeys: String, CodingKey {
            case workspaceId = "workspace_id"
            case tabId = "tab_id"
            case zoomed
            case area
            case focusedPaneId = "focused_pane_id"
            case panes
            case splits
        }
    }
}

extension HostServiceProtocol {
    public struct LayoutPane: Codable, Sendable, Equatable {
        public var paneId: String
        public var focused: Bool
        public var rect: LayoutRect

        public init(paneId: String, focused: Bool, rect: LayoutRect) {
            self.paneId = paneId
            self.focused = focused
            self.rect = rect
        }

        private enum CodingKeys: String, CodingKey {
            case paneId = "pane_id"
            case focused
            case rect
        }
    }
}

extension HostServiceProtocol {
    /// Tab 版面裡的一個分割(herdr 原樣)。
    public struct LayoutSplit: Codable, Sendable, Equatable {
        /// 例如 split_0_root。
        public var id: String
        /// herdr 的分割方向:right(左右分)或 down(上下分)。
        public var direction: String
        /// 第一個子區塊佔分割區的比例(0 到 1)。
        public var ratio: Double
        public var rect: LayoutRect

        public init(id: String, direction: String, ratio: Double, rect: LayoutRect) {
            self.id = id
            self.direction = direction
            self.ratio = ratio
            self.rect = rect
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case direction
            case ratio
            case rect
        }
    }
}

extension HostServiceProtocol {
    public struct LayoutRect: Codable, Sendable, Equatable {
        public var x: Int
        public var y: Int
        public var width: Int
        public var height: Int

        public init(x: Int, y: Int, width: Int, height: Int) {
            self.x = x
            self.y = y
            self.width = width
            self.height = height
        }

        private enum CodingKeys: String, CodingKey {
            case x
            case y
            case width
            case height
        }
    }
}

extension HostServiceProtocol {
    /// herdr 的 Tab。
    public struct Tab: Codable, Sendable, Equatable {
        public var tabId: String
        public var workspaceId: String
        /// Tab 名稱,照 herdr 原樣。沒命名的 Tab herdr 會給順序號(例如 "1");herdr 完全沒給名稱時為空字串。
        public var label: String

        public init(tabId: String, workspaceId: String, label: String) {
            self.tabId = tabId
            self.workspaceId = workspaceId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case tabId = "tab_id"
            case workspaceId = "workspace_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    public struct Workspace: Codable, Sendable, Equatable {
        public var workspaceId: String
        public var label: String

        public init(workspaceId: String, label: String) {
            self.workspaceId = workspaceId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case workspaceId = "workspace_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// herdr 在某個 Pane 偵測到的 Agent,或其他 Agent 來源的一段對話(帶 source,見 hello.accepts_agent_sources)。
    public struct Agent: Codable, Sendable, Equatable {
        /// 同一台主機內唯一的識別碼,app 不解析。其他來源的是「來源識別碼:來源自己的識別碼」,字元與長度限制同 herdr 的 pane_id。
        public var paneId: String
        /// 其他來源的 Agent 沒有 workspace,是空字串。
        public var workspaceId: String
        /// 其他來源的 Agent 沒有 Tab,是空字串。
        public var tabId: String
        /// herdr 的 agent 名稱，例如 claude、codex。
        public var agent: String?
        public var status: AgentStatus
        /// 去掉狀態符號的終端機標題。
        public var title: String?
        /// title 是不是沒有使用者取的名字(raychiutw/purrdr.host#349,welcome.features 有 title_is_default 才會帶):true 表示 title 是 Agent 的預設標題(Claude Code、Codex 等)、resume 指令、像 session id 的字串,或沒有標題;依 Agent 種類的規則由主機判斷(預設規則是 herdr 的 session 標題優先、沒有才用終端機標題,Codex 只取終端機標題「 | 」之前;herdr 目前的快照沒有 session 標題欄位),app 不比對標題字串。
        public var titleIsDefault: Bool?
        /// 使用者取的 session 標題(#349):title_is_default 為 false 時才有。多數 Agent 就是 title(去前後空白);Codex 的終端機標題是「名稱 | 資料夾」,這裡是去掉結尾「 | 資料夾」的名稱。
        public var sessionTitle: String?
        public var cwd: String?
        public var session: AgentSession?
        /// 來自哪個 Agent 來源的識別碼,對應 agent_sources 的 id。herdr 的 Agent 不帶。只用來顯示與對應狀態,app 不依它決定功能。
        public var source: String?
        /// 來源的顯示名稱,例如 Orca。有 source 就有。
        public var sourceName: String?
        /// 這段對話現在做得到什麼。有 source 就有(可能是空的,來源不能用時一定是空的);沒列的 app 不顯示入口,送了也會被拒。herdr 的 Agent 不帶,app 照舊判斷,不可當成沒有能力。
        public var capabilities: [AgentCapability]?
        /// 這段對話是 Bot 的,還是 Bot 群組成員的(raychiutw/purrdr.host#604)。只有其他來源的對話可能帶;專案聊天、命令列(終端機)對話、herdr 的 Agent、判斷不出來與舊版主機服務都不帶,app 沒收到就當一般聊天。新版本可能有新的值,不認得的也當一般聊天。
        public var chatKind: AgentChatKind?
        /// 這段對話所屬群組的名稱(raychiutw/purrdr.host#499)。不能從手機在群組發言時也會帶,能不能發言只看 capabilities 的 post_to_group。
        public var groupName: String?
        /// 這段對話所屬群組目前有幾個 Bot,包含在別台電腦上的。只有 Bot 群組的對話可能帶;群組的對話沒有這欄是不知道,app 不可當成 0,也不可自己數清單上的對話。
        public var groupMemberCount: Int?
        /// 這段對話還在跑的背景工作。三項都是 0 才是確定沒有;沒有這欄是不知道(來源沒提供、這次讀不完整,或 herdr 的 Agent),app 不可當成沒有。
        public var backgroundWork: AgentBackgroundWork?
        /// 這一輪正在用的工具。只在 status 是 working 而且來源有說時帶;沒有就不顯示,app 不從對話內容猜。
        public var activity: AgentActivity?
        /// 讀這段對話用的不透明參照,交給 conversation.open、conversation.older、conversation.previews 的 conversation。只有 capabilities 含 read 時有。只在這條連線有效,重連後以新的 agents.list 為準;同一條連線上同一段對話的值不變。app 不解析、不保存。
        public var conversation: String?

        public init(paneId: String, workspaceId: String, tabId: String, agent: String? = nil, status: AgentStatus, title: String? = nil, titleIsDefault: Bool? = nil, sessionTitle: String? = nil, cwd: String? = nil, session: AgentSession? = nil, source: String? = nil, sourceName: String? = nil, capabilities: [AgentCapability]? = nil, chatKind: AgentChatKind? = nil, groupName: String? = nil, groupMemberCount: Int? = nil, backgroundWork: AgentBackgroundWork? = nil, activity: AgentActivity? = nil, conversation: String? = nil) {
            self.paneId = paneId
            self.workspaceId = workspaceId
            self.tabId = tabId
            self.agent = agent
            self.status = status
            self.title = title
            self.titleIsDefault = titleIsDefault
            self.sessionTitle = sessionTitle
            self.cwd = cwd
            self.session = session
            self.source = source
            self.sourceName = sourceName
            self.capabilities = capabilities
            self.chatKind = chatKind
            self.groupName = groupName
            self.groupMemberCount = groupMemberCount
            self.backgroundWork = backgroundWork
            self.activity = activity
            self.conversation = conversation
        }

        private enum CodingKeys: String, CodingKey {
            case paneId = "pane_id"
            case workspaceId = "workspace_id"
            case tabId = "tab_id"
            case agent
            case status
            case title
            case titleIsDefault = "title_is_default"
            case sessionTitle = "session_title"
            case cwd
            case session
            case source
            case sourceName = "source_name"
            case capabilities
            case chatKind = "chat_kind"
            case groupName = "group_name"
            case groupMemberCount = "group_member_count"
            case backgroundWork = "background_work"
            case activity
            case conversation
        }
    }
}

extension HostServiceProtocol {
    /// 一段對話做得到的事(raychiutw/purrdr.host#446):read 讀對話、send 送訊息、answer 回答提問與核准、stop 停止、terminal 即時終端機畫面、post_to_group 在所屬的群組發言(raychiutw/purrdr.host#499):送出方式與 send 相同,但整個群組都看得到;與 send 不會同時出現,app 送出前要說明訊息會傳給整個群組。沒列的動作送了會回 agent_action_unsupported(#447)。attach(raychiutw/purrdr.host#626)是 send 或 post_to_group 的訊息可以帶 agent.prompt.attachments;不看 ADE 或來源名稱,只看這一項。app 略過不認得的值。
    public enum AgentCapability: String, Codable, Sendable, CaseIterable {
        case read
        case send
        case answer
        case stop
        case terminal
        case postToGroup = "post_to_group"
        case attach
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentCapability(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Agent 來源的對話屬於哪一種(raychiutw/purrdr.host#604):bot 是一個 Bot 自己的對話(巡視等背景工作各自一段,也算);bot_group 是 Bot 群組或它的討論串裡某個成員的對話。依來源的 Bot 與群組資料判斷,不看標題或訊息文字。
    public enum AgentChatKind: String, Codable, Sendable, CaseIterable {
        case bot
        case botGroup = "bot_group"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentChatKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 背景工作的數量,分種類。app 只要一個總數時自己相加。
    public struct AgentBackgroundWork: Codable, Sendable, Equatable {
        /// 子 Agent。來源分不出主 Agent 是不是在等它,所以等著的也算。
        public var agents: Int
        /// 在背景跑的指令。
        public var shells: Int
        /// 其他背景工作,例如 workflow 與監看。
        public var others: Int

        public init(agents: Int, shells: Int, others: Int) {
            self.agents = agents
            self.shells = shells
            self.others = others
        }

        private enum CodingKeys: String, CodingKey {
            case agents
            case shells
            case others
        }
    }
}

extension HostServiceProtocol {
    /// Agent 這一輪正在用的工具;兩個工具之間是剛用完的那一個。
    public struct AgentActivity: Codable, Sendable, Equatable {
        /// 工具名稱,來源的原文,例如 Bash。
        public var tool: String
        /// 工具內容的一行摘要,例如指令,已遮蔽機密;來源沒說就省略。
        public var detail: String?

        public init(tool: String, detail: String? = nil) {
            self.tool = tool
            self.detail = detail
        }

        private enum CodingKeys: String, CodingKey {
            case tool
            case detail
        }
    }
}

extension HostServiceProtocol {
    /// Agent 來源能不能用(raychiutw/purrdr.host#446):available;not_running(工具沒有啟動);reconnect_required(配對失效,要在主機上重新連接);unsupported_version(工具的版本不支援)。
    public enum AgentSourceState: String, Codable, Sendable, CaseIterable {
        case available
        case notRunning = "not_running"
        case reconnectRequired = "reconnect_required"
        case unsupportedVersion = "unsupported_version"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一個已設定的 Agent 來源(herdr 以外)。不是 available 時,主機服務最後看到的對話仍在 agents 裡,status 是 unknown、capabilities 是空的。
    public struct AgentSourceStatus: Codable, Sendable, Equatable {
        /// 來源識別碼,例如 orca。
        public var id: String
        /// 顯示名稱,例如 Orca。
        public var name: String
        public var state: AgentSourceState

        public init(id: String, name: String, state: AgentSourceState) {
            self.id = id
            self.name = name
            self.state = state
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case name
            case state
        }
    }
}

extension HostServiceProtocol {
    /// herdr 回報的 Agent 狀態。
    public enum AgentStatus: String, Codable, Sendable, CaseIterable {
        case idle
        case working
        case blocked
        case done
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentStatus(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 純終端機 Pane 的 shell 活動(raychiutw/purrdr.host#203):idle 是回到 shell 提示字元，working 是有指令在前景執行。
    public enum ShellActivity: String, Codable, Sendable, CaseIterable {
        case idle
        case working
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ShellActivity(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr 的 agent_session:定位對話紀錄用。
    public struct AgentSession: Codable, Sendable, Equatable {
        public var source: String
        public var agent: String
        public var kind: String
        public var value: String

        public init(source: String, agent: String, kind: String, value: String) {
            self.source = source
            self.agent = agent
            self.kind = kind
            self.value = value
        }

        private enum CodingKeys: String, CodingKey {
            case source
            case agent
            case kind
            case value
        }
    }
}

extension HostServiceProtocol {
    /// 對 Pane 送出按鍵(herdr pane.send_keys)。其他 Agent 來源的終端機(#452)也適用,不收 expected_screen;有不認得的鍵名就整則不送,回 agent_action_refused。
    public struct PaneSendKeys: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        /// herdr 鍵名，例如 enter、esc、ctrl+c。
        public var keys: [String]
        /// app 看到的 herdr agent_session id(raychiutw/purrdr.host#29)。帶了就先讀 session.snapshot 比對，這個 pane 的 Agent session 不同(或已沒有 Agent)時不送，回 pane_changed;沒帶時照送。
        public var expectedSession: String?
        /// app 看到的畫面指紋(pane.read 以 source visible、format text 回的 screen)。帶了就先讀畫面比對，不同時不送，回 pane_changed;回答選擇題時用。
        public var expectedScreen: String?

        public init(requestId: String, paneId: String, keys: [String], expectedSession: String? = nil, expectedScreen: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.keys = keys
            self.expectedSession = expectedSession
            self.expectedScreen = expectedScreen
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case keys
            case expectedSession = "expected_session"
            case expectedScreen = "expected_screen"
        }
    }
}

extension HostServiceProtocol {
    /// 按鍵已送到 Pane。
    public struct PaneSendKeysResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 其他 Agent 來源的終端機才有(raychiutw/purrdr.host#452):accepted = 來源已寫進終端機;unproven = 送了但無法證明,app 要如實顯示、不可自動重送。沒寫進去的一律回錯誤。
        public var outcome: AgentActionOutcome?

        public init(requestId: String, outcome: AgentActionOutcome? = nil) {
            self.requestId = requestId
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// 開 Pane 終端機(purrdr.ios#ADR-0005):主機服務以子行程執行 herdr terminal session control;唯讀裝置改用 observe(只能看)。串流識別碼就是這個請求的 request_id。其他 Agent 來源的終端機(capabilities 有 terminal,#452)以清單上的 pane_id 當 target:先回 open.result 再接上,接不上時送 pane.terminal.closed;宣告 agent_terminal_fit 的主機會把來源的終端機排成 columns 與 rows(唯讀裝置不改),離開後還原;電腦收回控制後,只有 takeover 或 user_opened 是 true 才排回手機尺寸。
    public struct PaneTerminalOpen: Codable, Sendable, Equatable {
        public var requestId: String
        /// pane id 或 terminal id。
        public var target: String
        public var columns: Int
        public var rows: Int
        /// 接管別人正在操作的 Pane(唯讀裝置忽略)。
        public var takeover: Bool?
        /// 使用者自己打開終端機畫面(只用於其他 Agent 來源的終端機);app 自動重接時不帶。電腦收回控制後,只有它或 takeover 是 true 才把終端機排回手機尺寸。
        public var userOpened: Bool?

        public init(requestId: String, target: String, columns: Int, rows: Int, takeover: Bool? = nil, userOpened: Bool? = nil) {
            self.requestId = requestId
            self.target = target
            self.columns = columns
            self.rows = rows
            self.takeover = takeover
            self.userOpened = userOpened
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case target
            case columns
            case rows
            case takeover
            case userOpened = "user_opened"
        }
    }
}

extension HostServiceProtocol {
    /// Pane 終端機已開啟;畫面更新接著以 pane.terminal.frame 送出，結束時送 pane.terminal.closed。
    public struct PaneTerminalOpenResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 等於開啟請求的 request_id。
        public var streamId: String
        /// 唯讀裝置以 observe 接上：只能看，輸入會被拒絕。
        public var readOnly: Bool

        public init(requestId: String, streamId: String, readOnly: Bool) {
            self.requestId = requestId
            self.streamId = streamId
            self.readOnly = readOnly
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case readOnly = "read_only"
        }
    }
}

extension HostServiceProtocol {
    /// 一次畫面更新:herdr terminal.frame 原樣轉接。其他 Agent 來源的終端機(#452):full 為 false 時 bytes 是程式的原始輸出(會換行捲動);width 與 height 是來源終端機的實際格數,可能與開啟時要求的不同,app 的 terminal 要用這個格數。跟不上時略過中間的輸出,改送 full 為 true 的目前畫面。
    public struct PaneTerminalFrame: Codable, Sendable, Equatable {
        public var streamId: String
        /// 每條連線從 1 起算。
        public var seq: Int
        public var width: Int
        public var height: Int
        /// true 是完整重繪。
        public var full: Bool
        /// ANSI 畫面 bytes 的標準 base64。
        public var bytes: String

        public init(streamId: String, seq: Int, width: Int, height: Int, full: Bool, bytes: String) {
            self.streamId = streamId
            self.seq = seq
            self.width = width
            self.height = height
            self.full = full
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case seq
            case width
            case height
            case full
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// Pane 終端機結束，之後這個串流不再有訊息。
    public struct PaneTerminalClosed: Codable, Sendable, Equatable {
        public var streamId: String
        public var ending: PaneTerminalEnding
        /// ending 是 closed 時,herdr terminal.closed 的原文。
        public var reason: String?
        /// ending 是 closed 或 failed 時,主機對 reason 或 message 的分類(0.60.0 起,raychiutw/purrdr.host#350;welcome.features 有 pane_terminal_close_codes)。app 依它說明原因,不比對 reason 的文字;舊版主機沒有這個欄位。
        public var code: PaneTerminalCloseCode?
        /// ending 是 failed 時,herdr 的 exit code。
        public var exitCode: Int?
        /// ending 是 failed 時,herdr 的 stderr(給開發者看)。
        public var message: String?

        public init(streamId: String, ending: PaneTerminalEnding, reason: String? = nil, code: PaneTerminalCloseCode? = nil, exitCode: Int? = nil, message: String? = nil) {
            self.streamId = streamId
            self.ending = ending
            self.reason = reason
            self.code = code
            self.exitCode = exitCode
            self.message = message
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case ending
            case reason
            case code
            case exitCode = "exit_code"
            case message
        }
    }
}

extension HostServiceProtocol {
    /// Pane 終端機結束的原因碼:detached 自己或別的 client 離開;taken_over 被別的 client 接管;already_attached 已有別的 client 在操作(要接管才能接上);not_found 主機上沒有這個 Pane;exited Pane 裡的程式結束了;herdr_not_installed(ending 是 failed)主機上找不到 herdr;unknown 主機認不得這個原因(reason 仍帶 herdr 原文)。
    public enum PaneTerminalCloseCode: String, Codable, Sendable, CaseIterable {
        case detached
        case takenOver = "taken_over"
        case alreadyAttached = "already_attached"
        case notFound = "not_found"
        case exited
        case herdrNotInstalled = "herdr_not_installed"
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PaneTerminalCloseCode(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// closed:herdr 送了 terminal.closed;disconnected:沒有 terminal.closed 就斷了(可重新連線);failed:herdr 沒跑起來。
    public enum PaneTerminalEnding: String, Codable, Sendable, CaseIterable {
        case closed
        case disconnected
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PaneTerminalEnding(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Pane 終端機的鍵盤輸入(herdr terminal.input)。不回應;稽核只在開啟時記一筆，不記內容。其他 Agent 來源的終端機(#452)只收 UTF-8 文字;送不進去、無法證明送達或來得太快時結束串流(ending closed、code unknown,reason 是原因),之後的輸入不會送。
    public struct PaneTerminalInput: Codable, Sendable, Equatable {
        public var streamId: String
        /// 輸入 bytes 的標準 base64,每則不超過 64 KiB。
        public var bytes: String

        public init(streamId: String, bytes: String) {
            self.streamId = streamId
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 改變 viewport 格數(herdr terminal.resize)。不回應。其他 Agent 來源的終端機忽略這則訊息(#452)。
    public struct PaneTerminalResize: Codable, Sendable, Equatable {
        public var streamId: String
        public var columns: Int
        public var rows: Int

        public init(streamId: String, columns: Int, rows: Int) {
            self.streamId = streamId
            self.columns = columns
            self.rows = rows
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case columns
            case rows
        }
    }
}

extension HostServiceProtocol {
    /// 捲動(herdr terminal.scroll)。source 沒帶時是 wheel。不回應。其他 Agent 來源的終端機忽略這則訊息,app 捲動自己的歷史(#452)。
    public struct PaneTerminalScroll: Codable, Sendable, Equatable {
        public var streamId: String
        public var direction: TerminalScrollDirection
        public var lines: Int
        public var column: Int
        public var row: Int
        public var source: TerminalScrollSource?

        public init(streamId: String, direction: TerminalScrollDirection, lines: Int, column: Int, row: Int, source: TerminalScrollSource? = nil) {
            self.streamId = streamId
            self.direction = direction
            self.lines = lines
            self.column = column
            self.row = row
            self.source = source
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case direction
            case lines
            case column
            case row
            case source
        }
    }
}

extension HostServiceProtocol {
    /// 捲動方向。
    public enum TerminalScrollDirection: String, Codable, Sendable, CaseIterable {
        case up
        case down
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = TerminalScrollDirection(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 捲動來源:wheel 是滾輪或單指滑動;page_key 是實體鍵盤 Page Up／Down,herdr 依 Pane 狀態捲主機 scrollback 或送 Page 鍵給程式。
    public enum TerminalScrollSource: String, Codable, Sendable, CaseIterable {
        case wheel
        case pageKey = "page_key"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = TerminalScrollSource(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 關閉 Pane 終端機:control 關閉 stdin(等同 release),observe 結束子行程。不回應。
    public struct PaneTerminalClose: Codable, Sendable, Equatable {
        public var streamId: String

        public init(streamId: String) {
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 重播 Pane 終端機(0.58.0 起,raychiutw/purrdr.host#202;welcome.features 有 terminal_replay 才送):主機服務替每個開過終端機串流的 Pane 用 headless terminal model 吃 herdr 的畫面更新，保留捲出畫面的最近 10,000 行歷史(只存記憶體)。這個請求把歷史、目前畫面、游標與輸入模式重組成一段 ANSI bytes，以 64 KiB 為上限分塊(pane.terminal.replay.chunk,index 從 0 起連續)送出，最後送 pane.terminal.replay.end 當結束標記。app 把全部分塊依序餵進一個剛建立、格數等於分塊 width／height 的 terminal 即還原。target 要與開終端機串流時的 target 完全相同(pane id 與 terminal id 是各自的 model);沒有這個 target 的 model(從沒開過、或 herdr 已回報該終端機結束而釋放)回 invalid_message。唯讀，唯讀裝置也可用;不經 herdr，只讀主機記憶體。其他 Agent 來源的終端機(#452)不必先開串流,歷史長度由來源決定;來源不能用時回 agent_source_unavailable,Agent 已不在時回 pane_changed。
    public struct PaneTerminalReplay: Codable, Sendable, Equatable {
        public var requestId: String
        /// 開終端機串流時的 target(pane id 或 terminal id)。
        public var target: String

        public init(requestId: String, target: String) {
            self.requestId = requestId
            self.target = target
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case target
        }
    }
}

extension HostServiceProtocol {
    /// 重播內容的一個分塊(0.58.0 起,#202):bytes 解碼後最多 64 KiB，所有分塊依 index 串起來才是完整的 ANSI 內容(分塊可能切在跳脫序列或多位元組字元中間，不能單獨解析)。以 pane.terminal.replay.end 結束。
    public struct PaneTerminalReplayChunk: Codable, Sendable, Equatable {
        /// 重播請求的 request_id。
        public var requestId: String
        /// 從 0 起連續。
        public var index: Int
        /// model 的欄數;餵 bytes 的 terminal 要先設成這個格數。
        public var width: Int
        /// model 的列數。
        public var height: Int
        /// ANSI bytes 的標準 base64。內容是捲出畫面的歷史行，接著畫面各列(每列結尾換行，最後一列除外)，再接輸入模式與游標位置;歷史與畫面都帶 SGR 顏色與樣式。
        public var bytes: String

        public init(requestId: String, index: Int, width: Int, height: Int, bytes: String) {
            self.requestId = requestId
            self.index = index
            self.width = width
            self.height = height
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case index
            case width
            case height
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 重播結束標記(0.58.0 起,#202):收到它才表示分塊齊了。游標與輸入模式也在這裡以結構化欄位回報(同樣已寫進分塊的 bytes)。herdr 的畫面更新只重畫 cell，不帶程式開的滑鼠與輸入模式;所以模式欄位只反映畫面更新裡實際出現的序列，通常是預設值。
    public struct PaneTerminalReplayEnd: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這次送了幾個分塊(index 0 到 chunks - 1)。
        public var chunks: Int
        public var width: Int
        public var height: Int
        /// 捲出畫面、包含在重播裡的歷史行數(上限 10,000，超過時丟棄最舊的)。
        public var historyLines: Int
        /// 游標在畫面內的列，從 0 起。
        public var cursorRow: Int
        /// 游標在畫面內的欄，從 0 起。
        public var cursorColumn: Int
        public var cursorVisible: Bool
        /// true 時目前是 alternate screen(重播只含它的畫面，沒有歷史)。
        public var altScreen: Bool
        /// none、click(1000)、drag(1002)或 motion(1003)。
        public var mouseMode: String
        /// default、utf8(1005)或 sgr(1006)。
        public var mouseEncoding: String
        /// DECCKM(?1)。
        public var applicationCursor: Bool
        /// DECKPAM(ESC =)。
        public var applicationKeypad: Bool
        /// ?2004。
        public var bracketedPaste: Bool
        /// ?1004。
        public var focusReporting: Bool
        /// ?1007。
        public var alternateScroll: Bool
        /// Kitty 鍵盤協定目前的旗標(0.58.0 起,raychiutw/purrdr.host#209;0 是沒開，位元意義同 Kitty 的 progressive enhancement:1 disambiguate、2 event types、4 alternate keys、8 all keys as escape、16 associated text)。非 0 時分塊的 bytes 也以 CSI > 旗標 u 還原。Pane 終端機的 herdr 畫面不帶這個序列，一律 0。
        public var kittyKeyboardFlags: Int?

        public init(requestId: String, chunks: Int, width: Int, height: Int, historyLines: Int, cursorRow: Int, cursorColumn: Int, cursorVisible: Bool, altScreen: Bool, mouseMode: String, mouseEncoding: String, applicationCursor: Bool, applicationKeypad: Bool, bracketedPaste: Bool, focusReporting: Bool, alternateScroll: Bool, kittyKeyboardFlags: Int? = nil) {
            self.requestId = requestId
            self.chunks = chunks
            self.width = width
            self.height = height
            self.historyLines = historyLines
            self.cursorRow = cursorRow
            self.cursorColumn = cursorColumn
            self.cursorVisible = cursorVisible
            self.altScreen = altScreen
            self.mouseMode = mouseMode
            self.mouseEncoding = mouseEncoding
            self.applicationCursor = applicationCursor
            self.applicationKeypad = applicationKeypad
            self.bracketedPaste = bracketedPaste
            self.focusReporting = focusReporting
            self.alternateScroll = alternateScroll
            self.kittyKeyboardFlags = kittyKeyboardFlags
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case chunks
            case width
            case height
            case historyLines = "history_lines"
            case cursorRow = "cursor_row"
            case cursorColumn = "cursor_column"
            case cursorVisible = "cursor_visible"
            case altScreen = "alt_screen"
            case mouseMode = "mouse_mode"
            case mouseEncoding = "mouse_encoding"
            case applicationCursor = "application_cursor"
            case applicationKeypad = "application_keypad"
            case bracketedPaste = "bracketed_paste"
            case focusReporting = "focus_reporting"
            case alternateScroll = "alternate_scroll"
            case kittyKeyboardFlags = "kitty_keyboard_flags"
        }
    }
}

extension HostServiceProtocol {
    /// 開一個登入 Shell(0.58.0 起,raychiutw/purrdr.host#208、ADR-0010;welcome.features 有 login_shell 才送):主機服務以 PTY 執行主機使用者自己的登入 Shell(Unix 是 $SHELL -l,Windows 見 ADR-0010),由主機服務持有，app 只 attach／detach。**app 不能指定要執行的程式、參數、環境或工作目錄**(這個訊息沒有那些欄位):app 能做的只有把按鍵 bytes 送進 PTY(shell.input)。開成功後這條連線就是它的 attach 者，不必再送 shell.attach。每支裝置最多同時 3 個;只有開它的裝置看得到、操作得了。唯讀裝置被拒絕(read_only_device)。稽核只記開啟與關閉，不記任何輸入輸出內容。
    public struct ShellOpen: Codable, Sendable, Equatable {
        public var requestId: String
        public var columns: Int
        public var rows: Int

        public init(requestId: String, columns: Int, rows: Int) {
            self.requestId = requestId
            self.columns = columns
            self.rows = rows
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case columns
            case rows
        }
    }
}

extension HostServiceProtocol {
    /// 登入 Shell 已開啟;輸出接著以 shell.output 送出，結束時送 shell.closed。
    public struct ShellOpenResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 主機服務產生的識別碼;之後 attach、輸入、關閉都用它。
        public var shellId: String

        public init(requestId: String, shellId: String) {
            self.requestId = requestId
            self.shellId = shellId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case shellId = "shell_id"
        }
    }
}

extension HostServiceProtocol {
    /// 接上開著的登入 Shell(重連、換 Pane 回來之後):先回 shell.attach.result,接著以 pane.terminal.replay.chunk／end(request_id 是這個請求的)重播歷史與目前畫面(同 #202 的重播機制，捲出畫面的最近 10,000 行，只存記憶體)，之後的新輸出以 shell.output 接續，中間不漏不重。不是這支裝置開的或已結束的 shell_id 回 shell_not_found。columns／rows 有給時順便調整 PTY 尺寸。
    public struct ShellAttach: Codable, Sendable, Equatable {
        public var requestId: String
        public var shellId: String
        public var columns: Int?
        public var rows: Int?

        public init(requestId: String, shellId: String, columns: Int? = nil, rows: Int? = nil) {
            self.requestId = requestId
            self.shellId = shellId
            self.columns = columns
            self.rows = rows
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case shellId = "shell_id"
            case columns
            case rows
        }
    }
}

extension HostServiceProtocol {
    /// 已接上;重播分塊與結束標記跟在後面。
    public struct ShellAttachResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var shellId: String

        public init(requestId: String, shellId: String) {
            self.requestId = requestId
            self.shellId = shellId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case shellId = "shell_id"
        }
    }
}

extension HostServiceProtocol {
    /// 放開登入 Shell:Shell 繼續在主機上跑，輸出累積在主機服務的 model，下次 shell.attach 補回。不回應;detach 之前已排進佇列的 shell.output 可能還會到，app 對已 detach 的 shell 應丟棄(重新 attach 的重播本來就含有)。沒有任何裝置 attach 且閒置 24 小時，主機服務結束它。
    public struct ShellDetach: Codable, Sendable, Equatable {
        public var shellId: String

        public init(shellId: String) {
            self.shellId = shellId
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
        }
    }
}

extension HostServiceProtocol {
    /// 登入 Shell 的鍵盤輸入(原樣寫進 PTY 的 bytes，不是指令字串)。不回應;稽核不記內容。這條連線沒有 attach 這個 shell 時忽略。
    public struct ShellInput: Codable, Sendable, Equatable {
        public var shellId: String
        /// 輸入 bytes 的標準 base64,每則不超過 64 KiB。
        public var bytes: String

        public init(shellId: String, bytes: String) {
            self.shellId = shellId
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 改變 PTY 格數(同時改主機服務保存的 model)。不回應。這條連線沒有 attach 這個 shell 時忽略。
    public struct ShellResize: Codable, Sendable, Equatable {
        public var shellId: String
        public var columns: Int
        public var rows: Int

        public init(shellId: String, columns: Int, rows: Int) {
            self.shellId = shellId
            self.columns = columns
            self.rows = rows
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case columns
            case rows
        }
    }
}

extension HostServiceProtocol {
    /// 登入 Shell 的輸出(PTY 原樣的 ANSI bytes)。
    public struct ShellOutput: Codable, Sendable, Equatable {
        public var shellId: String
        /// 標準 base64。
        public var bytes: String

        public init(shellId: String, bytes: String) {
            self.shellId = shellId
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 登入 Shell 的輸入模式變了(0.58.0 起,raychiutw/purrdr.host#209;welcome.features 有 shell_input_modes 才送):主機服務的 headless model 解析 PTY 輸出裡程式設定的模式，任何一項與上次不同時送出目前的全部模式(只有變動才送)。順序上排在造成變動的那則 shell.output 之後。attach 時的目前模式在 pane.terminal.replay.end。app 依這些模式決定方向鍵、Enter、Esc 等要送哪種 bytes(例如 application_cursor 時方向鍵送 ESC O A、kitty_keyboard_flags 非 0 時以 Kitty 鍵盤協定編碼)。只有登入 Shell 有:herdr Pane 的畫面更新不帶程式設定的模式(ADR-0025)。
    public struct ShellInputModes: Codable, Sendable, Equatable {
        public var shellId: String
        /// DECCKM(?1)。
        public var applicationCursor: Bool
        /// DECKPAM(ESC =)。
        public var applicationKeypad: Bool
        /// Kitty 鍵盤協定目前的旗標(CSI > 旗標 u push、CSI < u pop、CSI = 旗標 ; 模式 u 設定);0 是沒開。主畫面與 alternate screen 各自一份，這裡是目前畫面的。
        public var kittyKeyboardFlags: Int
        /// ?2004。
        public var bracketedPaste: Bool
        /// none、click(1000)、drag(1002)或 motion(1003)。
        public var mouseMode: String
        /// default、utf8(1005)或 sgr(1006)。
        public var mouseEncoding: String
        /// ?1004。
        public var focusReporting: Bool
        /// ?1007(alternate screen 時滾輪送方向鍵)。
        public var alternateScroll: Bool
        /// 目前是 alternate screen(?1049 等);與 alternate_scroll 一起決定滾輪的行為。
        public var altScreen: Bool

        public init(shellId: String, applicationCursor: Bool, applicationKeypad: Bool, kittyKeyboardFlags: Int, bracketedPaste: Bool, mouseMode: String, mouseEncoding: String, focusReporting: Bool, alternateScroll: Bool, altScreen: Bool) {
            self.shellId = shellId
            self.applicationCursor = applicationCursor
            self.applicationKeypad = applicationKeypad
            self.kittyKeyboardFlags = kittyKeyboardFlags
            self.bracketedPaste = bracketedPaste
            self.mouseMode = mouseMode
            self.mouseEncoding = mouseEncoding
            self.focusReporting = focusReporting
            self.alternateScroll = alternateScroll
            self.altScreen = altScreen
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case applicationCursor = "application_cursor"
            case applicationKeypad = "application_keypad"
            case kittyKeyboardFlags = "kitty_keyboard_flags"
            case bracketedPaste = "bracketed_paste"
            case mouseMode = "mouse_mode"
            case mouseEncoding = "mouse_encoding"
            case focusReporting = "focus_reporting"
            case alternateScroll = "alternate_scroll"
            case altScreen = "alt_screen"
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務放開了這條連線對 shell 的 attach(Shell 仍在跑):reason 目前只有 too_slow(app 收輸出太慢，落後主機服務保留的緩衝)。app 重新 shell.attach 即以重播補回。
    public struct ShellDetached: Codable, Sendable, Equatable {
        public var shellId: String
        public var reason: String

        public init(shellId: String, reason: String) {
            self.shellId = shellId
            self.reason = reason
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case reason
        }
    }
}

extension HostServiceProtocol {
    /// 登入 Shell 結束,attach 它的連線都會收到，之後這個 shell_id 不再有訊息。reason:exited(Shell 自己結束，例如使用者輸入 exit)、closed(shell.close)、idle(沒有裝置 attach 且閒置 24 小時)、device_revoked(擁有這個 Shell 的裝置被撤銷)、shutdown(主機服務結束或重啟;連線通常也已斷，不一定收得到這則)。Shell 結束時，還握著它終端機的背景工作與 nohup 工作一併結束。
    public struct ShellClosed: Codable, Sendable, Equatable {
        public var shellId: String
        public var reason: String
        /// Shell 的結束碼;被終止時沒有。
        public var exitCode: Int?

        public init(shellId: String, reason: String, exitCode: Int? = nil) {
            self.shellId = shellId
            self.reason = reason
            self.exitCode = exitCode
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case reason
            case exitCode = "exit_code"
        }
    }
}

extension HostServiceProtocol {
    /// 手動關閉登入 Shell:主機服務終止它的程序並釋放。不是這支裝置開的或已結束的 shell_id 回 shell_not_found。
    public struct ShellClose: Codable, Sendable, Equatable {
        public var requestId: String
        public var shellId: String

        public init(requestId: String, shellId: String) {
            self.requestId = requestId
            self.shellId = shellId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case shellId = "shell_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已要求關閉;attach 它的連線另外收到 shell.closed(與這則的先後不一定)。
    public struct ShellCloseResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 列出這支裝置開的、還在跑的登入 Shell(別的裝置開的看不到)。
    public struct ShellList: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 這支裝置的登入 Shell。
    public struct ShellListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var shells: [ShellInfo]

        public init(requestId: String, shells: [ShellInfo]) {
            self.requestId = requestId
            self.shells = shells
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case shells
        }
    }
}

extension HostServiceProtocol {
    public struct ShellInfo: Codable, Sendable, Equatable {
        public var shellId: String
        /// RFC 3339(UTC)。
        public var openedAt: String
        /// 目前有沒有連線 attach。
        public var attached: Bool
        public var columns: Int
        public var rows: Int

        public init(shellId: String, openedAt: String, attached: Bool, columns: Int, rows: Int) {
            self.shellId = shellId
            self.openedAt = openedAt
            self.attached = attached
            self.columns = columns
            self.rows = rows
        }

        private enum CodingKeys: String, CodingKey {
            case shellId = "shell_id"
            case openedAt = "opened_at"
            case attached
            case columns
            case rows
        }
    }
}

extension HostServiceProtocol {
    /// 定位對話紀錄(#59)。session 必須是 herdr snapshot 目前某個 Agent 的 agent_session;格式與 cwd 由主機服務從 snapshot 取得，app 不能指定路徑。
    public struct TranscriptLocate: Codable, Sendable, Equatable {
        public var requestId: String
        public var session: SessionReference
        /// 是否一併回傳檔案前兩行(Codex、Pi／OMP 的 header 檢查)。
        public var header: Bool

        public init(requestId: String, session: SessionReference, header: Bool) {
            self.requestId = requestId
            self.session = session
            self.header = header
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case session
            case header
        }
    }
}

extension HostServiceProtocol {
    /// herdr agent_session 的 kind 與 value。
    public struct SessionReference: Codable, Sendable, Equatable {
        /// id 或 path。
        public var kind: String
        public var value: String

        public init(kind: String, value: String) {
            self.kind = kind
            self.value = value
        }

        private enum CodingKeys: String, CodingKey {
            case kind
            case value
        }
    }
}

extension HostServiceProtocol {
    /// 對話紀錄的路徑與大小(byte)。之後這條連線才能以這個路徑讀視窗與追蹤。
    public struct TranscriptLocateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var size: Int
        /// 請求 header 時，檔案前兩行(原樣)。
        public var header: [String]?

        public init(requestId: String, path: String, size: Int, header: [String]? = nil) {
            self.requestId = requestId
            self.path = path
            self.size = size
            self.header = header
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case size
            case header
        }
    }
}

extension HostServiceProtocol {
    /// 讀以 end 為終點的最後 lines 行完整的行(開啟與往上翻頁)。path 必須是這條連線定位過的。
    public struct TranscriptWindow: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var end: Int
        public var lines: Int
        /// byte 上限(raychiutw/purrdr.host#52,0.11.0 起;app 打開聊天的短載入):只取 end 往前 max_bytes bytes 內完整的行，不放大範圍，所以回應的行數可能少於 lines;最後一行就比上限大時範圍是空的(start == end,由 app 決定要不要放寬)。同 SSH 視窗腳本的第五個參數。沒帶時照舊只依行數。0 或負數回 invalid_message。
        public var maxBytes: Int?

        public init(requestId: String, path: String, end: Int, lines: Int, maxBytes: Int? = nil) {
            self.requestId = requestId
            self.path = path
            self.end = end
            self.lines = lines
            self.maxBytes = maxBytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case end
            case lines
            case maxBytes = "max_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// 視窗的 byte 範圍與範圍內的行。
    public struct TranscriptWindowResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var start: Int
        public var end: Int
        public var records: [TranscriptRecord]

        public init(requestId: String, start: Int, end: Int, records: [TranscriptRecord]) {
            self.requestId = requestId
            self.start = start
            self.end = end
            self.records = records
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case start
            case end
            case records
        }
    }
}

extension HostServiceProtocol {
    /// 對話紀錄的一行：原始 byte 長度(不含換行)與剝除圖片後的內容(行為規格 R-B04、R-B06)。
    public struct TranscriptRecord: Codable, Sendable, Equatable {
        public var length: Int
        public var text: String

        public init(length: Int, text: String) {
            self.length = length
            self.text = text
        }

        private enum CodingKeys: String, CodingKey {
            case length
            case text
        }
    }
}

extension HostServiceProtocol {
    /// 開始追蹤對話紀錄尾端：從 from 起，主機服務把新增的完整行(每則最多 limit bytes,落後很多時分段接著送)以 transcript.update 推送，直到 transcript.unfollow、追蹤結束或連線關閉。stream_id 由 app 指定，同一條連線內不可重複。path 必須是這條連線定位過的。
    public struct TranscriptFollow: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        public var path: String
        public var from: Int
        /// 每則回應或推送的上限(byte,#173):落後超過時從游標分段送出，每次最多 limit bytes 的完整行，後面還有就下一次接著送;第一行就超過 limit 時只送那一行，剝除圖片後的內容截短到 limit bytes(length 照原始長度，游標照樣前進)。#173 之前的主機服務落後超過 limit 就以 too_far_behind 結束。
        public var limit: Int

        public init(requestId: String, streamId: String, path: String, from: Int, limit: Int) {
            self.requestId = requestId
            self.streamId = streamId
            self.path = path
            self.from = from
            self.limit = limit
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case path
            case from
            case limit
        }
    }
}

extension HostServiceProtocol {
    /// 追蹤開始，帶目前的大小與 from 之後已有的完整行;ended 有值時主機服務沒有開始追蹤。
    public struct TranscriptFollowResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        public var size: Int
        /// records 第一行的位置(byte)。
        public var start: Int
        public var records: [TranscriptRecord]
        /// 到 size 為止最後一則回覆的 context 用量(raychiutw/purrdr.host#143,0.56.0 起);只往回看檔尾有限的範圍，找不到、不是主對話紀錄(如 subagent)或 Agent 不支援時沒有這欄。
        public var context: TranscriptContext?
        public var ended: TranscriptStreamEnd?

        public init(requestId: String, streamId: String, size: Int, start: Int, records: [TranscriptRecord], context: TranscriptContext? = nil, ended: TranscriptStreamEnd? = nil) {
            self.requestId = requestId
            self.streamId = streamId
            self.size = size
            self.start = start
            self.records = records
            self.context = context
            self.ended = ended
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case size
            case start
            case records
            case context
            case ended
        }
    }
}

extension HostServiceProtocol {
    /// 追蹤中的對話紀錄有了新的完整行，或追蹤結束(ended)。主機服務主動推送，沒有 request_id。app 跟不上、這條串流待送達 1,000 則或 8 MiB 時，主機服務暫停讀檔，之後從游標接著推送，內容不缺(0.56.0 起,raychiutw/purrdr.host#125)。
    public struct TranscriptUpdate: Codable, Sendable, Equatable {
        public var streamId: String
        public var size: Int
        /// records 第一行的位置(byte)。
        public var start: Int
        public var records: [TranscriptRecord]
        /// records 裡最後一則回覆的 context 用量(raychiutw/purrdr.host#143,0.56.0 起);records 沒有帶 token 數的回覆時沒有這欄。
        public var context: TranscriptContext?
        public var ended: TranscriptStreamEnd?

        public init(streamId: String, size: Int, start: Int, records: [TranscriptRecord], context: TranscriptContext? = nil, ended: TranscriptStreamEnd? = nil) {
            self.streamId = streamId
            self.size = size
            self.start = start
            self.records = records
            self.context = context
            self.ended = ended
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case size
            case start
            case records
            case context
            case ended
        }
    }
}

extension HostServiceProtocol {
    /// 一則回覆後的 context 用量(raychiutw/purrdr.host#143,ADR-0023),由主機服務從對話紀錄算出，不依賴 status line。Claude:主對話(非 sidechain、非 <synthetic>、非 API 錯誤)assistant 行的 input + cache 寫入 + cache 讀取 + output;Codex:token_count 的 last_token_usage.total_tokens,上限是同一筆的 model_context_window;Antigravity:PLANNER_RESPONSE 的 input_tokens + cache_read_tokens + output_tokens。Claude 與 Antigravity 的上限查主機服務內嵌的模型目錄(protocol/model-catalog.json)。
    public struct TranscriptContext: Codable, Sendable, Equatable {
        /// 已用 token 數。
        public var tokens: Int
        /// context 上限(token 數);查不到，或同一模型有 200k 與 1M 兩種而 token 數分不出來時沒有這欄(不猜)。
        public var limit: Int?

        public init(tokens: Int, limit: Int? = nil) {
            self.tokens = tokens
            self.limit = limit
        }

        private enum CodingKeys: String, CodingKey {
            case tokens
            case limit
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務停止追蹤的原因:shrank 檔案變小(換新)、replaced 檔案被換成同長或更長的新檔(游標前的內容變了)、absent 檔案不見了、unreadable 讀不到。too_far_behind 只有 #173 之前的主機服務會送(落後超過 limit;現在改為分段送出),app 仍要能接受。
    public enum TranscriptStreamEnd: String, Codable, Sendable, CaseIterable {
        case shrank
        case replaced
        case tooFarBehind = "too_far_behind"
        case absent
        case unreadable
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = TranscriptStreamEnd(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 停止追蹤(對話關閉)。
    public struct TranscriptUnfollow: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已停止追蹤;之後不再推送這個 stream_id。
    public struct TranscriptUnfollowResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 列表預覽(raychiutw/purrdr.host#17):一次讀多個對話紀錄的檔尾。path 必須是這條連線定位過的，任一個不是就整個請求回 transcript_not_allowed。
    public struct TranscriptPreviews: Codable, Sendable, Equatable {
        public var requestId: String
        public var entries: [TranscriptPreviewEntry]

        public init(requestId: String, entries: [TranscriptPreviewEntry]) {
            self.requestId = requestId
            self.entries = entries
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case entries
        }
    }
}

extension HostServiceProtocol {
    /// 一個要讀預覽的對話紀錄。known_version 是上次這個主機服務回的 version(app 原樣帶回，不解讀)。
    public struct TranscriptPreviewEntry: Codable, Sendable, Equatable {
        public var key: String
        /// herdr 的對話紀錄路徑。給 conversation 時省略。
        public var path: String?
        /// agents.list 給的不透明對話參照(raychiutw/purrdr.host#446),只用於 conversation.previews;path 與 conversation 恰好給一個。
        public var conversation: String?
        public var knownVersion: String?

        public init(key: String, path: String? = nil, conversation: String? = nil, knownVersion: String? = nil) {
            self.key = key
            self.path = path
            self.conversation = conversation
            self.knownVersion = knownVersion
        }

        private enum CodingKeys: String, CodingKey {
            case key
            case path
            case conversation
            case knownVersion = "known_version"
        }
    }
}

extension HostServiceProtocol {
    /// 每個讀得到的對話紀錄一項(讀不到的不在結果裡，同 SSH 的預覽腳本)。
    public struct TranscriptPreviewsResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var previews: [TranscriptPreview]

        public init(requestId: String, previews: [TranscriptPreview]) {
            self.requestId = requestId
            self.previews = previews
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case previews
        }
    }
}

extension HostServiceProtocol {
    /// 一個對話紀錄的預覽。records 同其他對話紀錄讀取，每行是原始長度與剝除圖片後的內容:whole 是最後 48000 bytes(第一行可能被切在中間，長度從切點算起)、appended 是 known_version 之後附加的部分、unchanged 沒有內容。
    public struct TranscriptPreview: Codable, Sendable, Equatable {
        public var key: String
        public var change: TranscriptPreviewChange
        public var version: String
        public var records: [TranscriptRecord]

        public init(key: String, change: TranscriptPreviewChange, version: String, records: [TranscriptRecord]) {
            self.key = key
            self.change = change
            self.version = version
            self.records = records
        }

        private enum CodingKeys: String, CodingKey {
            case key
            case change
            case version
            case records
        }
    }
}

extension HostServiceProtocol {
    /// 這次讀到的範圍:unchanged 與 known_version 相同、appended 只有附加的部分、whole 整段檔尾。
    public enum TranscriptPreviewChange: String, Codable, Sendable, CaseIterable {
        case unchanged
        case appended
        case whole
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = TranscriptPreviewChange(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 找呼叫 call_id 啟動的 subagent 對話紀錄(raychiutw/purrdr.host#17):在 path 的 session 資料夾的 subagents/ 下找 toolUseId 完全等於 call_id 的 agent-*.meta.json。path 必須是這條連線可讀的對話紀錄。沒有 meta 回 transcript_absent,不只一個回 transcript_ambiguous。
    public struct TranscriptSubagent: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var callId: String

        public init(requestId: String, path: String, callId: String) {
            self.requestId = requestId
            self.path = path
            self.callId = callId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case callId = "call_id"
        }
    }
}

extension HostServiceProtocol {
    /// subagent 對話紀錄的路徑。session 資料夾 subagents/ 底下的 .jsonl 都可以讀視窗與追蹤。
    public struct TranscriptSubagentResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String

        public init(requestId: String, path: String) {
            self.requestId = requestId
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 讀 workflow 進度(raychiutw/purrdr.host#17):path 的 session 資料夾的 workflows/<run_id>.json(結束才寫)優先，否則 subagents/workflows/<run_id>/journal.jsonl。兩個都沒有回 transcript_absent。
    public struct TranscriptWorkflow: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var runId: String
        /// 上次回的 checksum;相同時不回內容。
        public var knownChecksum: String?

        public init(requestId: String, path: String, runId: String, knownChecksum: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.runId = runId
            self.knownChecksum = knownChecksum
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case runId = "run_id"
            case knownChecksum = "known_checksum"
        }
    }
}

extension HostServiceProtocol {
    /// kind 是讀到哪個檔(run 或 journal);content 是檔案原樣內容，checksum 等於 known_checksum 時省略。
    public struct TranscriptWorkflowResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var kind: TranscriptWorkflowKind
        public var checksum: String
        public var content: String?

        public init(requestId: String, kind: TranscriptWorkflowKind, checksum: String, content: String? = nil) {
            self.requestId = requestId
            self.kind = kind
            self.checksum = checksum
            self.content = content
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case kind
            case checksum
            case content
        }
    }
}

extension HostServiceProtocol {
    /// run:workflows/<run_id>.json;journal:subagents/workflows/<run_id>/journal.jsonl。
    public enum TranscriptWorkflowKind: String, Codable, Sendable, CaseIterable {
        case run
        case journal
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = TranscriptWorkflowKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 讀 workflow 進度並由主機解析(0.56.0 起,raychiutw/purrdr.host#162;welcome.features 有 workflow_parsed 才能用)。檔案來源與 transcript.workflow 相同(workflows/<run_id>.json 優先，否則 subagents/workflows/<run_id>/journal.jsonl),兩個都沒有回 transcript_absent。解析規則與 app 的 WorkflowRun.parse 相同,共用案例 protocol/workflow-cases.json。
    public struct TranscriptWorkflowRun: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var runId: String
        /// 上次回的 checksum;相同時 run 與 content 都不回(檔案沒變不重送)。
        public var knownChecksum: String?

        public init(requestId: String, path: String, runId: String, knownChecksum: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.runId = runId
            self.knownChecksum = knownChecksum
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case runId = "run_id"
            case knownChecksum = "known_checksum"
        }
    }
}

extension HostServiceProtocol {
    /// kind 是讀到哪個檔;checksum 是檔案內容的 checksum(與 transcript.workflow.result 相同算法)。解析得出來時帶 run;認不得(run 檔不是完整的 JSON 物件，或 journal 有內容卻沒有任何認得的行)時不猜，改帶 content(檔案原樣文字)讓 app 顯示原文;checksum 等於 known_checksum 時兩者都省略。
    public struct TranscriptWorkflowRunResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var kind: TranscriptWorkflowKind
        public var checksum: String
        public var run: WorkflowRun?
        public var content: String?
        /// 能不能以 agent.stop 的 workflow 只停這一個:它還在跑,而且名稱分得出來。每次都帶,不受 known_checksum 影響;沒有就是不能。
        public var canStop: Bool?

        public init(requestId: String, kind: TranscriptWorkflowKind, checksum: String, run: WorkflowRun? = nil, content: String? = nil, canStop: Bool? = nil) {
            self.requestId = requestId
            self.kind = kind
            self.checksum = checksum
            self.run = run
            self.content = content
            self.canStop = canStop
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case kind
            case checksum
            case run
            case content
            case canStop = "can_stop"
        }
    }
}

extension HostServiceProtocol {
    /// workflow 的進度(結束時寫的 run 檔，或執行中持續附加的 journal)。
    public struct WorkflowRun: Codable, Sendable, Equatable {
        public var name: String?
        public var summary: String?
        /// run 檔狀態 running／pending／queued／started／沒有都算執行中;journal 一律執行中。
        public var isRunning: Bool
        public var phases: [WorkflowPhase]
        public var logs: [String]
        public var durationMs: Int?
        public var agentCount: Int?
        public var totalTokens: Int?
        /// 執行中而且知道時才有:現在是第幾個階段,從 1 起。
        public var currentPhase: Int?
        /// 啟動時宣告的階段總數;不知道時沒有。phases 執行中只有已經開始的,不能拿來數。
        public var phaseCount: Int?

        public init(name: String? = nil, summary: String? = nil, isRunning: Bool, phases: [WorkflowPhase], logs: [String], durationMs: Int? = nil, agentCount: Int? = nil, totalTokens: Int? = nil, currentPhase: Int? = nil, phaseCount: Int? = nil) {
            self.name = name
            self.summary = summary
            self.isRunning = isRunning
            self.phases = phases
            self.logs = logs
            self.durationMs = durationMs
            self.agentCount = agentCount
            self.totalTokens = totalTokens
            self.currentPhase = currentPhase
            self.phaseCount = phaseCount
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case summary
            case isRunning = "is_running"
            case phases
            case logs
            case durationMs = "duration_ms"
            case agentCount = "agent_count"
            case totalTokens = "total_tokens"
            case currentPhase = "current_phase"
            case phaseCount = "phase_count"
        }
    }
}

extension HostServiceProtocol {
    public struct WorkflowPhase: Codable, Sendable, Equatable {
        public var title: String
        public var detail: String?
        public var agents: [WorkflowAgent]

        public init(title: String, detail: String? = nil, agents: [WorkflowAgent]) {
            self.title = title
            self.detail = detail
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case title
            case detail
            case agents
        }
    }
}

extension HostServiceProtocol {
    public struct WorkflowAgent: Codable, Sendable, Equatable {
        public var agentId: String?
        public var label: String
        public var model: String?
        public var state: WorkflowAgentState
        public var durationMs: Int?
        public var tokens: Int?
        public var toolCalls: Int?
        /// 目前在做什麼(最後用的工具名稱與摘要)。
        public var activity: String?
        public var resultPreview: String?
        public var error: String?

        public init(agentId: String? = nil, label: String, model: String? = nil, state: WorkflowAgentState, durationMs: Int? = nil, tokens: Int? = nil, toolCalls: Int? = nil, activity: String? = nil, resultPreview: String? = nil, error: String? = nil) {
            self.agentId = agentId
            self.label = label
            self.model = model
            self.state = state
            self.durationMs = durationMs
            self.tokens = tokens
            self.toolCalls = toolCalls
            self.activity = activity
            self.resultPreview = resultPreview
            self.error = error
        }

        private enum CodingKeys: String, CodingKey {
            case agentId = "agent_id"
            case label
            case model
            case state
            case durationMs = "duration_ms"
            case tokens
            case toolCalls = "tool_calls"
            case activity
            case resultPreview = "result_preview"
            case error
        }
    }
}

extension HostServiceProtocol {
    /// done／completed／cached 是 completed,error／failed／killed 是 failed,其他都是 running。
    public enum WorkflowAgentState: String, Codable, Sendable, CaseIterable {
        case running
        case completed
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = WorkflowAgentState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 父對話紀錄中含 call_id 或 agent_id 的行(委派是否結束，raychiutw/purrdr.host#17)。path 必須是這條連線可讀的對話紀錄。
    public struct TranscriptDelegation: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var callId: String
        public var agentId: String?
        /// 上次回的 checksum;相同時不回內容。
        public var knownChecksum: String?

        public init(requestId: String, path: String, callId: String, agentId: String? = nil, knownChecksum: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.callId = callId
            self.agentId = agentId
            self.knownChecksum = knownChecksum
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case callId = "call_id"
            case agentId = "agent_id"
            case knownChecksum = "known_checksum"
        }
    }
}

extension HostServiceProtocol {
    /// 這些行(剝除圖片後)的 checksum 與行;checksum 等於 known_checksum 時省略 records。
    public struct TranscriptDelegationResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var checksum: String
        public var records: [TranscriptRecord]?

        public init(requestId: String, checksum: String, records: [TranscriptRecord]? = nil) {
            self.requestId = requestId
            self.checksum = checksum
            self.records = records
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case checksum
            case records
        }
    }
}

extension HostServiceProtocol {
    /// 開啟一段已解析的對話(0.56.0 起,raychiutw/purrdr.host#158、ADR-0024;welcome.features 有 conversation_channel 才能用):主機服務直接讀對話紀錄、解析後回傳最近 limit 則訊息的快照(含 metadata、進度與游標),並開始追蹤,之後以 conversation.update 推送增量,直到 conversation.close、追蹤結束或連線關閉。path 必須是這條連線可讀的(定位過的對話紀錄,或其 subagents/ 底下的 .jsonl,同 transcript.window)。stream_id 由 app 指定,同一條連線內不可重複(與 transcript.follow 共用)。
    public struct ConversationOpen: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        /// herdr 的對話紀錄路徑。給 conversation 時省略。
        public var path: String?
        /// agents.list 給的不透明對話參照(raychiutw/purrdr.host#446),只用於 herdr 以外的來源。path 與 conversation 恰好給一個,否則回 invalid_message。不是這條連線目前看得到的對話回 transcript_not_allowed;來源現在不能用回 agent_source_unavailable。
        public var conversation: String?
        /// 快照最多幾則訊息(以整行為單位,同一行解出的訊息不拆開,所以可能多幾則);超過 1000 時夾到 1000。
        public var limit: Int
        /// 往前讀對話紀錄的 byte 上限,沒給時 4 MiB,最大 8 MiB(超過時夾到 8 MiB);大檔不整份讀進記憶體,上限內湊不滿 limit 時回較少的訊息(older_cursor 仍可往前翻)。單行超過上限時那一行不成為訊息、直接略過,older_cursor 一定比傳入的游標更前面。
        public var maxBytes: Int?
        /// 上次收到的 page.cursor(原樣帶回,不解讀)。游標仍有效時只回游標之後的增量(page.reset 為 false);紀錄被換掉、改名、fork 成另一份(游標綁定路徑與檔案內容)、游標對不上,或游標落後超過快照上限(max_bytes,最大 8 MiB)時重送有上限的快照(page.reset 為 true),不回錯誤。
        public var cursor: String?
        /// 要不要一併接上 Agent 的即時層(0.58.0 起,raychiutw/purrdr.host#206;welcome.features 有 codex_live 才能用,沒帶等於 false)。為 true 時主機服務另以 conversation.live 推送這段對話的即時狀態與正在生成的回覆(見 ConversationLive);目前只有 Codex 有即時層,其他 Agent 回一則 state 為 unavailable、reason 為 unsupported_agent 的 conversation.live。對話紀錄仍是正本,conversation.update 照常推送。
        public var live: Bool?

        public init(requestId: String, streamId: String, path: String? = nil, conversation: String? = nil, limit: Int, maxBytes: Int? = nil, cursor: String? = nil, live: Bool? = nil) {
            self.requestId = requestId
            self.streamId = streamId
            self.path = path
            self.conversation = conversation
            self.limit = limit
            self.maxBytes = maxBytes
            self.cursor = cursor
            self.live = live
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case path
            case conversation
            case limit
            case maxBytes = "max_bytes"
            case cursor
            case live
        }
    }
}

extension HostServiceProtocol {
    /// 開啟結果。ended 有值時主機服務沒有開始追蹤(此時 page 是讀到的內容)。
    public struct ConversationOpenResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        public var page: ConversationPage
        public var ended: TranscriptStreamEnd?

        public init(requestId: String, streamId: String, page: ConversationPage, ended: TranscriptStreamEnd? = nil) {
            self.requestId = requestId
            self.streamId = streamId
            self.page = page
            self.ended = ended
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case page
            case ended
        }
    }
}

extension HostServiceProtocol {
    /// 一批已解析的訊息與當下的狀態。reset 為 true 時 messages 取代裝置手上這段對話的全部內容(快照;Claude 的快照只含目前分支,rewind 留在檔案裡的舊分支不送);為 false 時依 id 加入或取代(增量,同 id 的訊息以這一版為準)。messages 每項是訊息的 JSON 文字,格式同 protocol/claude-transcript-cases.json 的 messageFormat(工具輸出只留摘錄、已知機密樣式換成 [REDACTED];被截斷的 toolResult 片段多帶 truncated: true 與 source,用 conversation.tool_output 分頁讀全文,0.58.0 起;委派工具的 toolResult 片段多帶 delegation,welcome.features 有 delegation_info 時)。metadata、progress 只在有值時出現;增量只在內容變了才帶(整份最新值),沒有就是沒變。Agent 沒有的欄位就缺席,不猜值。
    public struct ConversationPage: Codable, Sendable, Equatable {
        public var reset: Bool
        public var messages: [String]
        /// 目前追蹤到的位置(主機服務產生,原樣帶回,不解讀);open、update 與 reset 為 true 的頁都有。同一版主機服務重啟後仍有效;換了版本就失效,重送快照。
        public var cursor: String?
        /// 往前翻用的游標,交給 conversation.older。快照與 older 的回應才會帶;沒有表示已到對話最前面。增量不帶。
        public var olderCursor: String?
        public var metadata: ConversationMetadata?
        public var progress: ConversationProgress?
        /// Agent 建議的下一句提示詞(welcome.features 有 conversation_suggestion 的主機才會帶)。有 text 是換成這一句,物件裡沒有 text 是拿掉,整個欄位缺席是沒變。只有建議變動時也會推送沒有訊息的頁。conversation.older 的結果不帶。
        public var suggestion: ConversationSuggestion?

        public init(reset: Bool, messages: [String], cursor: String? = nil, olderCursor: String? = nil, metadata: ConversationMetadata? = nil, progress: ConversationProgress? = nil, suggestion: ConversationSuggestion? = nil) {
            self.reset = reset
            self.messages = messages
            self.cursor = cursor
            self.olderCursor = olderCursor
            self.metadata = metadata
            self.progress = progress
            self.suggestion = suggestion
        }

        private enum CodingKeys: String, CodingKey {
            case reset
            case messages
            case cursor
            case olderCursor = "older_cursor"
            case metadata
            case progress
            case suggestion
        }
    }
}

extension HostServiceProtocol {
    /// 建議提示詞目前的值。text 缺席表示沒有建議。機密遮蔽與訊息相同。
    public struct ConversationSuggestion: Codable, Sendable, Equatable {
        public var text: String?

        public init(text: String? = nil) {
            self.text = text
        }

        private enum CodingKeys: String, CodingKey {
            case text
        }
    }
}

extension HostServiceProtocol {
    /// 對話目前的設定(最新值,由對話紀錄讀出)。model:Claude 取非 sidechain、非 <synthetic>、非 API 錯誤的 assistant 行與 /model 的輸出,Codex 取 turn_context,Pi/OMP 取 model_change 與 assistant,Antigravity 取 PLANNER_RESPONSE,Grok 取 _meta.modelId;effort:Claude 的行與 /effort 的輸出、Codex 的 turn_context、Pi/OMP 的 thinking_level_change;approval_policy 只有 Codex(turn_context.approval_policy)。
    public struct ConversationMetadata: Codable, Sendable, Equatable {
        public var model: String?
        public var effort: String?
        public var approvalPolicy: String?

        public init(model: String? = nil, effort: String? = nil, approvalPolicy: String? = nil) {
            self.model = model
            self.effort = effort
            self.approvalPolicy = approvalPolicy
        }

        private enum CodingKeys: String, CodingKey {
            case model
            case effort
            case approvalPolicy = "approval_policy"
        }
    }
}

extension HostServiceProtocol {
    /// 對話的進度(最新值)。context 採主機服務口徑(ADR-0023,同 transcript.update.context,另加 Pi/OMP:contextSnapshot.promptTokens,沒有就 input + cacheRead + cacheWrite,中斷或出錯的輪次不算);Grok 沒有。todos 是最新一份整份清單(Claude 的 TodoWrite 或 Task 工具、Codex 的 update_plan);Task 工具只記改了什麼,主機沒讀到全部時不帶,herdr 對話的列表預覽接著上次讀,一律不帶。
    public struct ConversationProgress: Codable, Sendable, Equatable {
        public var context: TranscriptContext?
        public var todos: [ConversationTodo]?
        /// 主機看得出這段對話有沒有列待辦(目前只有直接呼叫工具的 Codex):true 而沒有 todos 就是還沒列過,主機從頭讀過才會這樣說。false 是列過但主機說不準現在的內容,之前的清單不算數。沒有這欄又沒有 todos 時,不知道有沒有。
        public var todosKnown: Bool?
        /// Claude 的目前權限模式(對話紀錄最後一筆 permission-mode 行或使用者行的 permissionMode;default、manual 也算 normal,bypass 算 bypassPermissions;認不得的值略過)。
        public var permissionMode: String?
        /// 這段對話讀過的範圍內曾出現的權限模式(依首次出現的順序);app 看過 bypassPermissions 或 auto 才把它加進 Shift+Tab 輪替。範圍是這次讀的快照加上之前最多 4 MiB,與之後追蹤到的全部。
        public var observedPermissionModes: [String]?

        public init(context: TranscriptContext? = nil, todos: [ConversationTodo]? = nil, todosKnown: Bool? = nil, permissionMode: String? = nil, observedPermissionModes: [String]? = nil) {
            self.context = context
            self.todos = todos
            self.todosKnown = todosKnown
            self.permissionMode = permissionMode
            self.observedPermissionModes = observedPermissionModes
        }

        private enum CodingKeys: String, CodingKey {
            case context
            case todos
            case todosKnown = "todos_known"
            case permissionMode = "permission_mode"
            case observedPermissionModes = "observed_permission_modes"
        }
    }
}

extension HostServiceProtocol {
    public struct ConversationTodo: Codable, Sendable, Equatable {
        public var text: String
        public var status: String

        public init(text: String, status: String) {
            self.text = text
            self.status = status
        }

        private enum CodingKeys: String, CodingKey {
            case text
            case status
        }
    }
}

extension HostServiceProtocol {
    /// 追蹤中的對話有了新內容,或追蹤結束(ended)。主機服務主動推送,沒有 request_id。page.reset 為 true 表示游標失效(紀錄被換成新的檔案或變小),或 Claude 的目前分支換了(使用者 rewind、編輯 prompt 或重新生成回覆,新行接回較早的訊息;0.58.0 起),這一頁是重送的快照,app 以它取代手上的整段對話。app 跟不上時主機服務暫停讀檔,之後從游標接著推送,內容不缺。
    public struct ConversationUpdate: Codable, Sendable, Equatable {
        public var streamId: String
        public var page: ConversationPage
        public var ended: TranscriptStreamEnd?

        public init(streamId: String, page: ConversationPage, ended: TranscriptStreamEnd? = nil) {
            self.streamId = streamId
            self.page = page
            self.ended = ended
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case page
            case ended
        }
    }
}

extension HostServiceProtocol {
    /// 對話的即時層(0.58.0 起,raychiutw/purrdr.host#206、purrdr.ios 的 A6 ADR;只推給以 live: true 開啟的對話,welcome.features 有 codex_live)。主機服務連到 Codex TUI 所用的共用 app-server daemon(`$CODEX_HOME/app-server-control/app-server-control.sock`),先以 thread/loaded/list 確認這段對話(rollout 第一行 session_meta 的 id)已由 daemon 載入,才以 thread/resume 加入;絕不自己啟動 codex app-server,也不讓 daemon 載入它沒在跑的 thread。即時層只是對話紀錄之上的一層:正在生成的回覆以 draft 推送,寫完的訊息仍以 conversation.update 從對話紀錄送來。每則只帶一件事:狀態改變(state、reason、codex_version)、一則回覆草稿(draft),或一輪結束(turn_completed)。state 為 unavailable 時 app 丟掉手上這段對話的所有草稿,以對話紀錄為準;主機服務會定期重試,接上後再送 state 為 live。
    public struct ConversationLive: Codable, Sendable, Equatable {
        public var streamId: String
        public var state: ConversationLiveState
        public var reason: ConversationLiveReason?
        /// daemon 回報的 Codex 版本(取自 initialize 回應的 userAgent);state 為 live 或 reason 為 codex_too_old 時才帶。
        public var codexVersion: String?
        public var draft: ConversationLiveDraft?
        /// 這一輪(turn id)結束了;app 丟掉這一輪的所有草稿,之後以對話紀錄為準。
        public var turnCompleted: String?

        public init(streamId: String, state: ConversationLiveState, reason: ConversationLiveReason? = nil, codexVersion: String? = nil, draft: ConversationLiveDraft? = nil, turnCompleted: String? = nil) {
            self.streamId = streamId
            self.state = state
            self.reason = reason
            self.codexVersion = codexVersion
            self.draft = draft
            self.turnCompleted = turnCompleted
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case state
            case reason
            case codexVersion = "codex_version"
            case draft
            case turnCompleted = "turn_completed"
        }
    }
}

extension HostServiceProtocol {
    /// 即時層的狀態:live 已接上 daemon 並訂閱這段對話;unavailable 沒有即時層(原因見 reason),對話照常從對話紀錄讀。
    public enum ConversationLiveState: String, Codable, Sendable, CaseIterable {
        case live
        case unavailable
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ConversationLiveState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 沒有即時層的原因(state 為 unavailable 時才帶)。daemon_not_found:找不到共用 daemon 的 control socket(daemon 沒在跑,或 Codex 太舊還沒有 daemon);codex_too_old:daemon 的版本低於 0.157.0;thread_not_in_daemon:daemon 在跑,但這段對話不在 daemon 裡(Codex TUI 以 --no-daemon 啟動,或已經結束);disconnected:原本接上的即時層斷了(daemon 重啟或結束);unsupported_agent:這個 Agent 沒有即時層;unsupported_platform:這個平台還不支援;failed:其他錯誤(讀不到對話的 thread id、daemon 回錯誤)。app 依原因顯示提示,例如「更新 Codex 可取得即時回覆」;認不得的值當成 failed。
    public enum ConversationLiveReason: String, Codable, Sendable, CaseIterable {
        case daemonNotFound = "daemon_not_found"
        case codexTooOld = "codex_too_old"
        case threadNotInDaemon = "thread_not_in_daemon"
        case disconnected
        case unsupportedAgent = "unsupported_agent"
        case unsupportedPlatform = "unsupported_platform"
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ConversationLiveReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一則正在生成的 Agent 回覆。text 是到目前為止的全文(已遮蔽機密,同 messages 的 [REDACTED] 規則),app 以 item_id 取代手上的同一則草稿,不是附加。completed 為 true 表示這則回覆寫完了(text 是完整內容),之後對話紀錄會出現同一則訊息;app 在 turn_completed、state 為 unavailable,或對話紀錄送來新訊息時丟掉寫完的草稿。只送主機服務從頭看到的回覆:即時層接上時已經寫到一半的回覆不送,等它寫完後從對話紀錄出現。
    public struct ConversationLiveDraft: Codable, Sendable, Equatable {
        public var turnId: String
        public var itemId: String
        public var text: String
        public var completed: Bool

        public init(turnId: String, itemId: String, text: String, completed: Bool) {
            self.turnId = turnId
            self.itemId = itemId
            self.text = text
            self.completed = completed
        }

        private enum CodingKeys: String, CodingKey {
            case turnId = "turn_id"
            case itemId = "item_id"
            case text
            case completed
        }
    }
}

extension HostServiceProtocol {
    /// 往前翻一頁(0.56.0 起,raychiutw/purrdr.host#158;welcome.features 有 conversation_channel 才能用)。cursor 是之前回應的 page.older_cursor;對不上(紀錄被換掉)時回 reset 為 true 的最新快照,不回錯誤。
    public struct ConversationOlder: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 的對話紀錄路徑。給 conversation 時省略。
        public var path: String?
        /// agents.list 給的不透明對話參照(raychiutw/purrdr.host#446),只用於 herdr 以外的來源。path 與 conversation 恰好給一個,否則回 invalid_message。不是這條連線目前看得到的對話回 transcript_not_allowed;來源現在不能用回 agent_source_unavailable。
        public var conversation: String?
        public var cursor: String
        /// 同 conversation.open(超過 1000 夾到 1000)。
        public var limit: Int
        /// 同 conversation.open(最大 8 MiB)。
        public var maxBytes: Int?

        public init(requestId: String, path: String? = nil, conversation: String? = nil, cursor: String, limit: Int, maxBytes: Int? = nil) {
            self.requestId = requestId
            self.path = path
            self.conversation = conversation
            self.cursor = cursor
            self.limit = limit
            self.maxBytes = maxBytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case conversation
            case cursor
            case limit
            case maxBytes = "max_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// 更早的一頁。reset 為 false:messages 是 cursor 之前的訊息(older_cursor 沒有表示到頂),metadata、progress 不帶;reset 為 true:同 conversation.open 的快照(帶 cursor)。
    public struct ConversationOlderResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var page: ConversationPage

        public init(requestId: String, page: ConversationPage) {
            self.requestId = requestId
            self.page = page
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case page
        }
    }
}

extension HostServiceProtocol {
    /// 停止追蹤(對話關閉)。不認得的 stream_id 也回成功。
    public struct ConversationClose: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已停止追蹤;之後不再推送這個 stream_id。
    public struct ConversationCloseResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 列表預覽(0.56.0 起,raychiutw/purrdr.host#158;welcome.features 有 conversation_channel 才能用):一次讀多個對話的最新狀態。path 必須是這條連線可讀的,任一個不是就整個請求回 transcript_not_allowed。entries 也可以改給 conversation(其他 Agent 來源),但一個請求只能全是 path 或全是 conversation,混用回 invalid_message;不認得、過期或來源不能用的 conversation 不在結果裡,不影響其他項。
    public struct ConversationPreviews: Codable, Sendable, Equatable {
        public var requestId: String
        public var entries: [TranscriptPreviewEntry]

        public init(requestId: String, entries: [TranscriptPreviewEntry]) {
            self.requestId = requestId
            self.entries = entries
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case entries
        }
    }
}

extension HostServiceProtocol {
    /// 每個讀得到的對話一項(讀不到的不在結果裡)。
    public struct ConversationPreviewsResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var previews: [ConversationPreview]

        public init(requestId: String, previews: [ConversationPreview]) {
            self.requestId = requestId
            self.previews = previews
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case previews
        }
    }
}

extension HostServiceProtocol {
    /// 一個對話的預覽。change 同 transcript.previews:unchanged 沒有 text 與 progress;appended 只依附加的部分算,沒找到的欄位就缺席,app 沿用上次的;whole 依檔尾算。text:最後一則非 sidechain、非 system 訊息的文字(使用者訊息含 ! 指令與去掉圖片註記),去掉 **、__、反引號、行首的 # 與清單記號,空白壓成一格,最多 200 字(超過加 …)。date 與 is_from_user 是那則訊息的。
    public struct ConversationPreview: Codable, Sendable, Equatable {
        public var key: String
        public var change: TranscriptPreviewChange
        public var version: String
        public var text: String?
        /// UTC、精確到毫秒的 RFC 3339。
        public var date: String?
        public var isFromUser: Bool?
        /// text 看起來含有密碼、金鑰等機密(raychiutw/purrdr.host#519):與推播「帶內容」同一個判斷,為 true 時推播不帶內容,app 自己發的通知也不要顯示 text。有 text 才給;舊版主機沒有這個欄位,不代表沒有機密。
        public var mayContainSecret: Bool?
        public var progress: ConversationProgress?

        public init(key: String, change: TranscriptPreviewChange, version: String, text: String? = nil, date: String? = nil, isFromUser: Bool? = nil, mayContainSecret: Bool? = nil, progress: ConversationProgress? = nil) {
            self.key = key
            self.change = change
            self.version = version
            self.text = text
            self.date = date
            self.isFromUser = isFromUser
            self.mayContainSecret = mayContainSecret
            self.progress = progress
        }

        private enum CodingKeys: String, CodingKey {
            case key
            case change
            case version
            case text
            case date
            case isFromUser = "is_from_user"
            case mayContainSecret = "may_contain_secret"
            case progress
        }
    }
}

extension HostServiceProtocol {
    /// subagent 的對話與狀態(0.56.0 起,raychiutw/purrdr.host#158;welcome.features 有 conversation_channel 才能用)。path 是父對話紀錄(必須是這條連線可讀的)。回 subagent 對話紀錄的路徑(之後用 conversation.open 開,與一般對話同一組通道)與父紀錄中提到這個委派的訊息(app 用它判斷 subagent 是否結束)。
    public struct ConversationSubagent: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var callId: String
        /// 沒給時同 call_id。
        public var agentId: String?
        /// 上次回的 checksum;相同時省略 messages。
        public var knownChecksum: String?

        public init(requestId: String, path: String, callId: String, agentId: String? = nil, knownChecksum: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.callId = callId
            self.agentId = agentId
            self.knownChecksum = knownChecksum
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case callId = "call_id"
            case agentId = "agent_id"
            case knownChecksum = "known_checksum"
        }
    }
}

extension HostServiceProtocol {
    /// subagent 對話紀錄還沒有時(尚未寫出 meta)沒有 subagent_path,委派訊息照回。
    public struct ConversationSubagentResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var subagentPath: String?
        /// 父紀錄中含 call_id 或 agent_id 的行(剝除圖片後)的 checksum。
        public var checksum: String
        /// 那些行解出的訊息(JSON 文字,同 ConversationPage.messages);checksum 等於 known_checksum 時省略。
        public var messages: [String]?

        public init(requestId: String, subagentPath: String? = nil, checksum: String, messages: [String]? = nil) {
            self.requestId = requestId
            self.subagentPath = subagentPath
            self.checksum = checksum
            self.messages = messages
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case subagentPath = "subagent_path"
            case checksum
            case messages
        }
    }
}

extension HostServiceProtocol {
    /// 離開期間摘要(0.56.0 起,raychiutw/purrdr.host#158;welcome.features 有 conversation_channel 才能用):讀對話最後一小段(400 行、256 KiB),算 since 之後(含 until 以前)Agent 回覆了幾輪。一輪是從一則使用者訊息(或 since 之後第一則訊息)到下一則使用者文字訊息之前、Agent 至少回過一次文字的一段;工作時間是每一輪第一則到最後一則有時間的訊息之差,相加後四捨五入成分鐘。
    public struct ConversationAway: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        /// 上次離開的時間(RFC 3339)。
        public var since: String
        /// 這次回來的時間(RFC 3339);沒給就不設上限。
        public var until: String?

        public init(requestId: String, path: String, since: String, until: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.since = since
            self.until = until
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case since
            case until
        }
    }
}

extension HostServiceProtocol {
    /// 離開期間的輪數與工作分鐘。沒有任何一輪(或讀不到時間)時 turns 是 0。
    public struct ConversationAwayResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var turns: Int
        public var workMinutes: Int

        public init(requestId: String, turns: Int, workMinutes: Int) {
            self.requestId = requestId
            self.turns = turns
            self.workMinutes = workMinutes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case turns
            case workMinutes = "work_minutes"
        }
    }
}

extension HostServiceProtocol {
    /// 讀一個 Pane 的 Agent 控制狀態(raychiutw/purrdr.host#344、purrdr.ios#1401,0.60.0 起;welcome.features 有 agent_controls 才能用):目前模型、effort、權限模式與各自的可選項。來源優先序只在主機:(1)status line 檔(Antigravity 裝了 status line 包裝時)、(2)對話紀錄 metadata(模型、effort、Codex 核准政策;Claude 的權限模式)、(3)畫面判讀(Antigravity 的畫面狀態列;Claude 的權限模式標示,只有畫面有明確標示時才蓋過對話紀錄,畫面只能推測一般模式時以對話紀錄為準)。主機自己讀這個 Pane 目前的 Agent 與 session,app 不必帶路徑。唯讀，唯讀裝置也可用。pane_id 規則同 Pane 終端機;Pane 不在 herdr 回報的 Agent 裡回 herdr_error。這項只讀取;切換由別的訊息負責。welcome.features 有 agent_source_controls 時，pane_id 也可以是其他 Agent 來源的 Pane:來源自己回報目前值與可選項時照它的(這時模型與推理強度是下一則訊息會用的值，不帶 source);終端機裡的 Agent 由主機照上面的方式讀，對話紀錄讀不到就只看畫面。這種 Pane 讀不到時回 agent_source_unavailable 或 agent_action_unsupported。
    public struct AgentControls: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String

        public init(requestId: String, paneId: String) {
            self.requestId = requestId
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// Pane 的 Agent 控制狀態。每個值各自附 state 與來源;Agent 沒有的控制是 unsupported(例如 Codex 沒有權限模式)，有但讀不出來是 unknown(主機會記一筆診斷，只記 Agent 種類、版本與哪一項，不記內容)。options 只列主機確定的選項;空陣列表示主機沒有清單，app 不要自己猜。
    public struct AgentControlsResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 的 agent 名稱(claude、codex、agy…);Pane 上沒有認得的 Agent 時沒有這欄(此時三個控制都是 unsupported)。
        public var agent: String?
        /// 對話紀錄記載的 Agent 版本(Claude Code、Codex 有);讀不到時沒有這欄。診斷與 app 的「已驗證版本」判斷用。
        public var agentVersion: String?
        public var model: AgentControlValue
        public var effort: AgentControlValue
        public var permissionMode: AgentControlValue
        /// Codex 的核准政策原文(例 on-request);只顯示。其他 Agent 沒有這欄。
        public var approvalPolicy: String?
        /// **可切換**的權限模式(依輪替順序),app 不必再過濾。Claude:預設一般、接受編輯、Plan,這段對話看過略過權限或自動、或目前就是它時才加入;主機以 Shift+Tab 輪一圈沒看到 plan 的 session,目前不是 plan 時不再列 plan(換模型或 session 後重新判斷);只能從啟動參數進入的 dontAsk 不在輪替裡,不列(目前模式是 dontAsk 時 permission_mode.value 仍回報它);Antigravity:它輪替裡的四種。沒有權限模式的 Agent 是空陣列。
        public var permissionModeOptions: [String]
        /// 目前模型可用的 effort(由低到高);沒有 effort 可選項的 Agent 是空陣列。來源見 effort_options_source。
        public var effortOptions: [String]
        /// effort_options 的來源:catalog = 主機上 Claude Code 的模型目錄確定這個模型支援的分級;default = 查不到(沒有目錄、模型不在目錄、模型未知,或 Agent 沒有目錄),給預設五級,app 不應當成確定。effort_options 為空時省略。
        public var effortOptionsSource: String?
        /// Ultracode(Claude Code 的 /effort ultracode 開關,raychiutw/purrdr.host#360;welcome.features 有 agent_controls_ultracode 才有這欄)。value 是 on 或 off。只有 Claude Code 有:其他 Agent 是 unsupported;Claude Code 讀不出來是 unknown。來源依序:閒置畫面的狀態列(認得出狀態列時,沒有 ultracode 字樣就是 off)、本 session 最後一筆 /effort ultracode 的指令輸出。舊版主機服務沒有這欄,app 當不支援。
        public var ultracode: AgentControlValue?
        /// 可以選的模型;value 原樣放進 agent.controls.switch。只有其他 Agent 來源的 Pane 會帶;空的是不能切換模型，省略是主機沒有清單，app 只顯示目前的模型。這種 Pane 不能切換的項目，effort_options 與 permission_mode_options 也是空的。
        public var modelOptions: [AgentModelOption]?

        public init(requestId: String, agent: String? = nil, agentVersion: String? = nil, model: AgentControlValue, effort: AgentControlValue, permissionMode: AgentControlValue, approvalPolicy: String? = nil, permissionModeOptions: [String], effortOptions: [String], effortOptionsSource: String? = nil, ultracode: AgentControlValue? = nil, modelOptions: [AgentModelOption]? = nil) {
            self.requestId = requestId
            self.agent = agent
            self.agentVersion = agentVersion
            self.model = model
            self.effort = effort
            self.permissionMode = permissionMode
            self.approvalPolicy = approvalPolicy
            self.permissionModeOptions = permissionModeOptions
            self.effortOptions = effortOptions
            self.effortOptionsSource = effortOptionsSource
            self.ultracode = ultracode
            self.modelOptions = modelOptions
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
            case agentVersion = "agent_version"
            case model
            case effort
            case permissionMode = "permission_mode"
            case approvalPolicy = "approval_policy"
            case permissionModeOptions = "permission_mode_options"
            case effortOptions = "effort_options"
            case effortOptionsSource = "effort_options_source"
            case ultracode
            case modelOptions = "model_options"
        }
    }
}

extension HostServiceProtocol {
    /// 由主機切換一個 Pane 的 Agent 控制(raychiutw/purrdr.host#345、purrdr.ios#1401;welcome.features 有 agent_controls_switch 才能用):主機送按鍵或 slash 指令、讀畫面確認,回報實際結果,app 不必自己送 /model、/effort、Shift+Tab 再讀畫面驗證。切換依 agent.controls 同一張 Agent 設定表:permission_mode 的 value 必須在 permission_mode_options 裡(Claude Code、Antigravity,以 Shift+Tab 輪替到目標);effort 的 value 必須在 effort_options 裡(Claude Code,經 /effort 面板,只用於這個 session);model 的 value 是模型名稱(Claude Code 面板上的名稱,例 Sonnet 5.5,不分大小寫;模型識別碼 claude-sonnet-5-5 也認得),經 /model 面板選取,只用於這個 session。不能切換的(Agent 沒有這項控制或這個值不在可選項)直接回 unsupported、一個鍵都不送;唯一的例外是 model、effort 在面板上找不到該模型或該級時(value_not_offered):已送 /model 或 /effort 開面板,看過後按 Esc 取消、不改任何設定。effort 與 model 的確認鍵用 s(只用於這個 session),不用 Enter(Enter 會存成預設);唯一例外是 effort 面板的提示列明寫 enter to use this session only(2.1.356 滑桿停在 max 時沒有 s)才按 Enter,事後仍要讀到 this session only 才算切到。Agent 在等回覆(blocked)時不送(Shift+Tab 會變成核准),回 busy;工作中時 Antigravity 的權限模式也回 busy。Claude Code 工作中可切 model、effort、ultracode(welcome.features 有 agent_controls_switch_working 才能;舊版主機仍回 busy,app 照舊停用):面板立刻打開、不中斷目前這一輪;主機先確認輸入框只有自己打的指令才按 Enter,失敗時只關認得出的面板(不盲送 Esc)。標 x-write,唯讀裝置被拒。同一個 Pane 的寫入依序處理。expected_session 同 pane.send_keys,不符回 pane_changed、什麼都沒送。welcome.features 有 agent_source_controls 時，pane_id 也可以是其他 Agent 來源的 Pane:來源自己有設定介面時由來源改,value 必須在 model_options、effort_options 或 permission_mode_options 裡;終端機裡的 Agent 與上面相同。
    public struct AgentControlsSwitch: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var control: AgentSwitchControl
        /// 目標值,格式同 agent.controls 回報的該控制(權限模式 normal／acceptEdits／plan／bypassPermissions／auto;effort 小寫;模型見上)。
        public var value: String
        /// 同 pane.send_keys 的 expected_session。
        public var expectedSession: String?

        public init(requestId: String, paneId: String, control: AgentSwitchControl, value: String, expectedSession: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.control = control
            self.value = value
            self.expectedSession = expectedSession
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case control
            case value
            case expectedSession = "expected_session"
        }
    }
}

extension HostServiceProtocol {
    /// 切換結果。outcome:switched = 已確認切到目標(主機切換後讀畫面或指令輸出看到目前值就是目標;「已經是目標」也要讀到確認才算);unsupported = 這個 Agent 不能切這一項或目標不在可選項,什麼都沒改(多半一個鍵都沒送;只有面板上找不到該模型或該級時,已送開面板的指令並以 Esc 取消);busy = Agent 現在不能切(等回覆或工作中),什麼都沒送;not_applied = 按鍵送了但沒確認生效(畫面讀不到、面板沒出現、輪替一圈沒到目標、沒有確認到結果),主機已取消面板、不留半開狀態,並記一筆診斷(只記 Agent 種類、版本與哪一項,不記內容)。controls 是切換後主機重讀的狀態,與 agent.controls.result 同一組欄位(AgentControlsState);已確認生效的那一項以畫面確認的值為準;Claude Code 的已確認切換之後的 agent.controls 也照回,直到對話紀錄或畫面出現比它新的同一欄位(工作中的切換不寫指令輸出、同一輪後續回覆的 effort 仍是舊值),換 session 或 Agent 結束即失效。模型的 value 是模型 id、display 是名稱,對不到 id 才是名稱。
    public struct AgentControlsSwitchResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var control: AgentSwitchControl
        public var requested: String
        public var outcome: AgentSwitchOutcome
        /// outcome 不是 switched 時才有。app 遇到未知的值照 outcome 處理。
        public var reason: AgentSwitchReason?
        public var controls: AgentControlsState

        public init(requestId: String, control: AgentSwitchControl, requested: String, outcome: AgentSwitchOutcome, reason: AgentSwitchReason? = nil, controls: AgentControlsState) {
            self.requestId = requestId
            self.control = control
            self.requested = requested
            self.outcome = outcome
            self.reason = reason
            self.controls = controls
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case control
            case requested
            case outcome
            case reason
            case controls
        }
    }
}

extension HostServiceProtocol {
    /// 由主機停止一個 Pane 裡 Agent 正在做的事(raychiutw/purrdr.host#429、purrdr.ios#1577;welcome.features 有 agent_stop 才能用):主機自己讀畫面判斷、送按鍵、確認結果,app 不讀畫面。target turn 停目前這一輪(主回合);主回合沒有在跑而只剩背景 Agent 時一個鍵都不送,回 background_only 與個數,由 app 詢問使用者後再送 target background。target background 停掉背景 Agent(Claude Code:ctrl+x ctrl+k,看到確認提示才送第二次)。背景指令(run_in_background 的 shell)停不掉,只回報 background_shells。只有 Claude Code;其他 Agent 回 unsupported、什麼都不送(app 照舊送 Esc)。Agent 在等回覆(blocked)時一律不送鍵。標 x-write,唯讀裝置被拒。同一個 Pane 的寫入依序處理。expected_session 同 pane.send_keys,不符回 pane_changed、什麼都沒送。舊版 app 直接送 Esc 的路徑不受影響。target agent 只停 agent_id 指定的那一個(見 AgentStopTarget):主機打開 Agent 自己的背景工作清單,確認名稱與種類都是它才停,之後回到原本的畫面。其他 Agent 來源的對話(raychiutw/purrdr.host#447)以 pane_id 指定,capabilities 要有 stop,只有 target turn(background 與 agent 回 agent_action_unsupported),expected_session 同 agent.prompt。
    public struct AgentStop: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var target: AgentStopTarget
        /// target 是 agent 時必填:agent.background.result 給的 agent_id。其他 target 忽略。
        public var agentId: String?
        /// target 是 workflow 時必填:啟動它的結果給的 run id(同 transcript.workflow_run 的 run_id)。其他 target 忽略。
        public var runId: String?
        /// 同 pane.send_keys 的 expected_session。
        public var expectedSession: String?

        public init(requestId: String, paneId: String, target: AgentStopTarget, agentId: String? = nil, runId: String? = nil, expectedSession: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.target = target
            self.agentId = agentId
            self.runId = runId
            self.expectedSession = expectedSession
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case target
            case agentId = "agent_id"
            case runId = "run_id"
            case expectedSession = "expected_session"
        }
    }
}

extension HostServiceProtocol {
    /// agent.stop 的結果。background_agents 與 background_shells 是最後一次讀畫面看到的、還在跑的數量;畫面判不出來時沒有。
    public struct AgentStopResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var target: AgentStopTarget
        public var outcome: AgentStopOutcome
        /// 還在跑的背景子代理數。
        public var backgroundAgents: Int?
        /// 還在跑的背景指令數;主機停不掉它們,大於 0 時 app 不得顯示「全部已停止」。leaves_shells 是 true 時是停掉的那一個留下、還在跑的個數;沒有這欄是不知道。
        public var backgroundShells: Int?
        /// 停掉的那一個開的背景指令不會跟著停(只有 target agent,目前是 Codex);沒有就是 false。
        public var leavesShells: Bool?
        /// 主機切到它的對話去停它,之後沒能確認切回原本的對話(只有 target agent,目前是 Codex)。之後送的訊息可能進不去,要請使用者到終端機以 /subagents 切回;沒有就是 false。
        public var isLeftOnAgent: Bool?
        /// 跟著這一輪一起停掉的背景工作。只有其他 Agent 來源、outcome 是 stopped 時可能有;三項都是 0 是沒有任何背景工作一起停,沒有這欄是不知道,app 不可當成 0。
        public var stoppedBackground: AgentBackgroundWork?

        public init(requestId: String, target: AgentStopTarget, outcome: AgentStopOutcome, backgroundAgents: Int? = nil, backgroundShells: Int? = nil, leavesShells: Bool? = nil, isLeftOnAgent: Bool? = nil, stoppedBackground: AgentBackgroundWork? = nil) {
            self.requestId = requestId
            self.target = target
            self.outcome = outcome
            self.backgroundAgents = backgroundAgents
            self.backgroundShells = backgroundShells
            self.leavesShells = leavesShells
            self.isLeftOnAgent = isLeftOnAgent
            self.stoppedBackground = stoppedBackground
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case target
            case outcome
            case backgroundAgents = "background_agents"
            case backgroundShells = "background_shells"
            case leavesShells = "leaves_shells"
            case isLeftOnAgent = "is_left_on_agent"
            case stoppedBackground = "stopped_background"
        }
    }
}

extension HostServiceProtocol {
    /// agent.stop 要停的對象:turn = 目前這一輪(主回合);background = 全部背景 Agent;agent = agent_id 指定的那一個背景 Agent(welcome.features 有 agent_stop_one 才能用),主回合與其他子 Agent 照常;workflow = run_id 指定的那一個 workflow(welcome.features 有 workflow_stop 才能用),主回合、其他 workflow、背景 Agent 與背景指令照常。結果是 gone 代表它已經結束,unreadable 代表找不到它,not_stopped 代表要求停止了但沒看到它停下來。
    public enum AgentStopTarget: String, Codable, Sendable, CaseIterable {
        case turn
        case background
        case agent
        case workflow
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentStopTarget(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一段對話還在跑的背景 Agent,以及能不能只停一個(welcome.features 有 agent_stop_one 才能用)。只讀對話紀錄,不碰終端機;讀不到時回 transcript_* 錯誤,不回空的清單。主機不推送,要重新整理就再問一次。
    public struct AgentBackground: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String

        public init(requestId: String, paneId: String) {
            self.requestId = requestId
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// agent.background 的結果。
    public struct AgentBackgroundResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 主機能不能只停這段對話的一個背景 Agent:Claude Code、Codex(0.173.0 起)與 Antigravity。false 時 agents 是空的,不代表沒有背景 Agent。
        public var canStopOne: Bool
        /// 還在跑的背景 Agent,依啟動順序。
        public var agents: [BackgroundAgent]

        public init(requestId: String, canStopOne: Bool, agents: [BackgroundAgent]) {
            self.requestId = requestId
            self.canStopOne = canStopOne
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case canStopOne = "can_stop_one"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 一個還在跑的背景 Agent,包含自己這一輪做完、在等自己開的背景工作的。
    public struct BackgroundAgent: Codable, Sendable, Equatable {
        /// 拿來停止這一個(agent.stop 的 agent_id),與委派結果的 agentId 相同,這個子 Agent 還在跑時不變。沒有這欄就是主機在畫面上分不出是哪一個(例如同時有兩個同名的),或它正在等自己開的背景工作(Agent 的清單上沒有它),不能單獨停止。
        public var agentId: String?
        /// 啟動時給的說明,與 Agent 自己的清單顯示的相同。
        public var name: String
        /// 子 Agent 的種類名(general-purpose、自訂類型名);不知道時沒有這欄。
        public var kind: String?

        public init(agentId: String? = nil, name: String, kind: String? = nil) {
            self.agentId = agentId
            self.name = name
            self.kind = kind
        }

        private enum CodingKeys: String, CodingKey {
            case agentId = "agent_id"
            case name
            case kind
        }
    }
}

extension HostServiceProtocol {
    /// agent.stop 的結果。stopped = 要停的對象已確認停下;background_only = target turn 時主回合沒有在跑、只剩背景 Agent,沒送任何鍵;nothing_running = 沒有可停的東西,沒送任何鍵;blocked = Agent 在等回覆,沒送任何鍵;not_stopped = 送了鍵但沒確認停下;unreadable = 畫面判不出來,沒送任何鍵(app 可退回自己送 Esc);unsupported = 這個 Agent 不由主機停,沒送任何鍵(app 照舊送 Esc;target agent 時不可以)。accepted = 其他 Agent 來源收下了停止要求,還沒確認停下(#447);其他來源的對話只會回 stopped、accepted、not_stopped。target agent 時:stopped = 指定的那一個停了;gone = 它已經不在執行,沒有停任何東西;ambiguous = 分不出是哪一個,沒有停任何東西;input_not_empty = 終端機的輸入框裡有還沒送出的字,沒有停任何東西(剛好同時打字時,主機打的 /tasks 或 /subagents 可能留在後面);unsupported 也包含 Codex 版本太舊與認不得 Codex、Antigravity 的畫面;unreadable = 沒有找到它或認不出畫面,沒有停任何東西,app 不可改送 Esc(會中斷主回合);not_stopped = 要求停止了,但對話紀錄還沒說它停下。app 遇到未知的值當 not_stopped。
    public enum AgentStopOutcome: String, Codable, Sendable, CaseIterable {
        case stopped
        case backgroundOnly = "background_only"
        case nothingRunning = "nothing_running"
        case blocked
        case notStopped = "not_stopped"
        case unreadable
        case unsupported
        case accepted
        case gone
        case ambiguous
        case inputNotEmpty = "input_not_empty"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentStopOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// agent.controls.switch 可切換的控制。ultracode(raychiutw/purrdr.host#360,welcome.features 有 agent_controls_ultracode 才能用):value 是 on 或 off,主機送 /effort ultracode(off 時 /effort ultracode off)並讀指令的輸出行確認;只有 Claude Code,目前的 session 不支援時回 unsupported。
    public enum AgentSwitchControl: String, Codable, Sendable, CaseIterable {
        case model
        case effort
        case permissionMode = "permission_mode"
        case ultracode
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSwitchControl(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// agent.controls.switch 的結果:switched、next_turn、unsupported、busy、not_applied(見 AgentControlsSwitchResult)。next_turn(只有其他 Agent 來源的 Pane 會回):設定已經改好，但 Agent 還沒回報生效,從下一輪開始用;controls 的那一項仍是切換前的值。app 遇到未知的值當 not_applied。
    public enum AgentSwitchOutcome: String, Codable, Sendable, CaseIterable {
        case switched
        case unsupported
        case busy
        case notApplied = "not_applied"
        case nextTurn = "next_turn"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSwitchOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// outcome 不是 switched 的原因:agent_unsupported = 這個 Agent 沒有這項控制或沒有切換方式;value_not_offered = 目標不在可選項(或 /model、/effort 面板上找不到那個模型、那一級);waiting_for_answer、working = busy 的原因;screen_unreadable = 讀不到畫面確認;panel_not_found = 面板沒有出現;not_reached = 按了鍵但沒生效(畫面確認的是別的值);confirm_not_session_only = 面板上沒有只用於這個 session 的確認鍵(沒有 s,提示也沒寫 enter 只用於這個 session),不確認、按 Esc 取消;mode_not_in_cycle = Shift+Tab 輪替一圈回到起點仍沒出現目標權限模式(這段對話現在的輪替沒有它);input_not_empty = 輸入框裡有使用者的草稿(工作中或閒置),沒有送出:打字前就有草稿時一個鍵都不送;打字途中使用者插入文字時不按 Enter,分得出的話收回主機自己打的指令,分不出就留著(raychiutw/purrdr.host#428)。refused = 對話來源拒絕了這次切換，設定沒有改;unconfirmed = 要求已送到對話來源、但沒有得到結果，可能已經改了(這兩個只有其他 Agent 來源的 Pane 會回)。
    public enum AgentSwitchReason: String, Codable, Sendable, CaseIterable {
        case agentUnsupported = "agent_unsupported"
        case valueNotOffered = "value_not_offered"
        case waitingForAnswer = "waiting_for_answer"
        case working
        case screenUnreadable = "screen_unreadable"
        case panelNotFound = "panel_not_found"
        case notReached = "not_reached"
        case modeNotInCycle = "mode_not_in_cycle"
        case inputNotEmpty = "input_not_empty"
        case confirmNotSessionOnly = "confirm_not_session_only"
        case refused
        case unconfirmed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSwitchReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Pane 的 Agent 控制狀態:欄位與 agent.controls.result 完全相同(同一份程式產生),只是沒有 type 與 request_id,讓切換結果能內嵌。
    public struct AgentControlsState: Codable, Sendable, Equatable {
        public var agent: String?
        public var agentVersion: String?
        public var model: AgentControlValue
        public var effort: AgentControlValue
        public var permissionMode: AgentControlValue
        public var approvalPolicy: String?
        public var permissionModeOptions: [String]
        public var effortOptions: [String]
        public var effortOptionsSource: String?
        /// Ultracode(Claude Code 的 /effort ultracode 開關,raychiutw/purrdr.host#360;welcome.features 有 agent_controls_ultracode 才有這欄)。value 是 on 或 off。只有 Claude Code 有:其他 Agent 是 unsupported;Claude Code 讀不出來是 unknown。來源依序:閒置畫面的狀態列(認得出狀態列時,沒有 ultracode 字樣就是 off)、本 session 最後一筆 /effort ultracode 的指令輸出。舊版主機服務沒有這欄,app 當不支援。
        public var ultracode: AgentControlValue?
        /// 可以選的模型;value 原樣放進 agent.controls.switch。只有其他 Agent 來源的 Pane 會帶;空的是不能切換模型，省略是主機沒有清單，app 只顯示目前的模型。這種 Pane 不能切換的項目，effort_options 與 permission_mode_options 也是空的。
        public var modelOptions: [AgentModelOption]?

        public init(agent: String? = nil, agentVersion: String? = nil, model: AgentControlValue, effort: AgentControlValue, permissionMode: AgentControlValue, approvalPolicy: String? = nil, permissionModeOptions: [String], effortOptions: [String], effortOptionsSource: String? = nil, ultracode: AgentControlValue? = nil, modelOptions: [AgentModelOption]? = nil) {
            self.agent = agent
            self.agentVersion = agentVersion
            self.model = model
            self.effort = effort
            self.permissionMode = permissionMode
            self.approvalPolicy = approvalPolicy
            self.permissionModeOptions = permissionModeOptions
            self.effortOptions = effortOptions
            self.effortOptionsSource = effortOptionsSource
            self.ultracode = ultracode
            self.modelOptions = modelOptions
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case agentVersion = "agent_version"
            case model
            case effort
            case permissionMode = "permission_mode"
            case approvalPolicy = "approval_policy"
            case permissionModeOptions = "permission_mode_options"
            case effortOptions = "effort_options"
            case effortOptionsSource = "effort_options_source"
            case ultracode
            case modelOptions = "model_options"
        }
    }
}

extension HostServiceProtocol {
    /// 一個可以選的模型。
    public struct AgentModelOption: Codable, Sendable, Equatable {
        public var value: String
        /// 給人看的名稱。
        public var display: String

        public init(value: String, display: String) {
            self.value = value
            self.display = display
        }

        private enum CodingKeys: String, CodingKey {
            case value
            case display
        }
    }
}

extension HostServiceProtocol {
    /// 一個控制的目前值。state 為 known 時有 value;unknown 與 unsupported 沒有 value。
    public struct AgentControlValue: Codable, Sendable, Equatable {
        /// known:讀到了;unknown:這個 Agent 有這項控制但主機讀不出來;unsupported:這個 Agent 沒有這項控制。app 遇到未知的值當 unknown。
        public var state: String
        /// 原值:模型是模型識別碼或名稱、effort 是 low／medium／high／xhigh／max 等原文(小寫)、權限模式是 normal／acceptEdits／plan／bypassPermissions／auto／dontAsk。
        public var value: String?
        /// 給人看的模型名稱(例 Gemini 4 Neon、Opus 5.5;只有模型會有;主機用同一個函式排出,查不到就是原樣;沒有就用 value)。
        public var display: String?
        /// 這個值從哪來(診斷用);app 遇到未知的值照常使用 value。
        public var source: String?

        public init(state: String, value: String? = nil, display: String? = nil, source: String? = nil) {
            self.state = state
            self.value = value
            self.display = display
            self.source = source
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case value
            case display
            case source
        }
    }
}

extension HostServiceProtocol {
    /// 讀一個 Pane 畫面上由主機判讀的項目(raychiutw/purrdr.host#347、purrdr.ios#1401,0.60.0 起;welcome.features 有 pane_screen_state 才能用):聊天裡 Agent 正在寫的即時預覽(已去掉狀態列、輸入框、排隊提示等介面)與 Claude Code 的建議提示詞。主機讀這個 Pane 的畫面(要建議時讀含 ANSI 的畫面,一次讀取給兩項共用)自己判讀,app 不讀畫面文字。want 列出要哪幾項,沒列的不判讀、不在結果裡;不認得的項目回 invalid_message(同其他請求裡的列舉)。唯讀，唯讀裝置也可用。pane_id 規則同 Pane 終端機;Pane 不在 herdr 回報的 Agent 裡時 agent 沒有,即時預覽只套通用規則、建議是 unsupported。即時預覽已是對話紀錄最後一則 Agent 回覆的一部分時是 none(去重由主機做);畫面有內容卻找不到錨點(spinner、狀態行、輸入框)時是 unknown。
    public struct PaneScreenState: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        /// 要判讀的項目;不認得的值回 invalid_message,app 只送自己認得的。
        public var want: [ScreenStateItem]

        public init(requestId: String, paneId: String, want: [ScreenStateItem]) {
            self.requestId = requestId
            self.paneId = paneId
            self.want = want
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case want
        }
    }
}

extension HostServiceProtocol {
    /// Pane 畫面的判讀結果。want 沒列的項目沒有對應欄位。
    public struct PaneScreenStateResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 的 agent 名稱(claude、codex、agy…);Pane 上沒有認得的 Agent 時沒有這欄。
        public var agent: String?
        /// 對話紀錄記載的 Agent 版本;只在有項目是 unknown 時才查(診斷用),其他時候沒有這欄。
        public var agentVersion: String?
        public var livePreview: ScreenReading?
        public var suggestion: ScreenReading?
        public var agentsPane: AgentsPaneReading?
        public var statusBar: StatusBarReading?

        public init(requestId: String, agent: String? = nil, agentVersion: String? = nil, livePreview: ScreenReading? = nil, suggestion: ScreenReading? = nil, agentsPane: AgentsPaneReading? = nil, statusBar: StatusBarReading? = nil) {
            self.requestId = requestId
            self.agent = agent
            self.agentVersion = agentVersion
            self.livePreview = livePreview
            self.suggestion = suggestion
            self.agentsPane = agentsPane
            self.statusBar = statusBar
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
            case agentVersion = "agent_version"
            case livePreview = "live_preview"
            case suggestion
            case agentsPane = "agents_pane"
            case statusBar = "status_bar"
        }
    }
}

extension HostServiceProtocol {
    /// 要判讀的畫面項目:live_preview 即時預覽(Agent 正在輸出的散文)、suggestion 建議提示詞(只有 Claude Code)、agents_pane 背景 agents 窗格(只有 Claude Code)、status_bar 狀態列與警告(只有 Claude Code)。後兩項要 welcome.features 有 pane_screen_agents_status。
    public enum ScreenStateItem: String, Codable, Sendable, CaseIterable {
        case livePreview = "live_preview"
        case suggestion
        case agentsPane = "agents_pane"
        case statusBar = "status_bar"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ScreenStateItem(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// found:有結構化內容;none:畫面上沒有(正常情況);unknown:畫面看起來有這項內容但主機看不懂(主機記一筆診斷,只記 Agent 種類、版本與哪一項,不記內容),app 不顯示並可提示;unsupported:這個 Agent 沒有這項。app 遇到未知的值當 unknown。
    public enum StructuredReadingState: String, Codable, Sendable, CaseIterable {
        case found
        case none
        case unknown
        case unsupported
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = StructuredReadingState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 背景 agents 窗格一列的狀態:running 執行中、completed 完成、failed 失敗。
    public enum AgentsPaneRowState: String, Codable, Sendable, CaseIterable {
        case running
        case completed
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentsPaneRowState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 背景 agents 窗格的一列。
    public struct AgentsPaneRow: Codable, Sendable, Equatable {
        public var state: AgentsPaneRowState
        /// 背景 agent 的種類名(general-purpose、fork、自訂類型名)。
        public var kind: String
        /// 任務說明(畫面上的原文)。畫面太窄、只放得下 waiting_on 時是空字串。
        public var task: String
        /// 畫面顯示的經過時間(秒);是主機讀畫面那一刻的值。有 waiting_on 時畫面沒有經過時間,固定是 0,不要顯示。
        public var elapsedSeconds: Int
        /// 它自己這一輪做完了,在等自己開的背景工作,做完會再接著做;值是畫面上的原文,例如 1 shell, 1 monitor,放不下時結尾是 …。state 仍是 running,停止全部停得掉它。只有這種列才有這欄。
        public var waitingOn: String?
        /// 畫面顯示的 token 數(k、M 已換算成整數);畫面的數字看不懂時沒有這欄。
        public var tokens: Int?

        public init(state: AgentsPaneRowState, kind: String, task: String, elapsedSeconds: Int, waitingOn: String? = nil, tokens: Int? = nil) {
            self.state = state
            self.kind = kind
            self.task = task
            self.elapsedSeconds = elapsedSeconds
            self.waitingOn = waitingOn
            self.tokens = tokens
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case kind
            case task
            case elapsedSeconds = "elapsed_seconds"
            case waitingOn = "waiting_on"
            case tokens
        }
    }
}

extension HostServiceProtocol {
    /// 背景 agents 窗格的判讀結果:state 為 found 時有 rows(可以是空的)。
    public struct AgentsPaneReading: Codable, Sendable, Equatable {
        public var state: StructuredReadingState
        public var rows: [AgentsPaneRow]?
        /// 窗格折疊起來、畫面沒顯示的列數(畫面最後一行 ↓ N more);沒有折疊時沒有這欄。
        public var hiddenCount: Int?

        public init(state: StructuredReadingState, rows: [AgentsPaneRow]? = nil, hiddenCount: Int? = nil) {
            self.state = state
            self.rows = rows
            self.hiddenCount = hiddenCount
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case rows
            case hiddenCount = "hidden_count"
        }
    }
}

extension HostServiceProtocol {
    /// 狀態列警告的種類:limit 用量達到上限(limit reached／exceeded);warning 其他警告(警告符號或 warning 字樣)。app 遇到未知的值當 warning。
    public enum StatusBarWarningKind: String, Codable, Sendable, CaseIterable {
        case limit
        case warning
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = StatusBarWarningKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 狀態列裡的警告(第一個含警告的那一行,原文)。
    public struct StatusBarWarning: Codable, Sendable, Equatable {
        public var kind: StatusBarWarningKind
        public var text: String

        public init(kind: StatusBarWarningKind, text: String) {
            self.kind = kind
            self.text = text
        }

        private enum CodingKeys: String, CodingKey {
            case kind
            case text
        }
    }
}

extension HostServiceProtocol {
    /// 狀態列的判讀結果:state 為 found 時有 lines、summary 與 bottom_rows,有警告才有 warning。
    public struct StatusBarReading: Codable, Sendable, Equatable {
        public var state: StructuredReadingState
        /// 狀態列的每一行(去掉前後空白,不重新排版)。
        public var lines: [String]?
        /// 收起時顯示的一行:用量與 Context 片段;都沒有時是第一行。
        public var summary: String?
        public var warning: StatusBarWarning?
        /// 從畫面最底往上數,輸入框下分隔線的下一列到畫面最後一列共幾列(分隔線本身不算;含狀態列、bypass 提示與背景 agents 窗格,空白列也算,結尾換行只是最後一列的結束)。與手機終端機 frame 同一個 Pane 尺寸,app 照數字略過最底那幾列。只有 state 為 found 且框線以下全是狀態列、bypass 提示、背景 agents 窗格或空白列時才有;框線以下有互動內容(slash 選單、編號選項、操作提示)時沒有這欄,判斷不出輸入框結構時 state 是 none(寧可不隱藏也不誤切內容)。沿用 pane_screen_agents_status 旗標,舊版主機沒有這欄。
        public var bottomRows: Int?
        /// 判讀當下 pane.read 的畫面總列數(每列以換行結尾,結尾換行不算多一列),與 bottom_rows 同時出現。app 只在它等於手機目前終端機列數時才套用 bottom_rows,Pane 尺寸不同就不隱藏。
        public var screenRows: Int?
        /// true 代表 screen_rows 是整個畫面的列數,沒有截掉,與 bottom_rows 同時出現。舊版主機沒有這欄,而且只讀畫面最後 40 列:screen_rows 是 40 時,Pane 可能比 40 列高,使用端要當成不確定。
        public var wholeScreen: Bool?

        public init(state: StructuredReadingState, lines: [String]? = nil, summary: String? = nil, warning: StatusBarWarning? = nil, bottomRows: Int? = nil, screenRows: Int? = nil, wholeScreen: Bool? = nil) {
            self.state = state
            self.lines = lines
            self.summary = summary
            self.warning = warning
            self.bottomRows = bottomRows
            self.screenRows = screenRows
            self.wholeScreen = wholeScreen
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case lines
            case summary
            case warning
            case bottomRows = "bottom_rows"
            case screenRows = "screen_rows"
            case wholeScreen = "whole_screen"
        }
    }
}

extension HostServiceProtocol {
    /// text:有可顯示的內容;none:畫面上沒有(正常情況);unknown:畫面看起來有這項內容但主機看不懂(主機記一筆診斷,只記 Agent 種類、版本與哪一項,不記內容),app 不顯示並可提示;unsupported:這個 Agent 沒有這項。app 遇到未知的值當 unknown。
    public enum ScreenReadingState: String, Codable, Sendable, CaseIterable {
        case text
        case none
        case unknown
        case unsupported
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ScreenReadingState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一項畫面判讀的結果:state 為 text 時有 text。
    public struct ScreenReading: Codable, Sendable, Equatable {
        public var state: ScreenReadingState
        /// state 為 text 時的內容:即時預覽是已清理(去掉框線、前導符號、介面列)並把換行併成一段的散文;建議提示詞是建議原文(換行的長建議以一個空白接起來)。
        public var text: String?

        public init(state: ScreenReadingState, text: String? = nil) {
            self.state = state
            self.text = text
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case text
        }
    }
}

extension HostServiceProtocol {
    /// 分頁讀工具結果的全文(0.58.0 起,raychiutw/purrdr.host#200;welcome.features 有 paged_tool_output 才能用)。訊息裡被截斷的工具結果(toolResult 片段帶 truncated: true)同時帶 source(不透明的來源位置,app 不解析、不修改,原樣帶回);主機服務用它回到對話紀錄找回原文。path 是產生這則訊息的對話紀錄,必須是這條連線可讀的(同 conversation.open;conversation.subagent 回的訊息來自父紀錄,path 仍是那份父紀錄);不是回 transcript_not_allowed。source 只能指向 path 那個檔案裡的一行,不符(被竄改、不屬於這個 path、那一行已被改寫或不是工具結果)回 invalid_message,不會讀到別處的內容。全文先遮蔽機密(同 messages 的 [REDACTED] 規則)再依 UTF-8 bytes 分頁,所以機密被頁界切開也不會留下片段;offset 與 total_bytes 都是遮蔽後全文的 bytes,offset 必須是上一頁的 next_offset(或 0),落在字元中間或超過全文回 invalid_message。每頁最多 1 MiB(max_bytes 超過時夾到 1 MiB,小於 4096 時夾到 4096),頁界不切在字元中間。
    public struct ConversationToolOutput: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        /// 訊息裡 toolResult 片段的 source,原樣帶回。
        public var source: String
        /// 從遮蔽後全文的第幾個 byte 開始讀;沒給是 0。
        public var offset: Int?
        /// 這一頁最多回幾 bytes;沒給或超過 1 MiB(1048576)時是 1 MiB。
        public var maxBytes: Int?

        public init(requestId: String, path: String, source: String, offset: Int? = nil, maxBytes: Int? = nil) {
            self.requestId = requestId
            self.path = path
            self.source = source
            self.offset = offset
            self.maxBytes = maxBytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case source
            case offset
            case maxBytes = "max_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// 一頁工具結果全文(已遮蔽機密)。next_offset 沒有表示讀完了;app 把它當下一次的 offset 接著讀。
    public struct ConversationToolOutputResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這一頁的文字(UTF-8 不超過 1 MiB)。
        public var text: String
        /// 這一頁從遮蔽後全文的第幾個 byte 開始(同請求的 offset)。
        public var offset: Int
        /// 下一頁的起點;沒有表示已讀完。
        public var nextOffset: Int?
        /// 遮蔽後全文的 bytes。
        public var totalBytes: Int

        public init(requestId: String, text: String, offset: Int, nextOffset: Int? = nil, totalBytes: Int) {
            self.requestId = requestId
            self.text = text
            self.offset = offset
            self.nextOffset = nextOffset
            self.totalBytes = totalBytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case text
            case offset
            case nextOffset = "next_offset"
            case totalBytes = "total_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// 讀一個工具呼叫目前的輸出(welcome.features 有 running_tool_output 才能用)。path 是有這個呼叫的對話紀錄,必須是這條連線可讀的(同 conversation.open),不是回 transcript_not_allowed。主機不推送:app 只在有人看的時候定時再問,帶上次的 version,沒變就不重送文字。
    public struct ConversationRunningOutput: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        /// toolCall 片段的 id,原樣帶回。
        public var callId: String
        /// 上次回的 version;相同時不回文字。
        public var knownVersion: String?

        public init(requestId: String, path: String, callId: String, knownVersion: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.callId = callId
            self.knownVersion = knownVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case callId = "call_id"
            case knownVersion = "known_version"
        }
    }
}

extension HostServiceProtocol {
    /// 一個工具呼叫目前的輸出。state 是 unsupported 時沒有其他欄位;是 finished 而沒有 version 時,結果在對話紀錄的 toolResult。version 等於 known_version 時只有 state 與 version。文字已遮蔽機密、去掉 ANSI 跳脫序列、換行一律是 LF;只從一行的開頭開始,最多約 64 KiB,更早的不送(is_partial)。
    public struct ConversationRunningOutputResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var state: RunningOutputState
        /// 不透明;輸出變了就不同。
        public var version: String?
        /// 目前輸出的最後一段;version 等於 known_version 時省略。
        public var text: String?
        /// text 前面還有沒送的輸出;沒有就是 false。
        public var isPartial: Bool?
        /// 目前全部輸出的行數,包括沒送的;太大而沒有數時省略。
        public var lineCount: Int?
        /// 目前全部輸出的 bytes,是 Agent 寫下的原樣大小。
        public var totalBytes: Int?

        public init(requestId: String, state: RunningOutputState, version: String? = nil, text: String? = nil, isPartial: Bool? = nil, lineCount: Int? = nil, totalBytes: Int? = nil) {
            self.requestId = requestId
            self.state = state
            self.version = version
            self.text = text
            self.isPartial = isPartial
            self.lineCount = lineCount
            self.totalBytes = totalBytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case state
            case version
            case text
            case isPartial = "is_partial"
            case lineCount = "line_count"
            case totalBytes = "total_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// running:還在跑;finished:跑完了;unsupported:主機讀不到這個呼叫執行中的輸出(Agent 沒有留下、分不出是哪一份,或不是會輸出文字的工具)。
    public enum RunningOutputState: String, Codable, Sendable, CaseIterable {
        case running
        case finished
        case unsupported
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = RunningOutputState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 對 Pane 送出文字(herdr pane.send_text),不補 Enter。其他 Agent 來源的終端機(#452)也適用,不收 expected_screen,text 不超過 64 KiB。
    public struct PaneSendText: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var text: String
        /// app 看到的 herdr agent_session id(raychiutw/purrdr.host#29)。帶了就先讀 session.snapshot 比對，這個 pane 的 Agent session 不同(或已沒有 Agent)時不送，回 pane_changed;沒帶時照送。
        public var expectedSession: String?
        /// app 看到的畫面指紋(pane.read 以 source visible、format text 回的 screen)。帶了就先讀畫面比對，不同時不送，回 pane_changed;回答選擇題時用。
        public var expectedScreen: String?

        public init(requestId: String, paneId: String, text: String, expectedSession: String? = nil, expectedScreen: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.text = text
            self.expectedSession = expectedSession
            self.expectedScreen = expectedScreen
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case text
            case expectedSession = "expected_session"
            case expectedScreen = "expected_screen"
        }
    }
}

extension HostServiceProtocol {
    /// 文字已送到 Pane。
    public struct PaneSendTextResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 其他 Agent 來源的終端機才有(raychiutw/purrdr.host#452):accepted = 來源已寫進終端機;unproven = 送了但無法證明,app 要如實顯示、不可自動重送。沒寫進去的一律回錯誤。
        public var outcome: AgentActionOutcome?

        public init(requestId: String, outcome: AgentActionOutcome? = nil) {
            self.requestId = requestId
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// 讀 Pane 畫面(herdr pane.read,raychiutw/purrdr.host#28)。主機服務只轉送並回傳文字與畫面指紋，不解析語意;pane_id 規則同 Pane 終端機的 target。
    public struct PaneRead: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var source: PaneReadSource
        public var format: PaneReadFormat?
        /// recent／recent_unwrapped 的行數(照 herdr);沒帶時由 herdr 決定。
        public var lines: Int?

        public init(requestId: String, paneId: String, source: PaneReadSource, format: PaneReadFormat? = nil, lines: Int? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.source = source
            self.format = format
            self.lines = lines
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case source
            case format
            case lines
        }
    }
}

extension HostServiceProtocol {
    /// 照 herdr:visible 可見區、recent 最近輸出、recent_unwrapped 不折行的最近輸出、detection herdr 判斷狀態用的區段。
    public enum PaneReadSource: String, Codable, Sendable, CaseIterable {
        case visible
        case recent
        case recentUnwrapped = "recent_unwrapped"
        case detection
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PaneReadSource(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// text 去掉 ANSI(預設);ansi 保留 ANSI 跳脫序列。
    public enum PaneReadFormat: String, Codable, Sendable, CaseIterable {
        case text
        case ansi
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PaneReadFormat(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 畫面文字與指紋。screen 是 text 的 UTF-8 bytes 的 SHA-256(小寫 hex);以 source visible、format text 讀到的 screen 可作為 expected_screen。
    public struct PaneReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var text: String
        public var screen: String
        /// herdr 截短了輸出。
        public var truncated: Bool

        public init(requestId: String, text: String, screen: String, truncated: Bool) {
            self.requestId = requestId
            self.text = text
            self.screen = screen
            self.truncated = truncated
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case text
            case screen
            case truncated
        }
    }
}

extension HostServiceProtocol {
    /// 對 Agent 送出 prompt(herdr agent.prompt,target 是 pane_id)。其他 Agent 來源的對話(raychiutw/purrdr.host#447)同樣以 pane_id 指定,capabilities 要有 send:expected_session 比對 agents.list 給的 session.value,不符或對話已不在回 pane_changed;wait 不看;不能帶 expected_screen(回 invalid_message);結果看 outcome。
    public struct AgentPrompt: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var text: String
        public var wait: PromptWait?
        /// app 看到的 herdr agent_session id(raychiutw/purrdr.host#29)。帶了就先讀 session.snapshot 比對，這個 pane 的 Agent session 不同(或已沒有 Agent)時不送，回 pane_changed;沒帶時照送。
        public var expectedSession: String?
        /// app 看到的畫面指紋(pane.read 以 source visible、format text 回的 screen)。帶了就先讀畫面比對，不同時不送，回 pane_changed;回答選擇題時用。
        public var expectedScreen: String?
        /// 送出識別碼(0.56.0 起,raychiutw/purrdr.host#133):app 為這一次送出產生的隨機值(1 到 128 字元)，重送時沿用同一個值。帶了時主機服務先回 request.accepted,再回結果;同一支裝置重送同一個識別碼不會再做一次，而是回第一次的結果(還在進行就等它做完);第一次的結果說 may_have_reached_herdr 是 false 時例外,會重新執行。識別碼記在主機服務資料夾，重啟後仍有效，從收到時起保留 24 小時,全主機最多 1000 筆(超過時先丟最舊的);不記得之後再送會當成新的請求。重啟前沒做完的重送回 request_interrupted。同一個識別碼用在內容不同的請求回 invalid_message。沒帶時照舊(舊版 app)。
        public var idempotencyKey: String?
        /// 這則訊息附的圖片與檔案(raychiutw/purrdr.host#626):file.upload.chunk 回的主機路徑,依使用者附加的順序。只能用在 capabilities 含 attach 的對話,其他 Agent 來源的對話沒有這項回 agent_action_unsupported,herdr 的 Agent 帶了回 invalid_message(照舊把路徑寫進 text)。路徑不在上傳資料夾、不是檔案或已清掉回 invalid_message。副檔名是 png、jpg、jpeg、gif、webp 的以圖片送給 Agent,最多 20 張、合計最多 64 MiB,超過回 agent_action_refused;其他檔案(含 heic)主機把路徑各寫一行接在 text 後面。有附件時 text 可以是空字串。圖片交給來源失敗時回 agent_action_refused,訊息沒有送出;送出後結果不明時 outcome 是 unproven,主機與 app 都不自動重送。沒帶或空陣列時照舊。
        public var attachments: [String]?

        public init(requestId: String, paneId: String, text: String, wait: PromptWait? = nil, expectedSession: String? = nil, expectedScreen: String? = nil, idempotencyKey: String? = nil, attachments: [String]? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.text = text
            self.wait = wait
            self.expectedSession = expectedSession
            self.expectedScreen = expectedScreen
            self.idempotencyKey = idempotencyKey
            self.attachments = attachments
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case text
            case wait
            case expectedSession = "expected_session"
            case expectedScreen = "expected_screen"
            case idempotencyKey = "idempotency_key"
            case attachments
        }
    }
}

extension HostServiceProtocol {
    /// herdr agent.prompt 的 wait:等 Agent 進入其中一個狀態;主機服務等 herdr 的時間隨 timeout_ms 延長。
    public struct PromptWait: Codable, Sendable, Equatable {
        public var until: [AgentStatus]
        public var timeoutMs: Int

        public init(until: [AgentStatus], timeoutMs: Int) {
            self.until = until
            self.timeoutMs = timeoutMs
        }

        private enum CodingKeys: String, CodingKey {
            case until
            case timeoutMs = "timeout_ms"
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務已收到帶 idempotency_key 的 agent.prompt／agent.start(0.56.0 起,raychiutw/purrdr.host#133),結果稍後以同一個 request_id 另外回。收到它之後斷線，重送同一個識別碼不會再做一次;結果說 may_have_reached_herdr 是 false 時例外。
    public struct RequestAccepted: Codable, Sendable, Equatable {
        public var requestId: String
        /// 請求帶的 idempotency_key。
        public var idempotencyKey: String
        /// true = 這個識別碼之前已收過，這次不會再做，結果是第一次的。
        public var repeated: Bool

        public init(requestId: String, idempotencyKey: String, repeated: Bool) {
            self.requestId = requestId
            self.idempotencyKey = idempotencyKey
            self.repeated = repeated
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case idempotencyKey = "idempotency_key"
            case repeated
        }
    }
}

extension HostServiceProtocol {
    /// 對其他 Agent 來源的對話做一個動作的結果(raychiutw/purrdr.host#447)。confirmed = 來源證明做到了;accepted = 來源收下了,還沒有證明;unproven = 送了但無法證明有沒有送達,app 要如實顯示、不可自動重送。什麼都沒做的一律回錯誤,不在這裡。列舉容許未知值。
    public enum AgentActionOutcome: String, Codable, Sendable, CaseIterable {
        case confirmed
        case accepted
        case unproven
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentActionOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr 收下 prompt。等待逾時、Agent 在等回答等情況以 herdr_error 回報(herdr_code 如 timeout、agent_blocked)。
    public struct AgentPromptResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 回報的送達方式(例如 written_to_pty);沒有時省略。
        public var delivery: String?
        /// 送出確認(raychiutw/purrdr.host#107)。herdr 只回報 written_to_pty、請求帶了 wait(prompt 路徑)、Agent 不是 codex 時，主機服務照 SSH 的規則自己等:先等 Agent 進入 working／blocked 最多 3.5 秒;沒反應就重讀狀態，只有 idle／done 才補一個 Enter(blocked 永不補;帶了 expected_session 時 session 不符也不補),再等 2.5 秒。true = Agent 已開始工作或停下來問問題(已送達);false = 仍沒反應(文字可能還在終端機裡,app 不可自動重送)。沒有這個欄位 = 主機服務沒做這段確認(舊版主機服務、不是 written_to_pty、沒帶 wait、codex),app 照原本的規則處理。
        public var submitConfirmed: Bool?
        /// 主機服務補送了一個 Enter 時才出現(true);沒補時省略。
        public var enterSent: Bool?
        /// 其他 Agent 來源的對話才有(raychiutw/purrdr.host#447),此時沒有 delivery、submit_confirmed 與 enter_sent。
        public var outcome: AgentActionOutcome?

        public init(requestId: String, delivery: String? = nil, submitConfirmed: Bool? = nil, enterSent: Bool? = nil, outcome: AgentActionOutcome? = nil) {
            self.requestId = requestId
            self.delivery = delivery
            self.submitConfirmed = submitConfirmed
            self.enterSent = enterSent
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case delivery
            case submitConfirmed = "submit_confirmed"
            case enterSent = "enter_sent"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// 在主機上的資料夾建立 workspace(herdr workspace.create,不搶桌機焦點)。cwd 必須是主機上存在的絕對路徑資料夾(herdr 遇到不存在的資料夾會改開家目錄，所以主機服務先檢查)。新增聊天 = workspace.create 後對 root pane 送 agent.start。
    public struct WorkspaceCreate: Codable, Sendable, Equatable {
        public var requestId: String
        /// 主機上的絕對路徑。
        public var cwd: String
        /// workspace 名稱;省略時由 herdr 以資料夾名命名。
        public var label: String?

        public init(requestId: String, cwd: String, label: String? = nil) {
            self.requestId = requestId
            self.cwd = cwd
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case cwd
            case label
        }
    }
}

extension HostServiceProtocol {
    /// workspace 已建立;聊天開在 root_pane_id。
    public struct WorkspaceCreateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaceId: String
        public var rootPaneId: String

        public init(requestId: String, workspaceId: String, rootPaneId: String) {
            self.requestId = requestId
            self.workspaceId = workspaceId
            self.rootPaneId = rootPaneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
            case rootPaneId = "root_pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 重新命名 workspace(herdr workspace.rename)。
    public struct WorkspaceRename: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaceId: String
        /// 新名稱，不可空白。
        public var label: String

        public init(requestId: String, workspaceId: String, label: String) {
            self.requestId = requestId
            self.workspaceId = workspaceId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// 已重新命名。
    public struct WorkspaceRenameResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 實際保存的名稱(可能經正規化);沒有時省略。
        public var label: String?

        public init(requestId: String, label: String? = nil) {
            self.requestId = requestId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// 重新命名 tab(herdr tab.rename)。
    public struct TabRename: Codable, Sendable, Equatable {
        public var requestId: String
        public var tabId: String
        /// 新名稱，不可空白。
        public var label: String

        public init(requestId: String, tabId: String, label: String) {
            self.requestId = requestId
            self.tabId = tabId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case tabId = "tab_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// tab 已重新命名。
    public struct TabRenameResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 實際保存的名稱(可能經正規化);沒有時省略。
        public var label: String?

        public init(requestId: String, label: String? = nil) {
            self.requestId = requestId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// 在既有 workspace 新增 tab(herdr tab.create,不搶桌機焦點)。新增聊天 = tab.create 後對 root pane 送 agent.start。workspace 不存在時以 herdr_error 回報(herdr_code workspace_not_found)。
    public struct TabCreate: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaceId: String
        /// tab 名稱,不可空白;省略時由 herdr 以序號命名。
        public var label: String?

        public init(requestId: String, workspaceId: String, label: String? = nil) {
            self.requestId = requestId
            self.workspaceId = workspaceId
            self.label = label
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
            case label
        }
    }
}

extension HostServiceProtocol {
    /// tab 已建立;聊天開在 root_pane_id。
    public struct TabCreateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var tabId: String
        public var rootPaneId: String

        public init(requestId: String, tabId: String, rootPaneId: String) {
            self.requestId = requestId
            self.tabId = tabId
            self.rootPaneId = rootPaneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case tabId = "tab_id"
            case rootPaneId = "root_pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 關閉 tab(herdr tab.close):裡面的 pane 與程序都會停止。關掉 workspace 的最後一個 tab 時,herdr 連 workspace 一起關(實測 herdr 0.9.5:仍回成功、不回錯誤);若那是 herdr 唯一的 workspace,herdr 會另開一個空的新 workspace(新的 workspace_id)。app 要關最後一個 tab 前應先提示使用者「會一併關閉這個 Workspace」。關掉最後一個 tab 會連同 repo 的 worktree workspace 一起關時不關,回報和 workspace.close 相同的錯誤與 open_worktrees;主機送出前先確認,確認不了就不關。tab 不存在時以 herdr_error 回報(herdr_code tab_not_found)。
    public struct TabClose: Codable, Sendable, Equatable {
        public var requestId: String
        public var tabId: String

        public init(requestId: String, tabId: String) {
            self.requestId = requestId
            self.tabId = tabId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case tabId = "tab_id"
        }
    }
}

extension HostServiceProtocol {
    /// tab 已關閉。
    public struct TabCloseResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 關閉 workspace(herdr workspace.close):裡面的 tab、pane 與程序都會停止。不連同 worktree 群組一起關，同 repo 的 worktree workspace 還開著時以 herdr_error 回報(herdr_code workspace_group_close_required),擋住的在 open_worktrees。herdr 0.9.0 之前會一起關掉它們,主機先確認並以同一個錯誤擋下;確認不了就不關。
    public struct WorkspaceClose: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaceId: String

        public init(requestId: String, workspaceId: String) {
            self.requestId = requestId
            self.workspaceId = workspaceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已關閉。
    public struct WorkspaceCloseResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 以 workspace 所在的 git repo 建立 worktree 與分支，開成新的 workspace(herdr worktree.create,不搶桌機焦點)。分支已存在時 herdr 直接 checkout。不在 git repo 裡時以 herdr_error 回報(herdr_code not_git_worktree);主機沒有安裝 git 時另帶 reason git_not_installed。
    public struct WorktreeCreate: Codable, Sendable, Equatable {
        public var requestId: String
        /// 以這個 workspace 的 repo 為底。
        public var workspaceId: String
        /// 分支名稱：不能以 - 開頭，不含空白、控制字元或 ..。
        public var branch: String

        public init(requestId: String, workspaceId: String, branch: String) {
            self.requestId = requestId
            self.workspaceId = workspaceId
            self.branch = branch
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
            case branch
        }
    }
}

extension HostServiceProtocol {
    /// worktree 已建立並開成新的 workspace;聊天開在 root_pane_id。
    public struct WorktreeCreateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var workspaceId: String
        public var rootPaneId: String

        public init(requestId: String, workspaceId: String, rootPaneId: String) {
            self.requestId = requestId
            self.workspaceId = workspaceId
            self.rootPaneId = rootPaneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case workspaceId = "workspace_id"
            case rootPaneId = "root_pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 在 pane 的 shell 啟動 Agent(herdr agent.start)。新增聊天 = workspace.create 或 worktree.create 後對 root pane 送這個。不接受任意參數：只有 Claude Code 可帶 permission_mode(轉成 --permission-mode),Claude Code 與 Codex 可帶 resume_session,其餘參數只收 args 裡 x-agent-start-arguments 列出的(ADR-0023)。主機服務等 herdr 的時間隨 timeout_ms 延長;Agent 停在啟動問題、pane 不在 shell 提示字元等以 herdr_error 回報(herdr_code 如 agent_not_ready、agent_pane_busy、agent_name_taken)。
    public struct AgentStart: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        /// herdr 的 Agent 名稱：英數字、-、_、.,不能以 - 開頭。
        public var name: String
        /// herdr 的 Agent 種類(herdr agent start --kind,例如 claude、codex),只有小寫英文字母與數字。
        public var kind: String
        public var permissionMode: ClaudePermissionMode?
        /// 啟動 Agent 的參數，旗標與值各占一個元素(例如 ["--model", "opus"]),只收 x-agent-start-arguments 列出的;規則見 x-agent-start-arguments-description。主機服務照順序轉給 herdr(在 permission_mode 之後、resume_session 之前)。
        public var args: [String]?
        /// 續接的 session id(sessions.list 的 id;英數字與 -),只限 claude(轉成 --resume)與 codex(轉成 resume 子指令)。主機服務先確認這個 session 的對話紀錄存在，不在時回 transcript_absent、不啟動(herdr 對不存在的 session 一樣回已啟動，Agent 隨即結束)。
        public var resumeSession: String?
        /// 啟動時指定的模型(raychiutw/purrdr.host#413;welcome.features 有 agent_launch_options 才收)。值只接受 agent.launch_options 清單裡的 models[].value,不在清單回 value_not_offered、不啟動;該 Agent 清單取不到回 launch_options_unsupported。旗標由主機產生:claude --model、codex -m、agy --model。新聊天與續接(resume_session)都可帶,續接是否生效見 agent.launch_options 的 resume。與 args 裡同一個旗標併用回 agent_argument_not_allowed。省略 = 沿用 Agent 自己的預設。
        public var model: String?
        /// 啟動時指定的推理強度(#413)。值只接受所選模型(省略 model 時是 default_model)的 effort_options[].value。旗標由主機產生:claude --effort、codex -c model_reasoning_effort=…(只由主機在這個欄位下產生,args 仍不收 -c)。agy 沒有這個欄位(推理強度在模型名稱裡),帶了回 invalid_message。省略 = 沿用預設。
        public var effort: String?
        /// 等 Agent 就緒的時間;省略時用 herdr 的預設(30 秒)。
        public var timeoutMs: Int?
        /// 送出識別碼，規則同 agent.prompt 的 idempotency_key。
        public var idempotencyKey: String?

        public init(requestId: String, paneId: String, name: String, kind: String, permissionMode: ClaudePermissionMode? = nil, args: [String]? = nil, resumeSession: String? = nil, model: String? = nil, effort: String? = nil, timeoutMs: Int? = nil, idempotencyKey: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.name = name
            self.kind = kind
            self.permissionMode = permissionMode
            self.args = args
            self.resumeSession = resumeSession
            self.model = model
            self.effort = effort
            self.timeoutMs = timeoutMs
            self.idempotencyKey = idempotencyKey
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case name
            case kind
            case permissionMode = "permission_mode"
            case args
            case resumeSession = "resume_session"
            case model
            case effort
            case timeoutMs = "timeout_ms"
            case idempotencyKey = "idempotency_key"
        }
    }
}

extension HostServiceProtocol {
    /// Claude Code 的 --permission-mode。省略時沿用使用者在主機上的設定。
    public enum ClaudePermissionMode: String, Codable, Sendable, CaseIterable {
        case manual
        case acceptEdits
        case plan
        case auto
        case bypassPermissions
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ClaudePermissionMode(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Agent 已在 pane 啟動。herdr 0.9.5 的 agent.start 一律立刻回成功(agent 帶 launch_pending:true,連已信任資料夾也是),不等 Agent 就緒;所以主機服務在 herdr 回成功後輪詢 herdr 的 agent.get,等到 launch_pending 消失(Agent 已就緒)、停在 blocked(例如資料夾尚未被 Claude 信任,要有人在桌機回答)或超過 timeout_ms(省略時 30 秒),再回報最終的 launch_pending。讀不到 Agent 狀態時保守回 true。launch_pending 為 true 時 app 不要立刻送 agent.prompt(會得到 herdr_error:agent_not_ready 或 agent_blocked),應把第一則訊息留在輸入框。agent.prompt 在 Agent 尚未就緒時回 herdr_error(herdr_code agent_not_ready:Agent 還在啟動,herdr 訊息 "is not an active named agent";agent_blocked:Agent 在等互動輸入,例如信任資料夾)。
    public struct AgentStartResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// Agent 是否仍未就緒(見上):false = 已就緒可送 agent.prompt;true = 仍在啟動、停在 blocked 或等待逾時。
        public var launchPending: Bool

        public init(requestId: String, launchPending: Bool) {
            self.requestId = requestId
            self.launchPending = launchPending
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case launchPending = "launch_pending"
        }
    }
}

extension HostServiceProtocol {
    /// 列出過去的 Claude／Codex session,給續接用。帶 cwd:只列那個工作資料夾的(raychiutw/purrdr.host#32;Claude 讀 <設定目錄>/projects/<cwd 轉成的資料夾名>/*.jsonl,Codex 讀 sessions/ 下 session_meta 的 cwd 等於這個資料夾的 rollout,agent_kind 這時必填)。省略 cwd(raychiutw/purrdr.host#412;welcome.features 有 sessions_list_all 才收):列整台主機最近的 session,跨資料夾、跨 Claude 與 Codex(agent_kind 可只選一種),排除目前有 Pane 在跑的(herdr 快照裡出現的 session id)。回 id、最後修改時間、第一則使用者訊息的摘要,以及 agent_kind 與 cwd;依修改時間新到舊，最多 50 筆。
    public struct SessionsList: Codable, Sendable, Equatable {
        public var requestId: String
        /// 絕對路徑。省略 = 整台主機(需 sessions_list_all)。
        public var cwd: String?
        /// 帶 cwd 時必填;整台主機時省略 = Claude 與 Codex 都列。
        public var agentKind: ResumableAgentKind?

        public init(requestId: String, cwd: String? = nil, agentKind: ResumableAgentKind? = nil) {
            self.requestId = requestId
            self.cwd = cwd
            self.agentKind = agentKind
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case cwd
            case agentKind = "agent_kind"
        }
    }
}

extension HostServiceProtocol {
    /// 可以續接 session 的 Agent。
    public enum ResumableAgentKind: String, Codable, Sendable, CaseIterable {
        case claude
        case codex
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ResumableAgentKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 可續接的 session;資料夾不在時是空的。不帶 cwd 時,herdr 暫時讀不到目前開著的 session,清單照常回,但開著的可能沒被排除,`running_unknown` 為 true(已排除時不帶欄位)。
    public struct SessionsListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var sessions: [HistorySession]
        /// true:這次沒能排除 herdr 目前開著的 session,清單裡可能含有正在跑的;沒帶就是已排除。
        public var runningUnknown: Bool?

        public init(requestId: String, sessions: [HistorySession], runningUnknown: Bool? = nil) {
            self.requestId = requestId
            self.sessions = sessions
            self.runningUnknown = runningUnknown
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessions
            case runningUnknown = "running_unknown"
        }
    }
}

extension HostServiceProtocol {
    /// 新增聊天時可選的模型與推理強度,以及預設值(raychiutw/purrdr.host#413;welcome.features 有 agent_launch_options 才收)。唯讀,唯讀裝置也能問。清單只來自主機:Claude = Claude Code 的模型目錄快取;Codex = $CODEX_HOME/models_cache.json 裡 visibility 為 list 的模型;Antigravity = `agy models`(記憶體快取 5 分鐘)。每次現讀(Antigravity 除外),不需要重連就會反映模型更新。
    public struct AgentLaunchOptions: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 的 Agent 種類(claude、codex、agy)。其他種類回 support = unsupported。
        public var kind: String

        public init(requestId: String, kind: String) {
            self.requestId = requestId
            self.kind = kind
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case kind
        }
    }
}

extension HostServiceProtocol {
    /// support = supported 才有可選的清單;unsupported(取不到清單、沒裝、沒登入、種類不認得)時 models 是空的,app 不顯示選擇器、不提供手動輸入。模型的 effort_options 為空代表這個模型沒有推理強度可選(例如 Haiku 4.5、Antigravity 所有模型)。
    public struct AgentLaunchOptionsResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var kind: String
        /// 未來可能增加值,app 要把不認得的當 unsupported。
        public var support: String
        public var models: [LaunchModel]
        /// 不指定時 Agent 會用的模型(models[].value);讀使用者在主機上的設定(~/.claude/settings.json、$CODEX_HOME/config.toml、Antigravity settings.json),設定不在清單裡或讀不到時省略,app 只寫「預設」,不猜。
        public var defaultModel: String?
        public var resume: LaunchResumeSupport
        /// 只有 Claude 會是 true:主機服務的環境或 Claude settings 的 env 設了 CLAUDE_CODE_EFFORT_LEVEL,它的優先序高於 --effort,所以選的推理強度可能不生效;app 啟動後以 agent.controls 讀回實際值。
        public var effortMayBeIgnored: Bool
        /// 啟動時可以選的權限模式(agent.start 的 permission_mode 值),和 support 無關。省略代表這種 Agent 沒有這項設定,或主機服務沒有宣告 launch_permission_modes。這台主機或 Claude 的設定(permissions.disableBypassPermissionsMode)關掉 bypassPermissions 時不列它。未來可能增加值,app 要略過不認得的。
        public var permissionModes: [String]?
        /// 不指定 permission_mode 時會用的權限模式:主機上的 Claude 設定(組織的 managed-settings.json 優先,再來 ~/.claude/settings.json)的 permissions.defaultMode,default 寫成 manual。沒有設定、讀不到或不是 agent.start 收得到的值時省略,app 只寫「預設」,不猜。可能不在 permission_modes 裡:這台主機不讓裝置指定 bypassPermissions,不影響使用者自己的設定。啟動資料夾自己的設定可能蓋過它。
        public var defaultPermissionMode: String?

        public init(requestId: String, kind: String, support: String, models: [LaunchModel], defaultModel: String? = nil, resume: LaunchResumeSupport, effortMayBeIgnored: Bool, permissionModes: [String]? = nil, defaultPermissionMode: String? = nil) {
            self.requestId = requestId
            self.kind = kind
            self.support = support
            self.models = models
            self.defaultModel = defaultModel
            self.resume = resume
            self.effortMayBeIgnored = effortMayBeIgnored
            self.permissionModes = permissionModes
            self.defaultPermissionMode = defaultPermissionMode
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case kind
            case support
            case models
            case defaultModel = "default_model"
            case resume
            case effortMayBeIgnored = "effort_may_be_ignored"
            case permissionModes = "permission_modes"
            case defaultPermissionMode = "default_permission_mode"
        }
    }
}

extension HostServiceProtocol {
    public struct LaunchModel: Codable, Sendable, Equatable {
        /// agent.start 的 model 值。
        public var value: String
        /// 給人看的名稱。
        public var display: String
        /// 不指定推理強度時這個模型的預設(effort_options[].value);已考慮使用者設定。讀不到時省略。
        public var defaultEffort: String?
        public var effortOptions: [LaunchEffort]

        public init(value: String, display: String, defaultEffort: String? = nil, effortOptions: [LaunchEffort]) {
            self.value = value
            self.display = display
            self.defaultEffort = defaultEffort
            self.effortOptions = effortOptions
        }

        private enum CodingKeys: String, CodingKey {
            case value
            case display
            case defaultEffort = "default_effort"
            case effortOptions = "effort_options"
        }
    }
}

extension HostServiceProtocol {
    public struct LaunchEffort: Codable, Sendable, Equatable {
        /// agent.start 的 effort 值。
        public var value: String
        public var display: String
        /// 目錄附的標註(例如 Recommended);沒有就省略。
        public var badge: String?

        public init(value: String, display: String, badge: String? = nil) {
            self.value = value
            self.display = display
            self.badge = badge
        }

        private enum CodingKeys: String, CodingKey {
            case value
            case display
            case badge
        }
    }
}

extension HostServiceProtocol {
    /// 續接(resume_session)時,帶 model 或 effort 是否真的生效(以真實 Agent 實測為準)。false 時續接帶那個欄位回 launch_options_unsupported,app 不顯示那一列。
    public struct LaunchResumeSupport: Codable, Sendable, Equatable {
        public var model: Bool
        public var effort: Bool

        public init(model: Bool, effort: Bool) {
            self.model = model
            self.effort = effort
        }

        private enum CodingKeys: String, CodingKey {
            case model
            case effort
        }
    }
}

extension HostServiceProtocol {
    /// 唯讀的 git 變更清單(raychiutw/purrdr.host#33):cwd 所在 repo 的工作目錄相對 HEAD 改了哪些檔案。cwd 必須是 herdr session.snapshot 當下回報的 Agent 工作目錄;以程序內函式庫讀取，不執行 git 或任何 filter 程式(所以不套用 clean／smudge 與換行轉換)。
    public struct GitStatus: Codable, Sendable, Equatable {
        public var requestId: String
        public var cwd: String

        public init(requestId: String, cwd: String) {
            self.requestId = requestId
            self.cwd = cwd
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case cwd
        }
    }
}

extension HostServiceProtocol {
    /// 變更的檔案，依路徑排序。
    public struct GitStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 目前分支的短名稱;detached HEAD 時省略。
        public var branch: String?
        public var files: [GitFileChange]
        /// 為 true 時 cwd 所在的工作目錄項目太多，還沒 git add 的新檔沒有找完，清單可能有缺;已經加進 index 或在 HEAD 裡的一定都在。找完時省略。
        public var incomplete: Bool?

        public init(requestId: String, branch: String? = nil, files: [GitFileChange], incomplete: Bool? = nil) {
            self.requestId = requestId
            self.branch = branch
            self.files = files
            self.incomplete = incomplete
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case branch
            case files
            case incomplete
        }
    }
}

extension HostServiceProtocol {
    /// 一個變更的檔案;path 相對 repo 根目錄，以 / 分隔。
    public struct GitFileChange: Codable, Sendable, Equatable {
        public var path: String
        public var change: GitChangeKind
        /// 改名時原本的路徑(welcome.features 有 git_renames 才會帶):與 HEAD 有、工作目錄沒有了的檔案內容完全相同的新檔。原本的路徑仍照舊另列一項 deleted;改名又改內容的不算,不帶。
        public var renamedFrom: String?

        public init(path: String, change: GitChangeKind, renamedFrom: String? = nil) {
            self.path = path
            self.change = change
            self.renamedFrom = renamedFrom
        }

        private enum CodingKeys: String, CodingKey {
            case path
            case change
            case renamedFrom = "renamed_from"
        }
    }
}

extension HostServiceProtocol {
    /// 相對 HEAD:added 已加入 index 的新檔、modified 內容不同、deleted 工作目錄沒有了、untracked 沒加入 index 也沒被 .gitignore 排除的新檔。
    public enum GitChangeKind: String, Codable, Sendable, CaseIterable {
        case added
        case modified
        case deleted
        case untracked
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = GitChangeKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 唯讀的 git diff(主機服務自己讀 repo,主機沒有安裝 git 也能用;工作目錄相對 HEAD 的 unified diff,前後 3 行)。cwd 規則同 git.status;帶 path 時只回這個檔案(必須是變更清單裡的路徑)。
    public struct GitDiff: Codable, Sendable, Equatable {
        public var requestId: String
        public var cwd: String
        /// 相對 repo 根目錄的路徑，以 / 分隔。
        public var path: String?

        public init(requestId: String, cwd: String, path: String? = nil) {
            self.requestId = requestId
            self.cwd = cwd
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case cwd
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 每個變更檔案的 diff。所有 diff 文字合計超過 x-maximum-file-size 時，之後的檔案只列路徑並標 truncated。
    public struct GitDiffResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var files: [GitFileDiff]
        public var truncated: Bool
        /// 為 true 時 cwd 所在的工作目錄項目太多，還沒 git add 的新檔沒有找完，files 可能有缺;已經加進 index 或在 HEAD 裡的一定都在。找完時省略。
        public var incomplete: Bool?

        public init(requestId: String, files: [GitFileDiff], truncated: Bool, incomplete: Bool? = nil) {
            self.requestId = requestId
            self.files = files
            self.truncated = truncated
            self.incomplete = incomplete
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case files
            case truncated
            case incomplete
        }
    }
}

extension HostServiceProtocol {
    /// 一個檔案的 diff;沒有 diff 文字時 omitted 說明原因。
    public struct GitFileDiff: Codable, Sendable, Equatable {
        public var path: String
        public var change: GitChangeKind
        /// unified diff 的 hunk(@@ 開頭，不含 ---／+++ 檔頭)。
        public var diff: String?
        public var omitted: GitDiffOmitted?
        /// 同 GitFileChange 的 renamed_from。
        public var renamedFrom: String?
        /// omitted 是 too_large 而且算得出來時,增加了幾行。
        public var addedLines: Int?
        /// omitted 是 too_large 而且算得出來時,刪除了幾行。
        public var removedLines: Int?
        /// omitted 是 too_large 而檔案本身太大、算不出差幾行時是 true。too_large 而沒有這個欄位也沒有行數,是主機較舊、沒有說。
        public var linesUnknown: Bool?
        /// 檔案本身超過 x-maximum-file-size 時實際幾 bytes(現在的內容;現在的沒有超過時是最後一次 commit 的)。
        public var size: Int?

        public init(path: String, change: GitChangeKind, diff: String? = nil, omitted: GitDiffOmitted? = nil, renamedFrom: String? = nil, addedLines: Int? = nil, removedLines: Int? = nil, linesUnknown: Bool? = nil, size: Int? = nil) {
            self.path = path
            self.change = change
            self.diff = diff
            self.omitted = omitted
            self.renamedFrom = renamedFrom
            self.addedLines = addedLines
            self.removedLines = removedLines
            self.linesUnknown = linesUnknown
            self.size = size
        }

        private enum CodingKeys: String, CodingKey {
            case path
            case change
            case diff
            case omitted
            case renamedFrom = "renamed_from"
            case addedLines = "added_lines"
            case removedLines = "removed_lines"
            case linesUnknown = "lines_unknown"
            case size
        }
    }
}

extension HostServiceProtocol {
    /// binary 二進位檔(含 NUL 或不是 UTF-8);too_large 超過 x-maximum-file-size 或總量已達上限(差多少看 added_lines、removed_lines、lines_unknown 與 size);excluded 路徑在 x-excluded-file-locations 排除清單。
    public enum GitDiffOmitted: String, Codable, Sendable, CaseIterable {
        case binary
        case tooLarge = "too_large"
        case excluded
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = GitDiffOmitted(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Send When Done 佇列(raychiutw/purrdr.host#30):主機服務的 Agent 觀察者在 Agent 從 working 變成 idle／done 時送出佇列的第一則(經 expected_session 比對)。帶 pane_id 時只回這個 pane。其他 Agent 來源的對話同樣能排(raychiutw/purrdr.host#447),只給 hello 帶 accepts_agent_sources 的連線。
    public struct QueueList: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String?

        public init(requestId: String, paneId: String? = nil) {
            self.requestId = requestId
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 有排隊訊息的 pane 的佇列。
    public struct QueueListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var queues: [PaneQueue]

        public init(requestId: String, queues: [PaneQueue]) {
            self.requestId = requestId
            self.queues = queues
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case queues
        }
    }
}

extension HostServiceProtocol {
    /// 一個 pane 的佇列，依送出順序。
    public struct PaneQueue: Codable, Sendable, Equatable {
        public var paneId: String
        public var items: [QueuedPrompt]
        public var paused: QueuePause?

        public init(paneId: String, items: [QueuedPrompt], paused: QueuePause? = nil) {
            self.paneId = paneId
            self.items = items
            self.paused = paused
        }

        private enum CodingKeys: String, CodingKey {
            case paneId = "pane_id"
            case items
            case paused
        }
    }
}

extension HostServiceProtocol {
    /// 排隊的一則訊息。
    public struct QueuedPrompt: Codable, Sendable, Equatable {
        public var itemId: String
        public var text: String
        public var expectedSession: String

        public init(itemId: String, text: String, expectedSession: String) {
            self.itemId = itemId
            self.text = text
            self.expectedSession = expectedSession
        }

        private enum CodingKeys: String, CodingKey {
            case itemId = "item_id"
            case text
            case expectedSession = "expected_session"
        }
    }
}

extension HostServiceProtocol {
    /// 佇列暫停的原因。session_changed:要送出時 pane 的 Agent session 已不是第一則的 expected_session,沒有送出;remove 或 reorder 換掉第一則後解除(add 加在後面不解除),下次 Agent 做完再試。unconfirmed:第一則送出了但無法證明有沒有送達(只有其他 Agent 來源,#447),留在佇列、不自動重送,解除方式相同。
    public enum QueuePause: String, Codable, Sendable, CaseIterable {
        case sessionChanged = "session_changed"
        case unconfirmed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = QueuePause(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 排一則訊息到 pane 的佇列尾端;expected_session 必填(送出前比對，對象換了就不送)。每個 pane 最多 20 則(超過回 queue_full),每則最多 64 KiB(UTF-8)。佇列存在狀態資料夾，主機服務重啟後還在;稽核不記內容。其他 Agent 來源的對話(#447)要有 send 能力,排入時就比對 expected_session,不符回 pane_changed。
    public struct QueueAdd: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var text: String
        public var expectedSession: String

        public init(requestId: String, paneId: String, text: String, expectedSession: String) {
            self.requestId = requestId
            self.paneId = paneId
            self.text = text
            self.expectedSession = expectedSession
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case text
            case expectedSession = "expected_session"
        }
    }
}

extension HostServiceProtocol {
    /// 已排入佇列。
    public struct QueueAddResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var itemId: String

        public init(requestId: String, itemId: String) {
            self.requestId = requestId
            self.itemId = itemId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case itemId = "item_id"
        }
    }
}

extension HostServiceProtocol {
    /// 從佇列刪除一則;不在佇列裡回 queue_item_unknown。
    public struct QueueRemove: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var itemId: String

        public init(requestId: String, paneId: String, itemId: String) {
            self.requestId = requestId
            self.paneId = paneId
            self.itemId = itemId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case itemId = "item_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已刪除。
    public struct QueueRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 重排佇列:item_ids 必須恰好是目前佇列的所有 item_id(換順序);否則回 queue_item_unknown。
    public struct QueueReorder: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        public var itemIds: [String]

        public init(requestId: String, paneId: String, itemIds: [String]) {
            self.requestId = requestId
            self.paneId = paneId
            self.itemIds = itemIds
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case itemIds = "item_ids"
        }
    }
}

extension HostServiceProtocol {
    /// 已重排。
    public struct QueueReorderResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 某個 pane 的佇列變了(新增、刪除、重排、送出或暫停),推給所有連線。sent_item_id:這次變更是因為這則已送出。
    public struct QueueChanged: Codable, Sendable, Equatable {
        public var queue: PaneQueue
        public var sentItemId: String?

        public init(queue: PaneQueue, sentItemId: String? = nil) {
            self.queue = queue
            self.sentItemId = sentItemId
        }

        private enum CodingKeys: String, CodingKey {
            case queue
            case sentItemId = "sent_item_id"
        }
    }
}

extension HostServiceProtocol {
    /// 一個過去的 session。
    public struct HistorySession: Codable, Sendable, Equatable {
        /// session id,可直接當 agent.start 的 resume_session。
        public var id: String
        /// 對話紀錄最後修改時間(RFC 3339 UTC)。
        public var modified: String
        /// 第一則使用者訊息，空白合併後截到 120 字;找不到時省略。
        public var summary: String?
        /// 這個 session 是哪種 Agent 的(#412;0.28.0 起一律帶)。
        public var agentKind: ResumableAgentKind?
        /// 這個 session 的工作資料夾,讀自對話紀錄裡的 cwd(不由資料夾名稱反推;#412,0.28.0 起帶)。整台主機模式讀不到 cwd 的 session 不列出;帶 cwd 查詢時是請求的 cwd。
        public var cwd: String?

        public init(id: String, modified: String, summary: String? = nil, agentKind: ResumableAgentKind? = nil, cwd: String? = nil) {
            self.id = id
            self.modified = modified
            self.summary = summary
            self.agentKind = agentKind
            self.cwd = cwd
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case modified
            case summary
            case agentKind = "agent_kind"
            case cwd
        }
    }
}

extension HostServiceProtocol {
    /// 開一條 Agent 事件串流(herdr events.subscribe)。herdr 接受後回 events.subscribe.result,之後以 events.event 推送，直到 events.ended 或 events.unsubscribe。事件只是「該重讀了」的訊號，對帳用 agents.list。
    public struct EventsSubscribe: Codable, Sendable, Equatable {
        public var requestId: String
        /// 串流識別碼(app 自訂，同一條連線內不可重複);這條串流的訊息都帶它。
        public var streamId: String
        public var subscriptions: [EventSubscription]

        public init(requestId: String, streamId: String, subscriptions: [EventSubscription]) {
            self.requestId = requestId
            self.streamId = streamId
            self.subscriptions = subscriptions
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case subscriptions
        }
    }
}

extension HostServiceProtocol {
    /// 一筆 herdr 事件訂閱。herdr 不認得的事件或不存在的 Pane 會讓整個訂閱被拒(herdr_error)。例外:hello 帶 accepts_agent_sources 的連線可以訂 agent_sources.changed(由主機服務產生,不經 herdr,沒有 herdr 也能訂):其他來源的 Agent 或來源狀態變了就推一則同名事件,app 重讀 agents.list。它要自己一條串流,與 herdr 的事件混在同一個請求回 invalid_message。
    public struct EventSubscription: Codable, Sendable, Equatable {
        /// herdr 的訂閱型別，例如 pane.agent_status_changed、workspace.created。
        public var event: String
        /// pane.agent_status_changed 必填;其他型別不帶。
        public var paneId: String?

        public init(event: String, paneId: String? = nil) {
            self.event = event
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case event
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 接受了訂閱。此後的變化才會推送;之前的要靠 agents.list 對帳。
    public struct EventsSubscribeResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 推送的一個事件(沒有 request_id)。
    public struct SubscribedEvent: Codable, Sendable, Equatable {
        public var streamId: String
        /// herdr 事件的 wire 名稱，例如 pane.agent_status_changed、workspace_closed。
        public var event: String
        /// 事件指名 Pane 時才有。
        public var paneId: String?

        public init(streamId: String, event: String, paneId: String? = nil) {
            self.streamId = streamId
            self.event = event
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case event
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 事件串流在主機端結束(沒有 request_id)。有 code 表示失敗;herdr 的 events_lost 是 code herdr_error 加 herdr_code events_lost,app 重新訂閱並對帳。app 跟不上、這個訂閱待送超過 1,000 則或 8 MiB 時，主機服務丟掉待送的一般事件(Agent 等核准的狀態變化不丟)並以同一組 code／herdr_code 結束(0.56.0 起,raychiutw/purrdr.host#125)。
    public struct EventsEnded: Codable, Sendable, Equatable {
        public var streamId: String
        public var code: ErrorCode?
        /// 給開發者看的說明。
        public var message: String?
        /// code 是 herdr_error 時，herdr 原本的錯誤碼。
        public var herdrCode: String?

        public init(streamId: String, code: ErrorCode? = nil, message: String? = nil, herdrCode: String? = nil) {
            self.streamId = streamId
            self.code = code
            self.message = message
            self.herdrCode = herdrCode
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case code
            case message
            case herdrCode = "herdr_code"
        }
    }
}

extension HostServiceProtocol {
    /// 關閉一條事件串流，主機服務關掉對應的 herdr 訂閱。不認得的串流識別碼也回成功。
    public struct EventsUnsubscribe: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 事件串流已關閉，之後不再有這條串流的訊息。
    public struct EventsUnsubscribeResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 列出主機上一個資料夾裡的子資料夾名稱(0.12.0 起,raychiutw/purrdr.host#26):給 HTTPS 主機的新增聊天瀏覽資料夾。只回資料夾名稱，絕不回檔案或檔案內容。唯讀，唯讀裝置也可用。主機服務解析 symlink 後再比對排除清單(x-excluded-file-locations)與主機服務資料夾:資料夾本身在排除清單就拒絕(directory_not_allowed),排除的子項目不列出。資料夾不存在或不是資料夾回 directory_not_found,讀不了回 directory_unreadable,path 不是絕對路徑或含 . 或 .. 段落回 invalid_message。~ 由 app 以 welcome 的 home_directory 換成路徑，主機服務不展開。
    public struct DirectoryList: Codable, Sendable, Equatable {
        public var requestId: String
        /// 主機上的絕對路徑(不可含 . 或 .. 段落)。
        public var path: String
        /// true 時回應多帶 entries(檔案與資料夾，含大小與修改時間;raychiutw/purrdr.host#171);省略或 false 與舊版相同，不回 entries、不回任何檔案名稱。舊版主機忽略這個欄位，所以 app 以回應有沒有 entries 判斷主機支不支援。
        public var includeFiles: Bool?

        public init(requestId: String, path: String, includeFiles: Bool? = nil) {
            self.requestId = requestId
            self.path = path
            self.includeFiles = includeFiles
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case includeFiles = "include_files"
        }
    }
}

extension HostServiceProtocol {
    /// 子資料夾名稱(0.12.0 起):含隱藏(點開頭)資料夾，不分大小寫排序;指向資料夾的 symlink 以解析後的目標判斷,目標在排除清單就不列。超過 1000 筆時只回前面的，truncated 為 true。請求帶 include_files 時另有 entries(raychiutw/purrdr.host#171):資料夾與檔案混合、不分大小寫排序(同名時以原樣比大小寫)，上限同樣 1000 筆(超過時 truncated 為 true);排除清單(x-excluded-file-locations，含 .env、.git/config、憑證)與主機服務資料夾底下的項目一律不列(檔案也一樣，路徑以解析 symlink 後的目標再比對一次)。symlink 以解析後的目標判斷:指向檔案就當檔案(size、modified_at 取目標的)，指向資料夾就當資料夾，目標不存在、讀不了或在排除清單就不列;符號連結本身不另外標示。Windows 與 POSIX 規則相同(路徑分隔符號依主機;排除清單不分大小寫)。
    public struct DirectoryListResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 原樣回傳要求的 path(不解析 symlink)。
        public var path: String
        /// 子資料夾的名稱(不含路徑)。
        public var directories: [String]
        /// 項目多於上限(或資料夾大到只掃了前面一段)，directories 與 entries 只含排序後的前面一段。
        public var truncated: Bool
        /// 請求帶 include_files 才有:資料夾與檔案(directories 仍照舊只含資料夾，舊 app 不受影響)。
        public var entries: [DirectoryEntry]?

        public init(requestId: String, path: String, directories: [String], truncated: Bool, entries: [DirectoryEntry]? = nil) {
            self.requestId = requestId
            self.path = path
            self.directories = directories
            self.truncated = truncated
            self.entries = entries
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case directories
            case truncated
            case entries
        }
    }
}

extension HostServiceProtocol {
    /// 資料夾裡的一個項目(raychiutw/purrdr.host#171)。
    public struct DirectoryEntry: Codable, Sendable, Equatable {
        /// 名稱(不含路徑)。
        public var name: String
        public var isDirectory: Bool
        /// 檔案大小(bytes);資料夾省略。
        public var size: Int?
        /// 修改時間(epoch 毫秒);檔案系統讀不到時省略。
        public var modifiedAt: Int?
        /// 這個項目本身是 symlink 時為 true,否則省略;name、is_directory、size、modified_at 仍是解析後目標的值(symlink 目標不存在或在排除清單的項目不列)。
        public var isSymlink: Bool?

        public init(name: String, isDirectory: Bool, size: Int? = nil, modifiedAt: Int? = nil, isSymlink: Bool? = nil) {
            self.name = name
            self.isDirectory = isDirectory
            self.size = size
            self.modifiedAt = modifiedAt
            self.isSymlink = isSymlink
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case isDirectory = "is_directory"
            case size
            case modifiedAt = "modified_at"
            case isSymlink = "is_symlink"
        }
    }
}

extension HostServiceProtocol {
    /// 主機檔案管理(raychiutw/purrdr.host#295、ADR-0031)的第一個訊息:查這台主機目前允許的根目錄。唯讀，唯讀裝置也可用。允許的根目錄只能在主機上以 purrdr file-roots 指令增減，協定裡沒有任何能改根目錄的訊息。files.* 全部訊息只在 welcome.features 有 file_management 時才可用;沒有旗標的主機服務不認得，app 自行降級。files.* 與既有的 file.stat／file.read(主機取檔，只限 Agent 碰過的路徑)是兩種權限、兩套範圍。
    public struct FilesRoots: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 允許的根目錄清單(解析 symlink 後的實際路徑，依設定順序)與本主機的檔案管理上限。沒有設定檔時只有預設根目錄(使用者家目錄;Windows 為使用者資料夾，is_default 為 true);使用者在主機上把預設根目錄移除後清單可以是空的(此時所有 files.* 路徑都回 files_out_of_scope)。add_command_example 是一行可拷貝的設定指令範例(app 原樣顯示，路徑部分是佔位文字)。
    public struct FilesRootsResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var roots: [FilesRoot]
        /// 例如 purrdr file-roots add /path/to/folder(Windows 為 purrdr file-roots add D:\)。
        public var addCommandExample: String
        public var limits: FilesLimits

        public init(requestId: String, roots: [FilesRoot], addCommandExample: String, limits: FilesLimits) {
            self.requestId = requestId
            self.roots = roots
            self.addCommandExample = addCommandExample
            self.limits = limits
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case roots
            case addCommandExample = "add_command_example"
            case limits
        }
    }
}

extension HostServiceProtocol {
    /// 一個允許的根目錄。
    public struct FilesRoot: Codable, Sendable, Equatable {
        /// 解析 symlink 後的絕對路徑。
        public var path: String
        /// true 表示這是預設根目錄(使用者家目錄)，不是使用者另外加的。
        public var isDefault: Bool

        public init(path: String, isDefault: Bool) {
            self.path = path
            self.isDefault = isDefault
        }

        private enum CodingKeys: String, CodingKey {
            case path
            case isDefault = "is_default"
        }
    }
}

extension HostServiceProtocol {
    /// 主機端的硬上限(app 的額度規則，例如直連 200 MiB、中繼 10／50 MiB，由 app 自己判斷)。單位 bytes 或筆數。
    public struct FilesLimits: Codable, Sendable, Equatable {
        /// files.list 單頁最多幾筆(請求的 limit 超過時以此為準)。
        public var listPageSize: Int
        /// files.download 單次最多回多少 bytes(原始內容，不含 base64)。
        public var downloadChunkBytes: Int
        /// files.text.read／files.text.write 的文字檔上限(1 MiB)。
        public var textMaximumBytes: Int
        /// 主機端單檔硬上限，超過的檔案 files.download 回 files_too_large。
        public var fileMaximumBytes: Int

        public init(listPageSize: Int, downloadChunkBytes: Int, textMaximumBytes: Int, fileMaximumBytes: Int) {
            self.listPageSize = listPageSize
            self.downloadChunkBytes = downloadChunkBytes
            self.textMaximumBytes = textMaximumBytes
            self.fileMaximumBytes = fileMaximumBytes
        }

        private enum CodingKeys: String, CodingKey {
            case listPageSize = "list_page_size"
            case downloadChunkBytes = "download_chunk_bytes"
            case textMaximumBytes = "text_maximum_bytes"
            case fileMaximumBytes = "file_maximum_bytes"
        }
    }
}

extension HostServiceProtocol {
    /// 列出允許根目錄內一個資料夾的項目(名稱、類型、大小、修改時間，不含內容)。唯讀。path 必須是絕對路徑;.. 與 . 段落由主機先正規化，symlink(Windows 含 junction)解析後再比對根目錄，指到根目錄外回 files_out_of_scope。排除清單(x-excluded-file-locations 與主機服務資料夾)的項目直接不列;path 本身在排除清單或不存在都回 files_not_found(對外同碼)，path 不是資料夾回 files_not_directory。結果不分大小寫排序(同名以原樣比大小寫)，資料夾與檔案混合;以 cursor 分頁。
    public struct FilesList: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        /// 上一頁回的 next_cursor(不透明字串);省略表示第一頁。
        public var cursor: String?
        /// 單頁筆數;省略或超過 limits.list_page_size 時用上限。
        public var limit: Int?

        public init(requestId: String, path: String, cursor: String? = nil, limit: Int? = nil) {
            self.requestId = requestId
            self.path = path
            self.cursor = cursor
            self.limit = limit
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case cursor
            case limit
        }
    }
}

extension HostServiceProtocol {
    /// 一頁項目。next_cursor 省略表示沒有下一頁。項目沿用 DirectoryEntry(symlink 以解析後的目標判斷，目標在根目錄外或排除清單就不列)。
    public struct FilesListResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 原樣回傳要求的 path。
        public var path: String
        public var entries: [DirectoryEntry]
        public var nextCursor: String?

        public init(requestId: String, path: String, entries: [DirectoryEntry], nextCursor: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.entries = entries
            self.nextCursor = nextCursor
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case entries
            case nextCursor = "next_cursor"
        }
    }
}

extension HostServiceProtocol {
    /// 分塊下載允許根目錄內任意一般檔案(不限 Agent 碰過的)。唯讀。每次讀 offset 起最多 length bytes(不超過 limits.download_chunk_bytes)。version 是主機定義的不透明字串(由檔案大小與修改時間組成):第一塊(offset 0)不帶，主機在回應帶目前版本;之後每塊都帶，檔案在下載中途被改(版本不同)回 files_version_mismatch，app 重新下載。主機端不保留下載狀態(每塊獨立檢查範圍並開檔)，所以取消只要不再送下一塊。檔案超過 limits.file_maximum_bytes 回 files_too_large;path 是資料夾回 files_not_file。
    public struct FilesDownload: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var offset: Int
        public var length: Int
        /// 上一塊回報的版本;第一塊省略。
        public var version: String?

        public init(requestId: String, path: String, offset: Int, length: Int, version: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.offset = offset
            self.length = length
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case offset
            case length
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 一塊內容。bytes 是標準 base64(超過檔尾時為空);size 與 version 是這一塊讀取當下檔案的大小與版本;offset 加上實際讀到的長度到達 size 時 end_of_file 為 true。
    public struct FilesDownloadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var offset: Int
        public var bytes: String
        public var size: Int
        public var version: String
        public var endOfFile: Bool

        public init(requestId: String, path: String, offset: Int, bytes: String, size: Int, version: String, endOfFile: Bool) {
            self.requestId = requestId
            self.path = path
            self.offset = offset
            self.bytes = bytes
            self.size = size
            self.version = version
            self.endOfFile = endOfFile
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case offset
            case bytes
            case size
            case version
            case endOfFile = "end_of_file"
        }
    }
}

extension HostServiceProtocol {
    /// 永久刪除(沒有垃圾桶)檔案或資料夾(遞迴)。寫入類。批次:paths 每一項各自處理，各自在 results 回報成功或失敗，某一項失敗不影響其他項。dry_run 為 true 時什麼都不刪，只在 results 回報每一項的 files(檔案數)與 directories(資料夾數，不含自己;檔案為 0)，給 app 刪除前請使用者確認;dry_run 仍是寫入類訊息(唯讀裝置被拒)。不能刪除允許根目錄本身(回 files_out_of_scope)。
    public struct FilesDelete: Codable, Sendable, Equatable {
        public var requestId: String
        public var paths: [String]
        public var dryRun: Bool?

        public init(requestId: String, paths: [String], dryRun: Bool? = nil) {
            self.requestId = requestId
            self.paths = paths
            self.dryRun = dryRun
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paths
            case dryRun = "dry_run"
        }
    }
}

extension HostServiceProtocol {
    /// 每一項各自的結果，順序同請求。
    public struct FilesDeleteResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var results: [FilesItemResult]

        public init(requestId: String, results: [FilesItemResult]) {
            self.requestId = requestId
            self.results = results
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case results
        }
    }
}

extension HostServiceProtocol {
    /// 批次動作(files.delete、files.move、files.copy)一個項目的結果。ok 為 false 時 error_code 是失敗原因(穩定字串，files_* 之一)。destination_path 只有 move／copy 成功時有(實際落地的路徑);conflict 是 skipped 時 ok 為 true、沒有 destination_path,來源原封不動。files 與 directories 只有 files.delete 的 dry_run 有;deleted 與 remaining 只有 files.delete 沒有刪完(ok 為 false、不是 dry_run)時有。
    public struct FilesItemResult: Codable, Sendable, Equatable {
        /// 原樣回傳請求的路徑。
        public var path: String
        public var ok: Bool
        public var errorCode: ErrorCode?
        /// 同 ErrorMessage 的 reason。
        public var errorReason: ErrorReason?
        public var destinationPath: String?
        public var files: Int?
        public var directories: Int?
        public var conflict: FileConflictResult?
        /// 已經刪掉的;都是 0 是什麼都沒刪。沒有這欄是不知道(數不出來,或主機服務較舊)。
        public var deleted: FilesCount?
        /// 還留著的;都是 0 是裡面清空了,只剩資料夾自己。沒有這欄是不知道:數不出來、裡面有受保護的項目而沒有數、項目本來就不在,或主機服務較舊。再送一次 files.delete 會接著刪。
        public var remaining: FilesCount?

        public init(path: String, ok: Bool, errorCode: ErrorCode? = nil, errorReason: ErrorReason? = nil, destinationPath: String? = nil, files: Int? = nil, directories: Int? = nil, conflict: FileConflictResult? = nil, deleted: FilesCount? = nil, remaining: FilesCount? = nil) {
            self.path = path
            self.ok = ok
            self.errorCode = errorCode
            self.errorReason = errorReason
            self.destinationPath = destinationPath
            self.files = files
            self.directories = directories
            self.conflict = conflict
            self.deleted = deleted
            self.remaining = remaining
        }

        private enum CodingKeys: String, CodingKey {
            case path
            case ok
            case errorCode = "error_code"
            case errorReason = "error_reason"
            case destinationPath = "destination_path"
            case files
            case directories
            case conflict
            case deleted
            case remaining
        }
    }
}

extension HostServiceProtocol {
    /// 一個項目的檔案與資料夾數,不含這個資料夾自己;項目本身是檔案或連結時算 1 個檔案。連結算檔案,不看它指到的東西。
    public struct FilesCount: Codable, Sendable, Equatable {
        public var files: Int
        public var directories: Int

        public init(files: Int, directories: Int) {
            self.files = files
            self.directories = directories
        }

        private enum CodingKeys: String, CodingKey {
            case files
            case directories
        }
    }
}

extension HostServiceProtocol {
    /// 在原資料夾內重新命名檔案或資料夾。寫入類。new_name 只能是單一名稱(不含路徑分隔符號、不是 . 或 ..);同資料夾已有同名項目而且沒帶 on_conflict 時回 files_already_exists(不覆蓋)。
    public struct FilesRename: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var newName: String
        /// 同資料夾已有同名項目時怎麼處理(welcome.features 有 file_conflicts);沒帶就是拒絕。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, path: String, newName: String, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.path = path
            self.newName = newName
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case newName = "new_name"
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    public struct FilesRenameResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 原樣回傳請求的路徑。
        public var path: String
        /// 改名後的路徑;conflict 是 skipped 時沒有改名,和 path 相同。
        public var newPath: String
        public var conflict: FileConflictResult?

        public init(requestId: String, path: String, newPath: String, conflict: FileConflictResult? = nil) {
            self.requestId = requestId
            self.path = path
            self.newPath = newPath
            self.conflict = conflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case newPath = "new_path"
            case conflict
        }
    }
}

extension HostServiceProtocol {
    /// 在允許根目錄內新增資料夾(path 是要新增的資料夾本身，上層資料夾必須已存在，不遞迴建立)。寫入類。已存在(任何類型)回 files_already_exists。
    public struct FilesMkdir: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String

        public init(requestId: String, path: String) {
            self.requestId = requestId
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
        }
    }
}

extension HostServiceProtocol {
    public struct FilesMkdirResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String

        public init(requestId: String, path: String) {
            self.requestId = requestId
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 把 paths 各項移到 destination_directory(同一台主機、同在允許根目錄內，來源與目的可在不同根目錄)。寫入類。批次語意同 files.delete;目的地已有同名項目而且沒帶 on_conflict 時回 files_already_exists(不覆蓋、不合併);不能把資料夾移進它自己底下。
    public struct FilesMove: Codable, Sendable, Equatable {
        public var requestId: String
        public var paths: [String]
        public var destinationDirectory: String
        /// 目的地已有同名項目時怎麼處理,每一項都一樣(welcome.features 有 file_conflicts);沒帶就是拒絕。replace 不會取代同一批前面剛放過去的,後面的回 files_already_exists。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, paths: [String], destinationDirectory: String, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.paths = paths
            self.destinationDirectory = destinationDirectory
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paths
            case destinationDirectory = "destination_directory"
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    public struct FilesMoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var results: [FilesItemResult]

        public init(requestId: String, results: [FilesItemResult]) {
            self.requestId = requestId
            self.results = results
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case results
        }
    }
}

extension HostServiceProtocol {
    /// 把 paths 各項複製到 destination_directory(資料夾遞迴複製);規則同 files.move。寫入類。
    public struct FilesCopy: Codable, Sendable, Equatable {
        public var requestId: String
        public var paths: [String]
        public var destinationDirectory: String
        /// 目的地已有同名項目時怎麼處理,每一項都一樣(welcome.features 有 file_conflicts);沒帶就是拒絕。replace 不會取代同一批前面剛放過去的,後面的回 files_already_exists。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, paths: [String], destinationDirectory: String, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.paths = paths
            self.destinationDirectory = destinationDirectory
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paths
            case destinationDirectory = "destination_directory"
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    public struct FilesCopyResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var results: [FilesItemResult]

        public init(requestId: String, results: [FilesItemResult]) {
            self.requestId = requestId
            self.results = results
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case results
        }
    }
}

extension HostServiceProtocol {
    /// 讀 UTF-8 文字檔(limits.text_maximum_bytes，1 MiB 以內)。唯讀。超過上限回 files_too_large，不是合法 UTF-8 回 files_not_utf8(app 只能提供下載)。
    public struct FilesTextRead: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String

        public init(requestId: String, path: String) {
            self.requestId = requestId
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
        }
    }
}

extension HostServiceProtocol {
    public struct FilesTextReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var text: String
        /// 讀取當下的版本，存檔時帶回 expected_version。
        public var version: String
        public var size: Int

        public init(requestId: String, path: String, text: String, version: String, size: Int) {
            self.requestId = requestId
            self.path = path
            self.text = text
            self.version = version
            self.size = size
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case text
            case version
            case size
        }
    }
}

extension HostServiceProtocol {
    /// 寫 UTF-8 文字檔(1 MiB 以內)，原子(寫同資料夾暫存檔再取代，寫到一半斷線不留半個檔)。寫入類。帶 expected_version:檔案目前版本相同才寫，不同就不寫、回 status version_mismatch 與目前版本(不是錯誤訊息，app 據此提示重新載入)。不帶 expected_version:新增檔案，已存在回 files_already_exists。檔案不存在而帶 expected_version 回 files_not_found。text 超過上限回 files_too_large。
    public struct FilesTextWrite: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var text: String
        public var expectedVersion: String?

        public init(requestId: String, path: String, text: String, expectedVersion: String? = nil) {
            self.requestId = requestId
            self.path = path
            self.text = text
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case text
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// status written:已寫入，version 與 size 是新檔的;version_mismatch:沒寫，version 與 size 是目前檔案的。
    public struct FilesTextWriteResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        public var status: FilesTextWriteStatus
        public var version: String
        public var size: Int

        public init(requestId: String, path: String, status: FilesTextWriteStatus, version: String, size: Int) {
            self.requestId = requestId
            self.path = path
            self.status = status
            self.version = version
            self.size = size
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case status
            case version
            case size
        }
    }
}

extension HostServiceProtocol {
    public enum FilesTextWriteStatus: String, Codable, Sendable, CaseIterable {
        case written
        case versionMismatch = "version_mismatch"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = FilesTextWriteStatus(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Claude 的 slash 清單(raychiutw/purrdr.host#106):給 HTTPS 主機的 slash 選單,對應 app 的 SlashMenuSource(SSH 主機由 app 自己讀 ~/.claude)。主機服務只讀這台主機使用者家目錄的 .claude(不執行任何指令):使用者層的 skills 與 commands、已安裝且啟用的 plugin 的 skills 與 commands(依 plugin.json 宣告的路徑,沒宣告才用預設 skills/、commands/)。只取 frontmatter 的名稱、說明與參數提示,不回檔案內容。內建指令不在這裡,由 app 處理。帶 pane_id(welcome.features 有 slash_list_context,raychiutw/purrdr.host#176)時,主機服務從 herdr snapshot 找出這個 pane 的 agent,多列兩組:專案層(source project:agent 工作資料夾底下 .claude 的 skills、commands 與 settings.json／settings.local.json 的 enabledPlugins,以及 installed_plugins.json 中 projectPath 等於工作資料夾的 plugin 安裝;工作資料夾不往上找 git root;工作資料夾是家目錄的上層或根目錄時不掃專案層;專案的 .claude 就是使用者設定目錄時不重複掃)與 session 層(Claude agent 才有:對話紀錄中最後一次 isInitial 的 skill_listing 加上之後的增量,名稱帶 <plugin>: 的 source 是 plugin,其餘是 session,說明取自 listing 的內容;對話紀錄超過 512 MiB 時讀最後 512 MiB(尾段)、單行超過 2 MiB 的略過,尾段裡找不到 isInitial 時 truncated 為 true)。專案資料夾與對話紀錄都由主機服務從 snapshot 決定,app 不能指定路徑;解析 symlink 後必須在家目錄、Claude 設定目錄或專案資料夾之內,並維持排除清單與主機服務資料夾的限制。pane_id 對不到 herdr 回報的 agent(或 herdr 連不上)時不是錯誤,只回不帶 pane_id 的結果。唯讀，唯讀裝置也可用。沒有家目錄或沒有 .claude 回空清單(不是錯誤)。
    public struct SlashList: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 的 pane id(如 w1:p1),或其他 Agent 來源的 pane id(welcome.features 有 slash_list_sources,#511);省略時行為與舊版完全相同(只有使用者層與 plugin)。
        public var paneId: String?
        /// true 表示 app 看得懂依 Agent 分的清單(welcome.features 有 slash_list_agents,raychiutw/purrdr.host#385):帶 pane_id 且 Pane 是 Codex、Antigravity 時回那個 Agent 自己的 skill,結果帶 agent,項目可能帶 prefix。省略或 false(舊版 app)時一律照舊回 Claude 的清單,不管 Pane 是什麼 Agent。
        public var perAgent: Bool?

        public init(requestId: String, paneId: String? = nil, perAgent: Bool? = nil) {
            self.requestId = requestId
            self.paneId = paneId
            self.perAgent = perAgent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case perAgent = "per_agent"
        }
    }
}

extension HostServiceProtocol {
    /// Claude 的 slash 清單。commands 依序為專案層(source project,帶 pane_id 才有)、使用者層、plugin(依 plugin 名稱)、session 層(source session,帶 pane_id 才有),各組內依名稱排序;同名只留排序在前的,它的說明空白時用被擋掉的同名項補上。最多 2000 筆,更多或掃描量達上限時 truncated 為 true。settings.json 的 enabledPlugins 為 false 的 plugin 不列指令,名稱放在 disabled_plugins(依名稱排序)。
    public struct SlashListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var commands: [SlashCommandEntry]
        /// 已安裝但 enabledPlugins 設成 false 的 plugin 名稱(取自 installed_plugins.json 的 <名稱>@<marketplace>)。
        public var disabledPlugins: [String]
        public var truncated: Bool
        /// 這份清單是哪個 Agent 的(請求帶 per_agent: true 才帶;raychiutw/purrdr.host#385)。沒帶 pane_id 或 Pane 不是 Codex、Antigravity 時一律是 claude_code。codex:~/.codex/skills(含 .system)、~/.agents/skills 與工作資料夾的 .agents/skills,Codex 的 / 選單沒有 skill、skill 以 $ 觸發,所以項目的 prefix 是 $;antigravity:~/.agents/skills、~/.gemini/config/skills 與工作資料夾的 .agents/skills、.agent/skills,frontmatter 的 disable-slash-command 為 true 的不列。這兩種 Agent 的 commands 只有 skill(內建指令由 app 處理),plugin 的 skill 尚無真實錄製、先不列;沒有 skill 時是空清單,不是錯誤。
        public var agent: String?

        public init(requestId: String, commands: [SlashCommandEntry], disabledPlugins: [String], truncated: Bool, agent: String? = nil) {
            self.requestId = requestId
            self.commands = commands
            self.disabledPlugins = disabledPlugins
            self.truncated = truncated
            self.agent = agent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case commands
            case disabledPlugins = "disabled_plugins"
            case truncated
            case agent
        }
    }
}

extension HostServiceProtocol {
    /// 一個 slash 指令(不含開頭的 /)。skill 的名稱取 frontmatter 的 name(沒有時用資料夾名);指令的名稱是相對 commands 資料夾的路徑,/ 換成 :(db/migrate.md 是 db:migrate);plugin 的前面加 <plugin>:。frontmatter 的 user-invocable 為 false 的不列。
    public struct SlashCommandEntry: Codable, Sendable, Equatable {
        public var name: String
        /// frontmatter 的 argument-hint;沒有時省略。
        public var argumentHint: String?
        /// frontmatter 的 description(最多 500 字元);沒有時為空字串。
        public var summary: String
        /// user:~/.claude/skills 或 commands;plugin:已啟用的 plugin(也含 session 的 skill_listing 中帶 <plugin>: 的名稱);project:agent 工作資料夾的 .claude(帶 pane_id 才有);session:只出現在對話紀錄 skill_listing、主機上找不到出處的 skill(帶 pane_id 才有)。
        public var source: String
        /// source 是 plugin 時的 plugin 名稱(取自 plugin.json,沒有時取安裝名稱)。
        public var plugin: String?
        /// 這個項目在 Agent 輸入框的觸發字元(raychiutw/purrdr.host#385,請求帶 per_agent: true 才會有)。省略時是 /;Codex 的 skill 是 $(Codex 的 / 選單沒有 skill)。
        public var prefix: String?

        public init(name: String, argumentHint: String? = nil, summary: String, source: String, plugin: String? = nil, prefix: String? = nil) {
            self.name = name
            self.argumentHint = argumentHint
            self.summary = summary
            self.source = source
            self.plugin = plugin
            self.prefix = prefix
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case argumentHint = "argument_hint"
            case summary
            case source
            case plugin
            case prefix
        }
    }
}

extension HostServiceProtocol {
    /// 主機取檔(raychiutw/purrdr.ios#227):查檔案狀態。只允許 herdr snapshot 目前回報的 Agent 工作目錄之下，或這條連線定位過的對話紀錄裡出現的路徑;主機服務解析 symlink 後再比對工作目錄與排除清單(x-excluded-file-locations)。唯讀，唯讀裝置也可用。
    public struct FileStat: Codable, Sendable, Equatable {
        public var requestId: String
        /// 主機上的絕對路徑(不可含 . 或 .. 段落)。
        public var path: String

        public init(requestId: String, path: String) {
            self.requestId = requestId
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 檔案狀態。status 是 file 時帶版本(內容的 SHA-256)與大小;too_large 只帶大小。
    public struct FileStatResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var status: FileStatus
        public var version: String?
        public var size: Int?
        /// status 是 file 或 too_large 時才有:這個檔案能不能以 files.download 下載(範圍與單檔上限同 files.download)。沒有這個欄位代表主機服務較舊，不知道。
        public var canDownload: Bool?

        public init(requestId: String, status: FileStatus, version: String? = nil, size: Int? = nil, canDownload: Bool? = nil) {
            self.requestId = requestId
            self.status = status
            self.version = version
            self.size = size
            self.canDownload = canDownload
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case status
            case version
            case size
            case canDownload = "can_download"
        }
    }
}

extension HostServiceProtocol {
    /// file:可讀的一般檔案;missing:不存在;not_regular_file:資料夾、FIFO、裝置等;unreadable:沒有權限或讀取失敗;denied:存取規則不允許;too_large:超過 25 MiB。
    public enum FileStatus: String, Codable, Sendable, CaseIterable {
        case file
        case missing
        case notRegularFile = "not_regular_file"
        case unreadable
        case denied
        case tooLarge = "too_large"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = FileStatus(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 依版本讀 offset 起最多 length bytes(每次最多 1 MiB)。從頭讀(offset 0)或還沒有這個檔案的快照時，主機服務先檢查存取規則、把檔案讀成這條連線的快照並比對版本;之後的分塊從快照讀，分塊之間檔案被覆寫也不會拼出兩個版本。版本不符回 file_changed。
    public struct FileRead: Codable, Sendable, Equatable {
        public var requestId: String
        public var path: String
        /// file.stat 回報的版本。
        public var version: String
        public var offset: Int
        public var length: Int

        public init(requestId: String, path: String, version: String, offset: Int, length: Int) {
            self.requestId = requestId
            self.path = path
            self.version = version
            self.offset = offset
            self.length = length
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case version
            case offset
            case length
        }
    }
}

extension HostServiceProtocol {
    /// status 是 file 時帶 offset 與 bytes(標準 base64,超過檔尾時為空);其他狀態同 file.stat,不帶內容。
    public struct FileReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var status: FileStatus
        /// status 是 too_large 時的大小。
        public var size: Int?
        public var offset: Int?
        public var bytes: String?

        public init(requestId: String, status: FileStatus, size: Int? = nil, offset: Int? = nil, bytes: String? = nil) {
            self.requestId = requestId
            self.status = status
            self.size = size
            self.offset = offset
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case status
            case size
            case offset
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 推播外掛代裝(raychiutw/purrdr.ios#261,0.6.0 起):查 herdr 是否已安裝推播外掛(purrdr.push)、這支裝置在這台主機是否已有推播配對(~/.purrdr/push-<device_id>/pairing)、其他已配對裝置數。唯讀，唯讀裝置也可用。
    public struct PushStatus: Codable, Sendable, Equatable {
        public var requestId: String
        /// app 的推播裝置 id(與 SSH 路徑相同):1–64 個小寫英數與 -,不能是 plugin。不合格回 invalid_message。
        public var deviceId: String

        public init(requestId: String, deviceId: String) {
            self.requestId = requestId
            self.deviceId = deviceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
        }
    }
}

extension HostServiceProtocol {
    /// 開啟這支裝置在這台主機的通知：寫入推播配對(與 SSH 路徑相同的 ~/.purrdr/push-<device_id>/pairing,已有就覆寫),外掛還沒安裝就以本機使用者身分執行 herdr plugin install raychiutw/purrdr.host/host-plugin --yes(來源固定，app 不能指定)。0.12.0 起主機服務能直接送推播(回覆的 direct_push 為 true)時只寫配對、不安裝外掛;主機服務不能接手(例如已裝舊版外掛 0.1.0)時行為不變。安裝失敗時還原成寫入前的樣子(原有的配對保留)並回 push_plugin_failed。重送一律代表「以這把 key 重新配對」(覆寫配對檔;外掛已裝就不重裝)。只改靜音請用 push.update_muted。
    public struct PushInstall: Codable, Sendable, Equatable {
        public var requestId: String
        /// app 的推播裝置 id(與 SSH 路徑相同):1–64 個小寫英數與 -,不能是 plugin。不合格回 invalid_message。
        public var deviceId: String
        public var pairing: PushPairing

        public init(requestId: String, deviceId: String, pairing: PushPairing) {
            self.requestId = requestId
            self.deviceId = deviceId
            self.pairing = pairing
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
            case pairing
        }
    }
}

extension HostServiceProtocol {
    /// 中繼模式(0.58.0 起,raychiutw/purrdr.host#219;welcome.features 有 relay_mode 才用):查這台主機有沒有設中繼配對金鑰與連線狀態。唯讀，唯讀裝置也可用。
    public struct RelayStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 改用中繼(welcome.features 有 relay_access 才用,raychiutw/purrdr.host#334、ADR-0032):已核准的裝置經 HTTPS／SSH 讀取自己的中繼資訊。只回給提出請求的裝置本身。它會換出新的長期 app 金鑰,所以是寫入類,唯讀裝置回 read_only_device。**每次讀取都會替這台裝置重新產生 app 金鑰**:取代舊的(主機只存雜湊)、立即更新房間的金鑰清單,舊金鑰立刻失效(正用舊金鑰經中繼連著的連線會被關閉);app 要存下回傳的新金鑰,不要輪詢。主機沒設中繼(或沒啟用中繼模式)時不換金鑰、也不回任何資訊。**經中繼連線送來一律回 invalid_message(不換金鑰、不推清單),只接受 HTTPS 與 SSH 連線**:金鑰要在還能連到主機的另一條路上讀,不能靠中繼自己交換。
    public struct RelayAccess: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 新版 app 不送(改用主機上的設定碼 purrdr relay set，ADR-0032)。舊版 app 的訊息沒有 relay_url，一律回 invalid_message 並提示改用設定碼，所以它無法再靠這個訊息設定中繼。帶 relay_url 時:設定主機中繼金鑰與中繼服務網址(寫入類，唯讀裝置被拒絕;重送代表以這把金鑰重新配對)。主機服務存下金鑰與網址(只有本人可讀)，之後以金鑰直接連上中繼服務。金鑰、網址不合格回 invalid_message。金鑰只寫進主機上的檔案，不記進 log 與稽核紀錄。
    public struct RelayInstall: Codable, Sendable, Equatable {
        public var requestId: String
        public var pairing: RelayPairing

        public init(requestId: String, pairing: RelayPairing) {
            self.requestId = requestId
            self.pairing = pairing
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case pairing
        }
    }
}

extension HostServiceProtocol {
    /// 移除中繼配對金鑰(寫入類，唯讀裝置被拒絕):刪掉主機上的金鑰、清空中繼服務的 app 金鑰清單並斷開中繼連線。原本就沒有設金鑰也算成功。
    public struct RelayRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 中繼配對設定:主機中繼金鑰與中繼服務網址(ADR-0032)。不合格回 invalid_message;沒有 relay_url(舊版 app 只送 ticket_endpoint)也回 invalid_message，請改用設定碼(主機上 purrdr relay set)。多餘的欄位靜默略過。
    public struct RelayPairing: Codable, Sendable, Equatable {
        /// 主機中繼金鑰(64 位小寫 hex);只寫進主機上的檔案，不記進 log 與稽核紀錄。
        public var key: String
        /// 中繼服務網址:https://<網域>[:<埠>]，不帶路徑、query、fragment、帳密與空白。
        public var relayUrl: String?
        /// 已不再使用(後台不再發中繼憑證);舊版 app 仍會送，主機忽略。
        public var ticketEndpoint: String?

        public init(key: String, relayUrl: String? = nil, ticketEndpoint: String? = nil) {
            self.key = key
            self.relayUrl = relayUrl
            self.ticketEndpoint = ticketEndpoint
        }

        private enum CodingKeys: String, CodingKey {
            case key
            case relayUrl = "relay_url"
            case ticketEndpoint = "ticket_endpoint"
        }
    }
}

extension HostServiceProtocol {
    /// 這台主機的中繼狀態。
    public struct RelayStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這台主機設了中繼配對金鑰。
        public var paired: Bool
        /// 中繼模式的狀態(固定字串):not_configured(沒有配對，不連)、disabled(這個主機服務沒有啟用中繼模式，設了配對也不連)、connecting(連線中)、connected(已連上中繼服務)、waiting(失敗，等退避後重試)。app 遇到不認得的值當成連不上。
        public var state: String
        /// 最近一次失敗的錯誤碼(固定字串，不含憑證或任何內容):relay_quota_exhausted、relay_unauthorized(中繼服務拒絕主機中繼金鑰)、relay_ping_timeout、relay_rejected、relay_unreachable;舊版主機服務另有 relay_not_enabled、relay_pairing_invalid、relay_not_provisioned、relay_unavailable、invalid_relay_ticket。沒有失敗時省略。
        public var lastError: String?
        /// 目前經中繼服務連線中的 app 數(最多 3)。
        public var apps: Int
        /// 主機中繼金鑰的雜湊(32 bytes 的 SHA-256，小寫 hex),也是中繼服務上的房間 id。只有雜湊，不含金鑰或網址;沒有配對時省略。
        public var keyHash: String?
        /// 已不再送出(後台不再參與中繼);舊版主機服務才會帶。
        public var updateRequired: Bool?
        /// 已不再送出(同 update_required)。
        public var minRelayVersion: String?
        /// 用量的日期(UTC,YYYY-MM-DD);今天的數字依這個日期歸零。沒有啟用中繼模式時省略。
        public var usageDate: String?
        /// 今天(UTC)經中繼收到的訊息數:中繼轉來的 app 資料框,對應中繼服務(Cloudflare Workers)計費的進入 WebSocket 訊息;協定 ping／pong 與中繼自己發的通知不算。
        public var messagesReceivedToday: Int?
        /// 今天(UTC)主機送出的訊息數:資料框與文字控制訊息(例如 app 金鑰清單),同樣對應進入中繼服務的計費訊息;ping 與關閉框不算。
        public var messagesSentToday: Int?

        public init(requestId: String, paired: Bool, state: String, lastError: String? = nil, apps: Int, keyHash: String? = nil, updateRequired: Bool? = nil, minRelayVersion: String? = nil, usageDate: String? = nil, messagesReceivedToday: Int? = nil, messagesSentToday: Int? = nil) {
            self.requestId = requestId
            self.paired = paired
            self.state = state
            self.lastError = lastError
            self.apps = apps
            self.keyHash = keyHash
            self.updateRequired = updateRequired
            self.minRelayVersion = minRelayVersion
            self.usageDate = usageDate
            self.messagesReceivedToday = messagesReceivedToday
            self.messagesSentToday = messagesSentToday
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paired
            case state
            case lastError = "last_error"
            case apps
            case keyHash = "key_hash"
            case updateRequired = "update_required"
            case minRelayVersion = "min_relay_version"
            case usageDate = "usage_date"
            case messagesReceivedToday = "messages_received_today"
            case messagesSentToday = "messages_sent_today"
        }
    }
}

extension HostServiceProtocol {
    /// 這台裝置的中繼資訊。paired 為 true 時帶 relay_url、room_id、app_key(app_key 是剛換的新金鑰,只回這一次,主機不存明文);主機沒設中繼時 paired 為 false,其餘欄位省略。
    public struct RelayAccessResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這台主機設了中繼配對金鑰且啟用中繼模式。
        public var paired: Bool
        /// 中繼服務網址(https://<網域>[:<埠>])。
        public var relayUrl: String?
        /// 房間 id(主機中繼金鑰的雜湊,同 relay.status 的 key_hash)。
        public var roomId: String?
        /// 這台裝置新的 app 金鑰(64 位小寫 hex);連 /v1/app 時放在 Purrdr-Relay-Key。舊金鑰已失效。
        public var appKey: String?

        public init(requestId: String, paired: Bool, relayUrl: String? = nil, roomId: String? = nil, appKey: String? = nil) {
            self.requestId = requestId
            self.paired = paired
            self.relayUrl = relayUrl
            self.roomId = roomId
            self.appKey = appKey
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paired
            case relayUrl = "relay_url"
            case roomId = "room_id"
            case appKey = "app_key"
        }
    }
}

extension HostServiceProtocol {
    /// 設定完成，帶設定後的中繼狀態(欄位同 relay.status.result;剛設定時 state 通常是 connecting)。
    public struct RelayInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這台主機設了中繼配對金鑰。
        public var paired: Bool
        /// 中繼模式的狀態(固定字串):not_configured(沒有配對，不連)、disabled(這個主機服務沒有啟用中繼模式，設了配對也不連)、connecting(連線中)、connected(已連上中繼服務)、waiting(失敗，等退避後重試)。app 遇到不認得的值當成連不上。
        public var state: String
        /// 最近一次失敗的錯誤碼(固定字串，不含憑證或任何內容):relay_quota_exhausted、relay_unauthorized(中繼服務拒絕主機中繼金鑰)、relay_ping_timeout、relay_rejected、relay_unreachable;舊版主機服務另有 relay_not_enabled、relay_pairing_invalid、relay_not_provisioned、relay_unavailable、invalid_relay_ticket。沒有失敗時省略。
        public var lastError: String?
        /// 目前經中繼服務連線中的 app 數(最多 3)。
        public var apps: Int
        /// 主機中繼金鑰的雜湊(32 bytes 的 SHA-256，小寫 hex),也是中繼服務上的房間 id。只有雜湊，不含金鑰或網址;沒有配對時省略。
        public var keyHash: String?
        /// 已不再送出(後台不再參與中繼);舊版主機服務才會帶。
        public var updateRequired: Bool?
        /// 已不再送出(同 update_required)。
        public var minRelayVersion: String?

        public init(requestId: String, paired: Bool, state: String, lastError: String? = nil, apps: Int, keyHash: String? = nil, updateRequired: Bool? = nil, minRelayVersion: String? = nil) {
            self.requestId = requestId
            self.paired = paired
            self.state = state
            self.lastError = lastError
            self.apps = apps
            self.keyHash = keyHash
            self.updateRequired = updateRequired
            self.minRelayVersion = minRelayVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paired
            case state
            case lastError = "last_error"
            case apps
            case keyHash = "key_hash"
            case updateRequired = "update_required"
            case minRelayVersion = "min_relay_version"
        }
    }
}

extension HostServiceProtocol {
    /// 移除完成，帶移除後的中繼狀態(欄位同 relay.status.result)。
    public struct RelayRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這台主機設了中繼配對金鑰。
        public var paired: Bool
        /// 中繼模式的狀態(固定字串):not_configured(沒有配對，不連)、disabled(這個主機服務沒有啟用中繼模式，設了配對也不連)、connecting(連線中)、connected(已連上中繼服務)、waiting(失敗，等退避後重試)。app 遇到不認得的值當成連不上。
        public var state: String
        /// 最近一次失敗的錯誤碼(固定字串，不含憑證或任何內容):relay_quota_exhausted、relay_unauthorized(中繼服務拒絕主機中繼金鑰)、relay_ping_timeout、relay_rejected、relay_unreachable;舊版主機服務另有 relay_not_enabled、relay_pairing_invalid、relay_not_provisioned、relay_unavailable、invalid_relay_ticket。沒有失敗時省略。
        public var lastError: String?
        /// 目前經中繼服務連線中的 app 數(最多 3)。
        public var apps: Int
        /// 主機中繼金鑰的雜湊(32 bytes 的 SHA-256，小寫 hex),也是中繼服務上的房間 id。只有雜湊，不含金鑰或網址;沒有配對時省略。
        public var keyHash: String?
        /// 已不再送出(後台不再參與中繼);舊版主機服務才會帶。
        public var updateRequired: Bool?
        /// 已不再送出(同 update_required)。
        public var minRelayVersion: String?

        public init(requestId: String, paired: Bool, state: String, lastError: String? = nil, apps: Int, keyHash: String? = nil, updateRequired: Bool? = nil, minRelayVersion: String? = nil) {
            self.requestId = requestId
            self.paired = paired
            self.state = state
            self.lastError = lastError
            self.apps = apps
            self.keyHash = keyHash
            self.updateRequired = updateRequired
            self.minRelayVersion = minRelayVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paired
            case state
            case lastError = "last_error"
            case apps
            case keyHash = "key_hash"
            case updateRequired = "update_required"
            case minRelayVersion = "min_relay_version"
        }
    }
}

extension HostServiceProtocol {
    /// 關閉這支裝置在這台主機的通知：只移除這支裝置的配對資料夾;沒有其他裝置的配對、且外掛是 Purrdr 裝的(~/.purrdr/push-plugin/ 的紀錄)才執行 herdr plugin uninstall purrdr.push。主機服務直接送時沒有安裝紀錄，也就不會執行 uninstall。使用者自己裝的外掛不動。外掛移除失敗回 push_plugin_failed(配對已移除)。
    public struct PushRemove: Codable, Sendable, Equatable {
        public var requestId: String
        /// app 的推播裝置 id(與 SSH 路徑相同):1–64 個小寫英數與 -,不能是 plugin。不合格回 invalid_message。
        public var deviceId: String

        public init(requestId: String, deviceId: String) {
            self.requestId = requestId
            self.deviceId = deviceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
        }
    }
}

extension HostServiceProtocol {
    /// 推播配對檔的內容(app 的 PushPairingFile):主機服務寫成 purrdr-push 1、endpoint=、key=、muted= 各一行。endpoint 必須是 https:// 開頭、不含空白與控制字元;key 是 64 位小寫 hex;muted 不能含控制字元。不合格回 invalid_message。
    public struct PushPairing: Codable, Sendable, Equatable {
        /// 後台 /v1/push 的網址。
        public var endpoint: String
        /// 推播配對密鑰(64 位小寫 hex);只寫進主機上的配對檔，不記進稽核紀錄。
        public var key: String
        /// 這支裝置靜音的聊天(Agent 的 session 值)。
        public var muted: [String]?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#215;welcome.features 有 push_preview 才用):這支裝置開了「帶內容」——「完成」「需要你」的推播多帶 Agent 最後一則回覆的開頭(約 60 字、單行、去 Markdown、過機密偵測;疑似機密就不帶)。對話內容會經過 Purrdr 後台與 Apple 推播伺服器，所以預設關;沒給等同 false。寫成配對檔的 preview=1 一行。
        public var includePreview: Bool?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#246;welcome.features 有 push_shell_done 才用):這支裝置要不要收「純 shell Pane 指令跑完」的完成推播。預設開(沒給等同 true);false 寫成配對檔的 shell_done=off 一行。只管 shell Pane 的完成推播(跑超過約 10 秒的指令回到 shell,固定門檻不可調);Agent 的 done／blocked 仍只由靜音清單管，shell Pane 沒有 Agent、靜音清單對它無效。關閉後 shell_activity 照常回報。
        public var notifyShellDone: Bool?

        public init(endpoint: String, key: String, muted: [String]? = nil, includePreview: Bool? = nil, notifyShellDone: Bool? = nil) {
            self.endpoint = endpoint
            self.key = key
            self.muted = muted
            self.includePreview = includePreview
            self.notifyShellDone = notifyShellDone
        }

        private enum CodingKeys: String, CodingKey {
            case endpoint
            case key
            case muted
            case includePreview = "include_preview"
            case notifyShellDone = "notify_shell_done"
        }
    }
}

extension HostServiceProtocol {
    /// 這台主機的推播狀態。
    public struct PushStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// herdr 已安裝 purrdr.push(不論是誰裝的)。
        public var pluginInstalled: Bool
        /// 這支裝置在這台主機有推播配對。
        public var paired: Bool
        /// 其他已配對裝置數(不含這支;不提供其他裝置的識別資訊)。
        public var otherDevices: Int
        /// 0.12.0 起(選用;舊版主機服務沒有):主機服務會直接送 blocked／done 推播(Agent 觀察者執行中，且沒有裝會重複送的舊版外掛 purrdr.push 0.1.0)。true 時 push.install 不安裝外掛。沒有這個欄位等同 false。
        public var directPush: Bool?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#214;welcome.features 有 push_status_key_hash 才會帶):這支裝置在這台主機的推播配對密鑰的雜湊 —— 密鑰(64 位小寫 hex)解碼成 32 bytes 後的 SHA-256，小寫 hex(64 字元)，與後台 push_pairings.key_hash 同算法。app 重裝後不記得舊密鑰，可用它先向後台撤銷舊配對。只有雜湊，不含密鑰、檔案路徑或其他配對內容;沒有配對、或配對檔讀不出合格的密鑰時省略。
        public var keyHash: String?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#215;welcome.features 有 push_preview 才用):這支裝置有沒有開「帶內容」(見 PushPairing.include_preview);沒有配對時省略。
        public var includePreview: Bool?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#246;welcome.features 有 push_shell_done 才用):這支裝置有沒有開 shell 指令完成推播(見 PushPairing.notify_shell_done);沒有配對時省略。
        public var notifyShellDone: Bool?

        public init(requestId: String, pluginInstalled: Bool, paired: Bool, otherDevices: Int, directPush: Bool? = nil, keyHash: String? = nil, includePreview: Bool? = nil, notifyShellDone: Bool? = nil) {
            self.requestId = requestId
            self.pluginInstalled = pluginInstalled
            self.paired = paired
            self.otherDevices = otherDevices
            self.directPush = directPush
            self.keyHash = keyHash
            self.includePreview = includePreview
            self.notifyShellDone = notifyShellDone
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case pluginInstalled = "plugin_installed"
            case paired
            case otherDevices = "other_devices"
            case directPush = "direct_push"
            case keyHash = "key_hash"
            case includePreview = "include_preview"
            case notifyShellDone = "notify_shell_done"
        }
    }
}

extension HostServiceProtocol {
    /// 開啟完成，帶完成後的推播狀態(欄位同 push.status.result)。
    public struct PushInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var pluginInstalled: Bool
        public var paired: Bool
        public var otherDevices: Int
        /// 0.12.0 起(選用):同 push.status.result。
        public var directPush: Bool?

        public init(requestId: String, pluginInstalled: Bool, paired: Bool, otherDevices: Int, directPush: Bool? = nil) {
            self.requestId = requestId
            self.pluginInstalled = pluginInstalled
            self.paired = paired
            self.otherDevices = otherDevices
            self.directPush = directPush
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case pluginInstalled = "plugin_installed"
            case paired
            case otherDevices = "other_devices"
            case directPush = "direct_push"
        }
    }
}

extension HostServiceProtocol {
    /// 關閉完成，帶完成後的推播狀態(欄位同 push.status.result)。
    public struct PushRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var pluginInstalled: Bool
        public var paired: Bool
        public var otherDevices: Int
        /// 0.12.0 起(選用):同 push.status.result。
        public var directPush: Bool?

        public init(requestId: String, pluginInstalled: Bool, paired: Bool, otherDevices: Int, directPush: Bool? = nil) {
            self.requestId = requestId
            self.pluginInstalled = pluginInstalled
            self.paired = paired
            self.otherDevices = otherDevices
            self.directPush = directPush
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case pluginInstalled = "plugin_installed"
            case paired
            case otherDevices = "other_devices"
            case directPush = "direct_push"
        }
    }
}

extension HostServiceProtocol {
    /// 同步這支裝置在這台主機的靜音清單(app 不保存配對密鑰，不能重送 push.install):只以原子方式改寫配對檔的 muted 行，保留 key 與 endpoint,不呼叫 herdr。沒有配對檔回 push_not_paired;muted 含控制字元或空字串回 invalid_message。
    public struct PushUpdateMuted: Codable, Sendable, Equatable {
        public var requestId: String
        /// 同 push.install 的 device_id。
        public var deviceId: String
        /// 靜音的聊天(Agent 的 session 值),整份取代;空陣列表示取消全部靜音。
        public var muted: [String]
        /// 0.58.0 起(選用,raychiutw/purrdr.host#215;welcome.features 有 push_preview 才用):同步「帶內容」開關(見 PushPairing.include_preview)。沒給(舊 app)就保留配對檔原本的設定，不會被靜音同步關掉或打開。
        public var includePreview: Bool?
        /// 0.58.0 起(選用,raychiutw/purrdr.host#246;welcome.features 有 push_shell_done 才用):同步 shell 指令完成推播開關(見 PushPairing.notify_shell_done)。沒給(舊 app)就保留配對檔原本的設定，不會被靜音同步洗掉。
        public var notifyShellDone: Bool?

        public init(requestId: String, deviceId: String, muted: [String], includePreview: Bool? = nil, notifyShellDone: Bool? = nil) {
            self.requestId = requestId
            self.deviceId = deviceId
            self.muted = muted
            self.includePreview = includePreview
            self.notifyShellDone = notifyShellDone
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
            case muted
            case includePreview = "include_preview"
            case notifyShellDone = "notify_shell_done"
        }
    }
}

extension HostServiceProtocol {
    /// 靜音已更新。不問 herdr,plugin_installed 一律是 true(要確認外掛請用 push.status)。
    public struct PushUpdateMutedResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var pluginInstalled: Bool
        public var paired: Bool
        public var otherDevices: Int
        /// 0.12.0 起(選用):不問 herdr,所以這個回覆不帶這個欄位(要確認請用 push.status)。
        public var directPush: Bool?

        public init(requestId: String, pluginInstalled: Bool, paired: Bool, otherDevices: Int, directPush: Bool? = nil) {
            self.requestId = requestId
            self.pluginInstalled = pluginInstalled
            self.paired = paired
            self.otherDevices = otherDevices
            self.directPush = directPush
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case pluginInstalled = "plugin_installed"
            case paired
            case otherDevices = "other_devices"
            case directPush = "direct_push"
        }
    }
}

extension HostServiceProtocol {
    /// 送一則測試通知給這支裝置(raychiutw/purrdr.host#60,0.11.0 起):讀這支裝置的推播配對，對它的 endpoint 送 {key, event: test, host_name?}(後台 raychiutw/purrdr.server#19 組固定內容的通知，不受推播種類偏好影響、不去重)。只送給這支裝置，不經過主機外掛與 herdr。沒有配對、後台回 404 或 410 都回 push_not_paired(410 時刪掉這組配對，期間重新配對的不刪);連不上或後台回其他狀態碼回 push_send_failed。
    public struct PushTest: Codable, Sendable, Equatable {
        public var requestId: String
        /// 同 push.install 的 device_id。
        public var deviceId: String
        /// app 主機清單上這台主機的名稱，轉給後台放進通知標題(「Test: <名稱> needs you」)。1–64 個字(同後台的上限)、不含控制字元，不合格回 invalid_message;沒帶時不送，後台用預設標題。
        public var hostName: String?

        public init(requestId: String, deviceId: String, hostName: String? = nil) {
            self.requestId = requestId
            self.deviceId = deviceId
            self.hostName = hostName
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
            case hostName = "host_name"
        }
    }
}

extension HostServiceProtocol {
    /// 後台已接受測試通知(回 2xx)。實際送達由 APNs 決定。
    public struct PushTestResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Codex 的方案用量(raychiutw/purrdr.host#62,0.12.0 起):主機服務以本機使用者身分執行一次 codex app-server,讀 account/read 與 account/rateLimits/read(同 app 經 SSH 的 CodexPlanUsageHost),讀到就結束子程序。同一來源 5 分鐘最多查一次、同時只查一個(raychiutw/purrdr.host#141);查詢失敗時回同一帳號上次成功的值(stale)。唯讀，唯讀裝置也可用。沒有上次的值時：找不到 codex 回 codex_not_found;沒以 ChatGPT 登入回 codex_not_signed_in;其他失敗回 codex_failed。
    public struct UsageCodex: Codable, Sendable, Equatable {
        public var requestId: String
        /// 手動重新整理(0.56.0 起):true 時一律查詢(仍與進行中的查詢排隊);省略或 false 時，同一來源 5 分鐘內查過(不論成敗)就回上次的結果，不另外查。
        public var refresh: Bool?
        /// 問哪個 Pane 的對話用的帳號(welcome.features 有 agent_source_usage 才送)。herdr 的 Pane 與省略一樣,回這台主機 Agent 登入的帳號;其他 Agent 來源的 Pane:確定是同一個帳號時沿用本機讀法,否則回來源回報的值,判斷不出來時回空的 periods(不含帳號與 captured_at;codex 的 captured_at 是現在時間)。
        public var paneId: String?

        public init(requestId: String, refresh: Bool? = nil, paneId: String? = nil) {
            self.requestId = requestId
            self.refresh = refresh
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case refresh
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// 其他來源的對話沒有方案用量的原因。account_unknown(判斷不出這段對話用的是哪個帳號)、not_answered(這次沒有從來源問到，之後可以再試)。
    public enum PlanUsageUnavailableReason: String, Codable, Sendable, CaseIterable {
        case accountUnknown = "account_unknown"
        case notAnswered = "not_answered"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PlanUsageUnavailableReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Codex 的方案用量。有多個 bucket 時用 Codex 本身的(codex)。
    public struct UsageCodexResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// RFC 3339(UTC,到秒):主機服務讀取的時間。
        public var capturedAt: String
        /// 依 five_hour、week 排序;Codex 沒回的週期、重置時間已過的週期不出現(可能是空陣列)。
        public var periods: [PlanUsagePeriod]
        /// 查詢時登入的帳號 email(0.56.0 起),只給裝置比對同一帳號，不寫入主機的記錄;查不到時沒有這欄。
        public var accountEmail: String?
        /// 查詢時的工作區或組織名稱(0.56.0 起),同 account_email 只給裝置比對;沒有時沒有這欄。
        public var accountWorkspace: String?
        /// 帶 pane_id 問其他來源的對話、而 periods 是空的又沒有帳號時才有;較舊的主機服務不帶。
        public var unavailableReason: PlanUsageUnavailableReason?
        /// true:這次查詢失敗，回的是同一帳號上次成功的值,captured_at 是那次的時間(0.56.0 起);成功時沒有這欄。
        public var stale: Bool?

        public init(requestId: String, capturedAt: String, periods: [PlanUsagePeriod], accountEmail: String? = nil, accountWorkspace: String? = nil, unavailableReason: PlanUsageUnavailableReason? = nil, stale: Bool? = nil) {
            self.requestId = requestId
            self.capturedAt = capturedAt
            self.periods = periods
            self.accountEmail = accountEmail
            self.accountWorkspace = accountWorkspace
            self.unavailableReason = unavailableReason
            self.stale = stale
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case capturedAt = "captured_at"
            case periods
            case accountEmail = "account_email"
            case accountWorkspace = "account_workspace"
            case unavailableReason = "unavailable_reason"
            case stale
        }
    }
}

extension HostServiceProtocol {
    /// Claude Code 的方案用量(raychiutw/purrdr.host#62,0.12.0 起;0.56.0 起改走 API,raychiutw/purrdr.host#141):主機服務以本機使用者身分短暫執行 claude(stream-json 控制介面，關閉設定來源與 hook、不存 session),只送 initialize 與 get_usage,不開對話、不送訊息，讀到就結束子程序。同一來源 5 分鐘最多查一次、同時只查一個;查詢失敗時回同一帳號上次成功的值(stale)。唯讀，唯讀裝置也可用。沒有上次的值時：找不到 claude 回 claude_cli_not_found;沒以 claude.ai 方案登入回 claude_not_signed_in;其他失敗回 claude_usage_failed。
    public struct UsageClaude: Codable, Sendable, Equatable {
        public var requestId: String
        /// 手動重新整理(0.56.0 起):true 時一律查詢(仍與進行中的查詢排隊);省略或 false 時，同一來源 5 分鐘內查過(不論成敗)就回上次的結果，不另外查。
        public var refresh: Bool?
        /// 問哪個 Pane 的對話用的帳號(welcome.features 有 agent_source_usage 才送)。herdr 的 Pane 與省略一樣,回這台主機 Agent 登入的帳號;其他 Agent 來源的 Pane:確定是同一個帳號時沿用本機讀法,否則回來源回報的值,判斷不出來時回空的 periods(不含帳號與 captured_at;codex 的 captured_at 是現在時間)。
        public var paneId: String?

        public init(requestId: String, refresh: Bool? = nil, paneId: String? = nil) {
            self.requestId = requestId
            self.refresh = refresh
            self.paneId = paneId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case refresh
            case paneId = "pane_id"
        }
    }
}

extension HostServiceProtocol {
    /// Claude Code 的方案用量(get_usage 的 rate_limits.five_hour／seven_day)。已過 resets_at 的視窗不回;utilization 缺少、為 null 或不是數字的視窗略過;沒有 resets_at 的視窗照回(resets_at 欄位省略);不認得的欄位忽略。
    public struct UsageClaudeResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 0.56.0 起方案用量不需安裝，一律 true(舊 app 依它決定是否顯示「未安裝」)。
        public var installed: Bool
        /// RFC 3339(UTC,到秒):主機服務查到這份用量的時間(stale 時是上次成功的時間)。
        public var capturedAt: String?
        /// 依 five_hour、week 排序(five_hour 對應 rate_limits.five_hour,week 對應 seven_day);可能是空陣列。
        public var periods: [PlanUsagePeriod]
        /// 查詢時登入的帳號 email(0.56.0 起),只給裝置比對同一帳號，不寫入主機的記錄;查不到時沒有這欄。
        public var accountEmail: String?
        /// 查詢時的工作區或組織名稱(0.56.0 起),同 account_email 只給裝置比對;沒有時沒有這欄。
        public var accountWorkspace: String?
        /// 帶 pane_id 問其他來源的對話、而 periods 是空的又沒有帳號時才有;較舊的主機服務不帶。
        public var unavailableReason: PlanUsageUnavailableReason?
        /// true:這次查詢失敗，回的是同一帳號上次成功的值,captured_at 是那次的時間(0.56.0 起);成功時沒有這欄。
        public var stale: Bool?

        public init(requestId: String, installed: Bool, capturedAt: String? = nil, periods: [PlanUsagePeriod], accountEmail: String? = nil, accountWorkspace: String? = nil, unavailableReason: PlanUsageUnavailableReason? = nil, stale: Bool? = nil) {
            self.requestId = requestId
            self.installed = installed
            self.capturedAt = capturedAt
            self.periods = periods
            self.accountEmail = accountEmail
            self.accountWorkspace = accountWorkspace
            self.unavailableReason = unavailableReason
            self.stale = stale
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case capturedAt = "captured_at"
            case periods
            case accountEmail = "account_email"
            case accountWorkspace = "account_workspace"
            case unavailableReason = "unavailable_reason"
            case stale
        }
    }
}

extension HostServiceProtocol {
    /// 每個 Claude session 的 context 用量(raychiutw/purrdr.host#62、#64,0.12.0 起):讀包裝腳本每個 session 存的 ~/.purrdr/claude-usage/sessions/<session_id>.json 的 status_line_input.context_window;0.56.0 起也讀 Antigravity 包裝存的 ~/.purrdr/antigravity-usage/sessions/<session_id>.json(同格式,raychiutw/purrdr.host#142)。唯讀，唯讀裝置也可用。只讀這兩個資料夾裡的檔案;沒有檔案的 session 不出現在結果。session_id 與腳本同一規則(1–128 個 A-Za-z0-9._- 字元,不是 . 或 ..),不合格回 invalid_message。
    public struct UsageSessionContext: Codable, Sendable, Equatable {
        public var requestId: String
        /// 要讀的 session(herdr 回報的 agent session);必填,1–50 個,超過或空陣列回 invalid_message。
        public var sessionIds: [String]

        public init(requestId: String, sessionIds: [String]) {
            self.requestId = requestId
            self.sessionIds = sessionIds
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessionIds = "session_ids"
        }
    }
}

extension HostServiceProtocol {
    /// 各 session 的 context 用量。
    public struct UsageSessionContextResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 有 session 檔且讀得懂的 session;依 session_ids 的請求順序。
        public var sessions: [SessionContext]

        public init(requestId: String, sessions: [SessionContext]) {
            self.requestId = requestId
            self.sessions = sessions
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessions
        }
    }
}

extension HostServiceProtocol {
    /// 一個 Claude session 最近一次 status line 回報的 context 用量。
    public struct SessionContext: Codable, Sendable, Equatable {
        public var sessionId: String
        /// RFC 3339(UTC,到秒):包裝腳本存下這份回報的時間。
        public var capturedAt: String
        /// context_window.used_percentage(夾在 0～100);Claude Code 沒回或為 null(第一次呼叫 API 前)時沒有這欄。
        public var usedPercentage: Double?
        /// context_window.context_window_size(token 數);沒有時沒有這欄。
        public var contextWindowSize: Int?

        public init(sessionId: String, capturedAt: String, usedPercentage: Double? = nil, contextWindowSize: Int? = nil) {
            self.sessionId = sessionId
            self.capturedAt = capturedAt
            self.usedPercentage = usedPercentage
            self.contextWindowSize = contextWindowSize
        }

        private enum CodingKeys: String, CodingKey {
            case sessionId = "session_id"
            case capturedAt = "captured_at"
            case usedPercentage = "used_percentage"
            case contextWindowSize = "context_window_size"
        }
    }
}

extension HostServiceProtocol {
    /// Claude 方案用量包裝的安裝狀態(raychiutw/purrdr.host#62,0.12.0 起)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct ClaudeUsageStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Claude 方案用量包裝的狀態(claude_usage.install／remove 的結果欄位相同)。
    public struct ClaudeUsageStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 0.56.0 起方案用量不需安裝，一律 true;舊包裝的安裝紀錄由主機服務啟動時還原(raychiutw/purrdr.host#141)。
        public var installed: Bool
        /// settings.json(固定 ~/.claude,不看 CLAUDE_CONFIG_DIR,同 app)的 statusLine.command 現在是 Purrdr 的包裝。使用者安裝後自己換掉 status line 時是 false。
        public var wrapperActive: Bool
        /// Claude Code 的設定資料夾存在(不存在時 claude_usage.install 回 claude_not_found)。
        public var claudeFound: Bool

        public init(requestId: String, installed: Bool, wrapperActive: Bool, claudeFound: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.wrapperActive = wrapperActive
            self.claudeFound = claudeFound
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case wrapperActive = "wrapper_active"
            case claudeFound = "claude_found"
        }
    }
}

extension HostServiceProtocol {
    /// 0.56.0 起不再安裝包裝(raychiutw/purrdr.host#141):有舊包裝時與 claude_usage.remove 一樣還原，回目前的狀態;以下是 0.55.x 以前的行為。安裝 Claude status line 包裝(raychiutw/purrdr.host#62,0.12.0 起;需要使用者同意,app 先取得同意再送)。與 app 經 SSH 的 ClaudePlanUsageHost／ReversibleHostWrite 相同:把 claude-usage/statusline.sh(Windows 主機是 statusline.ps1,指令為 powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File '<家目錄>/.purrdr/claude-usage/statusline.ps1')寫到 ~/.purrdr/claude-usage/,使用者原本的 statusLine.command 存進 original-command(包裝本身永遠不會被存成原本的),把 settings.json(固定 ~/.claude,不看 CLAUDE_CONFIG_DIR,同 app)的 statusLine 換成包裝,其餘設定保留。安裝前的內容記在 journal.json(格式同 app 的 HostWriteJournal),重複安裝在包裝仍生效時沿用第一次的紀錄(使用者安裝後自己換掉 status line 則以目前的設定為原本的);只在讀取之後設定檔沒被改過才寫入(否則回 host_write_failed)。設定檔不是合法 JSON 物件回 claude_settings_not_json、不動檔案;Claude Code 的設定資料夾不存在回 claude_not_found。
    public struct ClaudeUsageInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成,帶安裝後的狀態(欄位同 claude_usage.status.result)。
    public struct ClaudeUsageInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var installed: Bool
        public var wrapperActive: Bool
        public var claudeFound: Bool

        public init(requestId: String, installed: Bool, wrapperActive: Bool, claudeFound: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.wrapperActive = wrapperActive
            self.claudeFound = claudeFound
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case wrapperActive = "wrapper_active"
            case claudeFound = "claude_found"
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Claude status line 包裝(raychiutw/purrdr.host#62,0.12.0 起;app 以 SSH 或主機服務裝的都能還原)。設定檔仍是安裝寫入的內容 → 換回安裝前的 bytes(原本不存在就刪除);安裝後使用者又改過 → 只撤掉 statusLine 的修改(statusLine 已被使用者換掉就不動),其餘保留;最後移除 ~/.purrdr/claude-usage/。沒有安裝紀錄時什麼都不做。目前的設定檔不是合法 JSON 物件且需要合併時回 claude_settings_not_json、不動檔案。
    public struct ClaudeUsageRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原完成,帶還原後的狀態(欄位同 claude_usage.status.result)。
    public struct ClaudeUsageRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var installed: Bool
        public var wrapperActive: Bool
        public var claudeFound: Bool

        public init(requestId: String, installed: Bool, wrapperActive: Bool, claudeFound: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.wrapperActive = wrapperActive
            self.claudeFound = claudeFound
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case wrapperActive = "wrapper_active"
            case claudeFound = "claude_found"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 的方案用量(raychiutw/purrdr.host#142,0.56.0 起，ADR-0023):讀 status line 包裝存下的 ~/.purrdr/antigravity-usage/usage.json(agy 交給 status line 的 quota,只存用得到的欄位)。Antigravity 沒有查詢介面，所以不另外查;agy 沒在跑就不會更新。唯讀，唯讀裝置也可用。
    public struct UsageAntigravity: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 的方案用量。已過 resets_at 的週期不回;disabled 或沒有 remaining_fraction 的 bucket 略過;不認得的 bucket 忽略。
    public struct UsageAntigravityResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 同 antigravity_usage.status.result。
        public var wrapperActive: Bool
        /// 同 antigravity_usage.status.result。
        public var antigravityFound: Bool
        /// RFC 3339(UTC,到秒):包裝最後一次存下 quota 的時間;還沒有用量時沒有這欄。
        public var capturedAt: String?
        /// 依 gemini、third_party,再依 five_hour、week 排序;可能是空陣列。
        public var periods: [AntigravityUsagePeriod]
        /// 存下用量時 agy 回報的模型(model.id,沒有時 model.display_name);沒有時沒有這欄。
        public var model: String?

        public init(requestId: String, wrapperActive: Bool, antigravityFound: Bool, capturedAt: String? = nil, periods: [AntigravityUsagePeriod], model: String? = nil) {
            self.requestId = requestId
            self.wrapperActive = wrapperActive
            self.antigravityFound = antigravityFound
            self.capturedAt = capturedAt
            self.periods = periods
            self.model = model
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case wrapperActive = "wrapper_active"
            case antigravityFound = "antigravity_found"
            case capturedAt = "captured_at"
            case periods
            case model
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 一個模型群組的一個週期(quota 的 gemini-5h、gemini-weekly、3p-5h、3p-weekly)。
    public struct AntigravityUsagePeriod: Codable, Sendable, Equatable {
        public var group: AntigravityModelGroup
        public var kind: PlanUsagePeriodKind
        /// 已用比例:(1 - remaining_fraction) × 100,夾在 0～100。
        public var usedPercentage: Double
        /// RFC 3339(UTC,到秒):reset_time;沒有或看不懂時沒有這欄。
        public var resetsAt: String?

        public init(group: AntigravityModelGroup, kind: PlanUsagePeriodKind, usedPercentage: Double, resetsAt: String? = nil) {
            self.group = group
            self.kind = kind
            self.usedPercentage = usedPercentage
            self.resetsAt = resetsAt
        }

        private enum CodingKeys: String, CodingKey {
            case group
            case kind
            case usedPercentage = "used_percentage"
            case resetsAt = "resets_at"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 的額度群組:gemini 是 Gemini 模型，third_party 是第三方模型(quota 的 3p-*)。
    public enum AntigravityModelGroup: String, Codable, Sendable, CaseIterable {
        case gemini
        case thirdParty = "third_party"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AntigravityModelGroup(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity status line 包裝的狀態(raychiutw/purrdr.host#142,0.56.0 起)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct AntigravityUsageStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity status line 包裝的狀態(antigravity_usage.install／remove 的結果欄位相同)。
    public struct AntigravityUsageStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/antigravity-cli/settings.json 的 statusLine.command 現在是 Purrdr 的包裝(主機服務執行檔的 antigravity-statusline 子命令)。使用者安裝後自己換掉 status line 時是 false。
        public var wrapperActive: Bool
        /// Antigravity 的設定資料夾 ~/.gemini/antigravity-cli 存在。
        public var antigravityFound: Bool
        /// 這個平台可以安裝包裝(0.56.0 起 macOS、Linux、Windows 都是 true)。
        public var supported: Bool

        public init(requestId: String, wrapperActive: Bool, antigravityFound: Bool, supported: Bool) {
            self.requestId = requestId
            self.wrapperActive = wrapperActive
            self.antigravityFound = antigravityFound
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case wrapperActive = "wrapper_active"
            case antigravityFound = "antigravity_found"
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// 安裝 Antigravity status line 包裝(raychiutw/purrdr.host#142,0.56.0 起;需要使用者同意,app 先取得同意再送)。包裝就是主機服務執行檔(~/.purrdr/host-service/bin/purrdr-host-service antigravity-statusline):把 agy 交給 status line 的輸入只取 quota、model、context_window 存到 ~/.purrdr/antigravity-usage/,再原樣交給使用者原本的 status line(指令存在 original-command;包裝本身永遠不會被存成原本的，停用的也不接)。沒有原本的 status line 時裝成 stack_with_default: true(內建狀態列照常，包裝不輸出)。其餘設定保留;安裝前的內容記在 journal.json(格式同 app 的 HostWriteJournal,只存 installedDigest)。app 經 SSH 裝的舊包裝(statusline.sh)在主機服務啟動或安裝時接手：換成執行檔、沿用舊的安裝紀錄，不疊兩層。只在讀取之後設定檔沒被改過才寫入(否則回 host_write_failed)。設定檔不是合法 JSON 物件回 antigravity_settings_not_json;設定資料夾不存在回 antigravity_not_found。Windows 上 agy 以 cmd.exe 執行指令(不展開 ~、不接受引號)，包裝指令寫成 cmd 語法:先 cd 到 %USERPROFILE%/.purrdr/host-service/bin，再執行 purrdr-host-service.exe antigravity-statusline，資料夾或執行檔不在(升級中、已移除)時安靜結束;原本的 status line 在 agy 回報的工作目錄執行。
    public struct AntigravityUsageInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成，帶安裝後的狀態(欄位同 antigravity_usage.status.result)。
    public struct AntigravityUsageInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/antigravity-cli/settings.json 的 statusLine.command 現在是 Purrdr 的包裝(主機服務執行檔的 antigravity-statusline 子命令)。使用者安裝後自己換掉 status line 時是 false。
        public var wrapperActive: Bool
        /// Antigravity 的設定資料夾 ~/.gemini/antigravity-cli 存在。
        public var antigravityFound: Bool
        /// 這個平台可以安裝包裝(0.56.0 起 macOS、Linux、Windows 都是 true)。
        public var supported: Bool

        public init(requestId: String, wrapperActive: Bool, antigravityFound: Bool, supported: Bool) {
            self.requestId = requestId
            self.wrapperActive = wrapperActive
            self.antigravityFound = antigravityFound
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case wrapperActive = "wrapper_active"
            case antigravityFound = "antigravity_found"
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Antigravity status line 包裝(raychiutw/purrdr.host#142,0.56.0 起;app 以 SSH 或主機服務裝的都能還原，解除安裝主機服務時也會還原)。設定檔仍是安裝寫入的內容 → 換回安裝前的 bytes(原本不存在就刪除);安裝後使用者又改過 → 只撤掉 statusLine 的修改(已被使用者換掉就不動);最後移除 ~/.purrdr/antigravity-usage/。沒有安裝紀錄時什麼都不做。
    public struct AntigravityUsageRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原完成，帶還原後的狀態(欄位同 antigravity_usage.status.result)。
    public struct AntigravityUsageRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/antigravity-cli/settings.json 的 statusLine.command 現在是 Purrdr 的包裝(主機服務執行檔的 antigravity-statusline 子命令)。使用者安裝後自己換掉 status line 時是 false。
        public var wrapperActive: Bool
        /// Antigravity 的設定資料夾 ~/.gemini/antigravity-cli 存在。
        public var antigravityFound: Bool
        /// 這個平台可以安裝包裝(0.56.0 起 macOS、Linux、Windows 都是 true)。
        public var supported: Bool

        public init(requestId: String, wrapperActive: Bool, antigravityFound: Bool, supported: Bool) {
            self.requestId = requestId
            self.wrapperActive = wrapperActive
            self.antigravityFound = antigravityFound
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case wrapperActive = "wrapper_active"
            case antigravityFound = "antigravity_found"
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// Claude Code hook 的安裝狀態(raychiutw/purrdr.host#128,0.56.0 起)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct ClaudeHooksStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Claude Code hook 的安裝狀態(claude_hooks.install／remove 的結果欄位相同)。
    public struct ClaudeHooksStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.claude/settings.json 裡有 Purrdr 的 hook 項目(主機服務執行檔的 claude-hook 子命令)。使用者自己刪掉項目後是 false。
        public var hooksActive: Bool
        /// Claude Code 的設定資料夾 ~/.claude 存在。
        public var claudeFound: Bool
        /// 設定被鎖、不能安裝時的說明(英文，給人看)：組織管理設定的 allowManagedHooksOnly 或 disableAllHooks、使用者設定的 disableAllHooks、settings.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?
        /// 目前版本的 Purrdr hook 要接、但設定檔裡還沒有 Purrdr 項目的事件名稱(PreToolUse、PostToolUse、Stop、PermissionRequest)。空陣列表示已是最新;舊版主機服務裝的 hook 缺 PermissionRequest，會列出它，app 據此提示「需要更新」(重新 claude_hooks.install 補齊)。沒有這欄(舊版主機服務)視為未知，不要當成最新。只檢查每個事件有沒有 Purrdr 自己的項目，不比對 command 或 timeout 是否為最新;設定檔讀不到或不存在時回全部四個事件(意思是「沒裝」)。設定裡有 Purrdr 項目但安裝紀錄不見時，這欄仍會列出缺的事件，但 claude_hooks.install 會被拒絕(host_write_failed)，app 要顯示該錯誤並引導先 claude_hooks.remove 再 install。
        public var missingEvents: [String]?
        /// 安裝在設定裡的 Purrdr hook 的版本(主機服務內建的版本號，hook 的事件集合或指令內容改變時加一;目前是 1)，由主機服務安裝時記進安裝紀錄。app 可拿它與「目前版本」比較提示更新(補事件以外的變更也看得出來)。設定裡沒有 Purrdr 項目、安裝紀錄不見、或是這個欄位出現之前的主機服務裝的(紀錄沒有版本)時沒有這欄;沒有這欄視為未知，不要當成最新。
        public var hookVersion: Int?

        public init(requestId: String, hooksActive: Bool, claudeFound: Bool, lockedReason: String? = nil, missingEvents: [String]? = nil, hookVersion: Int? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.claudeFound = claudeFound
            self.lockedReason = lockedReason
            self.missingEvents = missingEvents
            self.hookVersion = hookVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case claudeFound = "claude_found"
            case lockedReason = "locked_reason"
            case missingEvents = "missing_events"
            case hookVersion = "hook_version"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝 Claude Code hook(raychiutw/purrdr.host#128,0.56.0 起;需要使用者同意,app 先取得同意再送)。只在 ~/.claude/settings.json 的 hooks 加入 Purrdr 自己的項目(PreToolUse、PostToolUse、Stop、PermissionRequest 各一筆，指令是主機服務執行檔的 claude-hook 子命令，明寫 timeout;PermissionRequest 的 timeout 為 24 小時，等手機回答),使用者的其他設定與 hook 一概不動;已裝好時不重複加;舊版主機服務裝的 hook 缺事件時，重新 install 只補缺的事件，安裝紀錄裡使用者最初的內容(original)沿用不變。設定裡已有 Purrdr 項目卻沒有安裝紀錄時不安裝，回 host_write_failed(entries exist without an install journal;app 應顯示此錯誤並引導先 claude_hooks.remove 再 install)。hook 只對 herdr Pane 內的 session 作用，出錯一律放手(結束碼 0、不輸出),Claude 照常運作;它把事件交給主機服務，主機服務用來即時更新權限請求的狀態，不讀取對話紀錄。安裝前的內容記在 ~/.purrdr/claude-hooks/journal.json(格式同 app 的 HostWriteJournal,只存 installedDigest)。設定被鎖(組織管理設定的 allowManagedHooksOnly 或 disableAllHooks、使用者設定的 disableAllHooks、settings.json 唯讀)時不安裝，回結果帶 locked_reason、hooks_active 為 false。只在讀取之後設定檔沒被改過才寫入(否則回 host_write_failed)。設定檔不是合法 JSON 物件回 claude_settings_not_json;設定資料夾不存在回 claude_not_found。
    public struct ClaudeHooksInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成(或被鎖而沒安裝)，帶安裝後的狀態(欄位同 claude_hooks.status.result)。
    public struct ClaudeHooksInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.claude/settings.json 裡有 Purrdr 的 hook 項目(主機服務執行檔的 claude-hook 子命令)。使用者自己刪掉項目後是 false。
        public var hooksActive: Bool
        /// Claude Code 的設定資料夾 ~/.claude 存在。
        public var claudeFound: Bool
        /// 設定被鎖、不能安裝時的說明(英文，給人看)：組織管理設定的 allowManagedHooksOnly 或 disableAllHooks、使用者設定的 disableAllHooks、settings.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?
        /// 目前版本的 Purrdr hook 要接、但設定檔裡還沒有 Purrdr 項目的事件名稱(PreToolUse、PostToolUse、Stop、PermissionRequest)。空陣列表示已是最新;舊版主機服務裝的 hook 缺 PermissionRequest，會列出它，app 據此提示「需要更新」(重新 claude_hooks.install 補齊)。沒有這欄(舊版主機服務)視為未知，不要當成最新。只檢查每個事件有沒有 Purrdr 自己的項目，不比對 command 或 timeout 是否為最新;設定檔讀不到或不存在時回全部四個事件(意思是「沒裝」)。設定裡有 Purrdr 項目但安裝紀錄不見時，這欄仍會列出缺的事件，但 claude_hooks.install 會被拒絕(host_write_failed)，app 要顯示該錯誤並引導先 claude_hooks.remove 再 install。
        public var missingEvents: [String]?
        /// 安裝在設定裡的 Purrdr hook 的版本(主機服務內建的版本號，hook 的事件集合或指令內容改變時加一;目前是 1)，由主機服務安裝時記進安裝紀錄。app 可拿它與「目前版本」比較提示更新(補事件以外的變更也看得出來)。設定裡沒有 Purrdr 項目、安裝紀錄不見、或是這個欄位出現之前的主機服務裝的(紀錄沒有版本)時沒有這欄;沒有這欄視為未知，不要當成最新。
        public var hookVersion: Int?

        public init(requestId: String, hooksActive: Bool, claudeFound: Bool, lockedReason: String? = nil, missingEvents: [String]? = nil, hookVersion: Int? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.claudeFound = claudeFound
            self.lockedReason = lockedReason
            self.missingEvents = missingEvents
            self.hookVersion = hookVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case claudeFound = "claude_found"
            case lockedReason = "locked_reason"
            case missingEvents = "missing_events"
            case hookVersion = "hook_version"
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Claude Code hook(raychiutw/purrdr.host#128,0.56.0 起;解除安裝主機服務時也會還原，這是主機首頁單獨關閉 hook 的做法)。設定檔仍是安裝寫入的內容 → 換回安裝前的 bytes(原本不存在就刪除);安裝後使用者又改過 → 只撤掉 Purrdr 自己的 hook 項目(使用者的一概保留);最後移除 ~/.purrdr/claude-hooks/。沒有安裝紀錄時什麼都不做。
    public struct ClaudeHooksRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原完成，帶還原後的狀態(欄位同 claude_hooks.status.result)。
    public struct ClaudeHooksRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.claude/settings.json 裡有 Purrdr 的 hook 項目(主機服務執行檔的 claude-hook 子命令)。使用者自己刪掉項目後是 false。
        public var hooksActive: Bool
        /// Claude Code 的設定資料夾 ~/.claude 存在。
        public var claudeFound: Bool
        /// 設定被鎖、不能安裝時的說明(英文，給人看)：組織管理設定的 allowManagedHooksOnly 或 disableAllHooks、使用者設定的 disableAllHooks、settings.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?
        /// 目前版本的 Purrdr hook 要接、但設定檔裡還沒有 Purrdr 項目的事件名稱(PreToolUse、PostToolUse、Stop、PermissionRequest)。空陣列表示已是最新;舊版主機服務裝的 hook 缺 PermissionRequest，會列出它，app 據此提示「需要更新」(重新 claude_hooks.install 補齊)。沒有這欄(舊版主機服務)視為未知，不要當成最新。只檢查每個事件有沒有 Purrdr 自己的項目，不比對 command 或 timeout 是否為最新;設定檔讀不到或不存在時回全部四個事件(意思是「沒裝」)。設定裡有 Purrdr 項目但安裝紀錄不見時，這欄仍會列出缺的事件，但 claude_hooks.install 會被拒絕(host_write_failed)，app 要顯示該錯誤並引導先 claude_hooks.remove 再 install。
        public var missingEvents: [String]?
        /// 安裝在設定裡的 Purrdr hook 的版本(主機服務內建的版本號，hook 的事件集合或指令內容改變時加一;目前是 1)，由主機服務安裝時記進安裝紀錄。app 可拿它與「目前版本」比較提示更新(補事件以外的變更也看得出來)。設定裡沒有 Purrdr 項目、安裝紀錄不見、或是這個欄位出現之前的主機服務裝的(紀錄沒有版本)時沒有這欄;沒有這欄視為未知，不要當成最新。
        public var hookVersion: Int?

        public init(requestId: String, hooksActive: Bool, claudeFound: Bool, lockedReason: String? = nil, missingEvents: [String]? = nil, hookVersion: Int? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.claudeFound = claudeFound
            self.lockedReason = lockedReason
            self.missingEvents = missingEvents
            self.hookVersion = hookVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case claudeFound = "claude_found"
            case lockedReason = "locked_reason"
            case missingEvents = "missing_events"
            case hookVersion = "hook_version"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 手機核准 hook 的安裝狀態(0.58.0 起，raychiutw/purrdr.host#207;welcome.features 有 antigravity_approval 才能用)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct AntigravityHooksStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Antigravity 手機核准 hook 的安裝狀態(antigravity_hooks.install／remove 的結果欄位相同)。
    public struct AntigravityHooksStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/config/hooks.json 裡有啟用的 Purrdr 具名 hook(purrdr-phone-approval，指令是主機服務執行檔的 antigravity-hook 子命令)。使用者刪掉或設 enabled: false 後是 false。
        public var hooksActive: Bool
        /// Antigravity 的 hook 設定資料夾 ~/.gemini/config 存在(agy 第一次執行時建立)。
        public var antigravityFound: Bool
        /// 不能安裝時的說明(英文，給人看)，目前只有 hooks.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?

        public init(requestId: String, hooksActive: Bool, antigravityFound: Bool, lockedReason: String? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.antigravityFound = antigravityFound
            self.lockedReason = lockedReason
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case antigravityFound = "antigravity_found"
            case lockedReason = "locked_reason"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝 Antigravity 手機核准 hook(0.58.0 起，raychiutw/purrdr.host#207;welcome.features 有 antigravity_approval 才能用;需要使用者同意,app 先取得同意再送)。只在 ~/.gemini/config/hooks.json 加一個具名 hook purrdr-phone-approval:PreToolUse、matcher run_command，指令是主機服務執行檔的 antigravity-hook 子命令，timeout 86400 秒(與 Claude 的權限請求 hook 一致);herdr 與使用者的其他 hook 一概不動，已裝好時不重複加。hook 只對 herdr Pane 內的 session 作用:有裝置以 agent_requests.subscribe 收權限請求時，agy 每次要執行指令都先送到裝置(kind permission,tool_name run_command,tool_input_json 是 agy 的工具參數，例如 CommandLine;options 一律是空陣列)，以 permission.answer 回答:allow_once 讓 agy 直接執行，deny 擋下(message 是 agy 收到的拒絕理由),claude_option 回 invalid_message。沒有裝置在收、最後一個裝置離開、逾時、主機服務停掉時不做決定,agy 照自己的權限規則(需要時在 TUI 問)。注意:hook 在等時 agy 不顯示 TUI 核准提示(畫面是 Running command,Esc 可中斷);agy 本來會自動執行的指令也會送到裝置;agy 的安全審查或組織政策要求確認的指令，允許後 agy 仍會在 TUI 再問一次。安裝前的內容記在 ~/.purrdr/antigravity-hooks/journal.json(格式同 app 的 HostWriteJournal,只存 installedDigest)。已有同名但不是 Purrdr 的 hook 回 host_write_failed、不改檔。hooks.json 唯讀時不安裝，回結果帶 locked_reason、hooks_active 為 false。只在讀取之後設定檔沒被改過才寫入(否則回 host_write_failed)。hooks.json 不是合法 JSON 物件回 antigravity_settings_not_json;~/.gemini/config 不存在回 antigravity_not_found。
    public struct AntigravityHooksInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成(或被鎖而沒安裝)，帶安裝後的狀態(欄位同 antigravity_hooks.status.result)。
    public struct AntigravityHooksInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/config/hooks.json 裡有啟用的 Purrdr 具名 hook(purrdr-phone-approval，指令是主機服務執行檔的 antigravity-hook 子命令)。使用者刪掉或設 enabled: false 後是 false。
        public var hooksActive: Bool
        /// Antigravity 的 hook 設定資料夾 ~/.gemini/config 存在(agy 第一次執行時建立)。
        public var antigravityFound: Bool
        /// 不能安裝時的說明(英文，給人看)，目前只有 hooks.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?

        public init(requestId: String, hooksActive: Bool, antigravityFound: Bool, lockedReason: String? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.antigravityFound = antigravityFound
            self.lockedReason = lockedReason
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case antigravityFound = "antigravity_found"
            case lockedReason = "locked_reason"
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Antigravity 手機核准 hook(0.58.0 起，raychiutw/purrdr.host#207;解除安裝主機服務時也會還原)。hooks.json 仍是安裝寫入的內容 → 換回安裝前的 bytes(原本不存在就刪除);安裝後使用者又改過 → 只撤掉 Purrdr 的具名 hook(其他的一概保留);最後移除 ~/.purrdr/antigravity-hooks/。沒有安裝紀錄時什麼都不做。
    public struct AntigravityHooksRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原完成，帶還原後的狀態(欄位同 antigravity_hooks.status.result)。
    public struct AntigravityHooksRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.gemini/config/hooks.json 裡有啟用的 Purrdr 具名 hook(purrdr-phone-approval，指令是主機服務執行檔的 antigravity-hook 子命令)。使用者刪掉或設 enabled: false 後是 false。
        public var hooksActive: Bool
        /// Antigravity 的 hook 設定資料夾 ~/.gemini/config 存在(agy 第一次執行時建立)。
        public var antigravityFound: Bool
        /// 不能安裝時的說明(英文，給人看)，目前只有 hooks.json 唯讀。沒被鎖時沒有這欄。
        public var lockedReason: String?

        public init(requestId: String, hooksActive: Bool, antigravityFound: Bool, lockedReason: String? = nil) {
            self.requestId = requestId
            self.hooksActive = hooksActive
            self.antigravityFound = antigravityFound
            self.lockedReason = lockedReason
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case hooksActive = "hooks_active"
            case antigravityFound = "antigravity_found"
            case lockedReason = "locked_reason"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 設定檔的主題狀態。theme:有 [theme](回內容);no_theme:設定檔存在但沒有 [theme](herdr 用預設主題);missing:沒有設定檔(herdr 用預設主題);invalid:設定檔不是合法 TOML(app 當作預設主題)。
    public enum HerdrThemeState: String, Codable, Sendable, CaseIterable {
        case theme
        case noTheme = "no_theme"
        case missing
        case invalid
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrThemeState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 讀 You Should Know plugin 的共用 store(raychiutw/purrdr.host#167,SSH 主機的 YouShouldKnowHost 搬進主機服務):找 ~/.claude/plugins/store/cc-plugin-you-should-know_<marketplace>-<hash>.json 裡最新的可讀檔(固定 ~/.claude,不看 CLAUDE_CONFIG_DIR,同 app)。唯讀，唯讀裝置也可用。帶 known_version 且檔案沒變時只回 unchanged。store 不是 JSON 物件回 you_should_know_invalid_store。
    public struct YouShouldKnowRead: Codable, Sendable, Equatable {
        public var requestId: String
        /// app 手上 store 的版本(上次 you_should_know.read.result 或寫入結果的 version);沒變時回 unchanged。省略就一定回內容。
        public var knownVersion: String?

        public init(requestId: String, knownVersion: String? = nil) {
            self.requestId = requestId
            self.knownVersion = knownVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case knownVersion = "known_version"
        }
    }
}

extension HostServiceProtocol {
    /// store 的內容與版本。沒有 store(plugin 沒開過、沒有 ~/.claude)時 found 是 false，其餘欄位省略。
    public struct YouShouldKnowReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var found: Bool
        /// true 表示 store 與 known_version 相同，沒有附 store。
        public var unchanged: Bool?
        /// store 位元組的 SHA-256(小寫 hex);不透明，只拿來比對與當 expected_version。
        public var version: String?
        /// store 的路徑(相對家目錄，一律用 / 分隔)。
        public var path: String?
        /// store 的原文(JSON 物件的文字)，app 自行解析。
        public var store: String?

        public init(requestId: String, found: Bool, unchanged: Bool? = nil, version: String? = nil, path: String? = nil, store: String? = nil) {
            self.requestId = requestId
            self.found = found
            self.unchanged = unchanged
            self.version = version
            self.path = path
            self.store = store
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case found
            case unchanged
            case version
            case path
            case store
        }
    }
}

extension HostServiceProtocol {
    /// 把一句加進 store 的 known(「我知道了」;raychiutw/purrdr.host#167;需要使用者同意,app 先取得同意再送)。compare-and-swap:expected_version 不是目前的版本(或寫入前檔案被 plugin 改過)就不寫，回可重試的 you_should_know_conflict，app 重讀、重套再送一次。比對不分大小寫，已在 known 時不寫(changed 為 false)。known 最多保留最新 50 句。store 其餘內容(未知的鍵、sessions)原樣保留。第一次寫入前的位元組記在 ~/.purrdr/you-should-know/journal.json(格式同 app 的 HostWriteJournal),Purrdr 加進 known 的句子另記在同資料夾的 added-known.json。沒有 store 回 you_should_know_not_found。
    public struct YouShouldKnowAddKnown: Codable, Sendable, Equatable {
        public var requestId: String
        /// 要加入的句子(去掉前後空白後不可為空)。
        public var sentence: String
        /// app 讀到的 store 版本。
        public var expectedVersion: String

        public init(requestId: String, sentence: String, expectedVersion: String) {
            self.requestId = requestId
            self.sentence = sentence
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sentence
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// 加入完成(或本來就在 known)。
    public struct YouShouldKnowAddKnownResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 有寫入 store;false 表示句子本來就在 known。
        public var changed: Bool
        /// 目前 store 的版本，下次寫入的 expected_version。
        public var version: String

        public init(requestId: String, changed: Bool, version: String) {
            self.requestId = requestId
            self.changed = changed
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case changed
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 把一句從 store 的 known 拿掉(raychiutw/purrdr.host#167;規則同 you_should_know.add_known:compare-and-swap、衝突回可重試的 you_should_know_conflict、不分大小寫、第一次寫入前的位元組記在安裝紀錄)。拿掉的句子也從 added-known.json 移除。沒有 store 回 you_should_know_not_found。
    public struct YouShouldKnowRemoveKnown: Codable, Sendable, Equatable {
        public var requestId: String
        public var sentence: String
        public var expectedVersion: String

        public init(requestId: String, sentence: String, expectedVersion: String) {
            self.requestId = requestId
            self.sentence = sentence
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sentence
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// 移除完成(或句子本來就不在 known)。
    public struct YouShouldKnowRemoveKnownResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 有寫入 store;false 表示句子不在 known。
        public var changed: Bool
        public var version: String

        public init(requestId: String, changed: Bool, version: String) {
            self.requestId = requestId
            self.changed = changed
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case changed
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 「早就知道」(raychiutw/purrdr.host#167;對應 app 的 YouShouldKnowAction.knewIt;需要使用者同意,app 先取得同意再送)。一次改三件事:該 session 的 view 移除、句子加入 known(不分大小寫，已在就不重複;最多保留最新 50 句)、store 裡有的 typedPastInARow／looksToSkip 計數器歸零(沒有的不新增)。其餘內容(未知的鍵、其他 session)原樣保留。compare-and-swap:expected_version 不是目前的版本(或寫入前檔案被 plugin 改過)回可重試的 you_should_know_conflict;該 session 的註記已不是 kind／line／shown_at 所指那則回 you_should_know_note_changed;兩者都沒有寫入。安裝紀錄與還原同 you_should_know.add_known(新加進 known 的句子記在 added-known.json，還原時 plugin 改過 store 就只拿掉它;view 與計數器只在 plugin 沒改過時隨位元組換回)。沒有 store 回 you_should_know_not_found。
    public struct YouShouldKnowKnewIt: Codable, Sendable, Equatable {
        public var requestId: String
        /// 註記所屬的 Claude session 完整 id(store 的 sessions[].id)。
        public var sessionId: String
        /// 畫面上那則 view 的種類(offer 或 explained);列舉容許未知值，不符合該列現在的 view 就是 you_should_know_note_changed。
        public var kind: String
        /// 註記的句子;同時是要加入 known 的句子(去掉前後空白後不可為空)。
        public var line: String
        /// view 的 shownAt(epoch 毫秒);省略表示該 view 沒有 shownAt。
        public var shownAt: Int?
        /// app 讀到的 store 版本。
        public var expectedVersion: String

        public init(requestId: String, sessionId: String, kind: String, line: String, shownAt: Int? = nil, expectedVersion: String) {
            self.requestId = requestId
            self.sessionId = sessionId
            self.kind = kind
            self.line = line
            self.shownAt = shownAt
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessionId = "session_id"
            case kind
            case line
            case shownAt = "shown_at"
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// 「早就知道」完成。
    public struct YouShouldKnowKnewItResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 目前 store 的版本，下次寫入的 expected_version。
        public var version: String

        public init(requestId: String, version: String) {
            self.requestId = requestId
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 「略過」(raychiutw/purrdr.host#172;對應 app 的 YouShouldKnowAction.dismiss;需要使用者同意,app 先取得同意再送)。只把該 session 的 view 移除，不動 known 與計數器，其餘內容(未知的鍵、其他 session)原樣保留。offer 與 explained 的 view 都能略過。compare-and-swap:expected_version 不是目前的版本(或寫入前檔案被 plugin 改過)回可重試的 you_should_know_conflict;該 session 的註記已不是 kind／line／shown_at 所指那則回 you_should_know_note_changed;兩者都沒有寫入。安裝紀錄與還原同 you_should_know.add_known(view 的改動只在 plugin 沒改過 store 時隨位元組換回;不動 known，所以 added-known.json 不變)。沒有 store 回 you_should_know_not_found，line 去掉前後空白後為空回 invalid_message。
    public struct YouShouldKnowDismiss: Codable, Sendable, Equatable {
        public var requestId: String
        /// 註記所屬的 Claude session 完整 id(store 的 sessions[].id)。
        public var sessionId: String
        /// 畫面上那則 view 的種類(offer 或 explained);列舉容許未知值，不符合該列現在的 view 就是 you_should_know_note_changed。
        public var kind: String
        /// 註記的句子(去掉前後空白後不可為空)，要與該列現在的 view 相同。
        public var line: String
        /// view 的 shownAt(epoch 毫秒);省略表示該 view 沒有 shownAt。
        public var shownAt: Int?
        /// app 讀到的 store 版本。
        public var expectedVersion: String

        public init(requestId: String, sessionId: String, kind: String, line: String, shownAt: Int? = nil, expectedVersion: String) {
            self.requestId = requestId
            self.sessionId = sessionId
            self.kind = kind
            self.line = line
            self.shownAt = shownAt
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessionId = "session_id"
            case kind
            case line
            case shownAt = "shown_at"
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// 「略過」完成。
    public struct YouShouldKnowDismissResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 目前 store 的版本，下次寫入的 expected_version。
        public var version: String

        public init(requestId: String, version: String) {
            self.requestId = requestId
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 「深入了解」(raychiutw/purrdr.host#172;對應 app 的 YouShouldKnowAction.learnMore;需要使用者同意,app 先取得同意再送)。只對帶說明的 offer 有效:該 session 的 view 換成 explained(kind explained、line 不變、text 取原 view 的 explanation、iteration 1、shownAt 為主機現在的 epoch 毫秒)，不動 known 與計數器。view 不是 offer、或 offer 沒有非空白的 explanation(plugin 要另開 agent 產生，主機做不到)都回 you_should_know_note_changed。compare-and-swap:expected_version 不是目前的版本(或寫入前檔案被 plugin 改過)回可重試的 you_should_know_conflict;該 session 的註記已不是 kind／line／shown_at 所指那則回 you_should_know_note_changed;兩者都沒有寫入。安裝紀錄與還原同 you_should_know.add_known(view 的改動只在 plugin 沒改過 store 時隨位元組換回;不動 known，所以 added-known.json 不變)。沒有 store 回 you_should_know_not_found，line 去掉前後空白後為空回 invalid_message。
    public struct YouShouldKnowLearnMore: Codable, Sendable, Equatable {
        public var requestId: String
        /// 註記所屬的 Claude session 完整 id(store 的 sessions[].id)。
        public var sessionId: String
        /// 畫面上那則 view 的種類(offer 或 explained);列舉容許未知值，不符合該列現在的 view 就是 you_should_know_note_changed。
        public var kind: String
        /// 註記的句子(去掉前後空白後不可為空)，要與該列現在的 view 相同。
        public var line: String
        /// view 的 shownAt(epoch 毫秒);省略表示該 view 沒有 shownAt。
        public var shownAt: Int?
        /// app 讀到的 store 版本。
        public var expectedVersion: String

        public init(requestId: String, sessionId: String, kind: String, line: String, shownAt: Int? = nil, expectedVersion: String) {
            self.requestId = requestId
            self.sessionId = sessionId
            self.kind = kind
            self.line = line
            self.shownAt = shownAt
            self.expectedVersion = expectedVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case sessionId = "session_id"
            case kind
            case line
            case shownAt = "shown_at"
            case expectedVersion = "expected_version"
        }
    }
}

extension HostServiceProtocol {
    /// 「深入了解」完成。
    public struct YouShouldKnowLearnMoreResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 目前 store 的版本，下次寫入的 expected_version。
        public var version: String

        public init(requestId: String, version: String) {
            self.requestId = requestId
            self.version = version
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case version
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Purrdr 對 You Should Know store 的修改(raychiutw/purrdr.host#167;app 以 SSH 寫的與主機服務寫的都能還原,安裝紀錄同一格式)。store 仍是最後一次寫入的樣子(plugin 沒再改過)→ 換回第一次寫入前的位元組;之後 plugin 又改過 → 只把 Purrdr 加進 known 的句子(added-known.json)拿掉，其餘保留;使用者刪掉的 store 不再建立;最後移除 ~/.purrdr/you-should-know/。沒有安裝紀錄時什麼都不做(restored 為 false)。紀錄壞了回 host_write_failed。
    public struct YouShouldKnowRestore: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原完成。
    public struct YouShouldKnowRestoreResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 有安裝紀錄並已還原;false 表示沒寫入過，什麼都沒動。
        public var restored: Bool

        public init(requestId: String, restored: Bool) {
            self.requestId = requestId
            self.restored = restored
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case restored
        }
    }
}

extension HostServiceProtocol {
    /// 偵測這台主機裝了哪些 Agent(raychiutw/purrdr.host#167;對應 app 的 HostAgentSettings.configurationFolder)。唯讀，唯讀裝置也可用，不跑 Agent 本身。看家目錄底下各 Agent 的設定資料夾在不在：claude=.claude、codex=.codex、grok=.grok、agy=.gemini/antigravity-cli、pi=.pi、omp=.omp。收到回應就代表連得上主機;一個都沒裝時 agents 仍逐一列出、installed 都是 false(連不上則根本沒有回應)。
    public struct AgentsInstalled: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 每種偵測得到的 Agent 是否裝了。清單隨版本增加，app 對不認得的 agent 忽略。
    public struct AgentsInstalledResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var agents: [InstalledAgent]

        public init(requestId: String, agents: [InstalledAgent]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    public struct InstalledAgent: Codable, Sendable, Equatable {
        /// herdr 的 agent 名稱，例如 claude、codex、agy。
        public var agent: String
        /// 設定資料夾在家目錄底下。
        public var installed: Bool

        public init(agent: String, installed: Bool) {
            self.agent = agent
            self.installed = installed
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case installed
        }
    }
}

extension HostServiceProtocol {
    /// 取模型目錄(raychiutw/purrdr.host#167;對應 app 的 ModelCatalogCommand 與 SSH 的 SSHModelCatalogReader)。唯讀，唯讀裝置也可用。內嵌的 context 上限目錄(protocol/model-catalog.json)隨主機服務發行，一併回;Claude Code 的模型目錄快取只讀 <CLAUDE_CONFIG_DIR 或 ~/.claude>/cache/model-catalog/ 下最新的 *-cc.json，最多 524288 位元組，不接受路徑參數。
    public struct ModelCatalogRead: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 模型目錄。
    public struct ModelCatalogReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 內嵌的 context 上限目錄原文(model-catalog.json 的文字，格式見該檔 description)。
        public var catalog: String
        /// Claude Code 的模型目錄快取原文，app 以既有的 ModelCatalogParser 解析。沒有快取時省略。
        public var claudeCache: String?

        public init(requestId: String, catalog: String, claudeCache: String? = nil) {
            self.requestId = requestId
            self.catalog = catalog
            self.claudeCache = claudeCache
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case catalog
            case claudeCache = "claude_cache"
        }
    }
}

extension HostServiceProtocol {
    /// 讀取這台主機上各 Agent 的「啟用」狀態與各項設定的狀態(raychiutw/purrdr.host#378、spec #377、ADR-0033;welcome.features 有 agent_activation 才能用)。唯讀,唯讀裝置也可用。啟用 Agent 由主機記錄哪些已配對、未撤銷的裝置啟用了它:第一支裝置啟用時主機把該 Agent 需要的設定全部裝好,最後一支停用(或被撤銷)時才全部還原。
    public struct AgentActivationStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 各 Agent 的啟用狀態。
    public struct AgentActivationStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 每種 Agent(claude、codex、grok、agy、pi、omp)一筆,依這個順序。
        public var agents: [AgentActivation]

        public init(requestId: String, agents: [AgentActivation]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 這支裝置啟用某種 Agent(寫入類,唯讀裝置被拒)。agent 只接受 claude、codex、grok、agy、pi 或 omp(其他回 invalid_message)。冪等:同一支裝置重複啟用不重複記、設定都裝好時不重裝;已啟用但某項設定沒裝好(失敗或被使用者刪掉)時,再送一次就是「再試一次」,只補沒裝好的項目。第一支裝置啟用時依序安裝該 Agent 需要的項目(Claude Code:Agent 整合、Claude Code hook),已裝好的(例如舊版 app 開過的 hook)視為完成、不重寫;單項失敗不影響其他項,失敗項在回覆的 items 裡帶原因碼,啟用紀錄照樣保留。第二支以後的裝置啟用只記錄。回覆帶所有 Agent 的最新狀態。
    public struct AgentActivationEnable: Codable, Sendable, Equatable {
        public var requestId: String
        /// claude、codex、grok、agy、pi 或 omp。
        public var agent: String

        public init(requestId: String, agent: String) {
            self.requestId = requestId
            self.agent = agent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
        }
    }
}

extension HostServiceProtocol {
    /// 啟用完成(安裝失敗也是這個回覆,失敗在對應項目的 state 與 reason)。
    public struct AgentActivationEnableResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 每種 Agent(claude、codex、grok、agy、pi、omp)一筆,依這個順序。
        public var agents: [AgentActivation]

        public init(requestId: String, agents: [AgentActivation]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 這支裝置停用某種 Agent(寫入類,唯讀裝置被拒)。冪等:沒啟用過時什麼都不做。還有其他已配對、未撤銷的裝置啟用著時只改紀錄、不動主機上的設定;這支是最後一支才依序還原 Purrdr 加的設定(沿用各項既有的還原紀錄,使用者自己裝的不動)。回覆帶所有 Agent 的最新狀態。
    public struct AgentActivationDisable: Codable, Sendable, Equatable {
        public var requestId: String
        /// claude、codex、grok、agy、pi 或 omp。
        public var agent: String

        public init(requestId: String, agent: String) {
            self.requestId = requestId
            self.agent = agent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
        }
    }
}

extension HostServiceProtocol {
    /// 停用完成。
    public struct AgentActivationDisableResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 每種 Agent(claude、codex、grok、agy、pi、omp)一筆,依這個順序。
        public var agents: [AgentActivation]

        public init(requestId: String, agents: [AgentActivation]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 升級登記(寫入類):app 一次送這支裝置目前啟用的 Agent 清單,語意等同對每一種逐一 agent_activation.enable。清單裡有不認得的 agent 回 invalid_message,什麼都不做。
    public struct AgentActivationRegister: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這支裝置啟用的 Agent(claude、codex、grok、agy、pi、omp)。
        public var agents: [String]

        public init(requestId: String, agents: [String]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 登記完成。
    public struct AgentActivationRegisterResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 每種 Agent(claude、codex、grok、agy、pi、omp)一筆,依這個順序。
        public var agents: [AgentActivation]

        public init(requestId: String, agents: [AgentActivation]) {
            self.requestId = requestId
            self.agents = agents
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
        }
    }
}

extension HostServiceProtocol {
    /// 一種 Agent 的啟用狀態。
    public struct AgentActivation: Codable, Sendable, Equatable {
        /// claude、codex、grok、agy、pi 或 omp。
        public var agent: String
        /// 這支裝置是否啟用了這種 Agent。
        public var enabled: Bool
        /// 目前有幾支已配對、未撤銷的裝置啟用(含這支)。大於 1 時關掉這支不會動主機上的設定。不看裝置現在有沒有連線。
        public var deviceCount: Int
        /// 這種 Agent 啟用時主機要裝的各項設定與目前狀態(沒有這一項的 Agent 不列)。
        public var items: [AgentActivationItem]
        /// 這次操作新裝好了設定,已經在跑的這種 Agent 要重開才生效。只在 enable、register 的回覆可能為 true;之後讀 status 不保留(false)。
        public var restartRequired: Bool

        public init(agent: String, enabled: Bool, deviceCount: Int, items: [AgentActivationItem], restartRequired: Bool) {
            self.agent = agent
            self.enabled = enabled
            self.deviceCount = deviceCount
            self.items = items
            self.restartRequired = restartRequired
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case enabled
            case deviceCount = "device_count"
            case items
            case restartRequired = "restart_required"
        }
    }
}

extension HostServiceProtocol {
    /// 啟用 Agent 要裝的一項設定。
    public struct AgentActivationItem: Codable, Sendable, Equatable {
        /// 項目:agent_integration(herdr 的 Agent 整合)、claude_hook(Claude Code hook)、codex_pane_title(Codex 標題帶 thread ID,ADR-0028)、antigravity_approval(Antigravity 手機核准 hook)、antigravity_usage(Antigravity 用量讀取)。之後的版本可能增加,app 對不認得的項目忽略。
        public var item: String
        public var state: AgentActivationItemState
        /// state 是 failed 或 locked 時的原因碼,以項目名稱開頭、看得出是哪一項。分類規則:使用者自己的設定檔讀不懂、無法安全修改或唯讀(Purrdr 不寫、重試沒用)一律是 locked;找不到、權限或寫入錯誤、內部錯誤是 failed(可再試一次)。locked:claude_settings_locked(Claude Code 的 hook 被停用或組織設定鎖住)、claude_settings_not_json、codex_pane_title_config_unsafe(config.toml 不是合法 TOML 或形狀無法安全修改)、codex_pane_title_settings_locked(config.toml 唯讀)、antigravity_approval_settings_not_json、antigravity_approval_settings_locked(hooks.json 唯讀)、antigravity_usage_settings_not_json、antigravity_usage_settings_locked(settings.json 唯讀)。failed:agent_integration_herdr_not_found、agent_integration_herdr_too_old、agent_integration_agent_not_found(該 Agent 的設定資料夾不存在)、agent_integration_unsupported、agent_integration_permission_denied、agent_integration_failed、agent_integration_internal_error(整合的內部錯誤)、agent_integration_journal_failed(整合的安裝紀錄壞了或寫不進去)、claude_not_found、claude_write_failed、claude_internal_error、codex_pane_title_config_not_found、codex_pane_title_permission_denied、codex_pane_title_failed、codex_pane_title_journal_failed、codex_pane_title_internal_error、antigravity_approval_not_found、antigravity_approval_write_failed、antigravity_approval_internal_error、antigravity_usage_not_found、antigravity_usage_write_failed、antigravity_usage_internal_error。
        public var reason: String?
        /// 原因的安全摘要(英文,給人看;已去控制字元、家目錄換成 ~、最多 400 字元)。
        public var message: String?
        /// reason 是 agent_integration_herdr_too_old 時,至少需要的 herdr 版本(正式版,例如 0.7.5)。省略是主機說不出來,或主機較舊。
        public var minimumHerdrVersion: String?

        public init(item: String, state: AgentActivationItemState, reason: String? = nil, message: String? = nil, minimumHerdrVersion: String? = nil) {
            self.item = item
            self.state = state
            self.reason = reason
            self.message = message
            self.minimumHerdrVersion = minimumHerdrVersion
        }

        private enum CodingKeys: String, CodingKey {
            case item
            case state
            case reason
            case message
            case minimumHerdrVersion = "minimum_herdr_version"
        }
    }
}

extension HostServiceProtocol {
    /// installed:已裝好;not_installed:沒裝;installing:安裝中(主機目前不會在回覆裡留這個值,保留給之後);failed:這次安裝失敗(附 reason);locked:被使用者或組織的設定鎖住無法開啟(例如 Claude Code 的 disableAllHooks);not_applicable:這種 Agent 沒有這一項。列舉容許未知值。
    public enum AgentActivationItemState: String, Codable, Sendable, CaseIterable {
        case installed
        case notInstalled = "not_installed"
        case installing
        case failed
        case locked
        case notApplicable = "not_applicable"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentActivationItemState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 各 Agent 的 herdr 整合狀態(raychiutw/purrdr.host#169;welcome.features 有 agent_integration 才能用)。對應 herdr integration status。沒有裝 herdr 的整合時 herdr 不會回報 agent_session,app 的聊天讀不到對話(畫面卡在「正在準備」),app 先查這個再決定要不要請使用者同意安裝。唯讀，唯讀裝置也可用，不改任何檔案。與 agents.installed 分開:那個是 Agent 本身裝了沒有，這個是 herdr 的整合裝了沒有。herdr 找不到回 agent_integration_herdr_not_found;herdr 太舊沒有 integration 指令回 agent_integration_herdr_too_old。
    public struct AgentIntegrationStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 列出的每個整合的狀態。清單隨 herdr 版本增加，app 對不認得的 agent 忽略。herdr 沒有整合的 Agent(claude、codex、grok、agy、pi、omp 之中)以 state unsupported 列出。
    public struct AgentIntegrationStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var integrations: [AgentIntegration]

        public init(requestId: String, integrations: [AgentIntegration]) {
            self.requestId = requestId
            self.integrations = integrations
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case integrations
        }
    }
}

extension HostServiceProtocol {
    public struct AgentIntegration: Codable, Sendable, Equatable {
        /// Agent 名稱，與 agents.installed 同一套(claude、codex、grok、agy、pi、omp…;herdr 的 antigravity-cli 對應 agy);herdr 列出但 Purrdr 沒有對應名稱的用 herdr 的整合名稱。
        public var agent: String
        public var state: AgentIntegrationState
        /// 已安裝的整合版本(herdr 的 vN);outdated 且是沒有版本標記的舊檔(herdr 的 legacy)、或沒安裝時省略。
        public var version: Int?
        /// 這版 herdr 帶的整合版本;current 時等於 version,not_installed 時省略。
        public var latestVersion: Int?
        /// herdr 回報的整合檔路徑;在家目錄底下時是相對家目錄、以 / 分隔的路徑(Windows 也是)，否則原樣。
        public var path: String?
        /// 安裝紀錄顯示這個整合是 Purrdr 裝的(裝之前不存在);只有這種才能用 agent_integration.restore 還原。
        public var installedByPurrdr: Bool

        public init(agent: String, state: AgentIntegrationState, version: Int? = nil, latestVersion: Int? = nil, path: String? = nil, installedByPurrdr: Bool) {
            self.agent = agent
            self.state = state
            self.version = version
            self.latestVersion = latestVersion
            self.path = path
            self.installedByPurrdr = installedByPurrdr
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case state
            case version
            case latestVersion = "latest_version"
            case path
            case installedByPurrdr = "installed_by_purrdr"
        }
    }
}

extension HostServiceProtocol {
    /// current:已安裝且是最新版;outdated:已安裝但比這版 herdr 帶的舊(重裝即更新);not_installed:沒安裝;unsupported:這版 herdr 沒有這個 Agent 的整合。列舉容許未知值。
    public enum AgentIntegrationState: String, Codable, Sendable, CaseIterable {
        case current
        case outdated
        case notInstalled = "not_installed"
        case unsupported
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentIntegrationState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 安裝某個 Agent 的 herdr 整合(raychiutw/purrdr.host#169;welcome.features 有 agent_integration 才能用;需要使用者同意,app 先取得同意再送)。對應 herdr integration install <agent>。agent 只接受 claude、codex、grok、agy、pi、omp(其他回 invalid_message)。herdr 會寫入該 Agent 設定資料夾底下的 hook 腳本，並在設定檔加入 SessionStart hook 項目(claude:~/.claude/hooks/herdr-agent-state.sh 與 ~/.claude/settings.json;codex:~/.codex/herdr-agent-state.sh、hooks.json、config.toml 的 [features] hooks = true;grok:~/.grok/hooks/;agy:~/.gemini/config/hooks/ 與 hooks.json;pi:~/.pi/agent/extensions/;omp:~/.omp/agent/extensions/;細節見 AGENTS.md)，使用者設定檔裡其他內容原樣保留。重複安裝不會再改檔案。安裝前先記下這個整合原本的狀態(~/.purrdr/agent-integration/journal.json):原本就裝了(使用者自己裝的或舊版)，agent_integration.restore 不會移除。成功回新的狀態與 restart_required true(已經在跑的 Agent 不會補送 session,要重開)。失敗回可分類的錯誤碼、沒有半套紀錄:agent_integration_herdr_not_found、agent_integration_herdr_too_old、agent_integration_agent_not_found(該 Agent 的設定資料夾不存在，先裝 Agent)、agent_integration_unsupported(herdr 沒有這個 Agent 的整合)、agent_integration_permission_denied、agent_integration_failed(message 是 herdr 輸出的安全摘要)。
    public struct AgentIntegrationInstall: Codable, Sendable, Equatable {
        public var requestId: String
        /// claude、codex、grok、agy、pi 或 omp。
        public var agent: String

        public init(requestId: String, agent: String) {
            self.requestId = requestId
            self.agent = agent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成。
    public struct AgentIntegrationInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 安裝後重新查到的狀態。
        public var integration: AgentIntegration
        /// 永遠是 true:已經在跑的 Agent 不會補送 session，要重開才生效。
        public var restartRequired: Bool

        public init(requestId: String, integration: AgentIntegration, restartRequired: Bool) {
            self.requestId = requestId
            self.integration = integration
            self.restartRequired = restartRequired
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case integration
            case restartRequired = "restart_required"
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Purrdr 裝的 herdr 整合(raychiutw/purrdr.host#169;welcome.features 有 agent_integration 才能用;需要使用者同意)。對應 herdr integration uninstall <agent>,但只還原安裝紀錄裡「裝之前不存在」的整合:沒有紀錄(不是 Purrdr 裝的)或紀錄顯示裝之前就已安裝(使用者自己裝的、舊版)時不動任何檔案，restored 為 false 並附 reason。herdr 移除整合時只拿掉它自己的 hook 項目，不動使用者其他設定(codex 的 [features] hooks = true 與空的 hooks 資料夾會留著)。還原後移除該 Agent 的安裝紀錄。錯誤碼同 agent_integration.install。
    public struct AgentIntegrationRestore: Codable, Sendable, Equatable {
        public var requestId: String
        /// claude、codex、grok、agy、pi 或 omp。
        public var agent: String

        public init(requestId: String, agent: String) {
            self.requestId = requestId
            self.agent = agent
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agent
        }
    }
}

extension HostServiceProtocol {
    /// 還原結果。
    public struct AgentIntegrationRestoreResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// true:Purrdr 裝的整合已移除;false:沒有動任何檔案，原因見 reason。
        public var restored: Bool
        /// restored 為 false 時才有。
        public var reason: AgentIntegrationRestoreSkipped?
        /// 還原後(或沒動時)重新查到的狀態。
        public var integration: AgentIntegration

        public init(requestId: String, restored: Bool, reason: AgentIntegrationRestoreSkipped? = nil, integration: AgentIntegration) {
            self.requestId = requestId
            self.restored = restored
            self.reason = reason
            self.integration = integration
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case restored
            case reason
            case integration
        }
    }
}

extension HostServiceProtocol {
    /// not_installed_by_purrdr:安裝紀錄裡沒有這個 Agent(不是 Purrdr 裝的);user_installed:安裝紀錄顯示裝之前就已安裝，不移除(紀錄也一併清掉，之後不再當作 Purrdr 裝的);already_removed:紀錄顯示是 Purrdr 裝的，但整合已經不在了(使用者自己移除了)，沒有再執行 herdr，紀錄清掉。列舉容許未知值。
    public enum AgentIntegrationRestoreSkipped: String, Codable, Sendable, CaseIterable {
        case notInstalledByPurrdr = "not_installed_by_purrdr"
        case userInstalled = "user_installed"
        case alreadyRemoved = "already_removed"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentIntegrationRestoreSkipped(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 查詢 Codex 的標題設定是否帶 thread ID(raychiutw/purrdr.host#229、ADR-0028;welcome.features 有 codex_pane_title 才能用)。主機服務把 Codex 的 Pane 對到 thread 靠標題裡的 thread ID(config.toml 的 [tui] terminal_title 含 thread-id);沒有這項設定時，連共用 daemon 的 Codex Pane 可能被 herdr 認錯。唯讀，唯讀裝置也可用，不改任何檔案。Codex 設定資料夾(CODEX_HOME 或 ~/.codex)不存在回 state codex_not_found(不是錯誤)，設定檔壞了或形狀不認得回 config_unreadable。
    public struct CodexPaneTitleStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Codex 標題設定的現況。
    public struct CodexPaneTitleStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var setting: CodexPaneTitleSetting

        public init(requestId: String, setting: CodexPaneTitleSetting) {
            self.requestId = requestId
            self.setting = setting
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case setting
        }
    }
}

extension HostServiceProtocol {
    public struct CodexPaneTitleSetting: Codable, Sendable, Equatable {
        public var state: CodexPaneTitleState
        /// 安裝紀錄顯示 thread-id 是 Purrdr 加的(加之前設定裡沒有)且現在還在;只有這種才能用 codex_pane_title.restore 還原。
        public var installedByPurrdr: Bool
        /// Codex 的 config.toml 路徑;在家目錄底下時是相對家目錄、以 / 分隔的路徑(Windows 也是)，否則原樣(CODEX_HOME 指到別處時)。
        public var path: String?

        public init(state: CodexPaneTitleState, installedByPurrdr: Bool, path: String? = nil) {
            self.state = state
            self.installedByPurrdr = installedByPurrdr
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case installedByPurrdr = "installed_by_purrdr"
            case path
        }
    }
}

extension HostServiceProtocol {
    /// enabled:標題項目已含 thread-id;not_enabled:還沒有(可安裝);codex_not_found:Codex 設定資料夾不存在，無法安裝;config_unreadable:config.toml 不是合法 TOML 或 terminal_title 的形狀 Purrdr 無法安全修改，安裝會被拒。列舉容許未知值。
    public enum CodexPaneTitleState: String, Codable, Sendable, CaseIterable {
        case enabled
        case notEnabled = "not_enabled"
        case codexNotFound = "codex_not_found"
        case configUnreadable = "config_unreadable"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = CodexPaneTitleState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 在 Codex 的標題設定加上 thread ID(raychiutw/purrdr.host#229、ADR-0028;welcome.features 有 codex_pane_title 才能用;需要使用者同意，app 先列出會改的檔案、取得同意才送)。直接編輯 config.toml([tui] terminal_title 陣列最後加一項 thread-id;沒有這個鍵時寫入 Codex 的預設標題項目 spinner、project 再加 thread-id，標題不會少掉原本看到的項目;[tui] 表不存在時新增)，使用者其他的鍵、註解、順序原樣保留，不用 -c(帶 -c 的 Codex 不連 daemon)。Codex 設定資料夾不存在回 codex_pane_title_config_not_found，不建立任何東西。重複安裝不會再改檔案。安裝前先記下原本的狀態(~/.purrdr/codex-pane-title/journal.json):原本就有 thread-id(使用者自己設的)，codex_pane_title.restore 不會移除。成功回新的狀態與 restart_required true(已經在跑的 Codex 不會更新標題，要重開)。失敗回可分類的錯誤碼、沒有半套紀錄:codex_pane_title_config_not_found、codex_pane_title_config_unsafe(不是合法 TOML 或 terminal_title 的形狀無法安全修改，檔案原封不動)、codex_pane_title_permission_denied、codex_pane_title_failed(message 是安全摘要:去控制字元、家目錄換成 ~、最多 400 字元)。
    public struct CodexPaneTitleInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成。
    public struct CodexPaneTitleInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 安裝後重新讀到的狀態。
        public var setting: CodexPaneTitleSetting
        /// 永遠是 true:已經在跑的 Codex 不會更新標題，要重開才生效。
        public var restartRequired: Bool

        public init(requestId: String, setting: CodexPaneTitleSetting, restartRequired: Bool) {
            self.requestId = requestId
            self.setting = setting
            self.restartRequired = restartRequired
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case setting
            case restartRequired = "restart_required"
        }
    }
}

extension HostServiceProtocol {
    /// 還原 Purrdr 加的 Codex 標題項目(raychiutw/purrdr.host#229、ADR-0028;welcome.features 有 codex_pane_title 才能用;需要使用者同意)。只移除安裝紀錄裡「加之前沒有」的那一項 thread-id，其餘原樣保留;沒有紀錄(不是 Purrdr 加的)或紀錄顯示加之前就有(使用者自己設的)時不動任何檔案，restored 為 false 並附 reason。原本沒有 terminal_title 鍵而由 Purrdr 寫入的，還原後留下 spinner、project(與沒有鍵時 Codex 的預設標題相同)。
    public struct CodexPaneTitleRestore: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 還原結果。
    public struct CodexPaneTitleRestoreResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// true:Purrdr 加的項目已移除;false:沒有動任何檔案，原因見 reason。
        public var restored: Bool
        /// restored 為 false 時才有。
        public var reason: CodexPaneTitleRestoreSkipped?
        /// 還原後(或沒動時)重新讀到的狀態。
        public var setting: CodexPaneTitleSetting

        public init(requestId: String, restored: Bool, reason: CodexPaneTitleRestoreSkipped? = nil, setting: CodexPaneTitleSetting) {
            self.requestId = requestId
            self.restored = restored
            self.reason = reason
            self.setting = setting
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case restored
            case reason
            case setting
        }
    }
}

extension HostServiceProtocol {
    /// not_installed_by_purrdr:安裝紀錄裡沒有(不是 Purrdr 加的);user_configured:安裝紀錄顯示加之前就有 thread-id，不移除(紀錄也一併清掉);already_removed:紀錄顯示是 Purrdr 加的，但設定裡已經沒有 thread-id(使用者自己移除了)，沒有動檔案，紀錄清掉。列舉容許未知值。
    public enum CodexPaneTitleRestoreSkipped: String, Codable, Sendable, CaseIterable {
        case notInstalledByPurrdr = "not_installed_by_purrdr"
        case userConfigured = "user_configured"
        case alreadyRemoved = "already_removed"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = CodexPaneTitleRestoreSkipped(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 讀 herdr 設定檔的主題(raychiutw/purrdr.host#155,0.56.0 起;welcome.features 有 herdr_theme 才能用)。唯讀，唯讀裝置也可用，主機服務絕不改 herdr 的設定。設定檔位置規則同快捷鍵安裝:HERDR_CONFIG_PATH、XDG_CONFIG_HOME/herdr、Windows 的 APPDATA 下的 herdr、macOS／Linux 的 ~/.config/herdr。設定檔不存在、沒有 [theme]、TOML 壞掉都是正常的回應(state),不是錯誤。
    public struct HerdrThemeRead: Codable, Sendable, Equatable {
        public var requestId: String
        /// app 手上的版本指紋(上一次回的 version);設定檔沒變就回 unchanged 且不帶內容。
        public var knownVersion: String?

        public init(requestId: String, knownVersion: String? = nil) {
            self.requestId = requestId
            self.knownVersion = knownVersion
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case knownVersion = "known_version"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 主題。toml 只含 [theme] 與它底下的子表(如 [theme.custom]、[theme.custom.dark]),寫成表頭加 鍵 = 字串／true／false 的形式，app 現有的主題解析可直接使用;設定檔的其他段落不回傳。
    public struct HerdrThemeReadResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var state: HerdrThemeState
        /// 設定檔的版本與 known_version 相同:不帶 toml,app 沿用上次的內容。
        public var unchanged: Bool
        /// 設定檔內容的版本指紋(SHA-256 十六進位);設定檔不存在(missing)時沒有這欄。
        public var version: String?
        /// 只在 state 是 theme 且 unchanged 為 false 時有。
        public var toml: String?

        public init(requestId: String, state: HerdrThemeState, unchanged: Bool, version: String? = nil, toml: String? = nil) {
            self.requestId = requestId
            self.state = state
            self.unchanged = unchanged
            self.version = version
            self.toml = toml
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case state
            case unchanged
            case version
            case toml
        }
    }
}

extension HostServiceProtocol {
    /// 主題參考檔 ~/.purrdr/theme/README.md 的安裝狀態(raychiutw/purrdr.host#155,0.56.0 起;welcome.features 有 herdr_theme 才能用)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct ThemeReferenceStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 主題參考檔的安裝狀態(theme_reference.install／remove 的結果欄位相同)。
    public struct ThemeReferenceStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.purrdr/theme/README.md 存在(使用者自己刪掉後是 false)。
        public var installed: Bool

        public init(requestId: String, installed: Bool) {
            self.requestId = requestId
            self.installed = installed
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
        }
    }
}

extension HostServiceProtocol {
    /// 放主題參考檔 ~/.purrdr/theme/README.md(raychiutw/purrdr.host#155,0.56.0 起;需要使用者同意,app 先取得同意再送)。內容說明 Purrdr 用了 herdr 主題的哪些 token 與對比規則(英文，給主機上的人與 agent 看)。只寫 ~/.purrdr/theme/,不改 herdr 設定;安裝紀錄在 ~/.purrdr/theme/journal.json。已裝好時結果相同。寫入類:唯讀裝置回 read_only_device。
    public struct ThemeReferenceInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成，帶安裝後的狀態(欄位同 theme_reference.status.result)。
    public struct ThemeReferenceInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.purrdr/theme/README.md 存在(使用者自己刪掉後是 false)。
        public var installed: Bool

        public init(requestId: String, installed: Bool) {
            self.requestId = requestId
            self.installed = installed
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
        }
    }
}

extension HostServiceProtocol {
    /// 移除主題參考檔(raychiutw/purrdr.host#155,0.56.0 起;解除安裝主機服務時也會移除)。整個 ~/.purrdr/theme/ 刪除，主機與安裝前相同;沒有安裝時什麼都不做。寫入類:唯讀裝置回 read_only_device。
    public struct ThemeReferenceRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 移除完成，帶移除後的狀態(欄位同 theme_reference.status.result)。
    public struct ThemeReferenceRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.purrdr/theme/README.md 存在(使用者自己刪掉後是 false)。
        public var installed: Bool

        public init(requestId: String, installed: Bool) {
            self.requestId = requestId
            self.installed = installed
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
        }
    }
}

extension HostServiceProtocol {
    /// Codex 啟動器的安裝狀態(raychiutw/purrdr.host#147、#165,0.56.0 起;Unix 是 ~/.local/bin/codex,Windows 是 PowerShell profile 裡的標記區塊;welcome.features 有 codex_launcher 才能用)。唯讀，唯讀裝置也可用。安裝紀錄壞了回 host_write_failed。
    public struct CodexLauncherStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// Codex 啟動器的安裝狀態(codex_launcher.install／remove 的結果欄位相同)。
    public struct CodexLauncherStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.local/bin/codex 是 Purrdr 裝的(有安裝紀錄，內容也還是安裝寫入的);使用者自己放了別的 codex 時是 false。app 先前裝的也算。Windows 看的是 PowerShell profile 的標記區塊(有安裝紀錄、區塊仍是安裝寫入的、記錄的路徑也還是現在的 profile 路徑);profile 被改過或搬位置時是 false。
        public var installed: Bool
        /// 這個平台可以安裝(macOS、Linux、Windows 都是 true);false 時 codex_launcher.install 回 codex_launcher_unsupported(目前沒有平台是 false)。
        public var supported: Bool

        public init(requestId: String, installed: Bool, supported: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// 安裝 Codex 啟動器(raychiutw/purrdr.host#147,0.56.0 起;需要使用者同意,app 先取得同意再送)。在 ~/.local/bin/codex 放一個 POSIX sh 啟動器:在 herdr 的 pane 裡執行時(HERDR_ENV 為 1 或有 HERDR_PANE_ID)，確保命令列有且只有一個 --no-daemon(使用者已帶就不重複，-- 之後的參數不動)再交給 PATH 上真正的 codex，其他參數原樣傳下去;pane 外原樣交給真的 codex、不加任何參數。預設不連共用 daemon(只有 macOS 與 Windows 非提升權限、且 config.toml 的標題含 thread-id 時才省略 --no-daemon,ADR-0028)的原因:herdr 以 SessionStart hook 讀「跑這個 session 的程序」的環境變數認 pane，連 daemon 時跑 session 的是 daemon，繼承的是最先啟動它的那個 pane，其他 pane 的 session 會被報成那個 pane;不連 daemon 時就是 TUI 本身，pane 身分本來就在，不需要也不再以 -c 注入。0.58.0 起舊版(注入 -c shell_environment_policy.set.*)的啟動器與 profile 區塊，只要有安裝紀錄且內容沒被改過，install 會換成新版。~/.local/bin/codex 已有別的檔案(使用者自己的 codex)時不覆蓋，回 codex_launcher_exists。app 先前經 SSH 裝的啟動器(有安裝紀錄)直接接手、不重複安裝。安裝紀錄在 ~/.purrdr/codex-launcher/journal.json(與 app 相同格式，記下建立的資料夾)。已裝好時結果相同。Windows(0.56.0 起,raychiutw/purrdr.host#165)不放檔案，改在 PowerShell 7 與 Windows PowerShell 5.1 的 profile(文件資料夾底下的 PowerShell、WindowsPowerShell 資料夾,OneDrive 或其他磁碟的重新導向都跟著走;PowerShell 7 的不存在就建立並記錄，5.1 的只在原本就存在時才寫，因為它預設禁止執行指令碼，新建只會讓每次開啟都報錯)各加一段以 # >>> Purrdr Codex launcher >>> 與 # <<< Purrdr Codex launcher <<< 包起來的 codex 函式，只在 HERDR_ENV 為 1(herdr 的 Pane)時才定義:確保有且只有一個 --no-daemon(不注入 Pane 身分)，其餘參數原樣交給真正的 codex，找不到時印出說明並以 127 結束。只增刪自己的區塊，使用者其他內容不動;profile 裡已有標記區塊但不是 Purrdr 寫的時回 codex_launcher_exists;UTF-16 編碼的 profile、讀取後到寫入前被改過的 profile 不編輯(回 host_write_failed)。不涵蓋:以 -NoProfile 啟動的 PowerShell、cmd、Git Bash 的 Pane。PowerShell 會自己吃掉命令列上單獨的 --。寫入類:唯讀裝置回 read_only_device。
    public struct CodexLauncherInstall: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 安裝完成，帶安裝後的狀態(欄位同 codex_launcher.status.result)。
    public struct CodexLauncherInstallResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.local/bin/codex 是 Purrdr 裝的(有安裝紀錄，內容也還是安裝寫入的);使用者自己放了別的 codex 時是 false。app 先前裝的也算。Windows 看的是 PowerShell profile 的標記區塊(有安裝紀錄、區塊仍是安裝寫入的、記錄的路徑也還是現在的 profile 路徑);profile 被改過或搬位置時是 false。
        public var installed: Bool
        /// 這個平台可以安裝(macOS、Linux、Windows 都是 true);false 時 codex_launcher.install 回 codex_launcher_unsupported(目前沒有平台是 false)。
        public var supported: Bool

        public init(requestId: String, installed: Bool, supported: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// 移除 Codex 啟動器(raychiutw/purrdr.host#147,0.56.0 起;解除安裝主機服務時也會移除)。刪掉啟動器與安裝時建立的空資料夾，再刪 ~/.purrdr/codex-launcher/，主機與安裝前相同;使用者安裝後換成自己的 codex 時保留它，沒有安裝時什麼都不做。Windows 拿掉 profile 裡自己的標記區塊(安裝時建立而空了的 profile 與空資料夾一併刪除)，使用者其他內容與安裝後改過的區塊保留。寫入類:唯讀裝置回 read_only_device。
    public struct CodexLauncherRemove: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 移除完成，帶移除後的狀態(欄位同 codex_launcher.status.result)。
    public struct CodexLauncherRemoveResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// ~/.local/bin/codex 是 Purrdr 裝的(有安裝紀錄，內容也還是安裝寫入的);使用者自己放了別的 codex 時是 false。app 先前裝的也算。Windows 看的是 PowerShell profile 的標記區塊(有安裝紀錄、區塊仍是安裝寫入的、記錄的路徑也還是現在的 profile 路徑);profile 被改過或搬位置時是 false。
        public var installed: Bool
        /// 這個平台可以安裝(macOS、Linux、Windows 都是 true);false 時 codex_launcher.install 回 codex_launcher_unsupported(目前沒有平台是 false)。
        public var supported: Bool

        public init(requestId: String, installed: Bool, supported: Bool) {
            self.requestId = requestId
            self.installed = installed
            self.supported = supported
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installed
            case supported
        }
    }
}

extension HostServiceProtocol {
    /// 還原舊版 app 以密碼加進 authorized_keys 的公鑰(raychiutw/purrdr.host#177,welcome.features 有 authorized_key_restore;需要使用者同意,app 刪除主機時送)。依 app 留下的安裝紀錄(~/.purrdr/authorized-key/journal.json,Windows 管理員另有 journal 旁的 administrators_authorized_keys.json)還原:使用者檔案(~/.ssh/authorized_keys)仍是安裝寫入的樣子就換回安裝前的內容(原本不存在就刪除，安裝時建立而空了的 ~/.ssh 一併移除);安裝後使用者又改過就只拿掉 public_key 那一整行(前後空白不計，其餘公鑰與換行格式原樣保留，註解不同的行不算)。Windows 管理員帳號另處理 %ProgramData%\ssh\administrators_authorized_keys(有 administrators_authorized_keys.json 才處理):沒再改過就換回原狀，改過就只拿掉那一行，寫入後權限維持只給 Administrators 與 SYSTEM;主機服務沒有提權(Windows 以一般身分啟動的主機服務拿到未提權的權杖，讀不了這個檔案)、使用者已不在 Administrators 或寫不進去時，這一段不動檔案、保留 administrators_authorized_keys.json 等之後重試，且不擋使用者檔案的還原，結果以 administrators_pending 回報。紀錄在使用者可寫的 ~/.purrdr/，所以不整份信任:只有檔案正好是 app 的附加寫法(安裝前內容、結尾沒換行先補一個換行、公鑰、換行)時才換回安裝前內容(沒有安裝前內容就只在整個檔案正好是公鑰那一行時刪檔);其他情形一律只拿掉那一行。只依安裝紀錄動手:沒有安裝紀錄不動任何檔案;安裝後使用者自己刪掉檔案不會重建。寫入以暫存檔原子換上並保留原權限。使用者紀錄與管理員紀錄都處理完才移除 ~/.purrdr/authorized-key/。安裝紀錄壞了、記著 authorized_keys 以外的檔案或 .ssh 以外的建立資料夾回 host_write_failed，不動任何檔案;public_key 空白、少於演算法與 base64 兩欄、含換行或控制字元回 invalid_message。寫入類:唯讀裝置回 read_only_device。
    public struct AuthorizedKeyRestore: Codable, Sendable, Equatable {
        public var requestId: String
        /// 當初加進 authorized_keys 的那一行(OpenSSH 一行格式，含註解，與 app 安裝時寫入的完全相同)。
        public var publicKey: String

        public init(requestId: String, publicKey: String) {
            self.requestId = requestId
            self.publicKey = publicKey
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case publicKey = "public_key"
        }
    }
}

extension HostServiceProtocol {
    /// 還原結果。restored 為 true 表示至少改動了一個檔案(換回安裝前的內容、刪除或拿掉那一行);false 時沒有改任何檔案，原因見 reason。使用者檔案的紀錄不論結果都會清掉;Windows 管理員檔案因沒提權等原因沒處理時 administrators_pending 為 true，那一份紀錄保留給之後重試(此時沒改任何檔案也不會有 reason)。
    public struct AuthorizedKeyRestoreResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var restored: Bool
        /// restored 為 false 時才有;administrators_pending 為 true 且沒改任何檔案時沒有。
        public var reason: AuthorizedKeyRestoreSkipped?
        /// true 表示 Windows 管理員檔案(administrators_authorized_keys)還沒處理(主機服務沒提權、使用者已不在 Administrators 或寫不進去)，它的紀錄保留，提權後再送一次 authorized_key.restore 即可重試。沒有這個欄位等於 false。
        public var administratorsPending: Bool?

        public init(requestId: String, restored: Bool, reason: AuthorizedKeyRestoreSkipped? = nil, administratorsPending: Bool? = nil) {
            self.requestId = requestId
            self.restored = restored
            self.reason = reason
            self.administratorsPending = administratorsPending
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case restored
            case reason
            case administratorsPending = "administrators_pending"
        }
    }
}

extension HostServiceProtocol {
    /// not_installed_by_purrdr:沒有安裝紀錄(不是 app 用密碼加的)，什麼都沒動;already_removed:有安裝紀錄，但檔案已經不在或裡面已經沒有那一行(使用者自己處理過了)，檔案沒動、紀錄清掉。列舉容許未知值。
    public enum AuthorizedKeyRestoreSkipped: String, Codable, Sendable, CaseIterable {
        case notInstalledByPurrdr = "not_installed_by_purrdr"
        case alreadyRemoved = "already_removed"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AuthorizedKeyRestoreSkipped(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 訂閱 Agent 的請求(0.56.0 起,raychiutw/purrdr.host#129;welcome.features 有 agent_requests 才能用):Agent 停下來等裝置回答的事，目前是 Claude、Antigravity 與 Codex 的權限請求(kind permission)與提問(kind question,要在 kinds 要求)。Codex 的卡片只在 Codex TUI 連到共用 app-server daemon 時才出現;--no-daemon 不會有,Windows 只在非提升權限且標題設定含 thread-id 時連 daemon(ADR-0028),此時 Codex 照常在終端機詢問。唯讀裝置也能訂閱(只能看，不能回答)。回結果帶目前還在等的請求，之後以 agent_request.opened／agent_request.closed 推送，直到 agent_requests.unsubscribe 或連線結束。請求不因壅塞遺失:訂閱的待送超量時這些推送照送。請求只存在記憶體，不進任何紀錄檔。
    public struct AgentRequestsSubscribe: Codable, Sendable, Equatable {
        public var requestId: String
        /// 這條訂閱的識別碼，推送訊息帶回;同一條連線不能重複。
        public var streamId: String
        /// 要收的請求種類(0.56.0 起,welcome.features 有 agent_questions 才認得 question)。沒給等於只收 permission，舊 app 不受影響;給了就只收列出的種類，pending 與推送、結束通知都照這份篩選。
        public var kinds: [AgentRequestKind]?

        public init(requestId: String, streamId: String, kinds: [AgentRequestKind]? = nil) {
            self.requestId = requestId
            self.streamId = streamId
            self.kinds = kinds
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case kinds
        }
    }
}

extension HostServiceProtocol {
    /// 訂閱成功，帶訂閱當下還在等的請求(之後的變化以推送為準)。
    public struct AgentRequestsSubscribeResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        public var pending: [AgentRequest]

        public init(requestId: String, streamId: String, pending: [AgentRequest]) {
            self.requestId = requestId
            self.streamId = streamId
            self.pending = pending
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case pending
        }
    }
}

extension HostServiceProtocol {
    /// 關閉一條請求訂閱。不認得的串流識別碼也回成功。
    public struct AgentRequestsUnsubscribe: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 請求訂閱已關閉，之後不再有這條串流的訊息。
    public struct AgentRequestsUnsubscribeResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// Agent 請求的種類。permission:Agent 的權限請求(Claude、Antigravity、Codex;允許一次、拒絕或 Claude 的選項);question:Agent 的提問(Claude 的 AskUserQuestion、Antigravity 與 Codex 的提問;與 Agent 種類無關，用同一種)，以 question.answer 回答。source 是 screen 的請求(raychiutw/purrdr.host#346,welcome.features 有 screen_requests)沒有 hook，由主機讀 Pane 畫面判讀:核准類的選單是 permission、提問形狀的選單是 question，回答一律走既有的 permission.answer／question.answer。列舉容許未知值。
    public enum AgentRequestKind: String, Codable, Sendable, CaseIterable {
        case permission
        case question
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentRequestKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一個等著裝置回答的 Agent 請求。agent_request_id 是主機服務產生的隨機識別碼，只在這次等待之內有效:回答綁它，已結束或被別人答掉的識別碼會被拒(agent_request_unknown)。
    public struct AgentRequest: Codable, Sendable, Equatable {
        public var agentRequestId: String
        public var kind: AgentRequestKind
        /// 請求所在的 herdr Pane,或其他 Agent 來源的對話(agents.list 的 pane_id)。
        public var paneId: String
        /// Agent 的 session(Claude 的 session;Codex 是 herdr 回報的 session)。其他 Agent 來源的是 agents.list 的 session.value,沒有時是空字串。
        public var sessionId: String
        /// 主機服務收到請求的時間(Unix 秒)。
        public var openedAt: Int
        /// kind 是 permission 時的內容。
        public var permission: PermissionContent?
        /// kind 是 question 時的內容。
        public var question: QuestionContent?
        /// 請求的來源(raychiutw/purrdr.host#346);省略代表 hook(Agent 的 hook 或 daemon 直接交來的結構化請求)。有 hook 的 Pane 不會同時出現畫面來源的請求。畫面來源的請求與 hook 來源同一個形狀，回答走同樣的訊息;差別只在主機怎麼做:送按鍵前重讀畫面比對、有期限、可能回 timed_out。
        public var source: AgentRequestSource?

        public init(agentRequestId: String, kind: AgentRequestKind, paneId: String, sessionId: String, openedAt: Int, permission: PermissionContent? = nil, question: QuestionContent? = nil, source: AgentRequestSource? = nil) {
            self.agentRequestId = agentRequestId
            self.kind = kind
            self.paneId = paneId
            self.sessionId = sessionId
            self.openedAt = openedAt
            self.permission = permission
            self.question = question
            self.source = source
        }

        private enum CodingKeys: String, CodingKey {
            case agentRequestId = "agent_request_id"
            case kind
            case paneId = "pane_id"
            case sessionId = "session_id"
            case openedAt = "opened_at"
            case permission
            case question
            case source
        }
    }
}

extension HostServiceProtocol {
    /// 請求怎麼來的。hook:Agent 的 hook 或 daemon 直接交來的結構化請求(省略 source 時的預設);screen:沒有 hook，主機讀 Pane 畫面判讀出來的。畫面來源的選項由主機依畫面分類，app 不比對 Agent 文字。agent_source:herdr 以外的 Agent 來源交來的(raychiutw/purrdr.host#447,只給 hello 帶 accepts_agent_sources 的連線);選項完全由來源給。列舉容許未知值。
    public enum AgentRequestSource: String, Codable, Sendable, CaseIterable {
        case hook
        case screen
        case agentSource = "agent_source"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentRequestSource(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// Agent 權限請求的內容:Claude(來自 PermissionRequest hook)、Antigravity(PreToolUse hook)、Codex(共用 app-server daemon 的指令核准與套用修改核准,0.58.0 起,raychiutw/purrdr.host#211)。只在連線上送給已認證的裝置，不寫進任何紀錄檔，也不放進推播。
    public struct PermissionContent: Codable, Sendable, Equatable {
        public var toolName: String
        /// 工具輸入的 JSON 文字(例如 Bash 的 command)。Codex 的指令核准 tool_name 為 Bash,內容含 command(原樣含 /bin/zsh -lc '…'),有才帶 cwd、description;套用修改 tool_name 為 apply_patch,含 changes,有才帶 description、grant_root。
        public var toolInputJson: String
        /// Claude 給的選項(permission_suggestions,例如永遠允許某個指令);沒有就是空陣列(Antigravity 與 Codex 一律是空陣列，只有允許一次與拒絕)。允許一次與拒絕不在這裡，固定提供。例外:請求的 source 是 agent_source 時(raychiutw/purrdr.host#447)這裡就是全部的選項,app 照順序顯示 label,不另外加允許與拒絕。
        public var options: [PermissionOption]
        /// 主機排好的核准預覽(raychiutw/purrdr.host#349,welcome.features 有 approval_preview 才會帶);app 顯示它,不自行解讀 tool_input_json。
        public var preview: ApprovalPreview?
        /// app 看得到的核准內容是不是全部(raychiutw/purrdr.host#520,welcome.features 有 approval_completeness 才會帶;所有來源都帶)。
        public var completeness: ApprovalCompleteness?
        /// 畫面來源(source: screen)的請求才有:主機從畫面讀出的核准內容(raychiutw/purrdr.host#520),app 照它顯示,不解讀 tool_input_json。
        public var screenDetails: ApprovalScreenDetails?

        public init(toolName: String, toolInputJson: String, options: [PermissionOption], preview: ApprovalPreview? = nil, completeness: ApprovalCompleteness? = nil, screenDetails: ApprovalScreenDetails? = nil) {
            self.toolName = toolName
            self.toolInputJson = toolInputJson
            self.options = options
            self.preview = preview
            self.completeness = completeness
            self.screenDetails = screenDetails
        }

        private enum CodingKeys: String, CodingKey {
            case toolName = "tool_name"
            case toolInputJson = "tool_input_json"
            case options
            case preview
            case completeness
            case screenDetails = "screen_details"
        }
    }
}

extension HostServiceProtocol {
    /// 核准內容的完整程度(raychiutw/purrdr.host#520)。只要有任何一行沒讓使用者看到,或無法確定全部看到,就不是 complete。complete:看得到全部(信任資料夾的問題、不認得的工具沒有任何參數也算;內容剛好以「…」結尾但沒有被截短的也算;明訂的例外:Write、Edit、apply_patch 預覽只有檔案路徑、沒有修改內容,仍是 complete,app 對這類請求一律提醒先到電腦上確認);truncated:preview.text 超過 2,000 字被截短,或畫面上有 Agent 收合內容的標示(「… +N lines」「⋯ (N lines hidden)」「… N more lines」,Antigravity 太長的指令結尾的「...」);offscreen:畫面來源的細節有一部分捲到終端機畫面外;missing:主機讀不到要核准什麼,或無法確定讀到了開頭與每一行(畫面上只有問題或標題、找不到提示的開頭、Codex 非指令核准只有理由、信任資料夾抓不到路徑;指令工具沒有指令,寫檔與套用修改沒有任何參數;來源沒帶任何工具輸入)。同時符合多種時只回最需要提醒的一種,優先順序 offscreen > missing > truncated > complete。app 遇到未知的值當作不完整。
    public enum ApprovalCompleteness: String, Codable, Sendable, CaseIterable {
        case complete
        case truncated
        case offscreen
        case missing
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ApprovalCompleteness(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 主機從終端機畫面讀出的核准內容(raychiutw/purrdr.host#520),有哪個給哪個;全部都沒有時整個欄位省略。工具或區塊標題在 PermissionContent 的 tool_name。
    public struct ApprovalScreenDetails: Codable, Sendable, Equatable {
        /// 畫面問的問題(「Do you want to proceed?」)。
        public var question: String?
        /// 標題下的摘要(例如檔案路徑、理由)。
        public var summary: String?
        /// 要核准的內容(指令、差異),多行以換行分隔,保留縮排。
        public var content: String?
        /// 畫面上的附註(警告、逾時自動拒絕),多行以換行分隔。
        public var note: String?

        public init(question: String? = nil, summary: String? = nil, content: String? = nil, note: String? = nil) {
            self.question = question
            self.summary = summary
            self.content = content
            self.note = note
        }

        private enum CodingKeys: String, CodingKey {
            case question
            case summary
            case content
            case note
        }
    }
}

extension HostServiceProtocol {
    /// 預覽內容的種類:command 指令;path 檔案或資料夾路徑;url 網址;paths 套用修改要改的檔案路徑(每行一個);raw 沒有常見欄位或欄位互相矛盾,顯示工具輸入的原文(核准卡是安全畫面,不猜)。app 遇到未知的值當 raw。
    public enum ApprovalPreviewKind: String, Codable, Sendable, CaseIterable {
        case command
        case path
        case url
        case paths
        case raw
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ApprovalPreviewKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 核准預覽(raychiutw/purrdr.host#349)。state 為 found 時有 kind 與 text;none:工具沒有任何參數(例如 EnterWorktree),不顯示預覽;unknown:套用修改 apply_patch 的欄位形狀主機看不懂(主機記一筆診斷,只記類別與 Agent 版本,不記內容),kind 與 text 是退回一般規則排出的備援預覽(多半是原文),app 照它顯示;一般規則也排不出東西時沒有。text 最多 2,000 字(超過加 …)。working_directory 是指令類請求的工作目錄(Codex 的 shell 指令帶 cwd),沒有指令或沒有 cwd 時省略。
    public struct ApprovalPreview: Codable, Sendable, Equatable {
        public var state: StructuredReadingState
        public var kind: ApprovalPreviewKind?
        public var text: String?
        public var workingDirectory: String?

        public init(state: StructuredReadingState, kind: ApprovalPreviewKind? = nil, text: String? = nil, workingDirectory: String? = nil) {
            self.state = state
            self.kind = kind
            self.text = text
            self.workingDirectory = workingDirectory
        }

        private enum CodingKeys: String, CodingKey {
            case state
            case kind
            case text
            case workingDirectory = "working_directory"
        }
    }
}

extension HostServiceProtocol {
    /// Claude 提供的一個選項(Antigravity 與 Codex 的請求不帶選項)。
    public struct PermissionOption: Codable, Sendable, Equatable {
        /// 回答時帶 option_index。
        public var index: Int
        /// Claude 這個選項的 JSON 文字(addRules、setMode 等),app 自行排版。畫面來源的選項沒有 Claude 的 suggestion，固定是 {}，以下面的 label、semantic 為準。
        public var suggestionJson: String
        /// 畫面來源(raychiutw/purrdr.host#346)與其他 Agent 來源(#447)的選項才有:畫面上或來源給的文字,app 原樣顯示。
        public var label: String?
        /// 畫面來源與其他 Agent 來源的選項才有:主機依畫面分類、或來源宣告的語意，app 不比對 Agent 文字。來源沒說的是 other(例如 Codex 的「Stop」:結束這一輪,不是拒絕後繼續)。
        public var semantic: PermissionOptionSemantic?
        /// 畫面來源與其他 Agent 來源的選項才有:true 表示這個選項會被記住(「不要再問」「這個 session 都允許」);省略代表不是。
        public var persistent: Bool?
        /// 畫面來源與其他 Agent 來源的選項才有:true 表示選它之後可以再輸入文字(「No, and tell Claude…」)，permission.answer 的 message 會由主機選這一項、輸入文字送出;省略代表不能。
        public var acceptsText: Bool?
        /// 這個選項的說明(raychiutw/purrdr.host#447);只有其他 Agent 來源給了才有。
        public var description: String?

        public init(index: Int, suggestionJson: String, label: String? = nil, semantic: PermissionOptionSemantic? = nil, persistent: Bool? = nil, acceptsText: Bool? = nil, description: String? = nil) {
            self.index = index
            self.suggestionJson = suggestionJson
            self.label = label
            self.semantic = semantic
            self.persistent = persistent
            self.acceptsText = acceptsText
            self.description = description
        }

        private enum CodingKeys: String, CodingKey {
            case index
            case suggestionJson = "suggestion_json"
            case label
            case semantic
            case persistent
            case acceptsText = "accepts_text"
            case description
        }
    }
}

extension HostServiceProtocol {
    /// 畫面來源選項的語意。allow:同意;deny:拒絕;other:其他。allow_once 選第一個不會被記住的 allow，deny 選第一個不會被記住的 deny(帶 message 時優先選 accepts_text 的)，claude_option 以 option_index 指定任何一項。列舉容許未知值。
    public enum PermissionOptionSemantic: String, Codable, Sendable, CaseIterable {
        case allow
        case deny
        case other
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PermissionOptionSemantic(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 畫面來源與其他 Agent 來源的回答結果(source 是 screen 或 agent_source 的請求才有)。delivered:按鍵已送出，且重讀畫面看到選單已經離開;timed_out:主機的期限(送鍵與確認合計)到了，沒有確認結果，請到終端機確認，請求以 unconfirmed 結束，app 不自動重送。agent_source 的請求(#447)只會回這四種:delivered 是來源證明這次的回答生效了;accepted 是來源收下了,還沒有證明;unconfirmed 是送了但無法證明,app 不自動重送;answered_elsewhere 是在這次之前已經有別的回答,這次沒有生效,actual_option 是實際選的。列舉容許未知值。
    public enum PermissionAnswerOutcome: String, Codable, Sendable, CaseIterable {
        case delivered
        case timedOut = "timed_out"
        case accepted
        case unconfirmed
        case answeredElsewhere = "answered_elsewhere"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PermissionAnswerOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 權限請求的回答。allow_once:允許這一次;deny:拒絕;claude_option:採用 Claude 的選項(帶 option_index)。
    public enum PermissionDecision: String, Codable, Sendable, CaseIterable {
        case allowOnce = "allow_once"
        case deny
        case claudeOption = "claude_option"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PermissionDecision(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 回答一個權限請求(0.56.0 起,raychiutw/purrdr.host#129)。寫入類:唯讀裝置回 read_only_device。與 TUI 先答先贏:請求已結束(別人答掉、TUI 先答、Agent 已離開、等太久)、識別碼不認得或是舊的，一律回 agent_request_unknown 且不做任何事。claude_option 的 option_index 缺少或超出範圍回 invalid_message，請求仍在等。source 是 agent_source 的請求(raychiutw/purrdr.host#447)只能用 claude_option 加 option_index 選來源給的選項,allow_once 與 deny 回 invalid_message;請求已換成新的版本回 agent_request_changed;結果看 outcome。成功只代表回答已交給 Claude 的 hook，不保證 Claude 之後怎麼做。
    public struct PermissionAnswer: Codable, Sendable, Equatable {
        public var requestId: String
        public var agentRequestId: String
        public var decision: PermissionDecision
        /// decision 是 claude_option 時必填。
        public var optionIndex: Int?
        /// 拒絕理由(0.58.0 起,raychiutw/purrdr.host#199;welcome.features 有 deny_reason 才送):decision 是 deny 時，主機服務把它當 Agent 收到的拒絕訊息(Claude 的 hook decision.message);沒帶或只有空白就用預設文字。去掉前後空白後最多 2000 個字元,超過回 invalid_message(請求仍在等,可以改用短一點的理由再答);三種 Agent 同一個上限。其他 decision 忽略。選填，舊 app 不送。例外(raychiutw/purrdr.host#363):畫面來源的 claude_option 也使用 message(指向 accepts_text 的選項時輸入它,規則見 PermissionAnswerResult.message_delivered,同一個上限);hook 來源的 claude_option 仍不使用它。Codex 的核准(0.58.0 起,raychiutw/purrdr.host#211)沒有理由欄位:主機服務回 daemon 拒絕,理由另以一則使用者訊息送進同一輪(turn/steer),會出現在對話裡;沒帶就不送任何文字,結果見 PermissionAnswerResult.message_delivered。
        public var message: String?

        public init(requestId: String, agentRequestId: String, decision: PermissionDecision, optionIndex: Int? = nil, message: String? = nil) {
            self.requestId = requestId
            self.agentRequestId = agentRequestId
            self.decision = decision
            self.optionIndex = optionIndex
            self.message = message
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agentRequestId = "agent_request_id"
            case decision
            case optionIndex = "option_index"
            case message
        }
    }
}

extension HostServiceProtocol {
    /// 回答已交給 Claude 的 hook。
    public struct PermissionAnswerResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var agentRequestId: String
        /// source 是 screen(raychiutw/purrdr.host#346)或 agent_source(#447)的請求才有;hook 來源省略。
        public var outcome: PermissionAnswerOutcome?
        /// outcome 是 answered_elsewhere 時實際選的選項文字(raychiutw/purrdr.host#447);來源說不出是哪一個時省略。
        public var actualOption: String?
        /// 畫面來源的請求(raychiutw/purrdr.host#346):帶了理由、選到的拒絕選項又能輸入文字才是 true;選項不能輸入文字時理由沒送到，是 false，拒絕本身仍已送出。claude_option 帶 message 同理(raychiutw/purrdr.host#363):option_index 指向 accepts_text 的選項(含非拒絕的，例如「是，並告訴 Claude 要做什麼」)時選它、輸入 message 再按 Enter,true;指向不能輸入文字的選項時照樣選它、message 沒送到，是 false(不回 invalid_message);長度與控制字元的檢查同拒絕理由。只有帶理由拒絕 Codex 的核准時才有(0.58.0 起,raychiutw/purrdr.host#211):true 表示 Codex 收下了理由;false 表示理由沒送到(那一輪已結束、daemon 拒收或斷線),拒絕本身仍已送出,app 應提示使用者。
        public var messageDelivered: Bool?

        public init(requestId: String, agentRequestId: String, outcome: PermissionAnswerOutcome? = nil, actualOption: String? = nil, messageDelivered: Bool? = nil) {
            self.requestId = requestId
            self.agentRequestId = agentRequestId
            self.outcome = outcome
            self.actualOption = actualOption
            self.messageDelivered = messageDelivered
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agentRequestId = "agent_request_id"
            case outcome
            case actualOption = "actual_option"
            case messageDelivered = "message_delivered"
        }
    }
}

extension HostServiceProtocol {
    /// 提問的內容(Claude 的 AskUserQuestion,來自 PermissionRequest hook;Antigravity 的提問;Codex 的 request_user_input,tool_name 為 request_user_input、multi_select 一律 false、不帶 preview,只有任一題 isSecret 時 terminal_only 才為 true;題目有選項且不能自訂答案時該題帶 allow_other:false)。一次可以有多題，整組一起回答。只在連線上送給已認證的裝置，不寫進任何紀錄檔，也不放進推播。
    public struct QuestionContent: Codable, Sendable, Equatable {
        /// 題目，依 Agent 給的順序;question.answer 的 answers 依同樣順序一題一個。
        public var questions: [Question]
        /// false 表示這個 Agent 沒有「先討論」(Antigravity，discuss 會回 invalid_message);省略代表有。
        public var discussAvailable: Bool?
        /// true 表示這組題目只能到終端機回答(形狀沒驗證過或看不懂，例如選項超過 9 個);題目照常帶讓使用者看得到在問什麼，question.answer 會回 invalid_message。省略代表可以回答。
        public var terminalOnly: Bool?

        public init(questions: [Question], discussAvailable: Bool? = nil, terminalOnly: Bool? = nil) {
            self.questions = questions
            self.discussAvailable = discussAvailable
            self.terminalOnly = terminalOnly
        }

        private enum CodingKeys: String, CodingKey {
            case questions
            case discussAvailable = "discuss_available"
            case terminalOnly = "terminal_only"
        }
    }
}

extension HostServiceProtocol {
    /// 一題。
    public struct Question: Codable, Sendable, Equatable {
        /// 題目全文。
        public var question: String
        /// 短標題;Agent 沒給時省略。
        public var header: String?
        public var options: [QuestionOption]
        /// true 是多選;false 是單選。
        public var multiSelect: Bool
        /// false 表示這題不能自訂答案(Codex 的題目有選項、daemon 又不允許自訂,填了主機服務會回 invalid_message);省略代表可以自訂(Claude、Antigravity 一律省略)。只是給 app 的提示,主機服務收到自訂文字時照舊把關。
        public var allowOther: Bool?

        public init(question: String, header: String? = nil, options: [QuestionOption], multiSelect: Bool, allowOther: Bool? = nil) {
            self.question = question
            self.header = header
            self.options = options
            self.multiSelect = multiSelect
            self.allowOther = allowOther
        }

        private enum CodingKeys: String, CodingKey {
            case question
            case header
            case options
            case multiSelect = "multi_select"
            case allowOther = "allow_other"
        }
    }
}

extension HostServiceProtocol {
    /// 題目的一個選項。
    public struct QuestionOption: Codable, Sendable, Equatable {
        /// 選項名稱;回答時以它指定。
        public var label: String
        /// 說明;Agent 沒給時省略。
        public var description: String?
        /// 預覽(Markdown 或程式碼文字);Agent 沒給時省略。
        public var preview: String?

        public init(label: String, description: String? = nil, preview: String? = nil) {
            self.label = label
            self.description = description
            self.preview = preview
        }

        private enum CodingKeys: String, CodingKey {
            case label
            case description
            case preview
        }
    }
}

extension HostServiceProtocol {
    /// 對提問的處理。answer:整組回答;discuss:先討論(帶可不填的說明與已選的答案，Agent 繼續這一輪);cancel:取消提問(中斷整輪，效果等於在 TUI 按 Esc)。
    public enum QuestionAction: String, Codable, Sendable, CaseIterable {
        case answer
        case discuss
        case cancel
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = QuestionAction(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一題的答案。selected 是選項的 label;text 是自訂文字(多選時與 selected 並存，單選時二選一)。
    public struct QuestionAnswerItem: Codable, Sendable, Equatable {
        /// 選的選項 label;沒選時省略或空陣列。
        public var selected: [String]?
        /// 自訂文字。
        public var text: String?

        public init(selected: [String]? = nil, text: String? = nil) {
            self.selected = selected
            self.text = text
        }

        private enum CodingKeys: String, CodingKey {
            case selected
            case text
        }
    }
}

extension HostServiceProtocol {
    /// 回答一個提問(0.56.0 起,raychiutw/purrdr.host#151;welcome.features 有 agent_questions 才能用)。寫入類:唯讀裝置回 read_only_device。action 是 answer 時 answers 依題目順序一題一個，每題都要有非空答案(缺題、空字串、不存在的選項、單選選兩個、單選又選又寫都回 invalid_message，請求仍在等)，因為 Claude 會把缺答案或空字串當成使用者不答;discuss 的 answers 可以空或只含已選的，note 可不填;cancel 不看 answers。識別碼不認得、已結束(TUI 先答、Agent 離開、等太久)、舊的或不是提問，回 agent_request_unknown(不是提問回 invalid_message)。成功的結果以 Agent 的對話紀錄為準:出現結果前不會回 adopted，等不到回 unconfirmed，不自動重送。Antigravity 的提問(0.56.0 起,raychiutw/purrdr.host#152)由主機依題目送鍵:送鍵前與途中核對畫面是同一題，對不上就停手回 unconfirmed(可能帶 leftover_input);discuss 回 invalid_message(QuestionContent.discuss_available 為 false);cancel 對應 Esc(略過)。source 是 agent_source 的請求(raychiutw/purrdr.host#447)只接受 answer(discuss 與 cancel 回 invalid_message,要中止請用 agent.stop);請求已換成新的版本回 agent_request_changed。
    public struct QuestionAnswer: Codable, Sendable, Equatable {
        public var requestId: String
        public var agentRequestId: String
        public var action: QuestionAction
        public var answers: [QuestionAnswerItem]
        /// action 是 discuss 時可帶的說明。
        public var note: String?

        public init(requestId: String, agentRequestId: String, action: QuestionAction, answers: [QuestionAnswerItem], note: String? = nil) {
            self.requestId = requestId
            self.agentRequestId = agentRequestId
            self.action = action
            self.answers = answers
            self.note = note
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agentRequestId = "agent_request_id"
            case action
            case answers
            case note
        }
    }
}

extension HostServiceProtocol {
    /// 回答送出後對話紀錄顯示的結果。adopted:Agent 採用了這次回答(只有對話紀錄出現結果且與送出的相符才回);answered_elsewhere:結果與送出的不同(別人先答掉)，actual_answers 是實際答案;gone:題目已不在(Esc、被取消，結果沒有答案);unconfirmed:時限內沒看到結果，無法確認，請到終端機確認。timed_out:只有畫面來源的請求(raychiutw/purrdr.host#346)才有，主機送鍵與確認的期限到了，沒有確認結果，請到終端機確認，不自動重送;adopted 在畫面來源是「重讀畫面看到選單已經離開」;accepted 只有其他 Agent 來源的請求(#447)才有:來源收下了,還沒有證明 Agent 採用。
    public enum QuestionOutcome: String, Codable, Sendable, CaseIterable {
        case adopted
        case answeredElsewhere = "answered_elsewhere"
        case gone
        case unconfirmed
        case timedOut = "timed_out"
        case accepted
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = QuestionOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 對話紀錄裡一題的實際答案。
    public struct QuestionActualAnswer: Codable, Sendable, Equatable {
        public var question: String
        public var answer: String

        public init(question: String, answer: String) {
            self.question = question
            self.answer = answer
        }

        private enum CodingKeys: String, CodingKey {
            case question
            case answer
        }
    }
}

extension HostServiceProtocol {
    /// 回答已交給 Agent，並依對話紀錄確認結果。
    public struct QuestionAnswerResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var agentRequestId: String
        public var outcome: QuestionOutcome
        /// outcome 是 answered_elsewhere 時的實際答案。
        public var actualAnswers: [QuestionActualAnswer]?
        /// true 表示主機停手時，已送出的選擇鍵可能還留在終端機的輸入框(沒有 Enter，不會送出)，請使用者到終端機確認。只有 Antigravity 的提問(主機送鍵)會帶。
        public var leftoverInput: Bool?

        public init(requestId: String, agentRequestId: String, outcome: QuestionOutcome, actualAnswers: [QuestionActualAnswer]? = nil, leftoverInput: Bool? = nil) {
            self.requestId = requestId
            self.agentRequestId = agentRequestId
            self.outcome = outcome
            self.actualAnswers = actualAnswers
            self.leftoverInput = leftoverInput
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agentRequestId = "agent_request_id"
            case outcome
            case actualAnswers = "actual_answers"
            case leftoverInput = "leftover_input"
        }
    }
}

extension HostServiceProtocol {
    /// 有新的請求在等裝置回答(沒有 request_id)。每個訂閱都會收到;重連後以 agent_requests.subscribe.result 的 pending 對帳，跟不上時可能重複收到同一個 agent_request_id。
    public struct AgentRequestOpened: Codable, Sendable, Equatable {
        public var streamId: String
        public var agentRequest: AgentRequest

        public init(streamId: String, agentRequest: AgentRequest) {
            self.streamId = streamId
            self.agentRequest = agentRequest
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case agentRequest = "agent_request"
        }
    }
}

extension HostServiceProtocol {
    /// 請求結束的原因。answered:某個裝置回答了(可能是別台);answered_on_terminal:TUI 先答;gone:Agent 那邊不再等(Esc、關 session、一輪結束);timed_out:等太久(上限 24 小時，沒有放行);unconfirmed:主機送鍵回答時中途停手，無法確認結果，請到終端機確認(只有 Antigravity 的提問會有)。gone／timed_out／unconfirmed 與 answered_on_terminal 之後 app 退回看畫面、送按鍵或到終端機處理，不自動重送。
    public enum AgentRequestOutcome: String, Codable, Sendable, CaseIterable {
        case answered
        case answeredOnTerminal = "answered_on_terminal"
        case gone
        case timedOut = "timed_out"
        case unconfirmed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentRequestOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 請求已結束(沒有 request_id)，裝置收起請求。
    public struct AgentRequestClosed: Codable, Sendable, Equatable {
        public var streamId: String
        public var agentRequestId: String
        public var outcome: AgentRequestOutcome

        public init(streamId: String, agentRequestId: String, outcome: AgentRequestOutcome) {
            self.streamId = streamId
            self.agentRequestId = agentRequestId
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case agentRequestId = "agent_request_id"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// 方案用量的一個週期。
    public struct PlanUsagePeriod: Codable, Sendable, Equatable {
        public var kind: PlanUsagePeriodKind
        /// 已用比例(夾在 0～100,不四捨五入：app 依它算剩餘比例與進度條)。
        public var usedPercentage: Double
        /// RFC 3339(UTC,到秒):這個週期重置的時間;Codex 沒回、或 Claude 的 status line 輸入沒帶 resets_at(缺少或為 null)時沒有這欄。
        public var resetsAt: String?

        public init(kind: PlanUsagePeriodKind, usedPercentage: Double, resetsAt: String? = nil) {
            self.kind = kind
            self.usedPercentage = usedPercentage
            self.resetsAt = resetsAt
        }

        private enum CodingKeys: String, CodingKey {
            case kind
            case usedPercentage = "used_percentage"
            case resetsAt = "resets_at"
        }
    }
}

extension HostServiceProtocol {
    /// 週期種類：週期長度不到一天是 five_hour,約 7 天(6–8 天)是 week,約 30 天(28–31 天)是 month,其他長度沒有對應種類、不回報(Codex 沒回長度時，primary 是 five_hour、secondary 是 week)。
    public enum PlanUsagePeriodKind: String, Codable, Sendable, CaseIterable {
        case fiveHour = "five_hour"
        case week
        case month
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = PlanUsagePeriodKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 上傳圖片或檔案(raychiutw/purrdr.host#16):開始一次分塊上傳。主機服務在系統暫存目錄底下的上傳資料夾(x-upload-folder)建暫存檔，檔名由主機服務產生(不採用 app 給的名稱),超過 7 天的上傳檔定期刪除。size 超過 x-maximum-file-size 回 upload_too_large。中繼資料剝除在 app 端做，主機服務不解析內容。
    public struct FileUploadStart: Codable, Sendable, Equatable {
        /// 也是這次上傳的 upload_id。
        public var requestId: String
        /// 總 bytes。0 時仍要送一塊 offset 0、內容為空的 chunk,收到後才存檔並回傳路徑。
        public var size: Int
        /// 主機檔名的副檔名(不含點):1–16 個英數字元，存成小寫;沒帶時不加副檔名。不合格回 invalid_message。
        public var `extension`: String?

        public init(requestId: String, size: Int, `extension`: String? = nil) {
            self.requestId = requestId
            self.size = size
            self.`extension` = `extension`
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case size
            case `extension`
        }
    }
}

extension HostServiceProtocol {
    /// 上傳已開始，之後以 upload_id 送分塊。
    public struct FileUploadStartResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String

        public init(requestId: String, uploadId: String) {
            self.requestId = requestId
            self.uploadId = uploadId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
        }
    }
}

extension HostServiceProtocol {
    /// 依序送一塊內容(解碼後最多 x-maximum-file-chunk bytes,超過回 upload_too_large)。offset 必須等於已收到的 bytes,超過 size 或 upload_id 不是這條連線開始的都回 invalid_message,失敗後這次上傳作廢。收滿 size 時存成正式檔。連線結束時未完成的上傳刪掉。
    public struct FileUploadChunk: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String
        public var offset: Int
        /// 標準 base64。
        public var bytes: String

        public init(requestId: String, uploadId: String, offset: Int, bytes: String) {
            self.requestId = requestId
            self.uploadId = uploadId
            self.offset = offset
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
            case offset
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 分塊已寫入。收滿 size 時帶 path:主機上的絕對路徑，app 放進 prompt。
    public struct FileUploadChunkResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String
        /// 目前已收到的 bytes。
        public var received: Int
        public var path: String?

        public init(requestId: String, uploadId: String, received: Int, path: String? = nil) {
            self.requestId = requestId
            self.uploadId = uploadId
            self.received = received
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
            case received
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 目的地已有同名項目時怎麼處理(ADR-0031)。replace:新的內容完整準備好之後一次換上,失敗、取消或中斷時原本的還在;資料夾是整個換掉、不合併;同名的一個是檔案一個是資料夾時回 files_kind_mismatch;原本的資料夾裡有受保護的項目時回 files_protected;不能取代自己、上層資料夾或允許的根目錄(files_out_of_scope)。keep_both:原本的不動,新的改成 name (1).ext、name (2).ext(沒有副檔名時 name (1));移到或改名成它自己不算同名,回 files_out_of_scope。skip:什麼都不做。
    public enum FileConflictChoice: String, Codable, Sendable, CaseIterable {
        case replace
        case keepBoth = "keep_both"
        case skip
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = FileConflictChoice(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 帶了 on_conflict 而且真的遇到同名項目時,最後怎麼處理:replaced 已取代、kept_both 兩個都留著(新的名稱在路徑裡)、skipped 已略過。沒有遇到同名項目時省略。
    public enum FileConflictResult: String, Codable, Sendable, CaseIterable {
        case replaced
        case keptBoth = "kept_both"
        case skipped
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = FileConflictResult(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 上傳一整個資料夾去取代同名的資料夾(welcome.features 有 file_conflicts):在 folder 裡準備一個隱藏的暫存資料夾,app 以 files.mkdir 與 folder.upload.* 把內容放進回應的 path,全部放好後送 folder.replace.finish 一次換上。在那之前原本的資料夾不動。暫存資料夾屬於這條連線:連線結束時刪掉;要放棄就以 files.delete 刪掉它。folder 裡還沒有同名項目時也可以用。welcome.features 有 folder_upload_staging 時可以帶 on_conflict,任何資料夾上傳都能先放在暫存資料夾,完成才出現在正式的位置。folder 與 name 的規則同 folder.upload.start,不能取代的情況同 FileConflictChoice 的 replace,開始時就先檢查。每條連線同時最多 8 個(超過回 invalid_message)。
    public struct FolderReplaceStart: Codable, Sendable, Equatable {
        public var requestId: String
        /// 放資料夾的位置(上層資料夾)的絕對路徑。
        public var folder: String
        /// 資料夾的名稱(不含路徑)。
        public var name: String
        /// 換上時已有同名項目怎麼處理(welcome.features 有 folder_upload_staging);沒帶就是 replace。keep_both 與 skip 不覆蓋途中才出現的同名項目。有帶時,放進暫存資料夾的每一項都以最後的位置檢查能不能放,不能的那一項照平常的錯誤拒絕,其他的不受影響。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, folder: String, name: String, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.folder = folder
            self.name = name
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case folder
            case name
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    public struct FolderReplaceStartResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 放內容的暫存資料夾;conflict 是 skipped 時是原本就在那裡的項目。
        public var path: String
        /// 請求帶 on_conflict 而且現在就有同名項目時才有:skipped 沒有準備暫存資料夾,不必送 folder.replace.finish;replaced、kept_both 是換上時會這樣處理,實際的結果看 folder.replace.finish.result。
        public var conflict: FileConflictResult?

        public init(requestId: String, path: String, conflict: FileConflictResult? = nil) {
            self.requestId = requestId
            self.path = path
            self.conflict = conflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case conflict
        }
    }
}

extension HostServiceProtocol {
    /// 把 folder.replace.start 準備的資料夾一次換上。path 不是這條連線準備的,或已經換上、刪掉了,回 files_not_found;還有檔案正在傳進去回 invalid_message。失敗時原本的資料夾還在,暫存資料夾也刪掉,要重新開始。
    public struct FolderReplaceFinish: Codable, Sendable, Equatable {
        public var requestId: String
        /// folder.replace.start.result 的 path。
        public var path: String
        /// 改用這個處理,不用開始時的(welcome.features 有 folder_upload_staging,而且開始時帶了 on_conflict)。例如內容有缺時改成 skip,不取代完整的那一個。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, path: String, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.path = path
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    public struct FolderReplaceFinishResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 換上之後的絕對路徑;conflict 是 skipped 時是原本就在那裡的項目。
        public var path: String
        /// replaced:取代了原本的資料夾。開始時帶了 on_conflict 才有 kept_both 與 skipped;skipped 沒有放上去,暫存資料夾也刪掉。
        public var conflict: FileConflictResult?

        public init(requestId: String, path: String, conflict: FileConflictResult? = nil) {
            self.requestId = requestId
            self.path = path
            self.conflict = conflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case path
            case conflict
        }
    }
}

extension HostServiceProtocol {
    /// 傳輸編碼。identity:原樣傳送(transfer_size 等於 size);gzip:傳的是 gzip,主機服務解壓後存檔。不認得的值 app 與主機服務都當作不支援。
    public enum FolderUploadEncoding: String, Codable, Sendable, CaseIterable {
        case identity
        case gzip
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = FolderUploadEncoding(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 上傳檔案到使用者選的任意資料夾(raychiutw/purrdr.host#174,welcome.features 有 folder_upload):開始一次分塊上傳。與 file.upload.* 不同:檔名是 app 給的、位置是 app 選的資料夾(不是上傳暫存資料夾),也不會被定期清理。存取規則(都在解析 symlink 之後判斷,任一條不過就拒絕、不寫任何東西):folder 必須是已存在的資料夾(不自動建立,否則 directory_not_found)、不能是系統目錄(POSIX:/、/etc、/usr、/bin、/sbin、/System、/Library、/var、/boot、/dev、/proc、/sys、/lib*、/run;Windows:磁碟機根目錄、Windows、Program Files、Program Files (x86)、ProgramData 等)、不能在 x-excluded-file-locations 排除清單或主機服務資料夾之內、不能是 .git/hooks、登入自動啟動位置(LaunchAgents、autostart、systemd、Start Menu),以上回 directory_not_allowed;name 不能含路徑分隔、..、控制字元、空字串或超過 200 bytes(Windows 另拒保留名稱與 : < > | ? * " 結尾的點或空白),回 invalid_message;name 是敏感檔名(排除清單的檔案如 .env,或 .bashrc、.zshrc、.profile、.gitconfig 這類登入時會被執行或影響工具行為的檔案)回 directory_not_allowed。size(解壓後)或 transfer_size(傳輸)超過上限回 upload_too_large;welcome.features 有 large_folder_upload 的主機上限是 200 MiB,沒有的是 x-maximum-file-size(25 MiB)。經中繼最多傳 50 MiB 由使用端自己檢查。同名檔案已存在時不覆蓋:自動改名成 name (1).ext、name (2).ext(沒有副檔名時 name (1)),完成時的 path 是實際寫入的路徑。檔案先寫成同資料夾的隱藏暫存檔,收滿後原子改名;失敗、作廢或連線結束時暫存檔刪掉。每條連線同時最多 8 個進行中的上傳(超過回 invalid_message)。
    public struct FolderUploadStart: Codable, Sendable, Equatable {
        /// 也是這次上傳的 upload_id。
        public var requestId: String
        /// 目標資料夾的絕對路徑(沒有 . 或 .. 段落;Windows 只收磁碟機路徑)。
        public var folder: String
        /// 檔名(不含路徑),原樣存;同名時改名。
        public var name: String
        /// 檔案內容的 bytes(解壓後)。0 時仍要送一塊 offset 0、內容為空的 chunk。
        public var size: Int
        /// 傳輸編碼;沒帶是 identity。
        public var encoding: FolderUploadEncoding?
        /// 傳輸的總 bytes(各塊解碼後加總);沒帶時等於 size。encoding 是 identity 時必須等於 size。
        public var transferSize: Int?
        /// 同名項目已存在時怎麼處理(welcome.features 有 file_conflicts);沒帶與 keep_both 都是改名。replace 時收滿並檢查過內容才一次換上,在那之前(含失敗、作廢與連線結束)原本的檔案不動。skip 在開始時就有同名項目的話,開始的結果帶 conflict 而且不必送分塊。
        public var onConflict: FileConflictChoice?

        public init(requestId: String, folder: String, name: String, size: Int, encoding: FolderUploadEncoding? = nil, transferSize: Int? = nil, onConflict: FileConflictChoice? = nil) {
            self.requestId = requestId
            self.folder = folder
            self.name = name
            self.size = size
            self.encoding = encoding
            self.transferSize = transferSize
            self.onConflict = onConflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case folder
            case name
            case size
            case encoding
            case transferSize = "transfer_size"
            case onConflict = "on_conflict"
        }
    }
}

extension HostServiceProtocol {
    /// 上傳已開始(資料夾與檔名已通過檢查),之後以 upload_id 送分塊。
    public struct FolderUploadStartResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String
        /// 只有 skipped:已有同名項目,這次上傳沒有開始,upload_id 不能用。
        public var conflict: FileConflictResult?

        public init(requestId: String, uploadId: String, conflict: FileConflictResult? = nil) {
            self.requestId = requestId
            self.uploadId = uploadId
            self.conflict = conflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
            case conflict
        }
    }
}

extension HostServiceProtocol {
    /// 依序送一塊內容(解碼後最多 x-maximum-file-chunk bytes,超過回 upload_too_large)。offset 與 received 都以傳輸 bytes 計(gzip 時是壓縮後的)。offset 必須等於已收到的 bytes,超過 transfer_size 或 upload_id 不是這條連線開始的都回 invalid_message,失敗後這次上傳作廢。收滿 transfer_size 時:gzip 解壓(解壓後超過 size 就在超過的當下中止回 upload_too_large,不寫檔;比 size 少、gzip 損壞回 invalid_message),再次確認資料夾仍通過存取規則(開始之後被換成 symlink 到別處也會被擋,回 directory_not_allowed),然後存成正式檔。
    public struct FolderUploadChunk: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String
        public var offset: Int
        /// 標準 base64。
        public var bytes: String

        public init(requestId: String, uploadId: String, offset: Int, bytes: String) {
            self.requestId = requestId
            self.uploadId = uploadId
            self.offset = offset
            self.bytes = bytes
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
            case offset
            case bytes
        }
    }
}

extension HostServiceProtocol {
    /// 分塊已收到。收滿時帶 path(實際寫入的絕對路徑,已解析資料夾的 symlink)與 renamed(同名而改名時為 true,沒改名時省略)。
    public struct FolderUploadChunkResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var uploadId: String
        /// 目前已收到的傳輸 bytes。
        public var received: Int
        public var path: String?
        public var renamed: Bool?
        /// 收滿而且開始時帶了 on_conflict、遇到同名項目才有。skipped 時沒有 path:上傳途中出現了同名項目,內容丟掉了。
        public var conflict: FileConflictResult?

        public init(requestId: String, uploadId: String, received: Int, path: String? = nil, renamed: Bool? = nil, conflict: FileConflictResult? = nil) {
            self.requestId = requestId
            self.uploadId = uploadId
            self.received = received
            self.path = path
            self.renamed = renamed
            self.conflict = conflict
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case uploadId = "upload_id"
            case received
            case path
            case renamed
            case conflict
        }
    }
}

extension HostServiceProtocol {
    /// 在場回報(raychiutw/purrdr.host#174,welcome.features 有 pane_presence):app 告知這個 pane 正被檢視,主機服務轉成 herdr 的 pane.report_metadata(source purrdr:presence、tokens phone=on 與選填的 model、ttl_ms 45000、seq 原樣),讓桌機 herdr 側欄顯示「手機正在看這個 Agent、用什麼模型」。純裝飾,唯讀裝置也可用(不是 x-write)。app 應每 20 秒左右回報一次;seq 必須單調遞增(以時鐘起算):herdr 對不大於上次的 seq 不報錯但直接忽略(0.9.5 實測)。pane_id 不合格(空、超過 128 字元、以 - 開頭或含 : _ - . 與英數以外的字元)或 seq 為負回 invalid_message;herdr 沒有這個方法回 herdr_capability_missing,pane 不存在等其他失敗回 herdr_error(herdr_code 帶 herdr 的碼,例如 pane_not_found),連不上 herdr 回 herdr_unavailable。
    public struct PaneReportPresence: Codable, Sendable, Equatable {
        public var requestId: String
        public var paneId: String
        /// 顯示用的模型名稱;空字串或沒帶時省略 model token,超過 80 字元截短。
        public var model: String?
        public var seq: Int

        public init(requestId: String, paneId: String, model: String? = nil, seq: Int) {
            self.requestId = requestId
            self.paneId = paneId
            self.model = model
            self.seq = seq
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case paneId = "pane_id"
            case model
            case seq
        }
    }
}

extension HostServiceProtocol {
    /// herdr 已接受在場回報(herdr 忽略過期的 seq 時也回這個,主機服務不另外判斷)。
    public struct PaneReportPresenceResult: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 列出這台主機已配對的裝置(raychiutw/purrdr.host#19;不含已撤銷的)。唯讀，唯讀裝置也可用。
    public struct DevicesList: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已配對的裝置，依配對先後。不含權杖或其雜湊。
    public struct DevicesListResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var devices: [PairedDevice]

        public init(requestId: String, devices: [PairedDevice]) {
            self.requestId = requestId
            self.devices = devices
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case devices
        }
    }
}

extension HostServiceProtocol {
    /// 一支已配對的裝置。時間是 RFC 3339 UTC(到秒)。
    public struct PairedDevice: Codable, Sendable, Equatable {
        public var deviceId: String
        /// app 給的裝置名稱:配對時的,或之後 hello.device_name 更新的。
        public var name: String
        public var readOnly: Bool
        public var pairedAt: String
        /// 是發出這個請求的裝置。
        public var current: Bool
        /// 這支裝置目前連著的傳輸(#318,只增不改):https(經 tailscale serve 的 HTTPS)、ssh(SSH 登入後經主機橋接)、relay(經中繼服務),去重、依字母排序;沒有連線時是空陣列。同一支裝置可以同時有多條連線、走不同傳輸。舊版主機沒有這個欄位,等於不知道。app 遇到不認得的值照原樣顯示或略過。
        public var connectedTransports: [String]?
        /// 最後一次連上主機的時間(raychiutw/purrdr.host#480),RFC 3339 UTC 到秒;三種傳輸都算,記的是連線開始的時間。從未連線時沒有這個欄位;welcome.features 沒有 paired_device_details 的主機也沒有,等於不知道。
        public var lastConnectedAt: String?
        /// 當初配對時用的傳輸(raychiutw/purrdr.host#480):https、ssh 或 relay,配對當下記下,之後不變;和 connected_transports(現在連著的)是兩回事。主機不能確定時沒有這個欄位,app 不要猜。app 遇到不認得的值就當作不知道。
        public var authorizedTransport: String?

        public init(deviceId: String, name: String, readOnly: Bool, pairedAt: String, current: Bool, connectedTransports: [String]? = nil, lastConnectedAt: String? = nil, authorizedTransport: String? = nil) {
            self.deviceId = deviceId
            self.name = name
            self.readOnly = readOnly
            self.pairedAt = pairedAt
            self.current = current
            self.connectedTransports = connectedTransports
            self.lastConnectedAt = lastConnectedAt
            self.authorizedTransport = authorizedTransport
        }

        private enum CodingKeys: String, CodingKey {
            case deviceId = "device_id"
            case name
            case readOnly = "read_only"
            case pairedAt = "paired_at"
            case current
            case connectedTransports = "connected_transports"
            case lastConnectedAt = "last_connected_at"
            case authorizedTransport = "authorized_transport"
        }
    }
}

extension HostServiceProtocol {
    /// 撤銷一支已配對的裝置：之後它的每個 WSS 訊息都以 device_token_revoked 與 close code 4401 拒絕。已撤銷的再撤銷一次也成功;不認得的 device_id 回 device_unknown;不能撤銷發出請求的這支裝置(回 invalid_message,撤銷自己用 POST /v1/revoke 或 device.revoke_self)。
    public struct DevicesRevoke: Codable, Sendable, Equatable {
        public var requestId: String
        /// devices.list.result 裡的 device_id。
        public var deviceId: String

        public init(requestId: String, deviceId: String) {
            self.requestId = requestId
            self.deviceId = deviceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已撤銷。
    public struct DevicesRevokeResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var deviceId: String

        public init(requestId: String, deviceId: String) {
            self.requestId = requestId
            self.deviceId = deviceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
        }
    }
}

extension HostServiceProtocol {
    /// 撤銷發出請求的這支裝置自己的權杖(raychiutw/purrdr.host#182,welcome.features 有 device_revoke_self;SSH 橋接沒有 HTTP 可用 POST /v1/revoke 時走這條)。行為與 POST /v1/revoke 一致:權杖撤銷、稽核紀錄 revoked(by device)、這支裝置其他開著的連線以 4401 關閉。先回 device.revoke_self.result,再以 close code 1000(reason device_revoked)關閉發出請求的這條連線。不是 x-write,唯讀裝置也可以撤銷自己。要先送 hello。
    public struct DeviceRevokeSelf: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已撤銷自己的權杖;之後這條連線以 close code 1000 關閉。
    public struct DeviceRevokeSelfResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var deviceId: String

        public init(requestId: String, deviceId: String) {
            self.requestId = requestId
            self.deviceId = deviceId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case deviceId = "device_id"
        }
    }
}

extension HostServiceProtocol {
    /// 從 app 管理主機服務(raychiutw/purrdr.host#18):查已安裝版本、最新版本(問 Release 來源)、自動更新開關、上次檢查或更新的結果與退回過的版本。唯讀，唯讀裝置也可用。沒有安裝(開發中直接執行)時回 host_service_not_installed。
    public struct HostServiceStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務的更新狀態(同主機上的 update --check 與 version)。
    public struct HostServiceStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 安裝好的執行檔回報的版本;更新後重啟前可能比 welcome 的 host_service_version 新。
        public var installedVersion: String
        /// Release 來源的最新版本;取不到時沒有這欄，改帶 latest_error。
        public var latestVersion: String?
        /// 取不到最新版本的原因(給開發者看)。
        public var latestError: String?
        /// 最新版本比已安裝的大(只往更大的版本更新)。
        public var updateAvailable: Bool
        /// 安裝紀錄的自動更新開關。
        public var autoUpdate: Bool
        /// 0.23.0 起(welcome.features 有 update_channel):這台主機的更新頻道(安裝紀錄的設定，預設 stable);latest_version 與 update_available 依這個頻道算。舊版主機服務沒有這欄，等於 stable。
        public var channel: HostServiceChannel?
        public var lastUpdate: HostServiceUpdateRecord?
        /// 上次更新後起不來、已換回舊版的版本;背景自動更新不再重試它，host_service.update 仍會再試。更新成功後清掉。
        public var rolledBack: String?
        /// 0.56.0 起：這台主機現在有沒有 working 的 Agent(herdr 與其他 Agent 來源都算),app 送 host_service.update 前用來提醒使用者;herdr 連不上時不算它,其他來源讀不到時為 true。舊版主機服務沒有這欄。
        public var agentsWorking: Bool?
        /// 從 app 或背景自動更新啟動的更新還在進行。變成 false 時 last_update 已經是這次的結果。主機上手動執行的 update 不算。舊版主機服務沒有這欄,不知道。
        public var updating: Bool?

        public init(requestId: String, installedVersion: String, latestVersion: String? = nil, latestError: String? = nil, updateAvailable: Bool, autoUpdate: Bool, channel: HostServiceChannel? = nil, lastUpdate: HostServiceUpdateRecord? = nil, rolledBack: String? = nil, agentsWorking: Bool? = nil, updating: Bool? = nil) {
            self.requestId = requestId
            self.installedVersion = installedVersion
            self.latestVersion = latestVersion
            self.latestError = latestError
            self.updateAvailable = updateAvailable
            self.autoUpdate = autoUpdate
            self.channel = channel
            self.lastUpdate = lastUpdate
            self.rolledBack = rolledBack
            self.agentsWorking = agentsWorking
            self.updating = updating
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installedVersion = "installed_version"
            case latestVersion = "latest_version"
            case latestError = "latest_error"
            case updateAvailable = "update_available"
            case autoUpdate = "auto_update"
            case channel
            case lastUpdate = "last_update"
            case rolledBack = "rolled_back"
            case agentsWorking = "agents_working"
            case updating
        }
    }
}

extension HostServiceProtocol {
    /// 上一次檢查或更新的時間與結果(update.json)。
    public struct HostServiceUpdateRecord: Codable, Sendable, Equatable {
        /// RFC 3339(UTC,到秒)。
        public var checkedAt: String
        /// 主機上 version 顯示的同一句話，例如 updated 0.5.0 -> 0.5.1、update failed: …(給人看，不解析)。家目錄寫成 ~。
        public var result: String
        /// 這一筆結果的識別碼,不透明;不論讀幾次都相同,每一筆都不同(started 與它之後的結果是兩筆),app 據此不重複通知。
        public var id: String?
        /// 可以判讀的結果。這欄與 id、to_version、failure 在較舊的主機服務寫的紀錄裡都沒有,等於不知道。
        public var outcome: HostServiceUpdateRecordOutcome?
        /// 這次要更新到的版本;還沒查到新版就失敗,或沒有要更新時沒有。
        public var toVersion: String?
        /// outcome 是 failed 時的原因。
        public var failure: HostServiceUpdateFailure?

        public init(checkedAt: String, result: String, id: String? = nil, outcome: HostServiceUpdateRecordOutcome? = nil, toVersion: String? = nil, failure: HostServiceUpdateFailure? = nil) {
            self.checkedAt = checkedAt
            self.result = result
            self.id = id
            self.outcome = outcome
            self.toVersion = toVersion
            self.failure = failure
        }

        private enum CodingKeys: String, CodingKey {
            case checkedAt = "checked_at"
            case result
            case id
            case outcome
            case toVersion = "to_version"
            case failure
        }
    }
}

extension HostServiceProtocol {
    /// started:更新程序已啟動,還沒有結果;updated:已更新;up_to_date:已經是最新;deferred:有 Agent 在工作,延後到下次檢查;skipped:這個版本先前起不來、已換回舊版,不再自動重試;failed:失敗,原因在 failure。
    public enum HostServiceUpdateRecordOutcome: String, Codable, Sendable, CaseIterable {
        case started
        case updated
        case upToDate = "up_to_date"
        case deferred
        case skipped
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HostServiceUpdateRecordOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// check_failed:查不到新版;rate_limited:GitHub 限制查詢次數,過一陣子再試;download_failed:下載失敗;verify_failed:下載的檔案與 SHA256SUMS 或開發者簽章不符,沒有安裝;install_failed:解開、替換執行檔或啟動更新程序失敗;start_failed:換上的新版起不來,有沒有換回舊版看 rolled_back 與 installed_version。
    public enum HostServiceUpdateFailure: String, Codable, Sendable, CaseIterable {
        case checkFailed = "check_failed"
        case rateLimited = "rate_limited"
        case downloadFailed = "download_failed"
        case verifyFailed = "verify_failed"
        case installFailed = "install_failed"
        case startFailed = "start_failed"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HostServiceUpdateFailure(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 立即更新：有更大的版本就以獨立程序執行安裝好的 update --yes(與主機上手動更新同一條流程：update.lock、核對 SHA256SUMS、起不來就換回),回應在重啟前送出。主機服務接著重啟、連線中斷，app 重新連線後以 welcome 的 host_service_version 確認結果，失敗退回時 host_service.status 看得到 rolled_back 與 last_update。已有更新在進行回 update_in_progress;取不到最新版本或啟動不了更新程序回 update_failed。
    public struct HostServiceUpdate: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// started:更新程序已啟動，from_version → to_version;up_to_date:已是最新，沒有更新(不重啟)。
    public struct HostServiceUpdateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var outcome: HostServiceUpdateOutcome
        /// 已安裝的版本。
        public var fromVersion: String
        /// 最新版本(started 時是要更新到的版本)。
        public var toVersion: String
        /// 0.56.0 起，started 時帶：更新啟動時這台主機有沒有 working 的 Agent(herdr 與其他 Agent 來源都算;app 要求的更新不因此延後，由 app 告知使用者);herdr 連不上時不算它,其他來源讀不到時為 true。up_to_date 與舊版主機服務沒有這欄。
        public var agentsWorking: Bool?

        public init(requestId: String, outcome: HostServiceUpdateOutcome, fromVersion: String, toVersion: String, agentsWorking: Bool? = nil) {
            self.requestId = requestId
            self.outcome = outcome
            self.fromVersion = fromVersion
            self.toVersion = toVersion
            self.agentsWorking = agentsWorking
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case outcome
            case fromVersion = "from_version"
            case toVersion = "to_version"
            case agentsWorking = "agents_working"
        }
    }
}

extension HostServiceProtocol {
    /// 立即更新的結果。
    public enum HostServiceUpdateOutcome: String, Codable, Sendable, CaseIterable {
        case started
        case upToDate = "up_to_date"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HostServiceUpdateOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 開關背景自動更新(同主機上的 auto-update on|off,改安裝紀錄的 auto_update);背景服務下一次檢查時就照新的設定。
    public struct HostServiceSetAutoUpdate: Codable, Sendable, Equatable {
        public var requestId: String
        public var enabled: Bool

        public init(requestId: String, enabled: Bool) {
            self.requestId = requestId
            self.enabled = enabled
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case enabled
        }
    }
}

extension HostServiceProtocol {
    /// 已改好，帶改完後的開關。
    public struct HostServiceSetAutoUpdateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var autoUpdate: Bool

        public init(requestId: String, autoUpdate: Bool) {
            self.requestId = requestId
            self.autoUpdate = autoUpdate
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case autoUpdate = "auto_update"
        }
    }
}

extension HostServiceProtocol {
    /// 主機服務的更新頻道(raychiutw/purrdr.host ADR-0001):stable 只收正式版;beta 也收 beta 版與比它新的正式版。
    public enum HostServiceChannel: String, Codable, Sendable, CaseIterable {
        case stable
        case beta
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HostServiceChannel(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 切換這台主機的更新頻道(0.23.0 起,raychiutw/purrdr.host#190,welcome.features 有 update_channel;同主機上的 update --channel,寫安裝紀錄的 channel,沿用同一套驗證)。只改設定:不下載、不重啟、不降版 —— 切回 stable 時主機留在目前的 beta 版，等正式版追上才會再更新(強制降版只能在主機上以 update --channel stable --allow-downgrade 手動做)。app 應在使用者確認後才送。不認得的 channel 值回 invalid_message;不是安裝好的那份回 host_service_not_installed。
    public struct HostServiceSetChannel: Codable, Sendable, Equatable {
        public var requestId: String
        public var channel: HostServiceChannel

        public init(requestId: String, channel: HostServiceChannel) {
            self.requestId = requestId
            self.channel = channel
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case channel
        }
    }
}

extension HostServiceProtocol {
    /// 已改好，帶改完後的頻道。
    public struct HostServiceSetChannelResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var channel: HostServiceChannel

        public init(requestId: String, channel: HostServiceChannel) {
            self.requestId = requestId
            self.channel = channel
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case channel
        }
    }
}

extension HostServiceProtocol {
    /// POST /v1/pair 的本文：以配對碼換裝置權杖。QR code 的內容是 purrdr://pair?address=<HTTPS 位址>&code=<配對碼>。
    public struct PairRequest: Codable, Sendable, Equatable {
        /// 大小寫與連字號不拘，例如 K7QM-2XPA。
        public var pairingCode: String
        /// 顯示在主機裝置列表的名稱。
        public var deviceName: String
        /// 0.58.0 起(#205)的選填:true 表示這個 app 認得待核准流程(會輪詢 GET /v1/pair/status 並顯示驗證碼)。帶 true 時換到的裝置權杖先是待核准(回應帶 approval)，沒有人能核准時回 pairing_code_invalid、不消耗配對碼(purrdr.host#ADR-0043;較舊的主機服務對第一台直接核准)。沒帶(舊 app)或 false:先比對配對碼(猜錯照舊計數)，相符回 426 protocol_version_unsupported，不發權杖、不消耗配對碼，要先更新 app(purrdr.host#ADR-0043;較舊的主機服務發立刻可用的唯讀權杖)。舊版主機服務忽略這個欄位，回應沒有 approval，等於已核准。
        public var deviceApproval: Bool?
        /// 選填:app 對自己亂數的承諾(purrdr.host#ADR-0043,算法與向量在 fixtures/https-pairing-code/),64 位小寫 hex。有帶時 device_approval 必須是 true，待核准的回應改帶 host_nonce、不帶 verification_code，app 接著呼叫 POST /v1/pair/reveal，驗證碼由兩端各自算出。格式不合(含 null)回 invalid_message，不消耗配對碼。舊版主機服務忽略這個欄位:待核准的回應沒有 host_nonce 時 app 必須停止並提示更新主機服務，不可改用 verification_code。
        public var commitment: String?

        public init(pairingCode: String, deviceName: String, deviceApproval: Bool? = nil, commitment: String? = nil) {
            self.pairingCode = pairingCode
            self.deviceName = deviceName
            self.deviceApproval = deviceApproval
            self.commitment = commitment
        }

        private enum CodingKeys: String, CodingKey {
            case pairingCode = "pairing_code"
            case deviceName = "device_name"
            case deviceApproval = "device_approval"
            case commitment
        }
    }
}

extension HostServiceProtocol {
    /// 配對成功。device_token 只在這裡出現一次，主機只存雜湊。
    public struct PairResponse: Codable, Sendable, Equatable {
        public var deviceId: String
        public var deviceToken: String
        /// 唯讀裝置的寫入類操作會被拒絕(read_only_device)。
        public var readOnly: Bool
        /// 0.58.0 起(#205)的選填:配對成功一律帶。沒有這個欄位(舊版主機服務)代表權杖立刻可用。
        public var approval: PairApproval?

        public init(deviceId: String, deviceToken: String, readOnly: Bool, approval: PairApproval? = nil) {
            self.deviceId = deviceId
            self.deviceToken = deviceToken
            self.readOnly = readOnly
            self.approval = approval
        }

        private enum CodingKeys: String, CodingKey {
            case deviceId = "device_id"
            case deviceToken = "device_token"
            case readOnly = "read_only"
            case approval
        }
    }
}

extension HostServiceProtocol {
    /// 這把裝置權杖的核准狀態(0.58.0 起,#205):PairResponse.approval,也是 GET /v1/pair/status(`Authorization: Bearer <裝置權杖>`)的回應本文。待核准(pending)的權杖只能呼叫 GET /v1/pair/status、POST /v1/pair/reveal 與 POST /v1/revoke(新裝置離開時作廢自己這一筆，還沒揭露的也可以:回 204，之後查狀態是 denied;較舊的主機服務回 401 device_pending_approval，那一筆等期限到了作廢)，其他請求(含 WSS)一律被拒;PairResponse.approval 一律是 pending:主機上沒有已核准裝置時(第一台裝置)也一樣，要在主機終端機輸入驗證碼(purrdr.host#ADR-0043;較舊的主機服務會直接回 approved)。pending 超過 10 分鐘自動作廢(expired);denied／expired 的權杖立即失效，之後用它查狀態仍回 denied／expired(保留 24 小時)，其他請求回 device_token_revoked。權杖不認得或已撤銷的回 401。這是未驗證入口，主機服務依來源位址與全域限流:超過回 429(帶 Retry-After 秒數，本文是 ErrorMessage)，app 稍後再輪詢即可。
    public struct PairApproval: Codable, Sendable, Equatable {
        public var status: DeviceApprovalStatus
        /// 只在 pending、而且配對時沒有帶 commitment 才有:6 位數驗證碼，待核准的裝置顯示在畫面上。主機服務不把它送給核准裝置(device_approval.opened 與 device_approvals.subscribe.result 都沒有);使用者必須在核准裝置上輸入這一組，由 device_approval.answer 帶回主機核對。
        public var verificationCode: String?
        /// 只在 pending 時有:作廢時間(RFC 3339 UTC,到秒)。
        public var expiresAt: String?
        /// 只在 pending 時有(raychiutw/purrdr.host#369 起的選填):這筆待核准請求的識別碼，與核准裝置收到的 DeviceApprovalRequest.approval_id(device_approval.opened、device_approvals.subscribe.result)相同，也與純中繼配對狀態(種類 12)pending 的 approval_id 相同。由主機指派、只交給待核准的裝置本人，app 用它認出其他連線方式上收到的那筆核准請求是自己發起的。舊版主機服務不帶。
        public var approvalId: String?
        /// 只在帶了 commitment 的 POST /v1/pair 回 pending 時有(purrdr.host#ADR-0043):主機的亂數,64 位小寫 hex。只給這一次，GET /v1/pair/status 與 POST /v1/pair/reveal 的回應都沒有。
        public var hostNonce: String?

        public init(status: DeviceApprovalStatus, verificationCode: String? = nil, expiresAt: String? = nil, approvalId: String? = nil, hostNonce: String? = nil) {
            self.status = status
            self.verificationCode = verificationCode
            self.expiresAt = expiresAt
            self.approvalId = approvalId
            self.hostNonce = hostNonce
        }

        private enum CodingKeys: String, CodingKey {
            case status
            case verificationCode = "verification_code"
            case expiresAt = "expires_at"
            case approvalId = "approval_id"
            case hostNonce = "host_nonce"
        }
    }
}

extension HostServiceProtocol {
    /// POST /v1/pair/reveal 的本文(purrdr.host#ADR-0043;`Authorization: Bearer <待核准的裝置權杖>`):揭露 PairRequest.commitment 承諾過的亂數，收到 host_nonce 後 30 秒內要送。相符回 PairApproval(pending，沒有驗證碼)，這筆從此可以核准;重送同一個亂數回同樣的結果;已經結束的回它的狀態。逾時、格式不合或不符(包含 app 連線的位址或釘選的 TLS 指紋不是主機公布的)回 400 invalid_message，這筆待核准立即作廢，app 不可自動重新配對。
    public struct PairReveal: Codable, Sendable, Equatable {
        public var deviceNonce: String

        public init(deviceNonce: String) {
            self.deviceNonce = deviceNonce
        }

        private enum CodingKeys: String, CodingKey {
            case deviceNonce = "device_nonce"
        }
    }
}

extension HostServiceProtocol {
    /// 新裝置的核准狀態。device_approval.closed 與 device_approval.answer.result 只會是 approved、denied、expired。
    public enum DeviceApprovalStatus: String, Codable, Sendable, CaseIterable {
        case pending
        case approved
        case denied
        case expired
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = DeviceApprovalStatus(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一筆等核准的新裝置(0.58.0 起,#205)。不含驗證碼:驗證碼只顯示在待核准的新裝置畫面上，不送給核准裝置(不送，才擋得住使用者誤核准冒名裝置——核准的人必須看著新裝置、把畫面上的 6 位數輸入核准裝置)。
    public struct DeviceApprovalRequest: Codable, Sendable, Equatable {
        /// 這筆核准的識別碼(不是裝置權杖，不能拿來登入)。
        public var approvalId: String
        /// 待核准的裝置自己宣稱的名稱，主機服務只去掉控制字元與限制長度，不可信，只能當提示。
        public var deviceName: String
        /// 核准後這支裝置是否唯讀(由配對碼決定)。
        public var readOnly: Bool
        public var requestedAt: String
        public var expiresAt: String

        public init(approvalId: String, deviceName: String, readOnly: Bool, requestedAt: String, expiresAt: String) {
            self.approvalId = approvalId
            self.deviceName = deviceName
            self.readOnly = readOnly
            self.requestedAt = requestedAt
            self.expiresAt = expiresAt
        }

        private enum CodingKeys: String, CodingKey {
            case approvalId = "approval_id"
            case deviceName = "device_name"
            case readOnly = "read_only"
            case requestedAt = "requested_at"
            case expiresAt = "expires_at"
        }
    }
}

extension HostServiceProtocol {
    /// 訂閱新裝置待核准(0.58.0 起,#205;welcome.features 有 device_approval 才送)。只有已核准且非唯讀的裝置能訂閱，唯讀裝置回 read_only_device。結果帶目前在等的請求，之後有新的待核准裝置時推 device_approval.opened,結束(核准、拒絕、作廢)時推 device_approval.closed。連線不在線時，主機服務改以推播通知這支裝置(需已以 push.install 配對)。stream_id 在這條連線上不能重複。
    public struct DeviceApprovalsSubscribe: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String

        public init(requestId: String, streamId: String) {
            self.requestId = requestId
            self.streamId = streamId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
        }
    }
}

extension HostServiceProtocol {
    /// 已訂閱,pending 是目前在等的請求(已作廢的不含)。
    public struct DeviceApprovalsSubscribeResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var streamId: String
        public var pending: [DeviceApprovalRequest]

        public init(requestId: String, streamId: String, pending: [DeviceApprovalRequest]) {
            self.requestId = requestId
            self.streamId = streamId
            self.pending = pending
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case streamId = "stream_id"
            case pending
        }
    }
}

extension HostServiceProtocol {
    /// 有新裝置等核准(推送;重送時 app 以 approval_id 去重)。
    public struct DeviceApprovalOpened: Codable, Sendable, Equatable {
        public var streamId: String
        public var approval: DeviceApprovalRequest

        public init(streamId: String, approval: DeviceApprovalRequest) {
            self.streamId = streamId
            self.approval = approval
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case approval
        }
    }
}

extension HostServiceProtocol {
    /// 一筆核准結束(推送):被這支或別支裝置核准／拒絕，或 10 分鐘作廢。app 收到就收掉那筆。
    public struct DeviceApprovalClosed: Codable, Sendable, Equatable {
        public var streamId: String
        public var approvalId: String
        public var outcome: DeviceApprovalStatus

        public init(streamId: String, approvalId: String, outcome: DeviceApprovalStatus) {
            self.streamId = streamId
            self.approvalId = approvalId
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case streamId = "stream_id"
            case approvalId = "approval_id"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// 核准或拒絕一筆待核准的新裝置(0.58.0 起,#205)。寫入類:唯讀裝置回 read_only_device(也記稽核 write)。核准(approve 為 true)必須帶 verification_code:使用者在核准裝置上輸入的、新裝置畫面顯示的 6 位數(主機服務不把驗證碼送給核准裝置)，主機以定時比對核對，不符回 device_approval_code_mismatch、不核准、請求仍在等;同一筆累計猜錯 5 次，這筆作廢(視同被拒絕:推 device_approval.closed outcome denied、新裝置查到 denied、記稽核 code_attempts_exceeded;這一次就回 device_approval_closed 並帶 code_attempts_exceeded)，之後再答回 device_approval_closed;拒絕不需要驗證碼。approval_id 不認得、已結束或已作廢回 device_approval_closed。核准／拒絕立即生效，並記稽核紀錄 device_approval(誰核准的、結果)。
    public struct DeviceApprovalAnswer: Codable, Sendable, Equatable {
        public var requestId: String
        public var approvalId: String
        public var approve: Bool
        /// approve 為 true 時必帶:使用者在核准裝置上輸入的、新裝置畫面顯示的 6 位數。
        public var verificationCode: String?

        public init(requestId: String, approvalId: String, approve: Bool, verificationCode: String? = nil) {
            self.requestId = requestId
            self.approvalId = approvalId
            self.approve = approve
            self.verificationCode = verificationCode
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case approvalId = "approval_id"
            case approve
            case verificationCode = "verification_code"
        }
    }
}

extension HostServiceProtocol {
    /// 已處理。outcome 是 approved 或 denied。
    public struct DeviceApprovalAnswerResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var approvalId: String
        public var outcome: DeviceApprovalStatus

        public init(requestId: String, approvalId: String, outcome: DeviceApprovalStatus) {
            self.requestId = requestId
            self.approvalId = approvalId
            self.outcome = outcome
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case approvalId = "approval_id"
            case outcome
        }
    }
}

extension HostServiceProtocol {
    /// SSH 登入後換裝置權杖：app 以 SSH exec 執行主機服務執行檔的 ssh-pair,把這個物件寫進 stdin;成功時 stdout 是 PairResponse,失敗時是 ErrorMessage。
    public struct SshPairRequest: Codable, Sendable, Equatable {
        /// 顯示在主機裝置列表的名稱。
        public var deviceName: String
        /// 發唯讀的裝置權杖;沒帶時是完整權限。
        public var readOnly: Bool?

        public init(deviceName: String, readOnly: Bool? = nil) {
            self.deviceName = deviceName
            self.readOnly = readOnly
        }

        private enum CodingKeys: String, CodingKey {
            case deviceName = "device_name"
            case readOnly = "read_only"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 能不能用(raychiutw/purrdr.host#432):ready;not_installed(找不到執行檔);not_running(有執行檔、伺服器沒在跑);unknown(無法確定,不可當成沒安裝)。
    public enum HerdrReadiness: String, Codable, Sendable, CaseIterable {
        case ready
        case notInstalled = "not_installed"
        case notRunning = "not_running"
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrReadiness(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr.setup 的進度:idle(主機服務啟動後還沒做過)、installing(下載並執行官方安裝程式)、starting(啟動背景伺服器)、done、failed。
    public enum HerdrSetupPhase: String, Codable, Sendable, CaseIterable {
        case idle
        case installing
        case starting
        case done
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrSetupPhase(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 查這台主機每個 ADE(herdr 與其他 Agent 來源的工具)的狀態、版本、能新增什麼與怎麼安裝(唯讀,唯讀裝置也可用;welcome.features 有 ade_status 才能用;creates、cannot_create 與 setup 要另有 ade_creates;raychiutw/purrdr.host#509)。每次都重新看,裝好、移除、配對或中斷之後再查就是新的。
    public struct AdeStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 每個 ADE 的狀態,herdr 在最前面;主機服務支援的都列,沒安裝的也列。
    public struct AdeStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var ades: [Ade]

        public init(requestId: String, ades: [Ade]) {
            self.requestId = requestId
            self.ades = ades
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case ades
        }
    }
}

extension HostServiceProtocol {
    /// 一個 ADE。
    public struct Ade: Codable, Sendable, Equatable {
        /// herdr,或與 AgentSourceStatus.id 相同的來源識別碼,例如 orca。
        public var id: String
        /// 顯示名稱,例如 Orca。
        public var name: String
        public var state: AdeState
        /// available 時是正在執行的版本(herdr 是它的伺服器),否則是已安裝的版本(herdr 是 herdr CLI)。不知道就省略。
        public var version: String?
        /// 現在能在這個 ADE 新增的種類,照建議的顯示順序;只在 state 是 available 時帶,空的是都不能新增。app 略過不認得的種類。
        public var creates: [AdeCreatableKind]?
        /// 這個 ADE 有、但現在不能新增的種類與原因;沒有就省略。
        public var cannotCreate: [AdeCannotCreate]?
        /// 怎麼讓這個 ADE 可以用。
        public var setup: AdeSetup?
        /// state 是 not_paired 或 reconnect_required 時,使用者在這台主機上配對要執行的指令(raychiutw/purrdr.host#603)。省略是不需要配對、主機不知道指令,或主機較舊;app 不可自己組出指令。
        public var pairingCommands: AdePairingCommands?

        public init(id: String, name: String, state: AdeState, version: String? = nil, creates: [AdeCreatableKind]? = nil, cannotCreate: [AdeCannotCreate]? = nil, setup: AdeSetup? = nil, pairingCommands: AdePairingCommands? = nil) {
            self.id = id
            self.name = name
            self.state = state
            self.version = version
            self.creates = creates
            self.cannotCreate = cannotCreate
            self.setup = setup
            self.pairingCommands = pairingCommands
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case name
            case state
            case version
            case creates
            case cannotCreate = "cannot_create"
            case setup
            case pairingCommands = "pairing_commands"
        }
    }
}

extension HostServiceProtocol {
    /// 配對一個 ADE 的兩個步驟,都由使用者在主機的終端機執行。名稱依主機的系統(例如 Orca 在 Linux 是 orca-ide);不含配對連結、密碼或金鑰。
    public struct AdePairingCommands: Codable, Sendable, Equatable {
        /// 第一步:讓這個 ADE 產生配對連結。產生的連結等同密碼,app 不接收。
        public var createLink: String
        /// 第二步:把連結交給主機服務;執行後才貼上連結,連結不是參數。
        public var connect: String

        public init(createLink: String, connect: String) {
            self.createLink = createLink
            self.connect = connect
        }

        private enum CodingKeys: String, CodingKey {
            case createLink = "create_link"
            case connect
        }
    }
}

extension HostServiceProtocol {
    /// 能新增的種類:chat(herdr 是在資料夾或 workspace 開新的聊天;其他來源是不屬於任何專案的一般聊天,用 agent_source.create 的 chat 新增)、project(在專案開新的 Agent 對話,也可以加入專案)、bot(固定的助手)、bot_group(多個 bot 的群組)。
    public enum AdeCreatableKind: String, Codable, Sendable, CaseIterable {
        case chat
        case project
        case bot
        case botGroup = "bot_group"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AdeCreatableKind(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一個現在不能新增的種類。
    public struct AdeCannotCreate: Codable, Sendable, Equatable {
        public var kind: AdeCreatableKind
        public var reason: AdeCannotCreateReason

        public init(kind: AdeCreatableKind, reason: AdeCannotCreateReason) {
            self.kind = kind
            self.reason = reason
        }

        private enum CodingKeys: String, CodingKey {
            case kind
            case reason
        }
    }
}

extension HostServiceProtocol {
    /// 不能新增的原因:turned_off(使用者在那個 ADE 關閉了這項功能)、outdated(那個 ADE 的版本太舊)、unknown(這次問不到,可以再查一次)。
    public enum AdeCannotCreateReason: String, Codable, Sendable, CaseIterable {
        case turnedOff = "turned_off"
        case outdated
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AdeCannotCreateReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 怎麼讓一個 ADE 可以用:not_needed(已經可以用)、by_purrdr(用 herdr.setup 由主機服務安裝並啟動)、manual(使用者自己在主機上安裝、啟動或配對;state 是 unknown 時也是這個)。
    public enum AdeSetup: String, Codable, Sendable, CaseIterable {
        case notNeeded = "not_needed"
        case byPurrdr = "by_purrdr"
        case manual
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AdeSetup(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 列出一個 Agent 來源的專案與工作區(唯讀,唯讀裝置也可用;welcome.features 有 agent_source_create 才能用)。只列在這台主機上的。來源不能用時回 agent_source_unavailable,來源沒有專案時回 agent_action_unsupported。
    public struct AgentSourceProjects: Codable, Sendable, Equatable {
        public var requestId: String
        /// 來源識別碼,與 ade.status 的 Ade.id 相同。
        public var source: String

        public init(requestId: String, source: String) {
            self.requestId = requestId
            self.source = source
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case source
        }
    }
}

extension HostServiceProtocol {
    /// 照來源的順序。
    public struct AgentSourceProjectsResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var projects: [AgentSourceProject]

        public init(requestId: String, projects: [AgentSourceProject]) {
            self.requestId = requestId
            self.projects = projects
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case projects
        }
    }
}

extension HostServiceProtocol {
    /// 一個專案。
    public struct AgentSourceProject: Codable, Sendable, Equatable {
        public var id: String
        /// 給人看的名稱。
        public var name: String
        /// 主機上的資料夾。
        public var path: String
        /// 可以在這個專案建立新的工作區(agent_source.create 的 new_workspace_name)。
        public var canAddWorkspace: Bool
        /// 現有的工作區;封存的不列。
        public var workspaces: [AgentSourceWorkspace]

        public init(id: String, name: String, path: String, canAddWorkspace: Bool, workspaces: [AgentSourceWorkspace]) {
            self.id = id
            self.name = name
            self.path = path
            self.canAddWorkspace = canAddWorkspace
            self.workspaces = workspaces
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case name
            case path
            case canAddWorkspace = "can_add_workspace"
            case workspaces
        }
    }
}

extension HostServiceProtocol {
    /// 專案的一個工作區。
    public struct AgentSourceWorkspace: Codable, Sendable, Equatable {
        public var id: String
        /// 給人看的名稱。
        public var name: String
        /// 主機上的資料夾。
        public var path: String
        /// Git 分支;不是 Git 專案時省略。
        public var branch: String?

        public init(id: String, name: String, path: String, branch: String? = nil) {
            self.id = id
            self.name = name
            self.path = path
            self.branch = branch
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case name
            case path
            case branch
        }
    }
}

extension HostServiceProtocol {
    /// 問新增一個種類時可以選什麼(唯讀,唯讀裝置也可用)。kind 是 chat、project 或 bot 時回 Agent;帶 agent 時另外回那個 Agent 的模型、推理強度與權限模式,第一次問可能要等來源列出模型。kind 是 bot_group 時回可以加入的 Bot。kind 是 chat 時另外回要填的欄位。每次都重新問。錯誤同 agent_source.projects;這個種類不能新增時也是 agent_action_unsupported。
    public struct AgentSourceCreateOptions: Codable, Sendable, Equatable {
        public var requestId: String
        /// 來源識別碼,與 ade.status 的 Ade.id 相同。
        public var source: String
        public var kind: AdeCreatableKind
        /// agents[].agent 其中一個。
        public var agent: String?
        /// 要在哪個現有的工作區開;模型清單可能因工作區而不同。
        public var workspaceId: String?
        /// 使用者選好的模型(choices.models[].value)。某個模型帶 effort_options_unknown 時,app 帶它再問一次,有些 Agent 要知道模型才問得到推理強度。不認得這個欄位的主機不會送 effort_options_unknown,所以不必另外判斷版本。
        public var model: String?

        public init(requestId: String, source: String, kind: AdeCreatableKind, agent: String? = nil, workspaceId: String? = nil, model: String? = nil) {
            self.requestId = requestId
            self.source = source
            self.kind = kind
            self.agent = agent
            self.workspaceId = workspaceId
            self.model = model
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case source
            case kind
            case agent
            case workspaceId = "workspace_id"
            case model
        }
    }
}

extension HostServiceProtocol {
    /// 沒有問到或和這個種類無關的欄位省略。
    public struct AgentSourceCreateOptionsResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 可以用的 Agent;沒有安裝的不列。
        public var agents: [AgentSourceAgent]?
        /// 來源建議的 Agent(agents[].agent);不知道就省略。
        public var defaultAgent: String?
        /// 請求帶的 agent 的選項。
        public var choices: AgentSourceAgentChoices?
        /// 可以加入群組的 Bot。
        public var bots: [AgentSourceBot]?
        /// 新增一般聊天可以填的欄位,照建議的顯示順序;只有 kind 是 chat 時有。沒有列的不要帶。app 略過不認得的選填欄位;有不認得的必填欄位時不能新增,請使用者更新 app。
        public var fields: [AgentSourceCreateField]?

        public init(requestId: String, agents: [AgentSourceAgent]? = nil, defaultAgent: String? = nil, choices: AgentSourceAgentChoices? = nil, bots: [AgentSourceBot]? = nil, fields: [AgentSourceCreateField]? = nil) {
            self.requestId = requestId
            self.agents = agents
            self.defaultAgent = defaultAgent
            self.choices = choices
            self.bots = bots
            self.fields = fields
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case agents
            case defaultAgent = "default_agent"
            case choices
            case bots
            case fields
        }
    }
}

extension HostServiceProtocol {
    /// agent_source.create 的 chat 的一個欄位。
    public struct AgentSourceCreateField: Codable, Sendable, Equatable {
        public var name: AgentSourceCreateFieldName
        public var isRequired: Bool

        public init(name: AgentSourceCreateFieldName, isRequired: Bool) {
            self.name = name
            self.isRequired = isRequired
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case isRequired = "is_required"
        }
    }
}

extension HostServiceProtocol {
    /// 欄位名稱,與 AgentSourceNewPlainChat 的相同。
    public enum AgentSourceCreateFieldName: String, Codable, Sendable, CaseIterable {
        case agent
        case opening
        case model
        case effort
        case firstMessage = "first_message"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceCreateFieldName(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一種可以用的 Agent。
    public struct AgentSourceAgent: Codable, Sendable, Equatable {
        /// 來源的 Agent 名稱,原樣放進 agent_source.create。
        public var agent: String
        /// 可以怎麼打開;Bot 一律是聊天。
        public var opens: [AgentSourceOpening]

        public init(agent: String, opens: [AgentSourceOpening]) {
            self.agent = agent
            self.opens = opens
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case opens
        }
    }
}

extension HostServiceProtocol {
    /// chat(聊天畫面)、terminal(命令列)。
    public enum AgentSourceOpening: String, Codable, Sendable, CaseIterable {
        case chat
        case terminal
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceOpening(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 一種 Agent 的選項。都不選就是來源的預設。
    public struct AgentSourceAgentChoices: Codable, Sendable, Equatable {
        /// 可以選的模型;省略是來源這次不知道,可以再問一次。
        public var models: [AgentSourceModel]?
        /// 可以選的權限模式,名稱與 agent.controls 的 permission_mode_options 相同;沒有這項設定是空的。這台主機關掉 bypassPermissions 時不列它。
        public var permissionModes: [String]

        public init(models: [AgentSourceModel]? = nil, permissionModes: [String]) {
            self.models = models
            self.permissionModes = permissionModes
        }

        private enum CodingKeys: String, CodingKey {
            case models
            case permissionModes = "permission_modes"
        }
    }
}

extension HostServiceProtocol {
    /// 一個可以選的模型。
    public struct AgentSourceModel: Codable, Sendable, Equatable {
        /// 原樣放進 agent_source.create。
        public var value: String
        /// 給人看的名稱。
        public var display: String
        /// 不選模型時會用這個。
        public var isDefault: Bool
        /// 不選推理強度時會用的;不知道就省略。
        public var defaultEffort: String?
        /// 可以選的推理強度,由低到高;沒有可選的是空的。只有聊天畫面能選的在 chat_effort_options。
        public var effortOptions: [String]
        /// 只有 true 會送:來源還不知道這個模型有哪些推理強度(不是沒有),effort_options 是空的。app 可以帶 model 再問一次;問完仍是 true 就照實說不知道。
        public var effortOptionsUnknown: Bool?
        /// 聊天畫面與 Bot 另外可以選的推理強度,命令列不行;沒有就省略。
        public var chatEffortOptions: [String]?
        /// 這個模型不能用的權限模式(choices.permission_modes 裡的);沒有就省略。
        public var unavailablePermissionModes: [String]?

        public init(value: String, display: String, isDefault: Bool, defaultEffort: String? = nil, effortOptions: [String], effortOptionsUnknown: Bool? = nil, chatEffortOptions: [String]? = nil, unavailablePermissionModes: [String]? = nil) {
            self.value = value
            self.display = display
            self.isDefault = isDefault
            self.defaultEffort = defaultEffort
            self.effortOptions = effortOptions
            self.effortOptionsUnknown = effortOptionsUnknown
            self.chatEffortOptions = chatEffortOptions
            self.unavailablePermissionModes = unavailablePermissionModes
        }

        private enum CodingKeys: String, CodingKey {
            case value
            case display
            case isDefault = "is_default"
            case defaultEffort = "default_effort"
            case effortOptions = "effort_options"
            case effortOptionsUnknown = "effort_options_unknown"
            case chatEffortOptions = "chat_effort_options"
            case unavailablePermissionModes = "unavailable_permission_modes"
        }
    }
}

extension HostServiceProtocol {
    /// 一個現有的 Bot。
    public struct AgentSourceBot: Codable, Sendable, Equatable {
        public var id: String
        public var name: String
        /// 不知道就省略。
        public var agent: String?
        /// 這個 Bot 所在專案的名稱(raychiutw/purrdr.host#595)。省略是沒有綁專案、來源沒有說或說不準,或主機較舊;app 不可自己猜。
        public var project: String?

        public init(id: String, name: String, agent: String? = nil, project: String? = nil) {
            self.id = id
            self.name = name
            self.agent = agent
            self.project = project
        }

        private enum CodingKeys: String, CodingKey {
            case id
            case name
            case agent
            case project
        }
    }
}

extension HostServiceProtocol {
    /// 把主機上的一個資料夾加入成來源的專案。只能是允許的根目錄(files.roots)裡的現有資料夾;要新的資料夾先用 files.mkdir 建立。已經是專案時回原本的那個,所以可以安全重送。標 x-write,唯讀裝置被拒。錯誤同 agent_source.projects。
    public struct AgentSourceAddProject: Codable, Sendable, Equatable {
        public var requestId: String
        /// 來源識別碼,與 ade.status 的 Ade.id 相同。
        public var source: String
        /// 主機上資料夾的絕對路徑。
        public var path: String

        public init(requestId: String, source: String, path: String) {
            self.requestId = requestId
            self.source = source
            self.path = path
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case source
            case path
        }
    }
}

extension HostServiceProtocol {
    /// 加入專案的結果。
    public struct AgentSourceAddProjectResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var outcome: AgentSourceCreateOutcome
        /// outcome 是 refused 時才有。
        public var reason: AgentSourceCreateReason?
        /// outcome 是 created 時才有。
        public var projectId: String?

        public init(requestId: String, outcome: AgentSourceCreateOutcome, reason: AgentSourceCreateReason? = nil, projectId: String? = nil) {
            self.requestId = requestId
            self.outcome = outcome
            self.reason = reason
            self.projectId = projectId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case outcome
            case reason
            case projectId = "project_id"
        }
    }
}

extension HostServiceProtocol {
    /// 在來源新增一段一般聊天、專案對話、Bot 或 Bot 群組。chat、project、bot、bot_group 只能帶一個,種類要在 ade.status 的 creates 裡。標 x-write,唯讀裝置被拒。可能要一兩分鐘(建立工作區、啟動 Agent)。idempotency_key 由 app 產生,一次新增一個:規則同 agent.prompt:先回 request.accepted,同一個識別碼與相同的內容重送時主機不會再建立一份,回第一次的結果(unconfirmed 也是)。使用者看過結果、決定再試一次時才換新的識別碼。錯誤同 agent_source.projects;識別碼不合格、帶的種類不是剛好一個時是 invalid_message。
    public struct AgentSourceCreate: Codable, Sendable, Equatable {
        public var requestId: String
        /// 來源識別碼,與 ade.status 的 Ade.id 相同。
        public var source: String
        /// 1 到 128 字元。
        public var idempotencyKey: String
        public var project: AgentSourceNewChat?
        public var bot: AgentSourceNewBot?
        public var botGroup: AgentSourceNewBotGroup?
        public var chat: AgentSourceNewPlainChat?

        public init(requestId: String, source: String, idempotencyKey: String, project: AgentSourceNewChat? = nil, bot: AgentSourceNewBot? = nil, botGroup: AgentSourceNewBotGroup? = nil, chat: AgentSourceNewPlainChat? = nil) {
            self.requestId = requestId
            self.source = source
            self.idempotencyKey = idempotencyKey
            self.project = project
            self.bot = bot
            self.botGroup = botGroup
            self.chat = chat
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case source
            case idempotencyKey = "idempotency_key"
            case project
            case bot
            case botGroup = "bot_group"
            case chat
        }
    }
}

extension HostServiceProtocol {
    /// 開一段不屬於任何專案的一般聊天(welcome.features 有 agent_source_create_chat 才能用)。開在來源自己的資料夾,app 不能指定。
    public struct AgentSourceNewPlainChat: Codable, Sendable, Equatable {
        /// create_options 的 agents[].agent。
        public var agent: String
        public var opening: AgentSourceOpening
        /// models[].value;省略用來源的預設。
        public var model: String?
        /// effort_options 其中一個;省略用來源的預設。
        public var effort: String?
        /// 啟動後送出的第一則訊息;省略就不送。
        public var firstMessage: String?

        public init(agent: String, opening: AgentSourceOpening, model: String? = nil, effort: String? = nil, firstMessage: String? = nil) {
            self.agent = agent
            self.opening = opening
            self.model = model
            self.effort = effort
            self.firstMessage = firstMessage
        }

        private enum CodingKeys: String, CodingKey {
            case agent
            case opening
            case model
            case effort
            case firstMessage = "first_message"
        }
    }
}

extension HostServiceProtocol {
    /// 在專案開一段新的 Agent 對話。workspace_id 與 new_workspace_name 剛好帶一個。
    public struct AgentSourceNewChat: Codable, Sendable, Equatable {
        public var projectId: String
        /// 在現有的工作區開。
        public var workspaceId: String?
        /// 先建立一個這個名稱的工作區,再在裡面開。
        public var newWorkspaceName: String?
        /// create_options 的 agents[].agent。
        public var agent: String
        public var opening: AgentSourceOpening
        /// models[].value;省略用來源的預設。
        public var model: String?
        /// effort_options 其中一個;省略用來源的預設。
        public var effort: String?
        /// 啟動後送出的第一則訊息;省略就不送。
        public var firstMessage: String?

        public init(projectId: String, workspaceId: String? = nil, newWorkspaceName: String? = nil, agent: String, opening: AgentSourceOpening, model: String? = nil, effort: String? = nil, firstMessage: String? = nil) {
            self.projectId = projectId
            self.workspaceId = workspaceId
            self.newWorkspaceName = newWorkspaceName
            self.agent = agent
            self.opening = opening
            self.model = model
            self.effort = effort
            self.firstMessage = firstMessage
        }

        private enum CodingKeys: String, CodingKey {
            case projectId = "project_id"
            case workspaceId = "workspace_id"
            case newWorkspaceName = "new_workspace_name"
            case agent
            case opening
            case model
            case effort
            case firstMessage = "first_message"
        }
    }
}

extension HostServiceProtocol {
    /// 新增一個 Bot 並開一段聊天。
    public struct AgentSourceNewBot: Codable, Sendable, Equatable {
        /// 1 到 64 個字元,不能有控制字元,不能和現有的 Bot 同名(不分大小寫)。
        public var name: String
        /// 在哪個專案工作;省略就在 Bot 自己的資料夾。
        public var projectId: String?
        /// create_options 的 agents[].agent。
        public var agent: String
        public var model: String?
        public var effort: String?
        /// choices.permission_modes 其中一個。
        public var permissionMode: String?

        public init(name: String, projectId: String? = nil, agent: String, model: String? = nil, effort: String? = nil, permissionMode: String? = nil) {
            self.name = name
            self.projectId = projectId
            self.agent = agent
            self.model = model
            self.effort = effort
            self.permissionMode = permissionMode
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case projectId = "project_id"
            case agent
            case model
            case effort
            case permissionMode = "permission_mode"
        }
    }
}

extension HostServiceProtocol {
    /// 新增一個 Bot 群組。
    public struct AgentSourceNewBotGroup: Codable, Sendable, Equatable {
        /// 規則同 Bot 的名字;群組可以同名。
        public var name: String
        /// 1 到 32 個 create_options 的 bots[].id,不能重複。
        public var botIds: [String]

        public init(name: String, botIds: [String]) {
            self.name = name
            self.botIds = botIds
        }

        private enum CodingKeys: String, CodingKey {
            case name
            case botIds = "bot_ids"
        }
    }
}

extension HostServiceProtocol {
    /// 新增的結果。
    public struct AgentSourceCreateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var outcome: AgentSourceCreateOutcome
        /// outcome 是 refused 或 workspace_only 時才有。
        public var reason: AgentSourceCreateReason?
        /// 新的對話,就是 agents.list 裡其他來源的 pane_id;群組是可以在群組發言的其中一個成員的對話。outcome 是 created 時才有;建立好了但對話還沒出現在清單上時省略,等 agents.list 更新。
        public var conversation: String?
        /// 為 true 時 Bot 建立好了，但它的聊天沒有打開，conversation 不會出現，不用等;在來源裡打開這個 Bot 就有。其他情況省略。
        public var chatNotOpened: Bool?
        /// 專案對話所在的工作區;outcome 是 workspace_only 時是已經建好的那個,重試時改帶 workspace_id,不要再建立一次。
        public var workspaceId: String?
        /// 請求有帶 first_message 而且 outcome 是 created 時才有。
        public var firstMessage: AgentSourceFirstMessage?

        public init(requestId: String, outcome: AgentSourceCreateOutcome, reason: AgentSourceCreateReason? = nil, conversation: String? = nil, chatNotOpened: Bool? = nil, workspaceId: String? = nil, firstMessage: AgentSourceFirstMessage? = nil) {
            self.requestId = requestId
            self.outcome = outcome
            self.reason = reason
            self.conversation = conversation
            self.chatNotOpened = chatNotOpened
            self.workspaceId = workspaceId
            self.firstMessage = firstMessage
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case outcome
            case reason
            case conversation
            case chatNotOpened = "chat_not_opened"
            case workspaceId = "workspace_id"
            case firstMessage = "first_message"
        }
    }
}

extension HostServiceProtocol {
    /// created(建立好了)、workspace_only(新的工作區建好了,但 Agent 沒有啟動)、refused(什麼都沒建立)、unconfirmed(送出了但不知道結果,不要自動用新的識別碼重試)。
    public enum AgentSourceCreateOutcome: String, Codable, Sendable, CaseIterable {
        case created
        case workspaceOnly = "workspace_only"
        case refused
        case unconfirmed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceCreateOutcome(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// name_taken(已經有同名的 Bot)、invalid_name(名稱不合規則)、turned_off(使用者在來源關閉了這項功能)、agent_not_installed(Agent 沒有安裝或現在不能用)、chat_unavailable(這個 Agent 不能用聊天畫面打開)、option_unavailable(沒有這個模型、推理強度或權限模式)、project_not_found、workspace_not_found、bot_not_found(已經不在了)、workspace_name_taken(已經有同名的工作區或分支)、folder_not_allowed(資料夾不在允許的範圍)、folder_not_found(資料夾不存在)、setup_choice_required(專案設定成每次都問要不要執行 setup,要到那個工具新增工作區)、refused(來源拒絕,沒有更多說明)。app 遇到未知的值當成 refused。
    public enum AgentSourceCreateReason: String, Codable, Sendable, CaseIterable {
        case nameTaken = "name_taken"
        case invalidName = "invalid_name"
        case turnedOff = "turned_off"
        case agentNotInstalled = "agent_not_installed"
        case chatUnavailable = "chat_unavailable"
        case optionUnavailable = "option_unavailable"
        case projectNotFound = "project_not_found"
        case workspaceNotFound = "workspace_not_found"
        case botNotFound = "bot_not_found"
        case workspaceNameTaken = "workspace_name_taken"
        case folderNotAllowed = "folder_not_allowed"
        case folderNotFound = "folder_not_found"
        case setupChoiceRequired = "setup_choice_required"
        case refused
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceCreateReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 第一則訊息:delivered(Agent 收到了)、not_delivered(沒有送到,app 可以放回輸入框)、unknown(不知道有沒有送到,不要自動重送)。
    public enum AgentSourceFirstMessage: String, Codable, Sendable, CaseIterable {
        case delivered
        case notDelivered = "not_delivered"
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AgentSourceFirstMessage(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// available(已配對而且可用);not_running(已配對但沒有啟動;herdr 不需要配對連結,有安裝而沒有啟動也是這個);reconnect_required(配對失效);unsupported_version(版本不支援);not_paired(有安裝,還沒配對);not_installed(確定沒有安裝;只有 herdr 桌面版、沒有 herdr CLI 也算);unknown(判斷不出來,不可當成沒安裝)。
    public enum AdeState: String, Codable, Sendable, CaseIterable {
        case available
        case notRunning = "not_running"
        case reconnectRequired = "reconnect_required"
        case unsupportedVersion = "unsupported_version"
        case notPaired = "not_paired"
        case notInstalled = "not_installed"
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = AdeState(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr.setup 失敗的原因:network(下載不到安裝程式或 herdr)、verification(下載不完整或校驗不符)、permission(沒有權限)、unsupported_system(官方安裝程式不支援這個系統)、start_failed(裝好了但伺服器起不來)、timeout(安裝超過期限)、other。
    public enum HerdrSetupFailure: String, Codable, Sendable, CaseIterable {
        case network
        case verification
        case permission
        case unsupportedSystem = "unsupported_system"
        case startFailed = "start_failed"
        case timeout
        case other
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrSetupFailure(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 讓 herdr 可用(寫入類,唯讀裝置被拒;welcome.features 有 herdr_setup 才能用;raychiutw/purrdr.host#432、ADR-0040):沒安裝就執行 herdr 官方安裝程式(固定網址,不收任何參數)再啟動,沒啟動只啟動,已經可用直接回 done;已安裝時絕不重裝。同一時間只跑一個,重複要求接到同一個進度。回覆是目前進度,工作在背景繼續(app 斷線也一樣),之後用 herdr.setup.status 查。整台主機同時只有一份;另一份還在跑時回 failed(other)。失敗後幾秒內重複要求回同一個結果,不重跑。
    public struct HerdrSetup: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 查 herdr.setup 的進度與結果(唯讀,唯讀裝置也可用)。herdr_state 是回覆當下查的(使用者自己在電腦上啟動 herdr 也看得到);變成 ready 之後,同一條連線的 agents.list、events.subscribe 等直接可用,不必重連(先前被拒的訂閱要重送)。
    public struct HerdrSetupStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// herdr.setup 受理時的進度。
    public struct HerdrSetupResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var phase: HerdrSetupPhase
        public var herdrState: HerdrReadiness
        /// phase 是 failed 時的原因。
        public var failure: HerdrSetupFailure?
        /// phase 是 failed 時安裝程式或 herdr 的輸出(只留結尾、去掉控制字元、家目錄寫成 ~),給「詳細資訊」用,不保證格式;唯讀裝置不給。
        public var detail: String?

        public init(requestId: String, phase: HerdrSetupPhase, herdrState: HerdrReadiness, failure: HerdrSetupFailure? = nil, detail: String? = nil) {
            self.requestId = requestId
            self.phase = phase
            self.herdrState = herdrState
            self.failure = failure
            self.detail = detail
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case phase
            case herdrState = "herdr_state"
            case failure
            case detail
        }
    }
}

extension HostServiceProtocol {
    /// herdr.setup 目前的進度。
    public struct HerdrSetupStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var phase: HerdrSetupPhase
        public var herdrState: HerdrReadiness
        /// phase 是 failed 時的原因。
        public var failure: HerdrSetupFailure?
        /// phase 是 failed 時安裝程式或 herdr 的輸出(只留結尾、去掉控制字元、家目錄寫成 ~),給「詳細資訊」用,不保證格式;唯讀裝置不給。
        public var detail: String?

        public init(requestId: String, phase: HerdrSetupPhase, herdrState: HerdrReadiness, failure: HerdrSetupFailure? = nil, detail: String? = nil) {
            self.requestId = requestId
            self.phase = phase
            self.herdrState = herdrState
            self.failure = failure
            self.detail = detail
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case phase
            case herdrState = "herdr_state"
            case failure
            case detail
        }
    }
}

extension HostServiceProtocol {
    /// herdr 怎麼更新:by_purrdr(用 herdr.update 由主機服務執行 herdr 自己的更新;不會結束正在執行的 Agent 與終端機,它們留在舊版的 herdr 裡,herdr 重新啟動後才全部換成新版);homebrew、mise、nix(由套件管理工具安裝,主機服務不代為更新,也不更換安裝方式);needs_permission(主機服務寫不進安裝位置,要以管理員身分更新);sessions_must_stop(新版接不上正在執行的 herdr,要結束它、重新啟動才能用,裡面的 Agent 與終端機會一起結束,所以主機服務不代做);not_installed;unknown(判斷不出來)。homebrew、mise、nix、needs_permission 與 sessions_must_stop 有 command。
    public enum HerdrUpdateMethod: String, Codable, Sendable, CaseIterable {
        case byPurrdr = "by_purrdr"
        case homebrew
        case mise
        case nix
        case needsPermission = "needs_permission"
        case sessionsMustStop = "sessions_must_stop"
        case notInstalled = "not_installed"
        case unknown
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrUpdateMethod(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr.update 的進度:idle(主機服務啟動後還沒做過)、updating、done、failed。
    public enum HerdrUpdatePhase: String, Codable, Sendable, CaseIterable {
        case idle
        case updating
        case done
        case failed
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrUpdatePhase(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// herdr.update 失敗的原因:network(查不到或下載不到新版本)、verification(下載不完整或校驗不符)、permission(寫不進安裝位置)、package_manager(由套件管理工具安裝)、sessions_must_stop(新版接不上正在執行的 herdr,要結束它、重新啟動才能用;還沒有更新)、not_installed、timeout(超過期限)、other。失敗時原本的 herdr 還在。
    public enum HerdrUpdateFailure: String, Codable, Sendable, CaseIterable {
        case network
        case verification
        case permission
        case packageManager = "package_manager"
        case sessionsMustStop = "sessions_must_stop"
        case notInstalled = "not_installed"
        case timeout
        case other
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = HerdrUpdateFailure(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 查 herdr 的版本、有沒有新版與怎麼更新(welcome.features 有 herdr_update 才能用;唯讀,唯讀裝置也可用)。每次都向官方的版本清單查。
    public struct HerdrUpdateCheck: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 執行 herdr 自己的更新(寫入類,唯讀裝置被拒;welcome.features 有 herdr_update 才能用;不收任何參數)。只在 herdr.update.check 的 method 是 by_purrdr 時做得到,其他的回 failed。不會結束正在執行的 Agent 與終端機。同一時間只跑一個(和 herdr.setup 一起算),重複要求接到同一個進度;工作在背景繼續(app 斷線也一樣),之後用 herdr.update.status 查。失敗後幾秒內重複要求回同一個結果,不重跑。還沒執行就知道做不到的(沒有安裝、套件管理工具、寫不進去、正在安裝或更新)只在這次的回應裡說,herdr.update.status 不變。
    public struct HerdrUpdate: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// 查 herdr.update 的進度與結果(welcome.features 有 herdr_update 才能用;唯讀,唯讀裝置也可用)。主機服務重新啟動後是 idle,有沒有更新成功以 herdr.update.check 的 installed_version 判斷。
    public struct HerdrUpdateStatus: Codable, Sendable, Equatable {
        public var requestId: String

        public init(requestId: String) {
            self.requestId = requestId
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
        }
    }
}

extension HostServiceProtocol {
    /// herdr 的版本與怎麼更新。
    public struct HerdrUpdateCheckResult: Codable, Sendable, Equatable {
        public var requestId: String
        /// 執行檔的版本;讀不到時沒有。
        public var installedVersion: String?
        /// 正在執行的 herdr 的版本;沒有在執行或沒有回應時沒有。比 installed_version 舊時,重新啟動 herdr 才會全部換成新版。
        public var runningVersion: String?
        /// 最新的正式版;由 Homebrew 安裝時是 Homebrew 上的。取不到時沒有這欄,改帶 latest_error。
        public var latestVersion: String?
        /// 取不到最新版本的原因(給開發者看)。
        public var latestError: String?
        /// 最新的比執行檔新。不知道時沒有這欄(取不到最新版本、讀不到執行檔的版本,或裝的是 herdr 的 preview 版),不可當成已是最新。
        public var updateAvailable: Bool?
        public var method: HerdrUpdateMethod
        /// 使用者自己在主機的終端機更新的指令(可拷貝)。by_purrdr、not_installed 與 unknown 沒有。
        public var command: String?

        public init(requestId: String, installedVersion: String? = nil, runningVersion: String? = nil, latestVersion: String? = nil, latestError: String? = nil, updateAvailable: Bool? = nil, method: HerdrUpdateMethod, command: String? = nil) {
            self.requestId = requestId
            self.installedVersion = installedVersion
            self.runningVersion = runningVersion
            self.latestVersion = latestVersion
            self.latestError = latestError
            self.updateAvailable = updateAvailable
            self.method = method
            self.command = command
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case installedVersion = "installed_version"
            case runningVersion = "running_version"
            case latestVersion = "latest_version"
            case latestError = "latest_error"
            case updateAvailable = "update_available"
            case method
            case command
        }
    }
}

extension HostServiceProtocol {
    /// herdr.update 受理時的進度。
    public struct HerdrUpdateResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var phase: HerdrUpdatePhase
        /// 更新前執行檔的版本。
        public var fromVersion: String?
        /// phase 是 done 時執行檔的版本;和 from_version 相同是原本就是最新的。
        public var toVersion: String?
        /// phase 是 failed 時的原因。
        public var failure: HerdrUpdateFailure?
        /// phase 是 failed 時 herdr 的輸出(只留結尾、去掉控制字元、家目錄寫成 ~),給「詳細資訊」用,不保證格式;唯讀裝置不給。
        public var detail: String?
        /// phase 是 failed 時,使用者自己在主機的終端機更新的指令(可拷貝);沒有這種指令時沒有這欄,唯讀裝置不給。
        public var command: String?

        public init(requestId: String, phase: HerdrUpdatePhase, fromVersion: String? = nil, toVersion: String? = nil, failure: HerdrUpdateFailure? = nil, detail: String? = nil, command: String? = nil) {
            self.requestId = requestId
            self.phase = phase
            self.fromVersion = fromVersion
            self.toVersion = toVersion
            self.failure = failure
            self.detail = detail
            self.command = command
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case phase
            case fromVersion = "from_version"
            case toVersion = "to_version"
            case failure
            case detail
            case command
        }
    }
}

extension HostServiceProtocol {
    /// herdr.update 目前的進度。
    public struct HerdrUpdateStatusResult: Codable, Sendable, Equatable {
        public var requestId: String
        public var phase: HerdrUpdatePhase
        /// 更新前執行檔的版本。
        public var fromVersion: String?
        /// phase 是 done 時執行檔的版本;和 from_version 相同是原本就是最新的。
        public var toVersion: String?
        /// phase 是 failed 時的原因。
        public var failure: HerdrUpdateFailure?
        /// phase 是 failed 時 herdr 的輸出(只留結尾、去掉控制字元、家目錄寫成 ~),給「詳細資訊」用,不保證格式;唯讀裝置不給。
        public var detail: String?
        /// phase 是 failed 時,使用者自己在主機的終端機更新的指令(可拷貝);沒有這種指令時沒有這欄,唯讀裝置不給。
        public var command: String?

        public init(requestId: String, phase: HerdrUpdatePhase, fromVersion: String? = nil, toVersion: String? = nil, failure: HerdrUpdateFailure? = nil, detail: String? = nil, command: String? = nil) {
            self.requestId = requestId
            self.phase = phase
            self.fromVersion = fromVersion
            self.toVersion = toVersion
            self.failure = failure
            self.detail = detail
            self.command = command
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case phase
            case fromVersion = "from_version"
            case toVersion = "to_version"
            case failure
            case detail
            case command
        }
    }
}

extension HostServiceProtocol {
    /// 請求失敗(WSS 訊息，也是配對與撤銷 HTTPS 請求失敗時的本文)。訊息本身無法解析時沒有 request_id。
    public struct ErrorMessage: Codable, Sendable, Equatable {
        public var requestId: String?
        public var code: ErrorCode
        /// 給開發者看的說明，不顯示給使用者。
        public var message: String
        /// code 是 herdr_error 時，herdr 原本的錯誤碼。
        public var herdrCode: String?
        /// code 是 herdr_capability_missing 或 agent_integration_herdr_too_old 時,至少需要的 herdr 版本(正式版,例如 0.7.5)。省略是主機說不出來,或主機較舊。
        public var minimumHerdrVersion: String?
        /// code 是 herdr_unavailable 或 may_have_reached_herdr 是 false,且這條連線的 hello 帶 accepts_herdr_state 時,herdr 目前的狀態。
        public var herdrState: HerdrReadiness?
        /// 會改變主機的請求沒有完成時,它有沒有可能已經送到 herdr:false 是確定沒有(連不上 herdr,或送出前就停下來),什麼都沒做,可以再送,帶同一個 idempotency_key 也會重新執行;true 是可能已經做了,不可直接重送。省略是主機沒有說:舊版主機服務、herdr 以錯誤碼拒絕了這個改變(herdr_code),或與 herdr 無關的錯誤。
        public var mayHaveReachedHerdr: Bool?
        /// herdr_code 是 workspace_group_close_required 或 confirmation_required 時,同一個 repo 還開著而擋住關閉的 worktree:各自的 Workspace 與它的名稱,至少一個。省略是主機說不準有哪些,或主機較舊。
        public var openWorktrees: [Workspace]?
        /// code 之外更明確的原因。省略是沒有更明確的,或主機較舊而沒有說。
        public var reason: ErrorReason?
        /// code 是 files_too_large 時,檔案(files.text.write 是要寫的文字)實際幾 bytes。省略是主機較舊而沒有說。
        public var fileSize: Int?
        /// code 是 device_approval_closed 時,true 是這次的驗證碼不對而且錯滿 5 次,這筆因此作廢。省略是別的原因已經結束,或主機較舊而沒有說。
        public var codeAttemptsExceeded: Bool?
        /// code 是 protocol_version_unsupported 時，主機服務支援的協定版本。
        public var supportedProtocolVersions: [Int]?

        public init(requestId: String? = nil, code: ErrorCode, message: String, herdrCode: String? = nil, minimumHerdrVersion: String? = nil, herdrState: HerdrReadiness? = nil, mayHaveReachedHerdr: Bool? = nil, openWorktrees: [Workspace]? = nil, reason: ErrorReason? = nil, fileSize: Int? = nil, codeAttemptsExceeded: Bool? = nil, supportedProtocolVersions: [Int]? = nil) {
            self.requestId = requestId
            self.code = code
            self.message = message
            self.herdrCode = herdrCode
            self.minimumHerdrVersion = minimumHerdrVersion
            self.herdrState = herdrState
            self.mayHaveReachedHerdr = mayHaveReachedHerdr
            self.openWorktrees = openWorktrees
            self.reason = reason
            self.fileSize = fileSize
            self.codeAttemptsExceeded = codeAttemptsExceeded
            self.supportedProtocolVersions = supportedProtocolVersions
        }

        private enum CodingKeys: String, CodingKey {
            case requestId = "request_id"
            case code
            case message
            case herdrCode = "herdr_code"
            case minimumHerdrVersion = "minimum_herdr_version"
            case herdrState = "herdr_state"
            case mayHaveReachedHerdr = "may_have_reached_herdr"
            case openWorktrees = "open_worktrees"
            case reason
            case fileSize = "file_size"
            case codeAttemptsExceeded = "code_attempts_exceeded"
            case supportedProtocolVersions = "supported_protocol_versions"
        }
    }
}

extension HostServiceProtocol {
    /// 錯誤更明確的原因;code 照舊,不認得的值當作沒有。name_not_allowed(code 是 invalid_message):檔名在這台主機的系統上不能用,例如 Windows 的 CON、a?b、a:b、結尾的點或空白,或名稱太長,不是找不到檔案;files.rename、files.mkdir、files.text.write(新檔案)、files.move、files.copy、folder.replace.start 與 folder.upload.start 會回,什麼都沒做。git_not_installed(worktree.create,code 是 herdr_error、herdr_code 照舊):主機上找不到 git,安裝之後再試;git.status 與 git.diff 不需要 git,不會回。
    public enum ErrorReason: String, Codable, Sendable, CaseIterable {
        case nameNotAllowed = "name_not_allowed"
        case gitNotInstalled = "git_not_installed"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ErrorReason(rawValue: value) ?? .unrecognized
        }
    }
}

extension HostServiceProtocol {
    /// 錯誤種類。files_* 是主機檔案管理(files.*,#295、ADR-0031;welcome.features 有 file_management 才可用)的穩定錯誤碼，唯讀裝置的寫入類訊息仍回 read_only_device:files_out_of_scope:路徑(解析 .. 與 symlink／junction 後)不在任何允許的根目錄內，或要刪除／搬走根目錄本身;files_not_found:不存在，或在排除清單(對外刻意同碼，不洩漏排除項目存在);files_already_exists:rename、mkdir、move、copy、新增文字檔的目的地已有同名項目;files_version_mismatch:files.download 的 version 已不是檔案目前的版本(檔案在下載中途被改);files_too_large:超過 limits 的單檔或文字檔上限;files_not_utf8:files.text.read 的檔案不是合法 UTF-8;files_permission_denied:作業系統拒絕(沒有權限);files_not_file:要檔案但路徑是資料夾;files_not_directory:要資料夾但路徑不是;files_kind_mismatch:要取代的同名項目一個是檔案、一個是資料夾;files_protected:要被取代的資料夾裡有受保護的項目(這兩個只有帶 on_conflict 或 folder.replace.* 才會出現);files_disk_full:主機的磁碟滿了或帳號的配額用完，這一項沒有做;files_in_use:主機上有別的程式正在用，這一項沒有做(這兩個 folder.upload.* 也會回;較舊的主機服務回 internal_error);files_unsupported:保留碼，主機服務目前不會回(files.* 全部可用，沒有關閉 files 功能的情境;沒有 file_management 旗標的主機服務根本不認得 files.*)。批次項目(FilesItemResult)的 error_code 也用這些碼。WSS 收到 device_token_invalid／device_token_revoked 後，主機服務以 close code 4401 關閉連線;HTTPS 請求回 401。transcript_not_allowed:session 不是 herdr 目前回報的，或路徑不是這條連線定位過的(或其 session 資料夾 subagents/ 底下的 .jsonl),或 conversation 不是這條連線目前看得到的對話;agent_source_unavailable:這個 Agent 來源現在不能用(沒有啟動、要重新連接、版本不支援或沒有回應),什麼都沒做(#446、#447);agent_action_unsupported:這段對話的 capabilities 沒有這個動作,或這種訊息只適用 herdr 的 Pane(#447),什麼都沒做;agent_action_refused:Agent 來源拒絕了這個動作(#447),什麼都沒做,message 是原因;agent_request_changed:請求已換成新的版本(#447),這次的回答沒有生效,新的會以 agent_request.opened 送來;transcript_unsupported:這種 agent 的對話紀錄主機服務還讀不了;file_changed:file.read 時檔案已不是要求的版本;push_plugin_failed:herdr plugin list／install／uninstall 失敗(message 是 herdr 的輸出);push_not_paired:push.update_muted／push.test 時這支裝置在這台主機沒有推播配對(push.test 另含後台回 404／410);codex_not_found:usage.codex 找不到 codex 執行檔;codex_not_signed_in:Codex 沒以 ChatGPT 登入(或用 API key);codex_failed:codex app-server 回報失敗、沒有回應或回應看不懂(message 是原因);claude_not_found:claude_usage.install 時 Claude Code 的設定資料夾(~/.claude)不存在;claude_settings_not_json:Claude 的 settings.json 不是合法的 JSON 物件，沒有改動檔案(0.12.0 起);claude_cli_not_found:usage.claude 找不到 claude 執行檔;claude_not_signed_in:Claude Code 沒以 claude.ai 方案登入(API key、第三方供應商時方案用量不適用);claude_usage_failed:claude 的 get_usage 失敗、沒有回應或回應看不懂(message 是原因);antigravity_not_found:antigravity_usage.install 時 Antigravity 的設定資料夾(~/.gemini/antigravity-cli)不存在(0.56.0 起);antigravity_settings_not_json:Antigravity 的 settings.json 不是合法的 JSON 物件，沒有改動檔案(0.56.0 起);antigravity_unsupported:舊版保留的碼，0.56.0 起 Windows 也能安裝 Antigravity 的 status line 包裝，不會再回;host_write_failed:claude_usage.*／antigravity_usage.* 的檔案無法安全修改(安裝紀錄壞了、設定檔不是一般檔案或讀不到、讀取之後被改過;message 是原因);push_send_failed:push.test 連不上後台或後台回其他狀態碼(message 是後台的錯誤碼，例如 subscription_required、rate_limited、apns_failed;沒有錯誤碼時是 http <狀態碼> 或連線錯誤);device_unknown:devices.revoke 的 device_id 不是這台主機配對過的裝置;upload_too_large:上傳的總大小或分塊超過 x-maximum-file-size／x-maximum-file-chunk;host_service_not_installed:主機服務不是安裝好的那份，不能從 app 管理;update_in_progress:已有另一個更新在進行;update_failed:取不到最新版本、改不了設定或啟動不了更新程序(message 是原因);pane_changed:送出前比對 expected_session／expected_screen 不符，沒有送出;cwd_not_allowed:git.status／git.diff 的 cwd 不是 herdr 目前回報的 Agent 工作目錄;not_git_repository:cwd 不在 git repo 的工作目錄裡;queue_full:這個 pane 的 Send When Done 佇列已有 20 則;queue_item_unknown:queue.remove／queue.reorder 的 item_id 不在佇列裡;request_interrupted:帶 idempotency_key 的請求在主機服務重啟前沒做完，結果不明，app 先看畫面再決定要不要用新的識別碼重送(0.56.0 起);agent_argument_not_allowed:agent.start 的 args 有清單外的旗標或不合格的值(見 x-agent-start-arguments-description;message 只指出第幾個參數);bypass_permissions_disabled:主機關閉了 Claude 的略過權限(purrdr bypass-permissions deny),要求 bypassPermissions 時不啟動;transcript_too_large:transcript.window 沒給 max_bytes 時，往前讀到 16 MiB 仍湊不滿 lines 行(超大對話檔，#108;改給 max_bytes 取得上限內的部分，或減少 lines);agent_request_unknown:permission.answer 的 agent_request_id 不認得、已結束或是舊的(0.56.0 起);agent_request_terminal_only:題目只能在終端機回答(question.terminal_only 為 true)，裝置送 question.answer／permission.answer 時回它，請求仍在等(0.56.0 起);codex_launcher_exists:codex_launcher.install 時 ~/.local/bin/codex 已是使用者自己的檔案(Windows:profile 裡已有標記區塊但不是 Purrdr 寫的)，沒有覆蓋(0.56.0 起);codex_launcher_unsupported:這個平台還不能安裝 Codex 啟動器(0.56.0 起，保留給還不支援的平台;macOS、Linux、Windows 目前都支援，不會回這個碼);you_should_know_invalid_store:You Should Know 的 store 不是 JSON 物件，沒有改動檔案;you_should_know_conflict:you_should_know.add_known／remove_known 的 expected_version 不是目前的版本，或寫入前 store 被 plugin 改過，沒有寫入，app 重讀、重套再送一次即可(可重試);you_should_know_not_found:you_should_know.add_known／remove_known／knew_it 時找不到 store;you_should_know_note_changed:you_should_know.knew_it 時該 session 的註記已不是 app 畫面上那則(plugin 換了新的或已處理)，沒有寫入，app 重讀即可(不必重送);agent_integration_herdr_not_found:agent_integration.*(0.56.0 起，#169)時找不到 herdr 執行檔;agent_integration_herdr_too_old:herdr 沒有 integration 指令(版本太舊);agent_integration_agent_not_found:agent_integration.install 時該 Agent 的設定資料夾不存在;agent_integration_unsupported:這版 herdr 沒有這個 Agent 的整合;agent_integration_permission_denied:herdr 寫整合檔時權限不足;agent_integration_failed:其他 herdr integration 失敗(message 是輸出的安全摘要:去掉控制字元、家目錄換成 ~、最多 400 字元);shell_limit_reached:shell.open 時這支裝置已有 3 個登入 Shell(0.58.0 起，#208);shell_not_found:shell.attach／shell.close 的 shell_id 不存在、已結束或不是這支裝置開的(刻意不區分，不讓別的裝置探測)；device_pending_approval:這把裝置權杖還在等已核准的裝置核准(0.58.0 起，#205;只有帶 device_approval 配對的 app 會拿到待核准的權杖，WSS 以 4401 關閉，只能用 GET /v1/pair/status 查狀態);device_approval_closed:device_approval.answer 的 approval_id 不認得、已核准／拒絕／作廢(刻意不區分);device_approval_code_mismatch:device_approval.answer 核准時帶的 verification_code 與這筆待核准的不符，沒有核准，仍在等；其他 transcript_* 對應行為規格 §4.7 的缺席、不可讀、有歧義、已壓縮。hello.app_version 比 0.56.0 舊或沒給的連線只收 0.55.x 認得的碼:claude_cli_not_found 送 claude_not_found;agent_argument_not_allowed、bypass_permissions_disabled 送 invalid_message;claude_not_signed_in、claude_usage_failed、antigravity_*、codex_launcher_*、request_interrupted、agent_request_unknown、agent_source_unavailable、agent_action_*、agent_request_changed、you_should_know_*、agent_integration_*、codex_pane_title_*、files_* 送 internal_error(message 不變);agent_request_terminal_only 送 invalid_message(message 不變);shell_limit_reached、shell_not_found 送 invalid_message(message 不變);device_pending_approval 送 device_token_invalid;device_approval_closed、device_approval_code_mismatch 送 invalid_message(message 不變)。value_not_offered(#413):agent.start 的 model 或 effort 不在主機自己的 agent.launch_options 清單內,不啟動;launch_options_unsupported(#413):這個 Agent 取不到清單,或續接時帶的欄位實測不生效(agent.launch_options 的 resume),不啟動。
    public enum ErrorCode: String, Codable, Sendable, CaseIterable {
        case invalidMessage = "invalid_message"
        case handshakeRequired = "handshake_required"
        case protocolVersionUnsupported = "protocol_version_unsupported"
        case herdrUnavailable = "herdr_unavailable"
        case herdrCapabilityMissing = "herdr_capability_missing"
        case herdrError = "herdr_error"
        case deviceTokenInvalid = "device_token_invalid"
        case deviceTokenRevoked = "device_token_revoked"
        case readOnlyDevice = "read_only_device"
        case pairingCodeInvalid = "pairing_code_invalid"
        case pairingCodeExpired = "pairing_code_expired"
        case transcriptNotAllowed = "transcript_not_allowed"
        case transcriptUnsupported = "transcript_unsupported"
        case transcriptAbsent = "transcript_absent"
        case transcriptUnreadable = "transcript_unreadable"
        case transcriptAmbiguous = "transcript_ambiguous"
        case transcriptCompressed = "transcript_compressed"
        case transcriptTooLarge = "transcript_too_large"
        case fileChanged = "file_changed"
        case pushPluginFailed = "push_plugin_failed"
        case pushNotPaired = "push_not_paired"
        case pushSendFailed = "push_send_failed"
        case codexNotFound = "codex_not_found"
        case codexNotSignedIn = "codex_not_signed_in"
        case codexFailed = "codex_failed"
        case claudeNotFound = "claude_not_found"
        case claudeSettingsNotJson = "claude_settings_not_json"
        case hostWriteFailed = "host_write_failed"
        case claudeCliNotFound = "claude_cli_not_found"
        case claudeNotSignedIn = "claude_not_signed_in"
        case claudeUsageFailed = "claude_usage_failed"
        case antigravityNotFound = "antigravity_not_found"
        case antigravitySettingsNotJson = "antigravity_settings_not_json"
        case antigravityUnsupported = "antigravity_unsupported"
        case uploadTooLarge = "upload_too_large"
        case deviceUnknown = "device_unknown"
        case hostServiceNotInstalled = "host_service_not_installed"
        case updateInProgress = "update_in_progress"
        case updateFailed = "update_failed"
        case paneChanged = "pane_changed"
        case cwdNotAllowed = "cwd_not_allowed"
        case notGitRepository = "not_git_repository"
        case directoryNotFound = "directory_not_found"
        case directoryNotAllowed = "directory_not_allowed"
        case directoryUnreadable = "directory_unreadable"
        case filesOutOfScope = "files_out_of_scope"
        case filesNotFound = "files_not_found"
        case filesAlreadyExists = "files_already_exists"
        case filesVersionMismatch = "files_version_mismatch"
        case filesTooLarge = "files_too_large"
        case filesNotUtf8 = "files_not_utf8"
        case filesPermissionDenied = "files_permission_denied"
        case filesNotFile = "files_not_file"
        case filesNotDirectory = "files_not_directory"
        case filesKindMismatch = "files_kind_mismatch"
        case filesProtected = "files_protected"
        case filesDiskFull = "files_disk_full"
        case filesInUse = "files_in_use"
        case filesUnsupported = "files_unsupported"
        case queueFull = "queue_full"
        case queueItemUnknown = "queue_item_unknown"
        case agentArgumentNotAllowed = "agent_argument_not_allowed"
        case valueNotOffered = "value_not_offered"
        case launchOptionsUnsupported = "launch_options_unsupported"
        case bypassPermissionsDisabled = "bypass_permissions_disabled"
        case shellLimitReached = "shell_limit_reached"
        case shellNotFound = "shell_not_found"
        case devicePendingApproval = "device_pending_approval"
        case deviceApprovalClosed = "device_approval_closed"
        case deviceApprovalCodeMismatch = "device_approval_code_mismatch"
        case agentSourceUnavailable = "agent_source_unavailable"
        case agentActionUnsupported = "agent_action_unsupported"
        case agentActionRefused = "agent_action_refused"
        case agentRequestChanged = "agent_request_changed"
        case requestInterrupted = "request_interrupted"
        case agentRequestUnknown = "agent_request_unknown"
        case agentRequestTerminalOnly = "agent_request_terminal_only"
        case codexLauncherExists = "codex_launcher_exists"
        case codexLauncherUnsupported = "codex_launcher_unsupported"
        case youShouldKnowInvalidStore = "you_should_know_invalid_store"
        case youShouldKnowConflict = "you_should_know_conflict"
        case youShouldKnowNotFound = "you_should_know_not_found"
        case youShouldKnowNoteChanged = "you_should_know_note_changed"
        case agentIntegrationHerdrNotFound = "agent_integration_herdr_not_found"
        case agentIntegrationHerdrTooOld = "agent_integration_herdr_too_old"
        case agentIntegrationAgentNotFound = "agent_integration_agent_not_found"
        case agentIntegrationUnsupported = "agent_integration_unsupported"
        case agentIntegrationPermissionDenied = "agent_integration_permission_denied"
        case agentIntegrationFailed = "agent_integration_failed"
        case codexPaneTitleConfigNotFound = "codex_pane_title_config_not_found"
        case codexPaneTitleConfigUnsafe = "codex_pane_title_config_unsafe"
        case codexPaneTitlePermissionDenied = "codex_pane_title_permission_denied"
        case codexPaneTitleFailed = "codex_pane_title_failed"
        case internalError = "internal_error"
        /// 不認得的值(較新版本才有)。
        case unrecognized

        public init(from decoder: any Decoder) throws {
            let value = try decoder.singleValueContainer().decode(String.self)
            self = ErrorCode(rawValue: value) ?? .unrecognized
        }
    }
}
