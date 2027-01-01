//! Purrdr 主機服務(ADR-0010)。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

mod accepted_requests;
mod agent_activation;
pub mod agent_activity;
mod agent_answers;
mod agent_arguments;
mod agent_controls;
mod agent_controls_switch;
mod agent_integration;
pub mod agent_kind;
pub mod agent_observer;
mod agent_pane;
mod agent_push;
pub mod agent_requests;
mod agent_sessions;
pub mod agent_setup;
pub mod agent_source;
mod agent_stop;
mod agent_stop_one;
pub mod agent_terminal;
mod antigravity_flow;
pub mod antigravity_hook;
pub(crate) mod antigravity_hooks;
pub mod antigravity_models;
mod antigravity_question;
pub mod antigravity_statusline;
mod antigravity_subagents;
pub mod antigravity_transcript;
pub mod antigravity_usage;
pub mod approval_completeness;
pub mod approval_preview;
mod atomic_file;
pub mod attention;
pub mod audit_log;
mod authorized_key;
pub mod auto_update;
mod background_agents;
mod claude_branch;
pub mod claude_cli;
mod claude_composer;
mod claude_delegation;
mod claude_fork;
pub mod claude_hook;
pub(crate) mod claude_hooks;
mod claude_live_session;
pub mod claude_transcript;
mod claude_usage;
mod cli_search;
pub(crate) mod codex_launcher;
pub mod codex_live;
mod codex_pane_title;
pub(crate) mod codex_profile;
mod codex_requests;
mod codex_subagents;
mod codex_title_setting;
pub mod codex_transcript;
pub mod codex_usage;
mod connection;
pub mod connection_transport;
pub mod conversation;
pub mod device_approval;
pub mod device_store;
mod direct_push;
mod directory_list;
pub mod file_replacement;
pub mod file_roots;
pub mod file_scope;
mod files_api;
mod files_download;
mod files_list;
mod files_mutate;
mod files_text;
pub mod files_transfer;
mod first_request_log;
mod folder_directory;
mod folder_upload;
pub mod folder_upload_policy;
mod follow;
mod git_changes;
pub mod grok_transcript;
pub mod herdr_cli;
pub mod herdr_client;
mod herdr_prompt;
pub mod herdr_setup;
mod herdr_snapshot;
pub mod herdr_socket;
pub mod herdr_source;
mod herdr_state;
pub(crate) mod herdr_theme;
pub mod herdr_update;
mod hook_events;
pub mod host_bridge;
pub mod host_files;
pub mod host_heartbeat;
mod host_id;
mod host_identity;
pub mod host_path_mentions;
mod host_policy;
mod host_probe;
mod http;
pub mod https;
pub mod install;
mod interpretation_diagnostics;
mod launch_options;
pub mod legacy_app;
pub mod login_shell;
pub mod management;
pub(crate) mod message_text;
pub mod tailscale;
pub use message_text::with_display_fields;
mod message_traits;
pub mod model_catalog;
pub mod model_display;
mod open_work;
pub mod orca;
mod pane_guard;
mod pane_lock;
mod pane_presence;
mod pane_screen;
mod pane_terminal;
mod permission_request;
pub mod pi_journal;
mod plan_usage;
mod process_tree;
pub mod prompter;
mod push_delivery;
mod push_plugin;
mod push_preview;
mod question_confirmation;
mod question_request;
mod question_result;
mod random_key;
pub mod rate_limit;
pub mod relay;
mod request_stream;
mod resident_models;
mod retired_journal;
mod running_output;
pub mod screen_agents;
mod screen_answer;
pub mod screen_preview;
pub mod screen_prompt;
pub mod screen_requests;
mod scrollback;
pub mod session_title;
mod shell_activity;
mod source_usage;
mod terminal_agent;
mod terminal_model;
mod terminal_prompt;
pub mod tool_display;
mod tool_output;
pub mod upload_list;
pub use purrdr_protocol as protocol;
pub use push_plugin::{PluginUpdate, PluginUpdater};
pub mod remote_management;
pub mod running_service;
pub mod service_log;
pub mod shutdown;
mod slash_list;
mod source_attention;
mod source_controls;
mod source_conversations;
mod source_creation;
mod source_requests;
mod source_terminal;
mod source_updates;
pub mod ssh_pairing;
pub mod state_directory;
mod structure_operations;
mod subscription_queue;
pub mod supervisor;
mod switch_observations;
pub mod terminal_close;
pub mod terminal_input;
mod terminal_keys;
mod text_format;
pub mod transcript;
mod transcript_context;
mod transcript_json;
mod transcript_reader;
pub mod transcript_reads;
mod transcript_session;
pub mod transport;
pub mod update;
pub mod update_push;
pub mod uploads;
pub mod usage_push;
mod version_command;
pub mod work_signal;
pub mod workflow_run;
mod workflow_script;
mod you_should_know;

mod service_main;
mod session_history;

use audit_log::AuditLog;
use device_store::DeviceStore;
use herdr_cli::HerdrCli;
use herdr_client::HerdrClient;
use herdr_socket::HerdrSocket;
pub use http::WEBSOCKET_PATH;
pub use service_main::run_service;

/// 主機服務的設定。位址固定是 127.0.0.1,對外由 `tailscale serve` 提供 HTTPS。
#[derive(Debug, Clone)]
pub struct HostServiceConfig {
    /// 0 表示由系統挑一個空的埠(測試用)。
    pub port: u16,
    pub herdr_socket: HerdrSocket,
    /// Pane 終端機與推播外掛代裝執行的 herdr CLI。
    pub herdr_cli: HerdrCli,
    /// 裝置、配對碼與稽核紀錄所在的資料夾。
    pub state_directory: PathBuf,
    pub heartbeat: Heartbeat,
    /// herdr 請求的逾時;預設 [`herdr_client::DEFAULT_REQUEST_TIMEOUT`]。
    pub herdr_request_timeout: Duration,
    /// `agents.list` 在清單讀到之後最多再等 herdr 版本多久。
    pub herdr_version_deadline: HerdrVersionDeadline,
    /// 對話紀錄所在的家目錄與設定目錄。
    pub transcripts: transcript::TranscriptEnvironment,
    /// 主機的暫存目錄(`TMPDIR`／`TEMP`);主機取檔放行 Agent 提到的暫存檔。
    pub temporary_directory: Option<PathBuf>,
    /// 從 app 管理主機服務(更新、自動更新);None 時 app 收到 host_service_not_installed。
    pub service_management: Option<remote_management::ServiceManagement>,
    /// 常駐的 Agent 觀察者(Send When Done 佇列);None 時不啟動(測試預設)。
    pub observer: Option<agent_observer::ObserverOptions>,
    /// Codex 方案用量執行的 codex。
    pub codex_cli: codex_usage::CodexCli,
    /// Claude 方案用量執行的 claude。
    pub claude_cli: claude_cli::ClaudeCli,
    /// agent.launch_options 列 Antigravity 的模型時執行的 agy。
    pub antigravity_models: antigravity_models::AntigravityModels,
    /// 權限請求等裝置回答的上限;逾時不放行，交還給 TUI。
    pub approval_wait: Duration,
    /// 提問回答送出後等對話紀錄出現結果的上限;逾時回「無法確認」。
    pub question_confirmation_wait: Duration,
    /// 登入 Shell(#208);正式執行用預設值，測試換掉程式與時鐘。
    pub login_shell: login_shell::LoginShellOptions,
    /// 待核准的新裝置通知核准裝置的推播(#205);測試換成記錄用的 transport。
    pub approval_push: device_approval::ApprovalPush,
    /// Codex 即時層(#206);測試縮短重試間隔。
    pub codex_live: codex_live::CodexLiveOptions,
    /// 中繼模式(#219)的對外縫與握手層;測試換成假 relay。主機身分金鑰存不了時不啟動中繼模式，也不宣告 `relay_mode`。
    pub relay: relay::RelayRuntime,
    pub orca: orca::OrcaOptions,
    pub agent_sources: Vec<std::sync::Arc<dyn agent_source::AgentSource>>,
    /// 啟用 Agent(#378)實際安裝與還原各項設定的執行器;None 時用系統的(正式執行),測試換成記錄呼叫的替身。
    pub agent_setup: Option<std::sync::Arc<dyn agent_setup::AgentSetupExecutor>>,
    /// 代為安裝與啟動 herdr(#432);正式用官方安裝程式,測試換成假腳本與暫存家目錄。
    pub herdr_setup: herdr_setup::HerdrSetupOptions,
    /// 背景工作的完成訊號(#354):觀察者、用量通知、登入 Shell、連線結束都在這裡記完成;測試用它等「做完了」再斷言。
    pub work_signal: work_signal::WorkSignal,
    /// TLS 對外監聽(ADR-0036)的綁定位址與重讀間隔;測試綁回送位址。
    pub https: https::HttpsOptions,
}

/// 預設埠(127.0.0.1 上)。
pub const DEFAULT_PORT: u16 = 47_820;

/// `agents.list` 的 herdr 版本是附帶資訊(#472):清單讀到後最多再等這麼久,到期就省略。
/// 呼叫一次回傳一個到期時完成的 future;測試換掉。
#[derive(Clone)]
pub struct HerdrVersionDeadline(pub std::sync::Arc<dyn Fn() -> futures_util::future::BoxFuture<'static, ()> + Send + Sync>);

impl std::fmt::Debug for HerdrVersionDeadline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HerdrVersionDeadline")
    }
}

impl Default for HerdrVersionDeadline {
    fn default() -> Self {
        HerdrVersionDeadline(std::sync::Arc::new(|| Box::pin(tokio::time::sleep(Duration::from_millis(500)))))
    }
}

/// WebSocket 心跳：每 `interval` 送一次 ping;`timeout` 內沒收到 app 的任何 frame(含 pong)就斷線。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    pub interval: Duration,
    pub timeout: Duration,
}

impl Default for Heartbeat {
    /// app 每 15 秒 ping 一次，所以 45 秒沒消息就算斷了。
    fn default() -> Self {
        Heartbeat {
            interval: Duration::from_secs(15),
            timeout: Duration::from_secs(45),
        }
    }
}

impl HostServiceConfig {
    /// 由命令列參數建立設定:`--port <埠>`、`--session <herdr session>`、`--state-dir <資料夾>`;其他參數一律拒絕。
    pub fn from_arguments(arguments: &[String], platform: herdr_socket::Platform, environment: &herdr_socket::SocketEnvironment) -> Result<Self, String> {
        let mut port = DEFAULT_PORT;
        let mut session = None;
        let mut state_directory = None;
        let mut remaining = arguments.iter();
        while let Some(argument) = remaining.next() {
            let mut value = || remaining.next().ok_or_else(|| format!("{argument} needs a value"));
            match argument.as_str() {
                "--port" => {
                    let text = value()?;
                    port = text.parse().map_err(|_| format!("invalid port: {text}"))?;
                }
                "--session" => session = Some(value()?.clone()),
                "--state-dir" => state_directory = Some(PathBuf::from(value()?)),
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        let herdr_socket =
            HerdrSocket::resolve(platform, session.as_deref(), environment).map_err(|error| format!("cannot resolve herdr socket: {error:?}"))?;
        let state_directory = state_directory
            .or_else(|| state_directory::resolve_state_directory(platform, environment))
            .ok_or("cannot find the home directory; pass --state-dir")?;
        Ok(HostServiceConfig {
            port,
            herdr_socket,
            herdr_cli: HerdrCli::search(session.as_deref()),
            state_directory,
            heartbeat: Heartbeat::default(),
            herdr_request_timeout: herdr_client::DEFAULT_REQUEST_TIMEOUT,
            herdr_version_deadline: HerdrVersionDeadline::default(),
            transcripts: transcript::TranscriptEnvironment::resolve(platform, environment),
            temporary_directory: Some(std::env::temp_dir()),
            service_management: crate::install::HostEnvironment::from_process()
                .ok()
                .and_then(remote_management::for_installed_copy),
            observer: Some(agent_observer::ObserverOptions::default()),
            codex_cli: codex_usage::CodexCli::search(),
            claude_cli: claude_cli::ClaudeCli::search(),
            antigravity_models: antigravity_models::AntigravityModels::search(),
            approval_wait: agent_requests::DEFAULT_WAIT,
            question_confirmation_wait: agent_requests::DEFAULT_CONFIRMATION_WAIT,
            login_shell: login_shell::LoginShellOptions::default(),
            approval_push: device_approval::ApprovalPush::default(),
            codex_live: codex_live::CodexLiveOptions::default(),
            relay: relay::RelayRuntime::default(),
            orca: orca::OrcaOptions {
                installation: orca::OrcaInstallation::on_this_host(),
                ..orca::OrcaOptions::default()
            },
            agent_sources: Vec::new(),
            agent_setup: None,
            herdr_setup: herdr_setup::HerdrSetupOptions::default(),
            work_signal: work_signal::WorkSignal::default(),
            https: https::HttpsOptions::default(),
        })
    }
}

/// 撤銷通知的緩衝;落後時各連線改為重新驗證權杖。
const REVOCATION_CHANNEL_CAPACITY: usize = 16;

/// 執行中的主機服務;drop 時停止接受新連線。
pub struct RunningHostService {
    local_addr: SocketAddr,
    accept_loop: tokio::task::JoinHandle<()>,
    /// 定期刪除超過 7 天的上傳檔;找不到家目錄時沒有。
    upload_cleanup: Option<tokio::task::JoinHandle<()>>,
    /// Agent 觀察者的常駐 task。
    observer: Option<tokio::task::JoinHandle<()>>,
    /// 主機心跳的常駐 task。
    host_heartbeat: Option<tokio::task::JoinHandle<()>>,
    codex_requests: Option<tokio::task::JoinHandle<()>>,
    /// 直接送推播的 lease;停止時收回，外掛才會立刻接回。
    lease: Option<direct_push::Lease>,
    /// 與服務共用 serial 鎖的外掛更新器(自動更新排程用)。
    plugin_updater: PluginUpdater,
    /// 待核准裝置作廢的定時掃描。
    approval_sweeper: tokio::task::JoinHandle<()>,
    /// 中繼模式的監督者(有設定 `relay` 才有)。
    relay_task: Option<tokio::task::JoinHandle<()>>,
    orca: orca::OrcaControl,
    orca_task: tokio::task::JoinHandle<()>,
    orca_source_task: tokio::task::JoinHandle<()>,
    _agent_source_watches: tokio::task::JoinSet<()>,
    /// TLS 對外監聽的重讀 task 與目前綁定的位址。
    https_task: tokio::task::JoinHandle<()>,
    https_listening: tokio::sync::watch::Receiver<Vec<SocketAddr>>,
    /// 連線共用的依賴(記憶體通道接進來時用)。
    context: http::ServiceContext,
    work_signal: work_signal::WorkSignal,
}

impl RunningHostService {
    /// 把為了手機改過尺寸的終端機還原;結束服務前呼叫。
    pub async fn restore_terminals(&self) {
        self.context.agent_sessions.restore_terminals().await;
    }

    /// 背景工作的完成訊號(#354);測試等它再斷言「沒有送出」。
    pub fn work_signal(&self) -> work_signal::WorkSignal {
        self.work_signal.clone()
    }

    /// TLS 對外監聽目前綁定的位址;沒有設定時是空的(測試用)。
    #[doc(hidden)]
    pub fn https_addresses(&self) -> Vec<SocketAddr> {
        self.https_listening.borrow().clone()
    }

    /// 等到 TLS 對外監聽有綁定位址(測試用)。
    #[doc(hidden)]
    pub async fn wait_for_https_listener(&self) -> Vec<SocketAddr> {
        let mut listening = self.https_listening.clone();
        let bound = listening.wait_for(|addresses| !addresses.is_empty()).await.expect("監聽 task 還在");
        bound.clone()
    }

    pub fn orca_state(&self) -> orca::OrcaState {
        self.orca.state()
    }

    /// 實際綁定的位址。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 更新前的忙碌檢查:問主機服務看得到的每個來源。要在 tokio runtime 裡呼叫。
    pub fn agent_activity(&self) -> agent_activity::HostAgentActivity {
        agent_activity::HostAgentActivity::of(self.context.agent_sessions.clone(), tokio::runtime::Handle::current())
    }

    /// 與服務自己處理安裝／移除共用同一把鎖的外掛更新器。
    pub fn plugin_updater(&self) -> PluginUpdater {
        self.plugin_updater.clone()
    }

    /// 以記憶體通道接上一條連線，協定與 WebSocket 相同。
    pub fn connect_in_memory(&self, device_token: Option<String>) -> transport::MemoryPeer {
        let (channel, peer) = transport::memory(transport::MEMORY_CHANNEL_CAPACITY);
        tokio::spawn(connection::serve(
            channel,
            self.context.clone(),
            device_token,
            connection_transport::ConnectionTransport::Https,
        ));
        peer
    }

    #[doc(hidden)]
    pub fn connect_websocket_in_memory(&self) -> tokio::io::DuplexStream {
        http::serve_in_memory(self.context.clone())
    }

    /// 一直執行到接受連線的迴圈結束(正式執行用)。
    pub async fn wait(&mut self) {
        let _ = (&mut self.accept_loop).await;
    }
}

impl Drop for RunningHostService {
    fn drop(&mut self) {
        self.accept_loop.abort();
        self.approval_sweeper.abort();
        self.https_task.abort();
        self.orca_task.abort();
        self.orca_source_task.abort();
        if let Some(relay_task) = &self.relay_task {
            relay_task.abort();
        }
        if let Some(upload_cleanup) = &self.upload_cleanup {
            upload_cleanup.abort();
        }
        if let Some(observer) = &self.observer {
            observer.abort();
        }
        if let Some(codex_requests) = &self.codex_requests {
            codex_requests.abort();
        }
        if let Some(host_heartbeat) = &self.host_heartbeat {
            host_heartbeat.abort();
        }
        if let Some(lease) = &self.lease {
            lease.retire();
        }
        // 主機服務結束時登入 Shell 全部結束(#208)。
        self.context.login_shells.shutdown();
    }
}

/// 綁定 127.0.0.1 並開始接受連線。
pub async fn start(mut config: HostServiceConfig) -> std::io::Result<RunningHostService> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", config.port)).await?;
    let local_addr = listener.local_addr()?;
    let log = service_log::ServiceLog::under(&config.state_directory);
    interpretation_diagnostics::install(log.clone());
    log.record(&format!("purrdr-host-service {} listening on http://{local_addr}", env!("CARGO_PKG_VERSION")));
    // 新資料夾在暫存目錄底下;舊的家目錄資料夾只清理。
    let uploads = config.temporary_directory.as_deref().map(uploads::UploadDirectory::under_temporary_directory);
    let upload_cleanup = {
        let directories: Vec<_> = uploads
            .iter()
            .cloned()
            .chain(config.transcripts.home.as_deref().map(uploads::UploadDirectory::legacy_under_home))
            .collect();
        (!directories.is_empty()).then(|| uploads::spawn_cleanup(directories, log.clone(), std::time::SystemTime::now))
    };
    let unfinished = file_replacement::Unfinished::under(&config.state_directory);
    if !unfinished.is_empty() {
        tokio::task::spawn_blocking(move || unfinished.tidy());
    }
    let socket_path = config.herdr_socket.path().to_owned();
    let herdr = HerdrClient::new(config.herdr_socket).with_request_timeout(config.herdr_request_timeout);
    let agent_state = herdr_state::HerdrState::new(herdr.clone())
        .with_codex_control_socket(codex_live::control_socket(&transcript::codex_home(&config.transcripts)))
        .with_claude_sessions(config.transcripts.clone())
        .with_work_signal(config.work_signal.clone());
    config.herdr_cli = config
        .herdr_cli
        .with_home(config.herdr_setup.home.clone())
        .with_interrupted_install(herdr_setup::interrupted_install(&config.herdr_setup));
    let push = push_plugin::PushPlugin::new(config.herdr_cli.clone(), config.transcripts.home.clone())
        .with_observer(config.observer.is_some())
        .with_herdr(herdr.clone());
    // 主機服務直接送 blocked／done 與維護 lease(raychiutw/purrdr.host#48):需要觀察者與家目錄。
    let plugin_updater = push.updater();
    let direct = config
        .observer
        .as_ref()
        .and(config.transcripts.home.as_deref())
        .map(|home| direct_push::DirectDelivery::new(push.clone(), home, &socket_path));
    let lease = direct.as_ref().map(direct_push::DirectDelivery::lease);
    // 主機心跳與睡眠回報(raychiutw/purrdr.host#99):同樣需要觀察者(正式執行)與家目錄。
    let host_heartbeat = config.observer.as_ref().and(config.transcripts.home.clone()).map(|home| {
        tokio::spawn(host_heartbeat::run(
            home,
            update_push::HttpPushTransport::default(),
            host_heartbeat::Schedule::default(),
            host_heartbeat::system_sleep_signals(),
        ))
    });
    let plan_usage = plan_usage::PlanUsage::new(config.claude_cli, config.codex_cli.clone(), &config.transcripts, config.work_signal.clone());
    let agent_requests = agent_requests::AgentRequests::default();
    let terminal_models = terminal_model::TerminalModels::default();
    let screen_requests = screen_requests::ScreenRequests::new(
        agent_state.clone(),
        agent_requests.clone(),
        config.observer.as_ref().map(|options| options.screen_pacing.clone()).unwrap_or_default(),
    );
    let herdr_source = herdr_source::HerdrSource::over(
        agent_state.clone(),
        config.herdr_cli.clone(),
        config.transcripts.clone(),
        &config.observer.clone().unwrap_or_default(),
    );
    let source_pushes = config
        .observer
        .as_ref()
        .zip(config.transcripts.home.clone())
        .map(|(options, home)| source_attention::SourcePushes::new(home, DeviceStore::new(&config.state_directory), options));
    let pane_locks = pane_lock::PaneLocks::default();
    let observer = config.observer.map(|options| {
        let observer = agent_observer::AgentObserver::load(&config.state_directory);
        let antigravity_questions = antigravity_flow::AntigravityQuestions::new(agent_state.clone(), agent_requests.clone(), config.transcripts.clone());
        let task = agent_observer::spawn(
            agent_state.clone(),
            observer.clone(),
            pane_locks.clone(),
            options,
            config.transcripts.home.clone(),
            direct,
            plan_usage.clone(),
            antigravity_questions,
            screen_requests.clone(),
            config.transcripts.clone(),
            resident_models::ResidentModels::new(config.herdr_cli.clone(), terminal_models.clone()),
            config.work_signal.clone(),
        );
        (observer, task)
    });
    // 方案用量改走 API(raychiutw/purrdr.host#141):舊的 status line 包裝在啟動時還原，使用者改過的不動。
    if let Some(home) = config.transcripts.home.clone()
        && let Err(failure) = claude_usage::ClaudeUsage::new(Some(home)).restore().await
    {
        log.record(&format!("the old Claude status line wrapper was not restored: {failure:?}"));
    }
    // Antigravity 的用量仍靠 status line(raychiutw/purrdr.host#142):app 裝的舊腳本換成這個執行檔。
    if let Some(home) = config.transcripts.home.clone()
        && let Err(failure) = antigravity_usage::AntigravityUsage::new(Some(home)).take_over_old_wrapper()
    {
        log.record(&format!("the old Antigravity status line wrapper was not taken over: {failure:?}"));
    }
    let host_id = host_id::load_or_create(&config.state_directory)
        .inspect_err(|error| log.record(&format!("host ID was not saved: {error}")))
        .ok();
    let host_identity = host_identity::load_or_create(&config.state_directory)
        .inspect_err(|error| log.record(&format!("host identity was not saved: {error}")))
        .ok()
        .map(std::sync::Arc::new);
    retired_journal::delete(&config.state_directory, &log);
    let audit = AuditLog::new(&config.state_directory);
    let devices = DeviceStore::new(&config.state_directory);
    if let Err(error) = devices.recover_authorized_transports(&audit) {
        log.record(&format!("cannot recover how the devices were paired: {error}"));
    }
    let approvals = device_approval::ApprovalHub::new(devices.clone(), audit.clone(), config.approval_push, config.transcripts.home.clone());
    if let Err(error) = approvals.withdraw_interrupted().await {
        log.record(&format!("relay pairings left by the previous run were not settled yet; retrying: {error}"));
    }
    let approval_sweeper = approvals.spawn_sweeper();
    let login_shells = login_shell::LoginShells::start(config.login_shell, audit.clone(), config.transcripts.home.clone(), config.work_signal.clone());
    {
        // 每次動到 Shell 與定期掃描都以裝置檔核對擁有者:已核准且未撤銷才算數;讀不到裝置檔不當成撤銷(同連線層)。
        let devices = devices.clone();
        login_shells.set_device_check(std::sync::Arc::new(move |device_id| match devices.devices() {
            Ok(all) => all
                .iter()
                .any(|device| device.device_id == device_id && device.revoked_at.is_none() && device.approval == device_store::Approval::Approved),
            Err(_) => true,
        }));
    }
    let mut relay_control = relay::RelayControl::new(&config.state_directory, host_identity.is_some());
    if let Some(interval) = config.relay.device_poll {
        relay_control = relay_control.checking_app_keys_every(interval);
    }
    let agent_setup = agent_setup::AgentSetup::new(
        &config.state_directory,
        config.agent_setup.unwrap_or_else(|| {
            std::sync::Arc::new(agent_setup::SystemAgentSetup::new(config.herdr_cli.clone(), config.transcripts.clone()).with_herdr(herdr.clone()))
        }),
        log.clone(),
    );
    // 最後一支啟用的裝置在沒人連線時被撤銷、背景還原又沒做完就重啟時,重啟後補還原(不等裝置連進來)。
    agent_setup.reconcile_in_background(&devices);
    let herdr_update = herdr_update::HerdrUpdate::new(herdr.clone(), config.herdr_cli.clone(), config.herdr_setup.clone());
    let herdr_setup = herdr_setup::HerdrSetup::new(herdr.clone(), config.herdr_cli.clone(), config.herdr_setup, config.state_directory.clone());
    let (orca, orca_task) = orca::supervisor::spawn(&config.state_directory, config.orca, log.clone());
    let (orca_source, orca_source_task) = orca::OrcaSource::start(&orca, &config.state_directory);
    config.agent_sources.push(orca_source);
    let (agent_sessions, agent_source_watches) = agent_sessions::AgentSessions::start(
        herdr_source,
        config.agent_sources,
        observer.as_ref().map(|(observer, _)| observer.clone()),
        pane_locks.clone(),
        source_pushes,
    );
    let agent_answers = agent_answers::AgentAnswers::new(agent_state.clone(), agent_requests.clone(), screen_requests, config.question_confirmation_wait);
    let context = http::ServiceContext {
        agent_setup,
        herdr_setup,
        herdr_update,
        herdr,
        agent_state,
        agent_sessions,
        observer: observer.as_ref().map(|(observer, _)| observer.clone()),
        push,
        herdr_cli: config.herdr_cli,
        plan_usage,
        slash_transcripts: slash_list::TranscriptCache::default(),
        antigravity_models: config.antigravity_models,
        devices,
        approvals,
        audit: audit.clone(),
        rejection_throttle: http::new_rejection_throttle(),
        pair_status_limiter: http::new_pair_status_limiter(),
        pair_reveal_limiter: http::new_pair_reveal_limiter(),
        log: log.clone(),
        heartbeat: config.heartbeat,
        herdr_version_deadline: config.herdr_version_deadline,
        uploads,
        files: host_files::FileAccessEnvironment {
            home: config.transcripts.home.clone(),
            temporary_directory: config.temporary_directory,
            state_directory: config.state_directory.clone(),
        },
        transcripts: config.transcripts,
        codex_live: config.codex_live,
        service_management: config.service_management,
        pane_locks,
        terminal_models,
        login_shells,
        accepted_requests: accepted_requests::AcceptedRequests::load(&config.state_directory),
        host_id,
        host_identity: host_identity.clone(),
        hook_token: hook_events::load_or_create_token(&config.state_directory)
            .inspect_err(|error| log.record(&format!("hook token was not saved: {error}")))
            .ok(),
        bridge_token: connection_transport::load_or_create_bridge_token(&config.state_directory)
            .inspect_err(|error| log.record(&format!("bridge token was not saved: {error}")))
            .ok(),
        live_connections: connection_transport::LiveConnections::default(),
        agent_answers,
        agent_requests,
        approval_wait: config.approval_wait,
        revocations: tokio::sync::broadcast::channel(REVOCATION_CHANNEL_CAPACITY).0,
        work_signal: config.work_signal.clone(),
        relay: relay_control,
        relay_pairing_guard: std::sync::Arc::new(relay::pairing_service::Guard::new(config.relay.pairing_clock.clone())),
        relay_pairing_poll: config.relay.device_poll.unwrap_or(relay::pairing_service::OUTCOME_POLL),
        hello_proof: None,
    };
    let relay_task = host_identity.as_ref().map(|identity| {
        let runtime = config.relay;
        let handshake = runtime.handshake.unwrap_or_else(|| relay::handshake::handshake(*identity.noise_secret()));
        let serving = context.clone();
        let accept: relay::session::Accept = std::sync::Arc::new(move |channel, token| {
            let serving = serving.clone();
            Box::pin(connection::serve(channel, serving, token, connection_transport::ConnectionTransport::Relay))
        });
        let pairing = context.clone();
        let pair: relay::session::PairAccept = std::sync::Arc::new(move |request, handshake_hash, link| {
            let pairing = pairing.clone();
            Box::pin(relay::pairing_service::serve(pairing, request, handshake_hash, link))
        });
        context.relay.spawn_with_pairing(runtime.backend, handshake, accept, pair, log.clone())
    });
    let codex_requests = codex_requests::spawn(&context);
    let (https_task, https_listening) = https::listener::spawn(context.clone(), config.https);
    let router = http::router(context.clone());
    let accept_log = log;
    let accept_loop = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await {
            accept_log.record(&format!("host service stopped: {error}"));
        }
    });
    Ok(RunningHostService {
        local_addr,
        accept_loop,
        upload_cleanup,
        observer: observer.map(|(_, task)| task),
        lease,
        plugin_updater,
        host_heartbeat,
        codex_requests,
        approval_sweeper,
        relay_task,
        orca,
        orca_task,
        orca_source_task,
        _agent_source_watches: agent_source_watches,
        https_task,
        https_listening,
        context,
        work_signal: config.work_signal,
    })
}
