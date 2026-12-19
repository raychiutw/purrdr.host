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
use crate::agent_integration::{AgentIntegration, SetupFailure, summarize};
use crate::agent_kind::AgentKind;
use crate::claude_hooks::ClaudeHooks;
use crate::connection::error;
use crate::device_store::{Approval, Device, DeviceStore};
use crate::herdr_cli::HerdrCli;
use crate::http::blocking;
use crate::protocol::{
    AgentActivation, AgentActivationDisableResult, AgentActivationEnableResult, AgentActivationItem, AgentActivationItemState, AgentActivationRegisterResult,
    AgentActivationStatusResult, AgentIntegrationState, ClientMessage, ErrorCode, ServerMessage,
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
}

impl SetupItem {
    pub fn name(self) -> &'static str {
        match self {
            SetupItem::AgentIntegration => "agent_integration",
            SetupItem::ClaudeHook => "claude_hook",
        }
    }
}

/// 每種 Agent 啟用時要裝的項目(順序即安裝順序)。Codex 標題設定與 Antigravity 的項目由後續票加進這張表。
pub fn items_for(agent: AgentKind) -> &'static [SetupItem] {
    match agent {
        AgentKind::Claude => &[SetupItem::AgentIntegration, SetupItem::ClaudeHook],
        _ => &[SetupItem::AgentIntegration],
    }
}

/// 一項設定現在(或這次安裝後)的狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReport {
    pub item: SetupItem,
    pub state: AgentActivationItemState,
    pub reason: Option<String>,
    pub message: Option<String>,
}

impl ItemReport {
    pub fn new(item: SetupItem, state: AgentActivationItemState) -> Self {
        ItemReport {
            item,
            state,
            reason: None,
            message: None,
        }
    }

    pub fn failed(item: SetupItem, code: &str, message: String) -> Self {
        ItemReport {
            item,
            state: AgentActivationItemState::Failed,
            reason: Some(code.to_owned()),
            message: Some(message),
        }
    }

    fn view(&self) -> AgentActivationItem {
        AgentActivationItem {
            item: self.item.name().to_owned(),
            state: self.state,
            reason: self.reason.clone(),
            message: self.message.clone(),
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
    environment: TranscriptEnvironment,
}

impl SystemAgentSetup {
    pub fn new(herdr_cli: HerdrCli, environment: TranscriptEnvironment) -> Self {
        SystemAgentSetup { herdr_cli, environment }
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

    fn failure_report(&self, item: SetupItem, failure: &SetupFailure) -> ItemReport {
        ItemReport::failed(item, failure.code, self.summary(&failure.message))
    }

    /// 整合那項的狀態:herdr 的整合清單裡這種 Agent 的那一行(讀不到清單帶原因)。
    fn integration_item(&self, agent: AgentKind, views: &Result<Vec<crate::protocol::AgentIntegration>, SetupFailure>) -> ItemReport {
        let item = SetupItem::AgentIntegration;
        match views {
            // 讀不到(herdr 找不到、太舊):不知道裝了沒有,帶原因讓 app 顯示。
            Err(failure) => self.failure_report(item, failure),
            Ok(views) => match views.iter().find(|view| view.agent == agent.herdr_name()).map(|view| view.state) {
                Some(AgentIntegrationState::Current | AgentIntegrationState::Outdated) => ItemReport::new(item, AgentActivationItemState::Installed),
                Some(AgentIntegrationState::Unsupported) => ItemReport::new(item, AgentActivationItemState::NotApplicable),
                _ => ItemReport::new(item, AgentActivationItemState::NotInstalled),
            },
        }
    }

    async fn integration_report(&self, agent: AgentKind) -> ItemReport {
        self.integration_item(agent, &self.integration().views().await)
    }

    fn hook_report(&self) -> ItemReport {
        match self.hooks().status() {
            Ok(state) => {
                if let Some(reason) = state.locked_reason {
                    ItemReport {
                        item: SetupItem::ClaudeHook,
                        state: AgentActivationItemState::Locked,
                        reason: Some("settings_locked".to_owned()),
                        message: Some(self.summary(&reason)),
                    }
                } else if state.hooks_active && state.missing_events.is_empty() {
                    ItemReport::new(SetupItem::ClaudeHook, AgentActivationItemState::Installed)
                } else {
                    ItemReport::new(SetupItem::ClaudeHook, AgentActivationItemState::NotInstalled)
                }
            }
            Err(failure) => {
                let (code, message) = failure.code_and_message();
                ItemReport::failed(SetupItem::ClaudeHook, code, self.summary(&message))
            }
        }
    }

    async fn report(&self, agent: AgentKind, item: SetupItem) -> ItemReport {
        match item {
            SetupItem::AgentIntegration => self.integration_report(agent).await,
            SetupItem::ClaudeHook => self.hook_report(),
        }
    }
}

impl AgentSetupExecutor for SystemAgentSetup {
    fn states(&self, agents: &[AgentKind]) -> BoxFuture<'_, Vec<(AgentKind, Vec<ItemReport>)>> {
        let agents = agents.to_vec();
        Box::pin(async move {
            // herdr 整合一次問完(每種 Agent 共用同一份輸出)。
            let integration = self.integration().views().await;
            let mut all = Vec::new();
            for agent in agents {
                let mut reports = Vec::new();
                for item in items_for(agent) {
                    reports.push(match item {
                        SetupItem::AgentIntegration => self.integration_item(agent, &integration),
                        SetupItem::ClaudeHook => self.hook_report(),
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
                if matches!(
                    current.state,
                    AgentActivationItemState::Installed | AgentActivationItemState::Locked | AgentActivationItemState::NotApplicable
                ) {
                    reports.push(current);
                    continue;
                }
                reports.push(match item {
                    SetupItem::AgentIntegration => match self.integration().install_for(agent.herdr_name()).await {
                        Ok(_) => ItemReport::new(*item, AgentActivationItemState::Installed),
                        Err(failure) => self.failure_report(*item, &failure),
                    },
                    SetupItem::ClaudeHook => match self.hooks().install() {
                        Ok(_) => self.hook_report(),
                        Err(failure) => {
                            let (code, message) = failure.code_and_message();
                            ItemReport::failed(*item, code, self.summary(&message))
                        }
                    },
                });
            }
            reports
        })
    }

    fn restore(&self, agent: AgentKind) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let mut failures = Vec::new();
            for item in items_for(agent).iter().rev() {
                match item {
                    SetupItem::ClaudeHook => {
                        if let Err(failure) = self.hooks().restore() {
                            failures.push(self.summary(&failure.code_and_message().1));
                        }
                    }
                    SetupItem::AgentIntegration => {
                        if let Err(failure) = self.integration().restore_for(agent.herdr_name()).await {
                            failures.push(self.summary(&failure.message));
                        }
                    }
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

/// 一次操作中某種 Agent 的安裝結果(失敗的項目蓋過之後讀到的現況,app 才看得到原因)。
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
                    for failed in outcome.reports.iter().filter(|report| report.state == AgentActivationItemState::Failed) {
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
