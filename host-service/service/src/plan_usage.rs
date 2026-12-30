//! 方案用量的查詢節流(raychiutw/purrdr.host#141,ADR-0023):同一來源 5 分鐘最多查一次、同時只查一個，
//! 手動重新整理一律查;失敗時回同一帳號上次成功的值。帳號 email 只回給裝置，不寫入記錄。

use crate::work_signal::Work;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::agent_kind::AgentKind;
use crate::agent_sessions::ConnectionSessions;
use crate::antigravity_usage::AntigravityUsage;
use crate::claude_cli::{self, ClaudeCli};
use crate::codex_usage::{self, CodexCli};
use crate::connection::error;
use crate::protocol::{ErrorCode, PlanUsagePeriod, PlanUsageUnavailableReason, ServerMessage, UsageClaudeResult, UsageCodexResult};
use crate::source_usage::SourceUsage;
use crate::transcript::{TranscriptEnvironment, codex_home};
use crate::update_push::pairings;
use crate::usage_push::{Reading, UsageAgent, UsageNotifications, readings_from};

/// 同一來源兩次自動查詢的最短間隔(不論上次成敗)。
const MINIMUM_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// 查詢時登入的帳號。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsageAccount {
    pub email: Option<String>,
    pub workspace: Option<String>,
    /// 組織(Claude)或工作區帳號(Codex)的識別,只用來比對是不是同一個登入,不回給裝置。
    pub id: Option<String>,
}

/// 讀不到用量的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UsageFailure {
    NotFound,
    NotSignedIn,
    /// 帶原因。
    Failed(String),
}

/// 一次成功的查詢。
#[derive(Debug, Clone)]
pub(crate) struct UsageSnapshot {
    /// RFC 3339(UTC,到秒)。
    pub captured_at: String,
    pub periods: Vec<PlanUsagePeriod>,
    pub account: Option<UsageAccount>,
}

/// 一次失敗的查詢;查得到帳號時一併帶回，用來判斷是否換了帳號。
#[derive(Debug, Clone)]
pub(crate) struct FailedReading {
    pub failure: UsageFailure,
    pub account: Option<UsageAccount>,
}

/// 回給裝置的用量。
#[derive(Debug, Clone)]
pub(crate) struct ServedUsage {
    pub snapshot: UsageSnapshot,
    /// 這次查詢失敗，回的是上次成功的值。
    pub stale: bool,
}

#[derive(Default)]
struct SourceState {
    last_attempt: Option<Instant>,
    last_success: Option<UsageSnapshot>,
    last_failure: Option<UsageFailure>,
}

impl SourceState {
    fn record(&mut self, reading: Result<UsageSnapshot, FailedReading>) {
        self.last_attempt = Some(Instant::now());
        match reading {
            Ok(snapshot) => {
                self.last_success = Some(snapshot);
                self.last_failure = None;
            }
            Err(failed) => {
                // 登出、找不到程式或換了帳號:舊的值不屬於現在的帳號。
                let other_account = failed.account.is_some() && self.last_success.as_ref().is_some_and(|snapshot| snapshot.account != failed.account);
                if other_account || matches!(failed.failure, UsageFailure::NotFound | UsageFailure::NotSignedIn) {
                    self.last_success = None;
                }
                self.last_failure = Some(failed.failure);
            }
        }
    }

    fn serve(&self) -> Result<ServedUsage, UsageFailure> {
        match &self.last_success {
            Some(snapshot) => Ok(ServedUsage {
                snapshot: without_expired_periods(snapshot),
                stale: self.last_failure.is_some(),
            }),
            None => Err(self
                .last_failure
                .clone()
                .unwrap_or_else(|| UsageFailure::Failed("no usage was read".to_owned()))),
        }
    }
}

/// 重置時間已過的週期不顯示成現在的值。
pub(crate) fn without_expired_periods(snapshot: &UsageSnapshot) -> UsageSnapshot {
    let now = SystemTime::now();
    let mut current = snapshot.clone();
    current.periods.retain(|period| {
        period
            .resets_at
            .as_deref()
            .and_then(|text| humantime::parse_rfc3339(text).ok())
            .is_none_or(|resets_at| resets_at > now)
    });
    current
}

/// 一個用量來源(一種 Agent)。
#[derive(Default)]
pub(crate) struct UsageSource {
    state: tokio::sync::Mutex<SourceState>,
}

impl UsageSource {
    /// `refresh` 是手動重新整理。查詢期間其他請求排隊，輪到時多半直接拿到剛查到的值。
    pub async fn query<Reading>(&self, refresh: bool, read: impl FnOnce() -> Reading) -> Result<ServedUsage, UsageFailure>
    where
        Reading: Future<Output = Result<UsageSnapshot, FailedReading>>,
    {
        let mut state = self.state.lock().await;
        let recently_queried = state.last_attempt.is_some_and(|attempt| attempt.elapsed() < MINIMUM_INTERVAL);
        if refresh || !recently_queried {
            let reading = read().await;
            state.record(reading);
        }
        state.serve()
    }
}

/// 整個主機服務共用的方案用量來源。
#[derive(Clone)]
pub(crate) struct PlanUsage {
    claude_cli: ClaudeCli,
    codex_cli: CodexCli,
    home: Option<PathBuf>,
    claude: Arc<UsageSource>,
    codex: Arc<UsageSource>,
    notifications: UsageNotifications,
    claude_folder: Option<PathBuf>,
    codex_folder: PathBuf,
    /// Claude Code 記目前登入帳號的檔案。
    claude_state_file: Option<PathBuf>,
    sources: SourceUsage,
}

impl PlanUsage {
    pub fn new(claude_cli: ClaudeCli, codex_cli: CodexCli, environment: &TranscriptEnvironment, signal: crate::work_signal::WorkSignal) -> Self {
        let home = environment.home.clone();
        PlanUsage {
            claude_folder: environment.claude_config_dir.clone().or_else(|| Some(home.as_ref()?.join(".claude"))),
            codex_folder: codex_home(environment),
            claude_state_file: environment
                .claude_config_dir
                .clone()
                .or_else(|| home.clone())
                .map(|folder| folder.join(".claude.json")),
            claude_cli,
            codex_cli,
            notifications: UsageNotifications::new(home.clone(), signal),
            home,
            claude: Arc::default(),
            codex: Arc::default(),
            sources: SourceUsage::default(),
        }
    }

    /// 本機讀法讀的是哪個設定資料夾登入的帳號。
    pub fn folder(&self, agent: AgentKind) -> Option<PathBuf> {
        match agent {
            AgentKind::Claude => self.claude_folder.clone(),
            AgentKind::Codex => Some(self.codex_folder.clone()),
            AgentKind::Antigravity | AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => None,
        }
    }

    /// `pane_id` 是其他 Agent 來源的 Pane 時看那段對話用哪個帳號,否則是這台主機登入的帳號。
    /// `Ok(Err(_))` 是沒有用量可回報與原因。`agent` 只能是 Claude 或 Codex。
    pub async fn of_pane(
        &self,
        sessions: &ConnectionSessions,
        agent: AgentKind,
        pane_id: Option<&str>,
        refresh: bool,
    ) -> Result<Result<ServedUsage, PlanUsageUnavailableReason>, UsageFailure> {
        match pane_id.filter(|pane_id| sessions.is_from_source(pane_id)) {
            Some(pane_id) => self.sources.read(self, sessions, agent, pane_id, refresh).await,
            None => self.of_host(agent, refresh).await.map(Ok),
        }
    }

    pub async fn of_host(&self, agent: AgentKind, refresh: bool) -> Result<ServedUsage, UsageFailure> {
        match agent {
            AgentKind::Claude => self.claude(refresh).await,
            AgentKind::Codex => self.codex(refresh).await,
            AgentKind::Antigravity | AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => Err(UsageFailure::Failed("this agent has no plan usage".to_owned())),
        }
    }

    pub async fn claude(&self, refresh: bool) -> Result<ServedUsage, UsageFailure> {
        self.claude_under(refresh, None).await
    }

    async fn claude_under(&self, refresh: bool, parent: Option<&Work>) -> Result<ServedUsage, UsageFailure> {
        self.claude
            .query(refresh, || async {
                let mut reading = claude_cli::read(&self.claude_cli, self.home.as_deref()).await;
                // 成功與失敗都要帶,換帳號的判斷才一致。
                let account = match &mut reading {
                    Ok(snapshot) => snapshot.account.as_mut(),
                    Err(failed) => failed.account.as_mut(),
                };
                if let Some(account) = account {
                    account.id = self.claude_organization(account.email.as_deref()).await;
                }
                self.notify_after_query(UsageAgent::Claude, &reading, parent);
                reading
            })
            .await
    }

    /// `claude` 回報的帳號沒有組織識別,從它記登入帳號的檔案拿;email 對不上就當不知道。
    async fn claude_organization(&self, email: Option<&str>) -> Option<String> {
        let text = tokio::task::spawn_blocking({
            let file = self.claude_state_file.clone()?;
            move || std::fs::read(file)
        });
        let state: serde_json::Value = serde_json::from_slice(&text.await.ok()?.ok()?).ok()?;
        let account = &state["oauthAccount"];
        account["emailAddress"]
            .as_str()
            .filter(|own| email.is_some_and(|email| own.eq_ignore_ascii_case(email)))?;
        account["organizationUuid"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)
    }

    pub async fn codex(&self, refresh: bool) -> Result<ServedUsage, UsageFailure> {
        self.codex_under(refresh, None).await
    }

    async fn codex_under(&self, refresh: bool, parent: Option<&Work>) -> Result<ServedUsage, UsageFailure> {
        self.codex
            .query(refresh, || async {
                let reading = codex_usage::read(&self.codex_cli).await;
                self.notify_after_query(UsageAgent::Codex, &reading, parent);
                reading
            })
            .await
    }

    /// 真的查完一輪(成功)才順帶發用量通知(#145):快取回答與失敗都不發。
    fn notify_after_query<Failure>(&self, agent: UsageAgent, reading: &Result<UsageSnapshot, Failure>, parent: Option<&Work>) {
        if let Ok(snapshot) = reading {
            self.notifications.send(readings_from(agent, &snapshot.periods), parent);
        }
    }

    /// Agent 做完一輪(ADR-0023):沒有推播配對就不查;Claude／Codex 走 app 同一條查詢(5 分鐘限制、同時只查一個),
    /// Antigravity 讀 status line 存下的用量檔,查到就順帶通知。其他 Agent 沒有用量。
    pub async fn after_round(&self, agent: AgentKind, round: &Work) {
        let Some(home) = self.home.clone() else { return };
        let paired = tokio::task::spawn_blocking(move || !pairings(&home.join(".purrdr")).is_empty())
            .await
            .unwrap_or(false);
        if !paired {
            return;
        }
        match agent {
            AgentKind::Claude => {
                let _ = self.claude_under(false, Some(round)).await;
            }
            AgentKind::Codex => {
                let _ = self.codex_under(false, Some(round)).await;
            }
            AgentKind::Antigravity => {
                let antigravity = AntigravityUsage::new(self.home.clone());
                if let Ok(readings) = tokio::task::spawn_blocking(move || antigravity.notification_readings()).await {
                    self.notifications.send(readings, Some(round));
                }
            }
            AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => {}
        }
    }

    /// 主機服務讀到 Antigravity 的用量檔時順帶發用量通知(#145)。
    pub fn notify_antigravity(&self, readings: Vec<Reading>) {
        self.notifications.send(readings, None);
    }
}

/// Codex 方案用量的結果轉成回應或錯誤。
pub(crate) fn codex_reply(request_id: String, outcome: Result<ServedUsage, UsageFailure>) -> ServerMessage {
    match outcome {
        Ok(served) => {
            let (account_email, account_workspace) = account_fields(&served);
            ServerMessage::UsageCodexResult(UsageCodexResult {
                request_id,
                captured_at: served.snapshot.captured_at,
                periods: served.snapshot.periods,
                account_email,
                account_workspace,
                stale: served.stale.then_some(true),
                unavailable_reason: None,
            })
        }
        Err(UsageFailure::NotFound) => error(Some(request_id), ErrorCode::CodexNotFound, "codex was not found on this host"),
        Err(UsageFailure::NotSignedIn) => error(Some(request_id), ErrorCode::CodexNotSignedIn, "Codex is not signed in with ChatGPT"),
        Err(UsageFailure::Failed(message)) => error(Some(request_id), ErrorCode::CodexFailed, &message),
    }
}

/// Claude 方案用量的結果轉成回應或錯誤。`installed` 一律 true:用量不再需要安裝(舊 app 依它顯示「未安裝」)。
pub(crate) fn claude_reply(request_id: String, outcome: Result<ServedUsage, UsageFailure>) -> ServerMessage {
    match outcome {
        Ok(served) => {
            let (account_email, account_workspace) = account_fields(&served);
            ServerMessage::UsageClaudeResult(UsageClaudeResult {
                request_id,
                installed: true,
                captured_at: Some(served.snapshot.captured_at),
                periods: served.snapshot.periods,
                account_email,
                account_workspace,
                stale: served.stale.then_some(true),
                unavailable_reason: None,
            })
        }
        Err(UsageFailure::NotFound) => error(Some(request_id), ErrorCode::ClaudeCliNotFound, "claude was not found on this host"),
        Err(UsageFailure::NotSignedIn) => error(
            Some(request_id),
            ErrorCode::ClaudeNotSignedIn,
            "Claude Code is not signed in with a claude.ai plan",
        ),
        Err(UsageFailure::Failed(message)) => error(Some(request_id), ErrorCode::ClaudeUsageFailed, &message),
    }
}

/// 來源的對話判斷不出用量時的回應:沒有週期、沒有帳號。
pub(crate) fn claude_none(request_id: String, reason: PlanUsageUnavailableReason) -> ServerMessage {
    ServerMessage::UsageClaudeResult(UsageClaudeResult {
        request_id,
        installed: true,
        captured_at: None,
        periods: Vec::new(),
        account_email: None,
        account_workspace: None,
        stale: None,
        unavailable_reason: Some(reason),
    })
}

pub(crate) fn codex_none(request_id: String, reason: PlanUsageUnavailableReason) -> ServerMessage {
    ServerMessage::UsageCodexResult(UsageCodexResult {
        request_id,
        captured_at: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
        periods: Vec::new(),
        account_email: None,
        account_workspace: None,
        stale: None,
        unavailable_reason: Some(reason),
    })
}

fn account_fields(served: &ServedUsage) -> (Option<String>, Option<String>) {
    let account = served.snapshot.account.clone();
    (
        account.as_ref().and_then(|account| account.email.clone()),
        account.and_then(|account| account.workspace),
    )
}
