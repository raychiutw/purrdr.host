//! Agent 整合的狀態、安裝、還原(raychiutw/purrdr.host#169;實測的檔案變動見 AGENTS.md「Agent 整合」)。
//!
//! 沒有裝 herdr 的 Agent 整合時 herdr 不會回報 `agent_session`,app 的聊天讀不到對話。這裡代使用者執行
//! `herdr integration status|install|uninstall <target>`(固定的子指令,`<target>` 只來自固定的清單,不是 app 給的字串):
//! - 狀態:解析 `herdr integration status` 的文字輸出(格式見 `fixtures/herdr-0.9.5/integration-cli/`);
//! - 安裝:先查現況並記進安裝紀錄(`~/.purrdr/agent-integration/journal.json`,裝之前的狀態),再執行 herdr,
//!   失敗時紀錄還原成原樣;成功後重新查狀態回覆,帶 `restart_required`;
//! - 還原:只執行安裝紀錄裡「裝之前不存在」的整合的 `herdr integration uninstall`;使用者自己裝的不動
//!   (herdr 的 uninstall 不分誰裝的都會移除，所以安裝紀錄是唯一的依據)。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::agent_kind::AgentKind;
use crate::agent_setup::{ItemFailure, SetupItem};
use crate::atomic_file::write_atomically;
use crate::connection::error;
use crate::files_api::error_message;
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::MINIMUM_HERDR_VERSION;
use crate::protocol::{
    AgentIntegration as IntegrationView, AgentIntegrationInstallResult, AgentIntegrationRestoreResult, AgentIntegrationRestoreSkipped, AgentIntegrationState,
    AgentIntegrationStatusResult, ClientMessage, ErrorCode, ErrorMessage, ServerMessage,
};

const FEATURE_DIRECTORY: &str = ".purrdr/agent-integration";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// 錯誤訊息裡 herdr 輸出摘要的字元上限。
const SUMMARY_LIMIT: usize = 400;
const NOT_INSTALLED: &str = "not_installed";

/// 同一個行程裡一次只動一次(兩支裝置同時按時不會交錯)。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug)]
pub(crate) enum Failure {
    InvalidRequest(&'static str),
    HerdrNotFound(String),
    HerdrTooOld(String),
    AgentNotFound(String),
    Unsupported(String),
    PermissionDenied(String),
    Failed(String),
    /// 安裝紀錄壞了或寫不進去。
    JournalFailed(String),
    Internal(String),
}

impl Failure {
    /// 啟用 Agent 用的分類:herdr 整合沒有「使用者設定擋住」的情況,全部是可再試的 `Failed`。
    pub(crate) fn item_failure(&self) -> ItemFailure {
        use SetupItem::AgentIntegration as ITEM;
        match self {
            Failure::InvalidRequest(message) => ItemFailure::failed(ITEM, "internal_error", *message),
            Failure::HerdrNotFound(message) => ItemFailure::failed(ITEM, "herdr_not_found", message.clone()),
            Failure::HerdrTooOld(message) => ItemFailure::failed(ITEM, "herdr_too_old", message.clone()).needing_herdr(MINIMUM_HERDR_VERSION),
            Failure::AgentNotFound(message) => ItemFailure::failed(ITEM, "agent_not_found", message.clone()),
            Failure::Unsupported(message) => ItemFailure::failed(ITEM, "unsupported", message.clone()),
            Failure::PermissionDenied(message) => ItemFailure::failed(ITEM, "permission_denied", message.clone()),
            Failure::Failed(message) => ItemFailure::failed(ITEM, "failed", message.clone()),
            Failure::JournalFailed(message) => ItemFailure::failed(ITEM, "journal_failed", message.clone()),
            Failure::Internal(message) => ItemFailure::failed(ITEM, "internal_error", message.clone()),
        }
    }
}

// MARK: - herdr 輸出

/// herdr 結束後的輸出。
struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

/// `herdr integration status` 的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusLine {
    /// herdr 的整合名稱(去掉「(experimental)」之類的標註)。
    target: String,
    state: AgentIntegrationState,
    version: Option<i64>,
    latest_version: Option<i64>,
    path: String,
}

/// 解析 `herdr integration status` 的輸出;看不懂的行略過。每行形如
/// `claude: current (v11) (<路徑>)`、`claude: outdated (v3 < v11) (<路徑>)`、`claude: outdated (legacy < v11) (<路徑>)`、
/// `omp: not installed (<路徑>)`,標籤可能帶標註(`letta (experimental): …`)。路徑可含括號(Windows 的 `Program Files (x86)`),
/// 所以先剝掉狀態與版本，剩下的最外層括號就是路徑。
fn parse_status(output: &str) -> Vec<StatusLine> {
    output.lines().filter_map(|line| parse_status_line(line.trim_end_matches('\r'))).collect()
}

fn parse_status_line(line: &str) -> Option<StatusLine> {
    let (label, rest) = line.split_once(": ")?;
    let target = label.split_whitespace().next()?.to_owned();
    let (state, mut remainder, has_version) = if let Some(rest) = rest.strip_prefix("not installed") {
        (AgentIntegrationState::NotInstalled, rest, false)
    } else if let Some(rest) = rest.strip_prefix("current") {
        (AgentIntegrationState::Current, rest, true)
    } else {
        (AgentIntegrationState::Outdated, rest.strip_prefix("outdated")?, true)
    };
    let (mut version, mut latest_version) = (None, None);
    if has_version {
        let group = remainder.strip_prefix(" (")?;
        let (inside, after) = group.split_once(')')?;
        remainder = after;
        let number = |text: &str| text.trim().strip_prefix('v')?.parse::<i64>().ok();
        match inside.split_once(" < ") {
            Some((installed, latest)) => {
                version = number(installed);
                latest_version = number(latest);
            }
            None => {
                version = number(inside);
                latest_version = version;
            }
        }
    }
    let path = remainder.strip_prefix(" (")?.strip_suffix(')')?.to_owned();
    Some(StatusLine {
        target,
        state,
        version,
        latest_version,
        path,
    })
}

/// 路徑在家目錄底下就換成相對家目錄、以 `/` 分隔的路徑(Windows 的 `\` 也換掉，磁碟機代號與大小寫不分);否則原樣。
pub(crate) fn home_relative(path: &str, home: &Path) -> String {
    let normalize = |text: &str| text.replace('\\', "/");
    let home = normalize(&home.to_string_lossy());
    let home = home.trim_end_matches('/');
    let path = normalize(path);
    let prefix_length = home.len() + 1;
    if !home.is_empty()
        && path.len() > prefix_length
        && path.is_char_boundary(prefix_length)
        && path[..prefix_length - 1].eq_ignore_ascii_case(home)
        && path.as_bytes()[prefix_length - 1] == b'/'
    {
        path[prefix_length..].to_owned()
    } else {
        path
    }
}

/// 家目錄換成 `~`。
pub(crate) fn hide_home(text: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let home = home.trim_end_matches(['/', '\\']);
    if home.is_empty() {
        return text.to_owned();
    }
    text.replace(home, "~").replace(&home.replace('\\', "/"), "~")
}

/// 給 app 看的 herdr 輸出摘要:去掉控制字元、家目錄換成 `~`、各行以 ` / ` 連起來、最多 400 字元。
pub(crate) fn summarize(text: &str, home: Option<&Path>) -> String {
    let text = home.map_or_else(|| text.to_owned(), |home| hide_home(text, home));
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.chars().filter(|character| !character.is_control()).collect::<String>().trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    let joined = lines.join(" / ");
    if joined.chars().count() > SUMMARY_LIMIT {
        format!("{}…", joined.chars().take(SUMMARY_LIMIT).collect::<String>())
    } else {
        joined
    }
}

/// herdr 非 0 結束時依輸出分類(依實測的輸出文字,見 fixtures)。
fn classify(output: &Output, home: Option<&Path>) -> Failure {
    let text = if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr };
    let summary = summarize(text, home);
    let lowercase = format!("{} {}", output.stderr, output.stdout).to_lowercase();
    let mentions = |needles: &[&str]| needles.iter().any(|needle| lowercase.contains(needle));
    if mentions(&["unknown command", "unrecognized command", "unrecognized subcommand"]) {
        Failure::HerdrTooOld(summary)
    } else if mentions(&["unknown integration target"]) {
        Failure::Unsupported(summary)
    } else if mentions(&["directory not found"]) {
        Failure::AgentNotFound(summary)
    } else if mentions(&["permission denied", "access is denied", "operation not permitted", "read-only file system"]) {
        Failure::PermissionDenied(summary)
    } else {
        Failure::Failed(summary)
    }
}

// MARK: - 安裝紀錄

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    agent: String,
    /// 裝之前的狀態:`not_installed`、`current`、`outdated`(不是 `not_installed` 就是使用者自己裝的)。
    before_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_version: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<Entry>,
}

impl Journal {
    fn entry(&self, agent: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.agent == agent)
    }

    fn installed_by_purrdr(&self, agent: &str) -> bool {
        self.entry(agent).is_some_and(|entry| entry.before_state == NOT_INSTALLED)
    }

    fn remove(&mut self, agent: &str) {
        self.entries.retain(|entry| entry.agent != agent);
    }

    fn set(&mut self, entry: Entry) {
        self.remove(&entry.agent);
        self.entries.push(entry);
    }
}

fn state_name(state: AgentIntegrationState) -> &'static str {
    match state {
        AgentIntegrationState::Current => "current",
        AgentIntegrationState::Outdated => "outdated",
        _ => NOT_INSTALLED,
    }
}

// MARK: - 主程式

pub(crate) struct AgentIntegration {
    herdr: HerdrCli,
    home: Option<PathBuf>,
}

impl AgentIntegration {
    pub fn new(herdr: HerdrCli, home: Option<PathBuf>) -> Self {
        AgentIntegration { herdr, home }
    }

    fn home(&self) -> Result<&Path, Failure> {
        self.home
            .as_deref()
            .ok_or_else(|| Failure::Internal("the home directory is unknown".to_owned()))
    }

    fn journal_path(&self) -> Result<PathBuf, Failure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY).join("journal.json"))
    }

    /// 讀安裝紀錄;壞了回 `JournalFailed`(寫入類操作不在不明的紀錄上動手)。
    fn read_journal(&self) -> Result<Journal, Failure> {
        let path = self.journal_path()?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Journal>(&bytes).map_err(|_| Failure::JournalFailed("the install journal is unreadable".to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Journal::default()),
            Err(error) => Err(Failure::JournalFailed(format!("the install journal cannot be read: {error}"))),
        }
    }

    /// 寫安裝紀錄;沒有項目時刪掉紀錄檔(與這次才建的資料夾)。
    fn write_journal(&self, journal: &Journal) -> Result<(), Failure> {
        let path = self.journal_path()?;
        if journal.entries.is_empty() {
            let _ = std::fs::remove_file(&path);
            if let Some(directory) = path.parent() {
                let _ = std::fs::remove_dir(directory);
            }
            return Ok(());
        }
        let journal = Journal { version: 1, ..journal.clone() };
        let contents = serde_json::to_vec(&journal).map_err(|error| Failure::Internal(error.to_string()))?;
        write_atomically(&path, &contents).map_err(|error| Failure::JournalFailed(format!("cannot write the install journal: {error}")))
    }

    /// 執行 `herdr integration …`(不帶 `--session`:整合是檔案層級的，與 herdr 伺服器無關)。
    async fn run(&self, subcommand: &[&str]) -> Result<Output, Failure> {
        let mut command = Command::new(self.herdr.program());
        command
            .args(self.herdr.program_arguments())
            .arg("integration")
            .args(subcommand)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let child = command.spawn().map_err(|error| {
            let summary = summarize(&format!("cannot run herdr: {error}"), self.home.as_deref());
            if error.kind() == std::io::ErrorKind::NotFound {
                Failure::HerdrNotFound(summary)
            } else {
                Failure::Failed(summary)
            }
        })?;
        let output = tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| Failure::Failed(format!("herdr integration {} timed out", subcommand.join(" "))))?
            .map_err(|error| Failure::Failed(summarize(&error.to_string(), self.home.as_deref())))?;
        Ok(Output {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// 執行並要求成功;失敗依輸出分類。
    async fn run_checked(&self, subcommand: &[&str]) -> Result<Output, Failure> {
        let output = self.run(subcommand).await?;
        if output.success {
            Ok(output)
        } else {
            Err(classify(&output, self.home.as_deref()))
        }
    }

    /// 查現況:herdr 列出的每個整合，再補上六種 Agent 裡 herdr 沒列的(unsupported)。
    async fn query(&self, journal: &Journal) -> Result<Vec<IntegrationView>, Failure> {
        let output = self.run_checked(&["status"]).await?;
        let lines = parse_status(&output.stdout);
        if lines.is_empty() {
            return Err(Failure::Failed(
                "herdr integration status gave no integrations that Purrdr understands".to_owned(),
            ));
        }
        let home = self.home()?;
        let mut views: Vec<IntegrationView> = lines
            .iter()
            .map(|line| {
                let agent = AgentKind::ALL
                    .iter()
                    .find(|kind| kind.integration_target() == line.target)
                    .map_or_else(|| line.target.clone(), |kind| kind.herdr_name().to_owned());
                let installed = matches!(line.state, AgentIntegrationState::Current | AgentIntegrationState::Outdated);
                IntegrationView {
                    installed_by_purrdr: installed && journal.installed_by_purrdr(&agent),
                    agent,
                    state: line.state,
                    version: line.version,
                    latest_version: line.latest_version,
                    path: Some(home_relative(&line.path, home)),
                }
            })
            .collect();
        for kind in AgentKind::ALL {
            if !views.iter().any(|view| view.agent == kind.herdr_name()) {
                views.push(IntegrationView {
                    agent: kind.herdr_name().to_owned(),
                    state: AgentIntegrationState::Unsupported,
                    version: None,
                    latest_version: None,
                    path: None,
                    installed_by_purrdr: false,
                });
            }
        }
        Ok(views)
    }

    pub(crate) async fn status(&self) -> Result<Vec<IntegrationView>, Failure> {
        // 唯讀:紀錄壞了不擋查詢，當作沒有紀錄。
        let journal = self.read_journal().unwrap_or_default();
        self.query(&journal).await
    }

    fn agent_kind(agent: &str) -> Result<AgentKind, Failure> {
        AgentKind::ALL
            .into_iter()
            .find(|kind| kind.herdr_name() == agent)
            .ok_or(Failure::InvalidRequest("agent must be one of claude, codex, grok, agy, pi, omp"))
    }

    pub(crate) async fn install(&self, agent: &str) -> Result<IntegrationView, Failure> {
        let kind = Self::agent_kind(agent)?;
        self.home()?;
        let _serial = SERIAL.lock().await;
        let original = self.read_journal()?;
        let before = find(self.query(&original).await?, agent)?;
        if before.state == AgentIntegrationState::Unsupported {
            return Err(Failure::Unsupported(format!("this herdr has no integration for {agent}")));
        }
        // 紀錄「裝之前」的狀態:已有紀錄且整合還在時沿用(保住 Purrdr 第一次裝之前的樣子);
        // 整合現在不在就以現在為準(紀錄已過時，例如使用者自己移除後 Purrdr 再裝)。
        let mut journal = original.clone();
        if before.state == AgentIntegrationState::NotInstalled || journal.entry(agent).is_none() {
            journal.set(Entry {
                agent: agent.to_owned(),
                before_state: state_name(before.state).to_owned(),
                before_version: before.version,
            });
        }
        if journal != original {
            self.write_journal(&journal)?;
        }
        if let Err(failure) = self.run_checked(&["install", kind.integration_target()]).await {
            if journal != original {
                let _ = self.write_journal(&original);
            }
            return Err(failure);
        }
        find(self.query(&journal).await?, agent)
    }

    /// 安裝紀錄裡有沒有這種 Agent;讀不到紀錄當作有。
    pub(crate) fn has_record(&self, agent: &str) -> bool {
        self.read_journal().map_or(true, |journal| journal.entry(agent).is_some())
    }

    pub(crate) async fn restore(&self, agent: &str) -> Result<(bool, Option<AgentIntegrationRestoreSkipped>, IntegrationView), Failure> {
        let kind = Self::agent_kind(agent)?;
        self.home()?;
        let _serial = SERIAL.lock().await;
        let mut journal = self.read_journal()?;
        let current = find(self.query(&journal).await?, agent)?;
        let Some(entry) = journal.entry(agent).cloned() else {
            return Ok((false, Some(AgentIntegrationRestoreSkipped::NotInstalledByPurrdr), current));
        };
        let skipped = if entry.before_state != NOT_INSTALLED {
            Some(AgentIntegrationRestoreSkipped::UserInstalled)
        } else if matches!(current.state, AgentIntegrationState::NotInstalled | AgentIntegrationState::Unsupported) {
            Some(AgentIntegrationRestoreSkipped::AlreadyRemoved)
        } else {
            None
        };
        if let Some(reason) = skipped {
            journal.remove(agent);
            self.write_journal(&journal)?;
            let current = IntegrationView {
                installed_by_purrdr: false,
                ..current
            };
            return Ok((false, Some(reason), current));
        }
        self.run_checked(&["uninstall", kind.integration_target()]).await?;
        journal.remove(agent);
        self.write_journal(&journal)?;
        let after = find(self.query(&journal).await?, agent)?;
        Ok((true, None, after))
    }

    /// 還原安裝紀錄裡的每一種,一種失敗不影響其他的;沒有紀錄就不執行 herdr。回每一個失敗。
    pub(crate) async fn restore_recorded(&self) -> Vec<Failure> {
        let agents: Vec<String> = match self.read_journal() {
            Ok(journal) => journal.entries.into_iter().map(|entry| entry.agent).collect(),
            Err(failure) => return vec![failure],
        };
        let mut failures = Vec::new();
        for agent in agents {
            if let Err(failure) = self.restore(&agent).await {
                failures.push(failure);
            }
        }
        failures
    }

    pub async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::AgentIntegrationStatus(request) => match self.status().await {
                Ok(integrations) => ServerMessage::AgentIntegrationStatusResult(AgentIntegrationStatusResult {
                    request_id: request.request_id,
                    integrations,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AgentIntegrationInstall(request) => match self.install(&request.agent).await {
                Ok(integration) => ServerMessage::AgentIntegrationInstallResult(AgentIntegrationInstallResult {
                    request_id: request.request_id,
                    integration,
                    restart_required: true,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::AgentIntegrationRestore(request) => match self.restore(&request.agent).await {
                Ok((restored, reason, integration)) => ServerMessage::AgentIntegrationRestoreResult(AgentIntegrationRestoreResult {
                    request_id: request.request_id,
                    restored,
                    reason,
                    integration,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not an agent integration request"),
        }
    }
}

fn find(views: Vec<IntegrationView>, agent: &str) -> Result<IntegrationView, Failure> {
    views
        .into_iter()
        .find(|view| view.agent == agent)
        .ok_or_else(|| Failure::Internal(format!("{agent} is missing from the integration status")))
}

fn failure_reply(request_id: String, failure: Failure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        Failure::InvalidRequest(message) => error(request_id, ErrorCode::InvalidMessage, message),
        Failure::HerdrNotFound(message) => error(request_id, ErrorCode::AgentIntegrationHerdrNotFound, &message),
        Failure::HerdrTooOld(message) => ServerMessage::ErrorMessage(ErrorMessage {
            minimum_herdr_version: Some(MINIMUM_HERDR_VERSION.to_owned()),
            ..error_message(request_id, ErrorCode::AgentIntegrationHerdrTooOld, &message)
        }),
        Failure::AgentNotFound(message) => error(request_id, ErrorCode::AgentIntegrationAgentNotFound, &message),
        Failure::Unsupported(message) => error(request_id, ErrorCode::AgentIntegrationUnsupported, &message),
        Failure::PermissionDenied(message) => error(request_id, ErrorCode::AgentIntegrationPermissionDenied, &message),
        Failure::Failed(message) => error(request_id, ErrorCode::AgentIntegrationFailed, &message),
        Failure::JournalFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        Failure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/herdr-0.9.5/integration-cli")
            .join(format!("{name}.json"));
        let recorded: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        recorded["stdout"].as_str().unwrap().to_owned()
    }

    #[test]
    fn item_failures_are_classified_in_one_place() {
        use crate::agent_setup::FailureKind::Failed;
        use crate::agent_setup::tests_support::assert_classified;
        assert_classified(
            SetupItem::AgentIntegration,
            vec![
                (Failure::InvalidRequest("x"), Failed, "agent_integration_internal_error"),
                (Failure::HerdrNotFound("x".into()), Failed, "agent_integration_herdr_not_found"),
                (Failure::HerdrTooOld("x".into()), Failed, "agent_integration_herdr_too_old"),
                (Failure::AgentNotFound("x".into()), Failed, "agent_integration_agent_not_found"),
                (Failure::Unsupported("x".into()), Failed, "agent_integration_unsupported"),
                (Failure::PermissionDenied("x".into()), Failed, "agent_integration_permission_denied"),
                (Failure::Failed("x".into()), Failed, "agent_integration_failed"),
                (Failure::JournalFailed("x".into()), Failed, "agent_integration_journal_failed"),
                (Failure::Internal("x".into()), Failed, "agent_integration_internal_error"),
            ],
            Failure::item_failure,
        );
        let needed = |failure: Failure| failure.item_failure().into_report(str::to_owned).minimum_herdr_version;
        assert_eq!(needed(Failure::HerdrTooOld("x".into())).as_deref(), Some("0.7.2"));
        assert_eq!(needed(Failure::HerdrNotFound("x".into())), None);
    }

    #[test]
    fn parses_the_recorded_status_of_a_real_herdr() {
        let lines = parse_status(&fixture("status.mixed"));

        assert_eq!(lines.len(), 18);
        let claude = lines.iter().find(|line| line.target == "claude").unwrap();
        assert_eq!(
            (claude.state, claude.version, claude.latest_version, claude.path.as_str()),
            (AgentIntegrationState::Outdated, Some(3), Some(11), "{HOME}/.claude/hooks/herdr-agent-state.sh")
        );
        let codex = lines.iter().find(|line| line.target == "codex").unwrap();
        assert_eq!(
            (codex.state, codex.version, codex.latest_version),
            (AgentIntegrationState::Current, Some(10), Some(10))
        );
        let letta = lines.iter().find(|line| line.target == "letta").unwrap();
        assert_eq!((letta.state, letta.version), (AgentIntegrationState::NotInstalled, None));
    }

    #[test]
    fn legacy_files_without_a_version_marker_are_outdated_with_only_the_latest_version() {
        let lines = parse_status("grok: outdated (legacy < v3) (/home/ray/.grok/hooks/herdr-agent-state.sh)\n");

        assert_eq!(
            (lines[0].state, lines[0].version, lines[0].latest_version),
            (AgentIntegrationState::Outdated, None, Some(3))
        );
    }

    #[test]
    fn windows_output_with_crlf_and_parentheses_in_the_path_parses_and_becomes_home_relative() {
        let output = "claude: current (v11) (C:\\Users\\ray\\.claude\\hooks\\herdr-agent-state.sh)\r\ncodex: not installed (D:\\Program Files (x86)\\x\\.codex\\herdr-agent-state.sh)\r\n";

        let lines = parse_status(output);

        assert_eq!(lines.len(), 2);
        assert_eq!(home_relative(&lines[0].path, Path::new("C:\\Users\\ray")), ".claude/hooks/herdr-agent-state.sh");
        // 磁碟機代號大小寫不同也算在家目錄底下。
        assert_eq!(
            home_relative(&lines[0].path, Path::new("c:\\users\\RAY\\")),
            ".claude/hooks/herdr-agent-state.sh"
        );
        assert_eq!(lines[1].path, "D:\\Program Files (x86)\\x\\.codex\\herdr-agent-state.sh");
        assert_eq!(
            home_relative(&lines[1].path, Path::new("C:\\Users\\ray")),
            "D:/Program Files (x86)/x/.codex/herdr-agent-state.sh"
        );
    }

    #[test]
    fn a_path_outside_the_home_or_sharing_only_a_prefix_stays_whole() {
        assert_eq!(home_relative("/Users/raymond/.claude/x", Path::new("/Users/ray")), "/Users/raymond/.claude/x");
        assert_eq!(home_relative("/Users/ray", Path::new("/Users/ray")), "/Users/ray");
        assert_eq!(home_relative("/opt/herdr/x", Path::new("/Users/ray")), "/opt/herdr/x");
    }

    #[test]
    fn lines_it_does_not_understand_are_skipped() {
        assert!(parse_status("hello\nclaude: weird (v1) (/x)\nclaude: current v11 /x\n").is_empty());
    }

    #[test]
    fn summary_hides_the_home_strips_control_characters_and_is_bounded() {
        let home = Path::new("/Users/ray");

        assert_eq!(
            summarize(
                "failed to parse /Users/ray/.claude/settings.json: \u{1b}[31mbad\u{7}\n\nsecond line\n",
                Some(home)
            ),
            "failed to parse ~/.claude/settings.json: [31mbad / second line"
        );
        let long = "x".repeat(1000);
        assert_eq!(summarize(&long, Some(home)).chars().count(), SUMMARY_LIMIT + 1);
    }

    fn output(stderr: &str) -> Output {
        Output {
            success: false,
            stdout: String::new(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn windows_style_permission_errors_are_permission_denied() {
        assert!(matches!(
            classify(&output("Access is denied. (os error 5)"), None),
            Failure::PermissionDenied(_)
        ));
        assert!(matches!(
            classify(&output("Read-only file system (os error 30)"), None),
            Failure::PermissionDenied(_)
        ));
        assert!(matches!(classify(&output("something else broke"), None), Failure::Failed(_)));
    }
}
