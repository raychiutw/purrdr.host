//! 中繼模式的常駐監督者(raychiutw/purrdr.host#219、#331):有中繼配對設定才以主機中繼金鑰連上中繼服務並服務 app;
//! 斷線(平台回收、網路、ping 沒回應)以退避重連。沒有配對就完全不建立任何對外連線。
//! 所有等待都用 tokio 的時鐘，測試以暫停的時鐘推進，不真的等。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use super::link::{ConnectError, RelayConnector, WireOut};
use super::pairing::{Pairing, PairingStore};
use super::resume::ReplaySettings;
use super::session::{Accept, Handshake, PairAccept, SessionEnd, SessionSettings, refuse_pairing};
use super::sessions::SessionRegistry;
use super::usage::{Clock, DayUsage, UsageMeter};
use crate::service_log::ServiceLog;

/// 退避:第一次重連等 1 秒，之後每次加倍，上限 30 秒(ADR-0018:被回收的連線 1–8 秒內會重連得上)。
pub const BACKOFF_START: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// 連線維持這麼久才算穩定，退避歸零。
pub const STABLE_AFTER: Duration = Duration::from_secs(60);
/// 額度、金鑰被拒這類「重試也不會很快好」的錯誤，重試的間隔。
pub const LASTING_RETRY: Duration = Duration::from_secs(10 * 60);
/// 主機上的 `purrdr relay` 是另一個程序，每隔這麼久重讀一次配對檔。
pub const CONFIG_POLL: Duration = Duration::from_secs(10);
/// 連上後第一則訊息:app 金鑰清單(ADR-0032)。app 金鑰的核發在 #332,之前已核准的裝置都還沒有,所以送空清單。
const EMPTY_APP_KEYS: &str = r#"{"type":"app_keys","v":1,"keys":[]}"#;

/// 退避計時器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { next: BACKOFF_START }
    }
}

impl Backoff {
    /// 這次要等多久，並把下一次加倍(上限 `BACKOFF_MAX`)。
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(BACKOFF_MAX);
        delay
    }

    pub fn reset(&mut self) {
        *self = Backoff::default();
    }
}

/// 對外的縫:連中繼服務。
#[derive(Clone)]
pub struct RelayBackend {
    pub connector: Arc<dyn RelayConnector>,
}

impl std::fmt::Debug for RelayBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelayBackend").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayState {
    /// 沒有中繼配對金鑰:不連。
    NotConfigured,
    /// 這個主機服務沒有啟用中繼模式(端對端加密握手還沒接上):設了配對也不連。
    Disabled,
    /// 連線中。
    Connecting,
    /// 已連上中繼服務。
    Connected,
    /// 失敗，等退避時間後重試。
    Waiting,
}

impl RelayState {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayState::NotConfigured => "not_configured",
            RelayState::Disabled => "disabled",
            RelayState::Connecting => "connecting",
            RelayState::Connected => "connected",
            RelayState::Waiting => "waiting",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayStatus {
    pub state: RelayState,
    /// 最近一次失敗的錯誤碼(固定字串，不含憑證或任何內容)。
    pub last_error: Option<&'static str>,
    /// 目前連線中的 app 數。
    pub apps: usize,
    /// 今天(UTC)經中繼收到與送出的訊息數。
    pub usage: DayUsage,
    /// `usage` 的日期(UTC,`YYYY-MM-DD`)。
    pub usage_date: String,
}

struct Shared {
    enabled: bool,
    store: PairingStore,
    changed: Notify,
    status: Mutex<(RelayState, Option<&'static str>)>,
    apps: Arc<AtomicUsize>,
    usage: UsageMeter,
}

/// 中繼模式的控制把手:查狀態、通知配對檔改了。
#[derive(Clone)]
pub struct RelayControl {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RelayControl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelayControl").finish_non_exhaustive()
    }
}

/// 讀環境變數得到重送緩衝的上限;無效的值記一行 log 並改用預設。`spawn` 與 `spawn_with_pairing` 共用。
fn replay_settings_from_env(log: &ServiceLog) -> ReplaySettings {
    let (replay, ignored) = ReplaySettings::from_lookup(|name| std::env::var(name).ok());
    for name in ignored {
        log.record(&format!("{name} is not a valid value; using the default"));
    }
    replay
}

impl RelayControl {
    /// `enabled` 為 false(沒有啟用中繼模式)時狀態固定是 `Disabled`。
    pub fn new(state_directory: &std::path::Path, enabled: bool) -> Self {
        Self::with_clock(state_directory, enabled, Arc::new(std::time::SystemTime::now))
    }

    /// 同 `new`,用量的 UTC 日期改看指定的時鐘(測試用)。
    pub fn with_clock(state_directory: &std::path::Path, enabled: bool, clock: Clock) -> Self {
        RelayControl {
            shared: Arc::new(Shared {
                enabled,
                store: PairingStore::new(state_directory),
                changed: Notify::new(),
                status: Mutex::new((if enabled { RelayState::NotConfigured } else { RelayState::Disabled }, None)),
                apps: Arc::new(AtomicUsize::new(0)),
                usage: UsageMeter::new(state_directory, clock),
            }),
        }
    }

    /// 這個主機服務有沒有啟用中繼模式。
    pub fn enabled(&self) -> bool {
        self.shared.enabled
    }

    pub fn store(&self) -> &PairingStore {
        &self.shared.store
    }

    pub fn status(&self) -> RelayStatus {
        let (state, last_error) = *self.shared.status.lock().expect("未中毒");
        let (usage_date, usage) = self.shared.usage.today();
        RelayStatus {
            state,
            last_error,
            apps: self.shared.apps.load(Ordering::Relaxed),
            usage,
            usage_date,
        }
    }

    /// 配對剛被設定或移除:叫監督者馬上重讀。
    pub fn pairing_changed(&self) {
        self.shared.changed.notify_one();
    }

    fn set(&self, state: RelayState, error: Option<&'static str>) {
        *self.shared.status.lock().expect("未中毒") = (state, error);
    }

    /// 啟動監督者(常駐 task);重送緩衝的上限讀環境變數(`PURRDR_RELAY_REPLAY_BYTES`、`PURRDR_RELAY_REPLAY_SECONDS`)。
    pub fn spawn(&self, backend: RelayBackend, handshake: Handshake, accept: Accept, log: ServiceLog) -> tokio::task::JoinHandle<()> {
        let replay = replay_settings_from_env(&log);
        self.spawn_with_replay(backend, handshake, accept, log, replay)
    }

    /// 同 `spawn`,另外處理經中繼的配對請求(種類 11,ADR-0030);`spawn` 沒有配對處理端,會回 `pairing_unavailable`。
    pub fn spawn_with_pairing(
        &self,
        backend: RelayBackend,
        handshake: Handshake,
        accept: Accept,
        pair: PairAccept,
        log: ServiceLog,
    ) -> tokio::task::JoinHandle<()> {
        let replay = replay_settings_from_env(&log);
        self.start(backend, handshake, accept, pair, log, replay)
    }

    /// 同 `spawn`,但直接指定重送緩衝的上限(測試用)。
    pub fn spawn_with_replay(
        &self,
        backend: RelayBackend,
        handshake: Handshake,
        accept: Accept,
        log: ServiceLog,
        replay: ReplaySettings,
    ) -> tokio::task::JoinHandle<()> {
        self.start(backend, handshake, accept, refuse_pairing(), log, replay)
    }

    fn start(
        &self,
        backend: RelayBackend,
        handshake: Handshake,
        accept: Accept,
        pair: PairAccept,
        log: ServiceLog,
        replay: ReplaySettings,
    ) -> tokio::task::JoinHandle<()> {
        let supervisor = Supervisor {
            control: self.clone(),
            backend,
            settings: SessionSettings {
                handshake,
                accept,
                pair,
                log: log.clone(),
                registry: SessionRegistry::new(replay, log.clone()),
                apps: self.shared.apps.clone(),
                usage: self.shared.usage.clone(),
            },
            log,
            active: Mutex::new(None),
        };
        tokio::spawn(supervisor.run())
    }
}

struct Supervisor {
    control: RelayControl,
    backend: RelayBackend,
    settings: SessionSettings,
    log: ServiceLog,
    /// 目前連線的送出端:配對被移除或換掉時,在連線放掉前送空的 app 金鑰清單並關閉。
    active: Mutex<Option<mpsc::Sender<WireOut>>>,
}

/// 一次連線嘗試的結果。
struct Attempt {
    /// 失敗的錯誤碼;沒有表示連上過、之後正常結束。
    error: Option<&'static str>,
    lasting: bool,
    /// 連上之後維持了多久(沒連上是 None)。
    connected_for: Option<Duration>,
}

impl Supervisor {
    async fn run(self) {
        let mut backoff = Backoff::default();
        let mut warned_malformed = false;
        let mut warned_legacy = false;
        // 上一輪服務的配對:只有配對被移除或換成別份(ADR-0029)才結束保留中的 session;
        // 同內容的 `relay.install` 重送(例如營運者開通後重新安裝)只是叫我們馬上重連,session 要能接回。
        let mut previous: Option<Pairing> = None;
        loop {
            let pairing = match self.control.shared.store.load() {
                Ok(Some(pairing)) => pairing,
                Ok(None) => {
                    self.settings.registry.clear();
                    previous = None;
                    // 舊格式(後台發憑證時代)視為沒有設定;提示一次,請用設定碼重新設定。
                    if self.control.shared.store.is_legacy() {
                        if !std::mem::replace(&mut warned_legacy, true) {
                            self.log
                                .record("relay pairing file is in an old format; relay mode is off until it is set up again with a setup code");
                        }
                    } else {
                        warned_legacy = false;
                    }
                    self.control.set(RelayState::NotConfigured, None);
                    self.wait_for_change(None).await;
                    continue;
                }
                Err(_) => {
                    self.settings.registry.clear();
                    previous = None;
                    // 壞掉的配對檔當成沒有配對(不連);只記一次。
                    if !std::mem::replace(&mut warned_malformed, true) {
                        self.log.record("relay pairing file is malformed; relay mode is off");
                    }
                    self.control.set(RelayState::NotConfigured, None);
                    self.wait_for_change(None).await;
                    continue;
                }
            };
            warned_malformed = false;
            warned_legacy = false;
            if previous.as_ref() != Some(&pairing) {
                self.settings.registry.clear();
            }
            previous = Some(pairing.clone());
            backoff.reset();
            self.serve_pairing(&pairing, &mut backoff).await;
        }
    }

    /// 這份配對在用的期間:連線、斷線、退避、重連;配對檔改了(移除或換成別份)就回傳。
    async fn serve_pairing(&self, pairing: &Pairing, backoff: &mut Backoff) {
        let mut last_logged_error: Option<&'static str> = None;
        let work = async {
            loop {
                self.control.set(RelayState::Connecting, None);
                let attempt = self.attempt(pairing).await;
                if attempt.connected_for.is_some_and(|connected| connected >= STABLE_AFTER) {
                    backoff.reset();
                }
                let delay = if attempt.lasting { LASTING_RETRY } else { backoff.next_delay() };
                match attempt.error {
                    Some(code) => {
                        if last_logged_error.replace(code) != Some(code) {
                            self.log.record(&format!("relay connection failed: {code}"));
                        }
                    }
                    None => last_logged_error = None,
                }
                self.control.set(RelayState::Waiting, attempt.error);
                tokio::time::sleep(delay).await;
            }
        };
        tokio::select! {
            () = work => {}
            () = self.wait_for_change(Some(pairing)) => {}
        }
        self.leave_room();
    }

    /// 配對被移除或換掉:通知中繼服務清空 app 金鑰清單,再關閉連線(沒有連著就什麼都不做)。
    fn leave_room(&self) {
        let outgoing = self.active.lock().expect("未中毒").take();
        if let Some(outgoing) = outgoing {
            if outgoing.try_send(WireOut::Text(EMPTY_APP_KEYS.to_owned())).is_ok() {
                self.control.shared.usage.record_sent();
            }
            let _ = outgoing.try_send(WireOut::Close);
        }
        self.control.shared.usage.flush();
    }

    /// 等到配對檔和 `current` 不同(新增、移除或換掉);或使用者明確要求重新配對(`pairing_changed`,內容沒變)而目前正在退避等待:
    /// 例如重新安裝同一份配對,不該還等 10 分鐘。連線正常或正在連的時候忽略,不把健康的連線斷開。
    async fn wait_for_change(&self, current: Option<&Pairing>) {
        loop {
            let requested = tokio::select! {
                () = self.control.shared.changed.notified() => true,
                () = tokio::time::sleep(CONFIG_POLL) => false,
            };
            // 讀檔暫時失敗(另一個程序正在改寫等)不能當成「配對被移除」:保留原本的判斷,只有讀到 None 或不同的內容才算變了。
            match self.control.shared.store.load() {
                Ok(latest) if latest.as_ref() != current => return,
                Ok(_) | Err(_) => {}
            }
            if requested && current.is_some() && self.control.status().state == RelayState::Waiting {
                return;
            }
        }
    }

    async fn attempt(&self, pairing: &Pairing) -> Attempt {
        let link = match self.backend.connector.connect(pairing).await {
            Ok(link) => link,
            Err(error) => {
                return Attempt {
                    error: Some(error.code()),
                    lasting: ConnectError::is_lasting(&error),
                    connected_for: None,
                };
            }
        };
        // 連上的第一則訊息:app 金鑰清單(在此之前進來的 app 依房間存的舊清單判斷)。
        if link.outgoing.send(WireOut::Text(EMPTY_APP_KEYS.to_owned())).await.is_ok() {
            self.control.shared.usage.record_sent();
        } else {
            return Attempt {
                error: Some(ConnectError::Network.code()),
                lasting: false,
                connected_for: None,
            };
        }
        *self.active.lock().expect("未中毒") = Some(link.outgoing.clone());
        self.control.set(RelayState::Connected, None);
        self.log.record("relay connected");
        let connected_at = Instant::now();
        let end = super::session::run(link, &self.settings).await;
        let connected_for = connected_at.elapsed();
        self.active.lock().expect("未中毒").take();
        let (error, lasting) = match end {
            SessionEnd::PingTimeout => (Some("relay_ping_timeout"), false),
            // 4429:中繼服務說今天的額度用完(連線中途)。
            SessionEnd::Closed(Some(4429)) => (Some("relay_quota_exhausted"), true),
            SessionEnd::Closed(_) => (None, false),
        };
        self.log.record(&match end {
            SessionEnd::PingTimeout => "relay disconnected: ping timeout".to_owned(),
            SessionEnd::Closed(Some(code)) => format!("relay disconnected: closed with code {code}"),
            SessionEnd::Closed(None) => "relay disconnected".to_owned(),
        });
        Attempt {
            error,
            lasting,
            connected_for: Some(connected_for),
        }
    }
}
