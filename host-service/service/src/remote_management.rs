//! 從 app 管理主機服務(raychiutw/purrdr.host#18):狀態查詢、立即更新與開關自動更新，都走既有的 `Updater`。

use std::future::Future;
use std::sync::Arc;
use std::time::SystemTime;

use crate::agent_integration::hide_home;
use crate::connection::error;
use crate::http::blocking;
use crate::install::system::{HostSystem, ProcessHostSystem};
use crate::install::{HostEnvironment, InstallError, InstalledService, Installer, ServiceLayout};
use crate::protocol::{
    ErrorCode, HostServiceChannel, HostServiceSetAutoUpdateResult, HostServiceSetChannelResult, HostServiceStatusResult, HostServiceUpdateFailure,
    HostServiceUpdateOutcome, HostServiceUpdateRecord, HostServiceUpdateRecordOutcome, HostServiceUpdateResult, ServerMessage,
};
use crate::text_format::rfc3339;
use crate::update::{
    CachedReleaseSource, Channel, Clock, FailedStep, HttpReleaseSource, RecordedOutcome, UpdateCheck, UpdateError, UpdateLaunch, UpdateLauncher, UpdateRecord,
    Updater, Version, system_clock,
};

/// 狀態查詢快取「最新版本」的檔案(狀態資料夾裡)。
const LATEST_VERSION_CACHE_FILE: &str = "latest-release.json";

/// 主機服務的更新狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostServiceState {
    pub check: UpdateCheck,
    pub rolled_back: Option<Version>,
    pub updating: bool,
}

/// 從 app 能做的主機服務管理(在 blocking 執行緒呼叫)。
pub trait HostServiceManagement: Send + Sync {
    fn status(&self) -> Result<HostServiceState, UpdateError>;
    /// 有新版就以獨立程序更新(回傳時還沒重啟)。
    fn update_now(&self) -> Result<UpdateLaunch, UpdateError>;
    /// 改安裝紀錄的 `auto_update`(同主機上的 `auto-update on|off`)。
    fn set_auto_update(&self, enabled: bool) -> Result<(), UpdateError>;
    /// 改安裝紀錄的 `channel`(同主機上的 `update --channel`;只改設定，不下載、不降版)。
    fn set_channel(&self, channel: Channel) -> Result<(), UpdateError>;
}

/// 連線共用的主機服務管理。
#[derive(Clone)]
pub struct ServiceManagement(Arc<dyn HostServiceManagement>);

impl ServiceManagement {
    pub fn new(management: impl HostServiceManagement + 'static) -> Self {
        ServiceManagement(Arc::new(management))
    }
}

impl std::fmt::Debug for ServiceManagement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ServiceManagement")
    }
}

type Factory<T> = Box<dyn Fn() -> T + Send + Sync>;
type LauncherFactory<S> = Box<dyn Fn(&InstalledService<S>) -> Box<dyn UpdateLauncher> + Send + Sync>;

/// 家目錄裡安裝好的主機服務(系統、Release 來源與更新程序的啟動器可替換，測試用假的)。
pub struct InstalledServiceManagement<S: HostSystem> {
    environment: HostEnvironment,
    system: Factory<S>,
    release_source: Factory<HttpReleaseSource>,
    launcher: LauncherFactory<S>,
    clock: Clock,
}

impl<S: HostSystem> InstalledServiceManagement<S> {
    pub fn new(
        environment: HostEnvironment,
        system: impl Fn() -> S + Send + Sync + 'static,
        release_source: impl Fn() -> HttpReleaseSource + Send + Sync + 'static,
        launcher: impl Fn(&InstalledService<S>) -> Box<dyn UpdateLauncher> + Send + Sync + 'static,
    ) -> Self {
        InstalledServiceManagement {
            environment,
            system: Box::new(system),
            release_source: Box::new(release_source),
            launcher: Box::new(launcher),
            clock: system_clock(),
        }
    }

    /// 換掉時鐘(測試推進時間)。
    pub fn with_clock(self, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        InstalledServiceManagement {
            clock: Arc::new(clock),
            ..self
        }
    }

    fn location(&self) -> InstalledService<S> {
        InstalledService::new(self.environment.clone(), (self.system)()).with_clock(self.clock.clone())
    }
}

impl<S: HostSystem> HostServiceManagement for InstalledServiceManagement<S> {
    fn status(&self) -> Result<HostServiceState, UpdateError> {
        let cache_file = ServiceLayout::of(&self.environment).directory().join(LATEST_VERSION_CACHE_FILE);
        let release_source = CachedReleaseSource::new((self.release_source)(), cache_file, self.clock.clone());
        let mut updater = Updater::new(release_source, self.location());
        let updating = updater.is_updating();
        let mut check = updater.check()?;
        let installed = check.installed;
        check.last_result = check
            .last_result
            .filter(|last| !installed.is_some_and(|installed| last.is_failure_before(installed)));
        if let Some(last) = &mut check.last_result {
            last.result = hide_home(&last.result, &self.environment.home);
        }
        Ok(HostServiceState {
            check,
            rolled_back: updater.rolled_back_version(),
            updating,
        })
    }

    fn update_now(&self) -> Result<UpdateLaunch, UpdateError> {
        let mut launcher = DeferredLauncher(|| (self.launcher)(&self.location()));
        Updater::new((self.release_source)(), self.location()).launch(&mut launcher)
    }

    fn set_auto_update(&self, enabled: bool) -> Result<(), UpdateError> {
        Installer::new(self.environment.clone(), (self.system)())
            .set_auto_update(enabled)
            .map_err(install_failure)
    }

    fn set_channel(&self, channel: Channel) -> Result<(), UpdateError> {
        Installer::new(self.environment.clone(), (self.system)())
            .set_channel(channel)
            .map_err(install_failure)
    }
}

fn install_failure(error: InstallError) -> UpdateError {
    match error {
        InstallError::NotInstalled => UpdateError::NotInstalled,
        other => UpdateError::Io(other.to_string().lines().next().unwrap_or_default().to_owned()),
    }
}

/// 執行中的是安裝好的那份時才能從 app 管理(與背景自動更新相同)。
pub fn for_installed_copy(environment: HostEnvironment) -> Option<ServiceManagement> {
    if !InstalledService::new(environment.clone(), ProcessHostSystem).runs_installed_copy() {
        return None;
    }
    Some(ServiceManagement::new(InstalledServiceManagement::new(
        environment,
        || ProcessHostSystem,
        HttpReleaseSource::from_environment,
        |location: &InstalledService<ProcessHostSystem>| Box::new(location.update_launcher()) as Box<dyn UpdateLauncher>,
    )))
}

/// 真的要更新時才建立啟動器。
struct DeferredLauncher<F: FnMut() -> Box<dyn UpdateLauncher>>(F);

impl<F: FnMut() -> Box<dyn UpdateLauncher>> UpdateLauncher for DeferredLauncher<F> {
    fn launch(&mut self) -> Result<(), String> {
        (self.0)().launch()
    }
}

/// 在 blocking 執行緒執行(檢查會連網路、執行已安裝的執行檔);不是安裝好的那份時回 `NotInstalled`。
async fn run<T: Send + 'static>(
    management: Option<ServiceManagement>,
    operation: impl FnOnce(&dyn HostServiceManagement) -> Result<T, UpdateError> + Send + 'static,
) -> Result<T, UpdateError> {
    let Some(ServiceManagement(management)) = management else {
        return Err(UpdateError::NotInstalled);
    };
    blocking(move || operation(management.as_ref())).await
}

/// `host_service.status`:另帶 `agents_working`,app 送更新前可以提醒。
pub(crate) async fn status<F: Future<Output = bool>>(
    management: Option<ServiceManagement>,
    request_id: String,
    agents_working: impl FnOnce() -> F,
) -> ServerMessage {
    match run(management, |management| management.status()).await {
        Ok(state) => status_result(request_id, state, agents_working().await),
        Err(update_error) => failure(request_id, update_error),
    }
}

/// `host_service.update`:不因 Agent 工作中而延後;啟動後以 `agents_working` 回報有沒有 Agent 在工作。
pub(crate) async fn update<F: Future<Output = bool>>(
    management: Option<ServiceManagement>,
    request_id: String,
    agents_working: impl FnOnce() -> F,
) -> ServerMessage {
    match run(management, |management| management.update_now()).await {
        Ok(launch @ UpdateLaunch::Started { .. }) => update_result(request_id, launch, Some(agents_working().await)),
        Ok(launch) => update_result(request_id, launch, None),
        Err(update_error) => failure(request_id, update_error),
    }
}

/// `host_service.set_auto_update`。
pub(crate) async fn set_auto_update(management: Option<ServiceManagement>, request_id: String, enabled: bool) -> ServerMessage {
    match run(management, move |management| management.set_auto_update(enabled)).await {
        Ok(()) => ServerMessage::HostServiceSetAutoUpdateResult(HostServiceSetAutoUpdateResult {
            request_id,
            auto_update: enabled,
        }),
        Err(update_error) => failure(request_id, update_error),
    }
}

/// `host_service.set_channel`:不認得的頻道值解碼成 `Unrecognized`(serde other),由這裡回 invalid_message。
pub(crate) async fn set_channel(management: Option<ServiceManagement>, request_id: String, channel: HostServiceChannel) -> ServerMessage {
    let Some(channel) = channel_of(channel) else {
        return error(Some(request_id), ErrorCode::InvalidMessage, "unrecognized update channel");
    };
    match run(management, move |management| management.set_channel(channel)).await {
        Ok(()) => ServerMessage::HostServiceSetChannelResult(HostServiceSetChannelResult {
            request_id,
            channel: protocol_channel(channel),
        }),
        Err(update_error) => failure(request_id, update_error),
    }
}

fn channel_of(channel: HostServiceChannel) -> Option<Channel> {
    match channel {
        HostServiceChannel::Stable => Some(Channel::Stable),
        HostServiceChannel::Beta => Some(Channel::Beta),
        HostServiceChannel::Unrecognized => None,
    }
}

fn protocol_channel(channel: Channel) -> HostServiceChannel {
    match channel {
        Channel::Stable => HostServiceChannel::Stable,
        Channel::Beta => HostServiceChannel::Beta,
    }
}

fn update_result(request_id: String, launch: UpdateLaunch, agents_working: Option<bool>) -> ServerMessage {
    let (outcome, from, to) = match launch {
        UpdateLaunch::Started { from, to } => (HostServiceUpdateOutcome::Started, from, to),
        UpdateLaunch::UpToDate { installed, latest } => (HostServiceUpdateOutcome::UpToDate, installed, latest),
    };
    ServerMessage::HostServiceUpdateResult(HostServiceUpdateResult {
        request_id,
        outcome,
        from_version: from.to_string(),
        to_version: to.to_string(),
        agents_working,
    })
}

fn status_result(request_id: String, state: HostServiceState, agents_working: bool) -> ServerMessage {
    let check = state.check;
    let update_available = check.update_available();
    let (Some(current), Some(auto_update)) = (check.installed, check.auto_update) else {
        return failure(request_id, UpdateError::NotInstalled);
    };
    let (latest_version, latest_error) = match check.latest {
        Ok(latest) => (Some(latest.to_string()), None),
        Err(error) => (None, Some(error.summary())),
    };
    ServerMessage::HostServiceStatusResult(HostServiceStatusResult {
        request_id,
        installed_version: current.to_string(),
        latest_version,
        latest_error,
        update_available,
        auto_update,
        channel: Some(protocol_channel(check.channel)),
        last_update: check.last_result.map(update_record),
        rolled_back: state.rolled_back.map(|version| version.to_string()),
        agents_working: Some(agents_working),
        updating: Some(state.updating),
    })
}

fn update_record(record: UpdateRecord) -> HostServiceUpdateRecord {
    let details = record.details;
    let (outcome, failure) = details.as_ref().map(|details| recorded_outcome(details.outcome)).unzip();
    let (id, to_version) = details.map(|details| (details.id, details.to_version)).unzip();
    HostServiceUpdateRecord {
        checked_at: rfc3339(record.checked_at),
        result: record.result,
        id,
        outcome,
        to_version: to_version.flatten(),
        failure: failure.flatten(),
    }
}

fn recorded_outcome(outcome: RecordedOutcome) -> (HostServiceUpdateRecordOutcome, Option<HostServiceUpdateFailure>) {
    let told = match outcome {
        RecordedOutcome::Started => HostServiceUpdateRecordOutcome::Started,
        RecordedOutcome::Updated => HostServiceUpdateRecordOutcome::Updated,
        RecordedOutcome::UpToDate => HostServiceUpdateRecordOutcome::UpToDate,
        RecordedOutcome::Deferred => HostServiceUpdateRecordOutcome::Deferred,
        RecordedOutcome::Skipped => HostServiceUpdateRecordOutcome::Skipped,
        RecordedOutcome::Failed(step) => return (HostServiceUpdateRecordOutcome::Failed, Some(failed_step(step))),
    };
    (told, None)
}

fn failed_step(step: FailedStep) -> HostServiceUpdateFailure {
    match step {
        FailedStep::Check => HostServiceUpdateFailure::CheckFailed,
        FailedStep::RateLimited => HostServiceUpdateFailure::RateLimited,
        FailedStep::Download => HostServiceUpdateFailure::DownloadFailed,
        FailedStep::Verify => HostServiceUpdateFailure::VerifyFailed,
        FailedStep::Install => HostServiceUpdateFailure::InstallFailed,
        FailedStep::Start => HostServiceUpdateFailure::StartFailed,
    }
}

fn failure(request_id: String, update_error: UpdateError) -> ServerMessage {
    let (code, message) = match update_error {
        UpdateError::NotInstalled => (
            ErrorCode::HostServiceNotInstalled,
            "this host service is not the installed copy, so it cannot be managed from the app".to_owned(),
        ),
        UpdateError::InProgress => (
            ErrorCode::UpdateInProgress,
            "another update of the host service is already in progress".to_owned(),
        ),
        other => (ErrorCode::UpdateFailed, other.summary()),
    };
    error(Some(request_id), code, &message)
}
