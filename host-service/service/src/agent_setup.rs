//! 啟用 Agent(raychiutw/purrdr.host#378、ADR-0033):app 只說「這支裝置啟用／停用某種 Agent」,
//! 由主機依 [`crate::agent_activation`] 的登記決定要不要動主機上的設定。
//!
//! - `AgentSetupExecutor` 是實際安裝與還原各項設定的縫:正式的 [`SystemAgentSetup`] 呼叫既有模組
//!   (`agent_integration`、`claude_hooks`);測試換成記錄呼叫的替身。
//! - `AgentSetup` 持有登記與執行器,所有操作在同一把鎖底下(兩支裝置同時操作不會交錯、不會裝兩次),
//!   每次操作先與裝置清單對帳(被撤銷的裝置視同停用)。

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use crate::agent_activation::{Action, ActivationStore, Activations, Decision, Event};
use crate::agent_integration::{AgentIntegration, summarize};
use crate::agent_kind::AgentKind;
use crate::antigravity_hooks::AntigravityHooks;
use crate::antigravity_usage::AntigravityUsage;
use crate::claude_hooks::ClaudeHooks;
use crate::codex_title_setting::CodexTitleSetting;
use crate::connection::error;
use crate::device_store::{Approval, Device, DeviceStore};
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::http::blocking;
use crate::protocol::{
    AgentActivation, AgentActivationDisableResult, AgentActivationEnableResult, AgentActivationItem, AgentActivationItemState, AgentActivationRegisterResult,
    AgentActivationStatusResult, AgentIntegrationState, ClientMessage, CodexPaneTitleState, ErrorCode, ServerMessage,
};
use crate::transcript::TranscriptEnvironment;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 啟用一種 Agent 時主機要裝的一項設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetupItem {
    /// herdr 的 Agent 整合。
    AgentIntegration,
    /// Claude Code hook。
    ClaudeHook,
    /// Codex 標題帶 thread ID(ADR-0028;啟用 Codex 一併開啟、不另詢問)。
    CodexPaneTitle,
    /// Antigravity 手機核准 hook。
    AntigravityApproval,
    /// Antigravity 用量讀取(status line 包裝)。
    AntigravityUsage,
}

impl SetupItem {
    /// 只有 herdr 用得到:沒裝 herdr 時不適用,不寫。
    fn needs_herdr(self) -> bool {
        match self {
            SetupItem::AgentIntegration | SetupItem::ClaudeHook | SetupItem::CodexPaneTitle | SetupItem::AntigravityApproval => true,
            SetupItem::AntigravityUsage => false,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SetupItem::AgentIntegration => "agent_integration",
            SetupItem::ClaudeHook => "claude_hook",
            SetupItem::CodexPaneTitle => "codex_pane_title",
            SetupItem::AntigravityApproval => "antigravity_approval",
            SetupItem::AntigravityUsage => "antigravity_usage",
        }
    }

    /// 這一項所有原因碼的前綴(ADR-0033:看得出是哪一項)。`ClaudeHook` 沿用 `claude_`,
    /// 與 `claude_hooks.*` 的錯誤碼(`claude_not_found` 等)同一組。前綴只由 [`ItemFailure`] 的建構組出。
    pub const fn reason_prefix(self) -> &'static str {
        match self {
            SetupItem::AgentIntegration => "agent_integration_",
            SetupItem::ClaudeHook => "claude_",
            SetupItem::CodexPaneTitle => "codex_pane_title_",
            SetupItem::AntigravityApproval => "antigravity_approval_",
            SetupItem::AntigravityUsage => "antigravity_usage_",
        }
    }
}

/// 每種 Agent 啟用時要裝的項目(順序即安裝順序,還原倒著做)。其他 herdr 支援整合的種類只裝 Agent 整合。
pub fn items_for(agent: AgentKind) -> &'static [SetupItem] {
    match agent {
        AgentKind::Claude => &[SetupItem::AgentIntegration, SetupItem::ClaudeHook],
        AgentKind::Codex => &[SetupItem::AgentIntegration, SetupItem::CodexPaneTitle],
        AgentKind::Antigravity => &[SetupItem::AgentIntegration, SetupItem::AntigravityApproval, SetupItem::AntigravityUsage],
        AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => &[SetupItem::AgentIntegration],
    }
}

/// 單項安裝失敗的分類。
/// - `Locked`:使用者自己的設定擋住(設定檔讀不懂、無法安全修改、唯讀或被停用),Purrdr 不寫、重試也沒用,要使用者自己處理;
/// - `Failed`:其他失敗(找不到、權限或寫入錯誤、內部錯誤),可再試一次。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureKind {
    Locked,
    Failed,
}

/// 單項安裝失敗(**分類只在各模組的 `item_failure()` 一處決定**,呼叫端不比對原因碼)。
/// 建構時帶著是哪一項與原因碼的**後綴**,完整原因碼固定是 [`SetupItem::reason_prefix`] 加後綴:
/// 前綴只在這裡組出,各模組的 `item_failure()` 是 exhaustive match,新增失敗變體時編譯期就必須給後綴與分類。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemFailure {
    item: SetupItem,
    kind: FailureKind,
    reason: String,
    message: String,
    minimum_herdr_version: Option<&'static str>,
}

impl ItemFailure {
    pub(crate) fn locked(item: SetupItem, suffix: &'static str, message: impl Into<String>) -> Self {
        Self::new(item, FailureKind::Locked, suffix, message.into())
    }

    pub(crate) fn failed(item: SetupItem, suffix: &'static str, message: impl Into<String>) -> Self {
        Self::new(item, FailureKind::Failed, suffix, message.into())
    }

    fn new(item: SetupItem, kind: FailureKind, suffix: &'static str, message: String) -> Self {
        ItemFailure {
            item,
            kind,
            reason: format!("{}{suffix}", item.reason_prefix()),
            message,
            minimum_herdr_version: None,
        }
    }

    pub(crate) fn needing_herdr(self, version: &'static str) -> Self {
        ItemFailure {
            minimum_herdr_version: Some(version),
            ..self
        }
    }

    pub(crate) fn kind_and_reason(&self) -> (FailureKind, &str) {
        (self.kind, &self.reason)
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn into_report(self, summary: impl Fn(&str) -> String) -> ItemReport {
        let (kind, reason) = self.kind_and_reason();
        let state = match kind {
            FailureKind::Locked => AgentActivationItemState::Locked,
            FailureKind::Failed => AgentActivationItemState::Failed,
        };
        ItemReport {
            item: self.item,
            state,
            reason: Some(reason.to_owned()),
            message: Some(summary(&self.message)),
            minimum_herdr_version: self.minimum_herdr_version.map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    const ALL_ITEMS: [SetupItem; 5] = [
        SetupItem::AgentIntegration,
        SetupItem::ClaudeHook,
        SetupItem::CodexPaneTitle,
        SetupItem::AntigravityApproval,
        SetupItem::AntigravityUsage,
    ];

    #[test]
    fn every_item_has_its_own_reason_prefix_that_no_other_item_shares() {
        for item in ALL_ITEMS {
            for other in ALL_ITEMS.into_iter().filter(|other| *other != item) {
                assert!(!other.reason_prefix().starts_with(item.reason_prefix()), "{item:?} 與 {other:?} 的前綴重疊");
            }
        }
    }

    #[test]
    fn every_agent_install_list_item_is_covered_by_the_prefix_table() {
        for agent in AgentKind::ALL {
            for item in items_for(agent) {
                assert!(ALL_ITEMS.contains(item), "{item:?} 沒有登記前綴");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    /// 各模組的分類表格測試共用:每一列是 (失敗, 預期分類, 預期原因碼),`classify` 是該模組的 `item_failure()`;
    /// 同時核對失敗帶的項目就是這一項、原因碼以該項的前綴開頭。
    pub(crate) fn assert_classified<F: std::fmt::Debug>(item: SetupItem, table: Vec<(F, FailureKind, &'static str)>, classify: impl Fn(&F) -> ItemFailure) {
        for (failure, kind, reason) in table {
            let actual = classify(&failure);
            assert_eq!(actual.kind_and_reason(), (kind, reason), "{failure:?}");
            assert_eq!(actual.item, item, "{failure:?}");
            assert!(reason.starts_with(item.reason_prefix()), "{reason} must start with {}", item.reason_prefix());
        }
    }
}

/// 一項設定現在(或這次安裝後)的狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReport {
    pub item: SetupItem,
    pub state: AgentActivationItemState,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub minimum_herdr_version: Option<String>,
}

impl ItemReport {
    pub fn new(item: SetupItem, state: AgentActivationItemState) -> Self {
        ItemReport {
            item,
            state,
            reason: None,
            message: None,
            minimum_herdr_version: None,
        }
    }

    pub fn failed(item: SetupItem, code: &str, message: String) -> Self {
        ItemReport {
            item,
            state: AgentActivationItemState::Failed,
            reason: Some(code.to_owned()),
            message: Some(message),
            minimum_herdr_version: None,
        }
    }

    fn view(&self) -> AgentActivationItem {
        AgentActivationItem {
            item: self.item.name().to_owned(),
            state: self.state,
            reason: self.reason.clone(),
            message: self.message.clone(),
            minimum_herdr_version: self.minimum_herdr_version.clone(),
        }
    }
}

/// 實際安裝與還原各項設定。
pub trait AgentSetupExecutor: Send + Sync + std::fmt::Debug {
    /// 每種 Agent 各項設定的現況(依 [`items_for`] 的順序)。
    fn states(&self, agents: &[AgentKind]) -> BoxFuture<'_, Vec<(AgentKind, Vec<ItemReport>)>>;
    /// 把這種 Agent 的設定裝好:已裝好的項目略過(視為完成、不重寫),單項失敗不影響其他項;回每一項這次之後的狀態。
    fn install(&self, agent: AgentKind) -> BoxFuture<'_, Vec<ItemReport>>;
    /// 還原 Purrdr 加的設定(沿用各項既有的還原紀錄);任何一項失敗回錯誤訊息(其餘仍照做)。
    fn restore(&self, agent: AgentKind) -> BoxFuture<'_, Result<(), String>>;
}

// MARK: - 正式的執行器

/// 以既有的安裝模組實作。
#[derive(Debug)]
pub struct SystemAgentSetup {
    herdr_cli: HerdrCli,
    herdr: Option<HerdrClient>,
    environment: TranscriptEnvironment,
}

impl SystemAgentSetup {
    pub fn new(herdr_cli: HerdrCli, environment: TranscriptEnvironment) -> Self {
        SystemAgentSetup {
            herdr_cli,
            herdr: None,
            environment,
        }
    }

    pub fn with_herdr(mut self, herdr: HerdrClient) -> Self {
        self.herdr = Some(herdr);
        self
    }

    async fn herdr_is_absent(&self) -> bool {
        crate::herdr_setup::is_absent(self.herdr.as_ref(), &self.herdr_cli).await
    }

    fn integration(&self) -> AgentIntegration {
        AgentIntegration::new(self.herdr_cli.clone(), self.environment.home.clone())
    }

    fn hooks(&self) -> ClaudeHooks {
        ClaudeHooks::new(&self.environment)
    }

    fn summary(&self, text: &str) -> String {
        summarize(text, self.environment.home.as_deref())
    }

    /// 整合那項的狀態:herdr 的整合清單裡這種 Agent 的那一行(讀不到清單帶原因)。
    fn integration_item(&self, agent: AgentKind, views: &Result<Vec<crate::protocol::AgentIntegration>, ItemFailure>) -> ItemReport {
        let item = SetupItem::AgentIntegration;
        match views {
            // 讀不到(herdr 找不到、太舊):不知道裝了沒有,帶原因讓 app 顯示。
            Err(failure) => self.report_of(failure.clone()),
            Ok(views) => match views.iter().find(|view| view.agent == agent.herdr_name()).map(|view| view.state) {
                Some(AgentIntegrationState::Current | AgentIntegrationState::Outdated) => ItemReport::new(item, AgentActivationItemState::Installed),
                Some(AgentIntegrationState::Unsupported) => ItemReport::new(item, AgentActivationItemState::NotApplicable),
                _ => ItemReport::new(item, AgentActivationItemState::NotInstalled),
            },
        }
    }

    async fn integration_report(&self, agent: AgentKind) -> ItemReport {
        self.integration_item(agent, &self.integration().status().await.map_err(|failure| failure.item_failure()))
    }

    /// 失敗(含被鎖住)轉成這一項的回報;分類由各模組的 `item_failure()` 決定。
    fn report_of(&self, failure: ItemFailure) -> ItemReport {
        failure.into_report(|text| self.summary(text))
    }

    fn hook_report(&self) -> ItemReport {
        let item = SetupItem::ClaudeHook;
        match self.hooks().status() {
            Ok(state) => {
                if let Some(reason) = state.locked_reason {
                    self.report_of(ItemFailure::locked(item, "settings_locked", reason))
                } else if state.hooks_active && state.missing_events.is_empty() {
                    ItemReport::new(item, AgentActivationItemState::Installed)
                } else {
                    ItemReport::new(item, AgentActivationItemState::NotInstalled)
                }
            }
            Err(failure) => self.report_of(failure.item_failure()),
        }
    }

    fn codex_title(&self) -> CodexTitleSetting {
        CodexTitleSetting::new(&self.environment)
    }

    fn codex_title_report(&self) -> ItemReport {
        let item = SetupItem::CodexPaneTitle;
        let title = self.codex_title();
        match title.status().map_err(|failure| failure.item_failure()) {
            Ok(setting) => match setting.state {
                CodexPaneTitleState::Enabled => ItemReport::new(item, AgentActivationItemState::Installed),
                // config.toml 讀不懂或無法安全修改:使用者自己的設定擋住,不寫。
                CodexPaneTitleState::ConfigUnreadable => {
                    self.report_of(ItemFailure::locked(item, "config_unsafe", "Codex config.toml cannot be read or changed safely"))
                }
                _ if title.config_is_readonly() => self.report_of(ItemFailure::locked(item, "settings_locked", "Codex config.toml is read-only")),
                CodexPaneTitleState::NotEnabled | CodexPaneTitleState::CodexNotFound | CodexPaneTitleState::Unrecognized => {
                    ItemReport::new(item, AgentActivationItemState::NotInstalled)
                }
            },
            Err(failure) => self.report_of(failure),
        }
    }

    fn antigravity_approval_report(&self) -> ItemReport {
        let item = SetupItem::AntigravityApproval;
        match AntigravityHooks::new(self.environment.home.clone()).status() {
            Ok(state) => {
                if let Some(reason) = state.locked_reason {
                    self.report_of(ItemFailure::locked(item, "settings_locked", reason))
                } else if state.hooks_active {
                    ItemReport::new(item, AgentActivationItemState::Installed)
                } else {
                    ItemReport::new(item, AgentActivationItemState::NotInstalled)
                }
            }
            Err(failure) => self.report_of(failure.item_failure()),
        }
    }

    fn antigravity_usage_report(&self) -> ItemReport {
        let item = SetupItem::AntigravityUsage;
        let usage = AntigravityUsage::new(self.environment.home.clone());
        match usage.status() {
            Ok(state) if state.wrapper_active => ItemReport::new(item, AgentActivationItemState::Installed),
            Ok(_) => match usage.locked_reason() {
                Some(reason) => self.report_of(ItemFailure::locked(item, "settings_locked", reason)),
                None => ItemReport::new(item, AgentActivationItemState::NotInstalled),
            },
            Err(failure) => self.report_of(failure.item_failure()),
        }
    }

    /// 不是整合的項目現況(整合要問 herdr,另外處理)。
    fn local_report(&self, item: SetupItem) -> ItemReport {
        match item {
            SetupItem::ClaudeHook => self.hook_report(),
            SetupItem::CodexPaneTitle => self.codex_title_report(),
            SetupItem::AntigravityApproval => self.antigravity_approval_report(),
            SetupItem::AntigravityUsage => self.antigravity_usage_report(),
            SetupItem::AgentIntegration => unreachable!("integration state comes from herdr"),
        }
    }

    async fn report(&self, agent: AgentKind, item: SetupItem) -> ItemReport {
        if item.needs_herdr() && self.herdr_is_absent().await {
            return ItemReport::new(item, AgentActivationItemState::NotApplicable);
        }
        match item {
            SetupItem::AgentIntegration => self.integration_report(agent).await,
            other => self.local_report(other),
        }
    }

    /// 安裝這一項(已確認需要裝);回安裝後的狀態。
    async fn install_item(&self, agent: AgentKind, item: SetupItem) -> ItemReport {
        match item {
            SetupItem::AgentIntegration => match self.integration().install(agent.herdr_name()).await {
                Ok(_) => ItemReport::new(item, AgentActivationItemState::Installed),
                Err(failure) => self.report_of(failure.item_failure()),
            },
            SetupItem::ClaudeHook => match self.hooks().install() {
                Ok(_) => self.hook_report(),
                Err(failure) => self.report_of(failure.item_failure()),
            },
            SetupItem::CodexPaneTitle => match self.codex_title().install().map_err(|failure| failure.item_failure()) {
                Ok(_) => ItemReport::new(item, AgentActivationItemState::Installed),
                Err(failure) => self.report_of(failure),
            },
            SetupItem::AntigravityApproval => match AntigravityHooks::new(self.environment.home.clone()).install() {
                Ok(_) => self.antigravity_approval_report(),
                Err(failure) => self.report_of(failure.item_failure()),
            },
            SetupItem::AntigravityUsage => match AntigravityUsage::new(self.environment.home.clone()).install() {
                Ok(_) => self.antigravity_usage_report(),
                Err(failure) => self.report_of(failure.item_failure()),
            },
        }
    }

    /// 還原這一項 Purrdr 加的部分(各模組依自己的安裝紀錄,沒有紀錄就不動);失敗回摘要。
    async fn restore_item(&self, agent: AgentKind, item: SetupItem) -> Result<(), String> {
        // 沒裝 herdr 又沒替它裝過整合:沒有東西要還原。裝過的照舊嘗試,失敗就等 herdr 回來再還原。
        if item == SetupItem::AgentIntegration && self.herdr_is_absent().await && !self.integration().has_record(agent.herdr_name()) {
            return Ok(());
        }
        match item {
            SetupItem::AgentIntegration => self
                .integration()
                .restore(agent.herdr_name())
                .await
                .map(|_| ())
                .map_err(|failure| self.summary(failure.item_failure().message())),
            SetupItem::ClaudeHook => self.hooks().restore().map_err(|failure| self.summary(failure.item_failure().message())),
            SetupItem::CodexPaneTitle => self
                .codex_title()
                .restore()
                .map(|_| ())
                .map_err(|failure| self.summary(failure.item_failure().message())),
            SetupItem::AntigravityApproval => AntigravityHooks::new(self.environment.home.clone())
                .restore()
                .map_err(|failure| self.summary(failure.item_failure().message())),
            SetupItem::AntigravityUsage => AntigravityUsage::new(self.environment.home.clone())
                .restore()
                .map_err(|failure| self.summary(failure.item_failure().message())),
        }
    }
}

impl AgentSetupExecutor for SystemAgentSetup {
    fn states(&self, agents: &[AgentKind]) -> BoxFuture<'_, Vec<(AgentKind, Vec<ItemReport>)>> {
        let agents = agents.to_vec();
        Box::pin(async move {
            // herdr 整合一次問完(每種 Agent 共用同一份輸出)。
            let integration = match self.herdr_is_absent().await {
                true => None,
                false => Some(self.integration().status().await.map_err(|failure| failure.item_failure())),
            };
            let mut all = Vec::new();
            for agent in agents {
                let mut reports = Vec::new();
                for item in items_for(agent) {
                    reports.push(match (item, &integration) {
                        (item, None) if item.needs_herdr() => ItemReport::new(*item, AgentActivationItemState::NotApplicable),
                        (SetupItem::AgentIntegration, Some(integration)) => self.integration_item(agent, integration),
                        (other, _) => self.local_report(*other),
                    });
                }
                all.push((agent, reports));
            }
            all
        })
    }

    fn install(&self, agent: AgentKind) -> BoxFuture<'_, Vec<ItemReport>> {
        Box::pin(async move {
            let mut reports = Vec::new();
            for item in items_for(agent) {
                let current = self.report(agent, *item).await;
                // 已裝好的(例如舊版 app 開過的 hook)視為完成;被鎖住的不寫。
                // `current` 每次都現讀(鎖住與否由設定檔現況決定,不是記起來的),所以使用者解除鎖定後再啟用,
                // 這一項已經是 `NotInstalled`、會被補裝,不需要另外「重試 Locked」。
                if matches!(
                    current.state,
                    AgentActivationItemState::Installed | AgentActivationItemState::Locked | AgentActivationItemState::NotApplicable
                ) {
                    reports.push(current);
                    continue;
                }
                reports.push(self.install_item(agent, *item).await);
            }
            reports
        })
    }

    fn restore(&self, agent: AgentKind) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let mut failures = Vec::new();
            for item in items_for(agent).iter().rev() {
                if let Err(message) = self.restore_item(agent, *item).await {
                    failures.push(message);
                }
            }
            if failures.is_empty() { Ok(()) } else { Err(failures.join(" / ")) }
        })
    }
}

// MARK: - 登記與訊息處理

/// 啟用登記與執行器;每個主機服務一份。
#[derive(Clone)]
pub(crate) struct AgentSetup {
    store: ActivationStore,
    executor: Arc<dyn AgentSetupExecutor>,
    /// 所有操作排隊:同一時間只有一個在讀登記、決定、安裝或還原。
    lock: Arc<tokio::sync::Mutex<()>>,
    log: crate::service_log::ServiceLog,
}

/// 一次操作中某種 Agent 的安裝結果(失敗或被鎖住的項目蓋過之後讀到的現況,app 才看得到原因)。
#[derive(Default)]
struct InstallOutcome {
    reports: Vec<ItemReport>,
    restart_required: bool,
}

#[derive(Debug)]
enum Rejection {
    InvalidAgent,
    Store(String),
}

impl Rejection {
    fn describe(&self) -> String {
        match self {
            Rejection::InvalidAgent => "unknown agent".to_owned(),
            Rejection::Store(message) => message.clone(),
        }
    }
}

fn parse_agent(name: &str) -> Result<AgentKind, Rejection> {
    AgentKind::ALL.into_iter().find(|kind| kind.herdr_name() == name).ok_or(Rejection::InvalidAgent)
}

fn invalid_agent_message() -> String {
    let names: Vec<&str> = AgentKind::ALL.iter().map(|kind| kind.herdr_name()).collect();
    format!("agent must be one of {}", names.join(", "))
}

/// 有沒有補得起來的項目。`Locked`(使用者的設定擋住)不算:狀態是現讀的,他解除鎖定後再啟用時這一項已經是 `NotInstalled`。
fn needs_repair(reports: &[ItemReport]) -> bool {
    reports
        .iter()
        .any(|report| matches!(report.state, AgentActivationItemState::NotInstalled | AgentActivationItemState::Failed))
}

impl AgentSetup {
    pub fn new(state_directory: &Path, executor: Arc<dyn AgentSetupExecutor>, log: crate::service_log::ServiceLog) -> Self {
        AgentSetup {
            store: ActivationStore::new(state_directory),
            executor,
            lock: Arc::new(tokio::sync::Mutex::new(())),
            log,
        }
    }

    /// 已配對、已核准、未撤銷的裝置;讀不到裝置檔時 `None`(不當成都被撤銷)。
    async fn live_devices(devices: &DeviceStore) -> Option<BTreeSet<String>> {
        let devices = devices.clone();
        let all = blocking(move || devices.devices()).await.ok()?;
        Some(
            all.into_iter()
                .filter(|device| device.revoked_at.is_none() && device.approval == Approval::Approved)
                .map(|device| device.device_id)
                .collect(),
        )
    }

    /// 與裝置清單對帳並做出決策(還原);呼叫時已持有鎖。
    async fn reconcile_locked(&self, activations: &mut Activations, devices: &DeviceStore) -> Result<(), Rejection> {
        let Some(live) = Self::live_devices(devices).await else {
            return Ok(());
        };
        let decisions = activations.apply(Event::Reconcile { live: &live });
        self.persist_and_run(activations, decisions, &mut HashMap::new()).await
    }

    /// 先把紀錄存好(決策已記進紀錄),再執行決策;還原結果再記一次。
    async fn persist_and_run(
        &self,
        activations: &mut Activations,
        decisions: Vec<Decision>,
        outcomes: &mut HashMap<String, InstallOutcome>,
    ) -> Result<(), Rejection> {
        if decisions.is_empty() {
            return Ok(());
        }
        self.store.save(activations).map_err(|failure| Rejection::Store(failure.0))?;
        let mut restored = false;
        for decision in decisions {
            let Ok(kind) = parse_agent(&decision.agent) else { continue };
            match decision.action {
                Action::Install => {
                    let before = self.executor.states(&[kind]).await;
                    let reports = self.executor.install(kind).await;
                    let was_installed = |item: SetupItem| {
                        before
                            .iter()
                            .flat_map(|(_, reports)| reports)
                            .any(|report| report.item == item && report.state == AgentActivationItemState::Installed)
                    };
                    let restart_required = reports
                        .iter()
                        .any(|report| report.state == AgentActivationItemState::Installed && !was_installed(report.item));
                    outcomes.insert(decision.agent, InstallOutcome { reports, restart_required });
                }
                Action::Restore => {
                    let succeeded = self.executor.restore(kind).await.is_ok();
                    activations.apply(Event::RestoreFinished {
                        agent: &decision.agent,
                        succeeded,
                    });
                    restored = true;
                }
            }
        }
        if restored {
            self.store.save(activations).map_err(|failure| Rejection::Store(failure.0))?;
        }
        Ok(())
    }

    async fn enable(
        &self,
        activations: &mut Activations,
        device_id: &str,
        agent: &str,
        outcomes: &mut HashMap<String, InstallOutcome>,
    ) -> Result<(), Rejection> {
        let kind = parse_agent(agent)?;
        let incomplete = self.executor.states(&[kind]).await.iter().any(|(_, reports)| needs_repair(reports));
        let decisions = activations.apply(Event::Enable {
            device: device_id,
            agent,
            incomplete,
        });
        if decisions.is_empty() {
            // 只記錄也要存(新裝置加進集合)。
            self.store.save(activations).map_err(|failure| Rejection::Store(failure.0))?;
            return Ok(());
        }
        self.persist_and_run(activations, decisions, outcomes).await
    }

    async fn reply(&self, activations: &Activations, device_id: &str, outcomes: &HashMap<String, InstallOutcome>) -> Vec<AgentActivation> {
        let states = self.executor.states(&AgentKind::ALL).await;
        states
            .into_iter()
            .map(|(kind, mut reports)| {
                let name = kind.herdr_name();
                let outcome = outcomes.get(name);
                if let Some(outcome) = outcome {
                    for failed in outcome
                        .reports
                        .iter()
                        .filter(|report| matches!(report.state, AgentActivationItemState::Failed | AgentActivationItemState::Locked))
                    {
                        if let Some(slot) = reports.iter_mut().find(|report| report.item == failed.item) {
                            *slot = failed.clone();
                        }
                    }
                }
                AgentActivation {
                    agent: name.to_owned(),
                    enabled: activations.is_enabled(device_id, name),
                    device_count: i64::try_from(activations.device_count(name)).unwrap_or(i64::MAX),
                    items: reports.iter().map(ItemReport::view).collect(),
                    restart_required: outcome.is_some_and(|outcome| outcome.restart_required),
                }
            })
            .collect()
    }

    /// 裝置被撤銷後呼叫:與裝置清單對帳,最後一支啟用的裝置不在了就還原。失敗只記 log(不含使用者資料),下次請求再試。
    pub async fn reconcile(&self, devices: &DeviceStore) {
        let _serial = self.lock.lock().await;
        let result = match self.store.load() {
            Ok(mut activations) => self.reconcile_locked(&mut activations, devices).await,
            Err(failure) => Err(Rejection::Store(failure.0)),
        };
        if let Err(rejection) = result {
            self.log.record(&format!("agent activation reconcile failed: {}", rejection.describe()));
        }
    }

    /// 撤銷的回覆先送出,對帳放到背景做:herdr 安裝或還原卡住不會拖慢撤銷回覆。
    pub fn reconcile_in_background(&self, devices: &DeviceStore) {
        let (setup, devices) = (self.clone(), devices.clone());
        tokio::spawn(async move { setup.reconcile(&devices).await });
    }

    /// 一次操作:對帳、依序做每個啟用或停用、回所有 Agent 的最新狀態。
    async fn run(&self, device: &Device, devices: &DeviceStore, operations: &[Op]) -> Result<Vec<AgentActivation>, Rejection> {
        // 先驗完所有 agent 名稱,有不認得的就什麼都不做。
        for operation in operations {
            parse_agent(operation.agent())?;
        }
        let mut activations = self.store.load().map_err(|failure| Rejection::Store(failure.0))?;
        self.reconcile_locked(&mut activations, devices).await?;
        let mut outcomes = HashMap::new();
        for operation in operations {
            match operation {
                Op::Enable(agent) => self.enable(&mut activations, &device.device_id, agent, &mut outcomes).await?,
                Op::Disable(agent) => {
                    let decisions = activations.apply(Event::Disable {
                        device: &device.device_id,
                        agent,
                    });
                    if decisions.is_empty() {
                        self.store.save(&activations).map_err(|failure| Rejection::Store(failure.0))?;
                    } else {
                        self.persist_and_run(&mut activations, decisions, &mut outcomes).await?;
                    }
                }
            }
        }
        Ok(self.reply(&activations, &device.device_id, &outcomes).await)
    }

    /// 處理 `agent_activation.*`。
    pub async fn handle(&self, message: ClientMessage, device: &Device, devices: &DeviceStore) -> ServerMessage {
        let _serial = self.lock.lock().await;
        let (request_id, operations, build): (String, Vec<Op>, BuildReply) = match message {
            ClientMessage::AgentActivationStatus(request) => (request.request_id, Vec::new(), |request_id, agents| {
                ServerMessage::AgentActivationStatusResult(AgentActivationStatusResult { request_id, agents })
            }),
            ClientMessage::AgentActivationEnable(request) => (request.request_id, vec![Op::Enable(request.agent)], |request_id, agents| {
                ServerMessage::AgentActivationEnableResult(AgentActivationEnableResult { request_id, agents })
            }),
            ClientMessage::AgentActivationDisable(request) => (request.request_id, vec![Op::Disable(request.agent)], |request_id, agents| {
                ServerMessage::AgentActivationDisableResult(AgentActivationDisableResult { request_id, agents })
            }),
            ClientMessage::AgentActivationRegister(request) => (
                request.request_id,
                request.agents.into_iter().map(Op::Enable).collect(),
                |request_id, agents| ServerMessage::AgentActivationRegisterResult(AgentActivationRegisterResult { request_id, agents }),
            ),
            _ => return error(None, ErrorCode::InternalError, "not an agent activation request"),
        };
        match self.run(device, devices, &operations).await {
            Ok(agents) => build(request_id, agents),
            Err(Rejection::InvalidAgent) => error(Some(request_id), ErrorCode::InvalidMessage, &invalid_agent_message()),
            Err(Rejection::Store(message)) => error(Some(request_id), ErrorCode::HostWriteFailed, &message),
        }
    }
}

/// 把一次操作的結果包成對應的回覆訊息。
type BuildReply = fn(String, Vec<AgentActivation>) -> ServerMessage;

enum Op {
    Enable(String),
    Disable(String),
}

impl Op {
    fn agent(&self) -> &str {
        match self {
            Op::Enable(agent) | Op::Disable(agent) => agent,
        }
    }
}
