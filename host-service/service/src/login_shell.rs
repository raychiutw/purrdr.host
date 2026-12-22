//! 登入 Shell(raychiutw/purrdr.host#208、ADR-0010)。
//!
//! 主機服務以 `portable-pty` 在 PTY 裡執行**主機使用者自己的登入 Shell**(Unix 是 `$SHELL -l`，Windows 見 [`ShellLookup`]),
//! 並持有它:app 只 attach／detach，斷線不結束 Shell，重連時以 headless model 的重播(#202)補輸出。
//!
//! 安全邊界(ADR-0010):
//! - **要執行什麼只由主機端決定**(`resolve` 與 [`LoginShellOptions`])，協定的 `shell.*` 訊息沒有程式、參數、環境、工作目錄欄位;
//!   app 能做的只有把按鍵 bytes 寫進 PTY。這個檔案是主機服務唯一以 PTY 執行子行程的地方(`tests/no_command_execution.rs` 守門)。
//! - 每個 Shell 屬於開它的裝置:別的裝置查不到、attach 不了、輸入不了、關不了(一律當成不存在)。每支裝置最多
//!   [`MAXIMUM_SHELLS_PER_DEVICE`] 個。授權(已核准、非唯讀)在連線層以 `x-write` 檢查，唯讀裝置開不了。
//! - 稽核只記開啟與關閉(誰、哪個 Shell、原因)，不記任何輸入輸出。輸出只存在記憶體，不落地。
//! - 沒有裝置 attach **且** [`IDLE_TIMEOUT`] 沒有輸出後結束(有輸出就重新計時;attach 中的沒有絕對壽命上限);手動關閉、Shell 自己結束、
//!   擁有者裝置被撤銷(`close_all`)、主機服務結束(或重啟)也結束。結束時連後代程序一起結束(`process_tree.rs`)。

use crate::work_signal::{RootKind, WorkSignal};
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::audit_log::{AuditEvent, AuditLog};
use crate::process_tree::ProcessTree;
use crate::terminal_model::{InputModes, Replay, TerminalModel};
use crate::text_format::hex;

/// 每支裝置同時開著的登入 Shell 上限。
pub const MAXIMUM_SHELLS_PER_DEVICE: usize = 3;
/// 沒有裝置 attach 後閒置多久結束。
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// 多久掃描一次(核對擁有者有沒有被撤銷、檢查閒置);與連線層重新驗證權杖的心跳間隔同量級。
const SWEEP_INTERVAL: Duration = Duration::from_secs(15);
/// 每個 Shell 的輸出事件緩衝(則數);app 收得比這慢就被放開(shell.detached),重新 attach 以重播補回。
const EVENT_BUFFER: usize = 1024;
/// 等待寫進 PTY 的輸入則數上限;滿了(Shell 不讀輸入)就丟掉新的輸入，不卡住連線。
const INPUT_BUFFER: usize = 256;
/// Shell 結束後等讀取執行緒把剩下的輸出讀完的時間(背景程序可能還握著 PTY，讀取不會結束)。
const OUTPUT_DRAIN: Duration = Duration::from_millis(500);
/// 關閉時先送終止訊號(Unix 是 SIGHUP);這麼久還沒結束再強制結束。
const KILL_ESCALATION: Duration = Duration::from_secs(3);
/// 記下後代程序的最短間隔(有輸入或輸出才記)。
const TRACK_INTERVAL: Duration = Duration::from_millis(250);
/// 主機服務結束時，送完終止訊號到強制結束之間的等待(同步等，所以要短)。
const SHUTDOWN_GRACE: Duration = Duration::from_millis(300);

/// 裝置被撤銷(或被拒、作廢)而結束 Shell 的原因(稽核與 `shell.closed` 都用它)。
pub const DEVICE_REVOKED: &str = "device_revoked";

/// 登入 Shell 的設定。正式執行用預設值;測試換掉程式(`/bin/sh` 加乾淨環境)與時鐘。
#[derive(Debug, Clone)]
pub struct LoginShellOptions {
    /// 要執行的程式;None 時依主機使用者環境決定([`ShellLookup`])。**只來自主機端設定，不來自 app。**
    pub program: Option<ShellProgram>,
    pub idle_timeout: Duration,
    pub sweep_interval: Duration,
    pub clock: ShellClock,
}

impl Default for LoginShellOptions {
    fn default() -> Self {
        LoginShellOptions {
            program: None,
            idle_timeout: IDLE_TIMEOUT,
            sweep_interval: SWEEP_INTERVAL,
            clock: ShellClock::system(),
        }
    }
}

/// 指定的 Shell 程式。
#[derive(Debug, Clone)]
pub struct ShellProgram {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    /// Some 時整個取代子行程的環境(不繼承主機服務的;測試用乾淨環境);None 時繼承主機服務的環境再補 `TERM` 等。
    pub environment: Option<Vec<(String, String)>>,
    pub directory: Option<PathBuf>,
}

/// 單調時鐘(從某個起點算起的經過時間);閒置判定用它，測試以 [`ManualShellClock`] 注入。
#[derive(Clone)]
pub struct ShellClock(Arc<dyn Fn() -> Duration + Send + Sync>);

impl ShellClock {
    pub fn system() -> ShellClock {
        let start = Instant::now();
        ShellClock(Arc::new(move || start.elapsed()))
    }

    pub fn now(&self) -> Duration {
        (self.0)()
    }
}

impl fmt::Debug for ShellClock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ShellClock")
    }
}

/// 手動推進的時鐘(測試用)。
#[derive(Clone, Default)]
pub struct ManualShellClock(Arc<AtomicU64>);

impl ManualShellClock {
    pub fn advance(&self, duration: Duration) {
        self.0.fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
    }

    pub fn clock(&self) -> ShellClock {
        let milliseconds = self.0.clone();
        ShellClock(Arc::new(move || Duration::from_millis(milliseconds.load(Ordering::SeqCst))))
    }
}

/// 主機平台(決定 Shell 的選法)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPlatform {
    Macos,
    Linux,
    Windows,
}

/// 從主機使用者的環境決定要跑哪個 Shell(全部是主機端的資訊，沒有任何一項來自 app)。
pub struct ShellLookup<'a> {
    pub platform: HostPlatform,
    /// `$SHELL`。launchd 與 systemd 起的服務常常沒有它。
    pub shell_variable: Option<String>,
    pub path: Vec<PathBuf>,
    /// `/etc/passwd` 的內容(Linux)。
    pub passwd: Option<String>,
    pub uid: Option<u32>,
    /// Windows 的 `%SystemRoot%` 與 `%ComSpec%`。
    pub system_root: Option<PathBuf>,
    pub command_interpreter: Option<PathBuf>,
    pub exists: &'a dyn Fn(&Path) -> bool,
}

impl ShellLookup<'_> {
    /// 程式與參數。Unix 一律是登入 Shell(`-l`);Windows 沒有登入 Shell 的概念，PowerShell 照預設載入使用者的 profile。
    ///
    /// Unix:`$SHELL`(絕對路徑且存在)→ passwd 裡這個使用者的 Shell(Linux)→ macOS 的 `/bin/zsh` → `/bin/sh`。
    /// Windows:`$SHELL`(Git Bash 等)→ PATH 上的 `pwsh.exe` → 內建的 Windows PowerShell → `%ComSpec%`(`cmd.exe`)。
    pub fn resolve(&self) -> (PathBuf, Vec<String>) {
        let login = vec!["-l".to_owned()];
        if let Some(shell) = self.shell_variable.as_deref().map(PathBuf::from)
            && shell.is_absolute()
            && (self.exists)(&shell)
        {
            return (shell, login);
        }
        if self.platform == HostPlatform::Windows {
            let powershell_arguments = vec!["-NoLogo".to_owned()];
            if let Some(found) = self
                .path
                .iter()
                .map(|directory| directory.join("pwsh.exe"))
                .find(|candidate| (self.exists)(candidate))
            {
                return (found, powershell_arguments);
            }
            let builtin = self
                .system_root
                .as_ref()
                .map(|root| root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"));
            if let Some(builtin) = builtin.filter(|candidate| (self.exists)(candidate)) {
                return (builtin, powershell_arguments);
            }
            return (self.command_interpreter.clone().unwrap_or_else(|| PathBuf::from("cmd.exe")), Vec::new());
        }
        if let (Some(passwd), Some(uid)) = (&self.passwd, self.uid) {
            let from_passwd = passwd
                .lines()
                .map(|line| line.split(':').collect::<Vec<_>>())
                .find(|fields| fields.len() >= 7 && fields[2].parse() == Ok(uid))
                .map(|fields| PathBuf::from(fields[6]))
                .filter(|shell| shell.is_absolute() && (self.exists)(shell));
            if let Some(shell) = from_passwd {
                return (shell, login);
            }
        }
        if self.platform == HostPlatform::Macos && (self.exists)(Path::new("/bin/zsh")) {
            return (PathBuf::from("/bin/zsh"), login);
        }
        (PathBuf::from("/bin/sh"), login)
    }
}

pub(crate) fn resolve_from_process() -> (PathBuf, Vec<String>) {
    let platform = if cfg!(windows) {
        HostPlatform::Windows
    } else if cfg!(target_os = "macos") {
        HostPlatform::Macos
    } else {
        HostPlatform::Linux
    };
    let exists = |path: &Path| path.is_file();
    ShellLookup {
        platform,
        shell_variable: std::env::var("SHELL").ok(),
        path: std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default(),
        passwd: (platform == HostPlatform::Linux).then(|| std::fs::read_to_string("/etc/passwd").ok()).flatten(),
        #[cfg(unix)]
        uid: Some(rustix::process::getuid().as_raw()),
        #[cfg(not(unix))]
        uid: None,
        system_root: std::env::var_os("SystemRoot").map(PathBuf::from),
        command_interpreter: std::env::var_os("ComSpec").map(PathBuf::from),
        exists: &exists,
    }
    .resolve()
}

/// 開 Shell 失敗的原因。
#[derive(Debug)]
pub enum OpenFailure {
    /// 這支裝置已有 [`MAXIMUM_SHELLS_PER_DEVICE`] 個。
    LimitReached,
    /// 啟動不了(找不到 Shell、PTY 開不了)。
    Spawn(String),
    /// 裝置已被撤銷(核對沒通過)。
    Revoked,
}

/// 不存在、已結束或不是這支裝置開的(刻意不區分)。
#[derive(Debug, PartialEq, Eq)]
pub struct NotFound;

/// `shell.list` 的一列。
#[derive(Debug, Clone)]
pub struct ShellSummary {
    pub shell_id: String,
    pub opened_at: SystemTime,
    pub attached: bool,
    pub columns: usize,
    pub rows: usize,
}

/// Shell 的事件:輸出(PTY 原樣的 bytes)、輸入模式變了(#209)與結束。
#[derive(Debug, Clone)]
pub enum ShellEvent {
    Output(Arc<[u8]>),
    /// 程式設定的輸入模式變了(DECCKM、Kitty 鍵盤旗標等);排在造成變動的那則輸出之後。
    InputModes(InputModes),
    Closed {
        reason: &'static str,
        exit_code: Option<i64>,
    },
}

/// 一次 attach:之後的事件從 `events` 讀;`guard` 活著才算 attached(drop 時扣掉，沒人 attach 就開始算閒置)。
pub struct Attachment {
    pub shell_id: String,
    pub events: broadcast::Receiver<ShellEvent>,
    pub guard: AttachGuard,
}

/// attach 的記帳;drop 就是 detach。
pub struct AttachGuard {
    session: Arc<Session>,
    clock: ShellClock,
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.session.state);
        state.attached = state.attached.saturating_sub(1);
        if state.attached == 0 {
            state.idle_since = self.clock.now();
        }
    }
}

struct State {
    model: TerminalModel,
    /// 上次推給 app 的輸入模式(與 model 目前的比，變了才推)。
    input_modes: InputModes,
    attached: usize,
    /// 最後一次變成沒人 attach 的時間(`attached` 為 0 時才有意義)。
    idle_since: Duration,
    /// 最後一次收到輸出的時間;有輸出就重新計閒置。
    last_output: Duration,
    finished: bool,
}

struct Session {
    id: String,
    owner: String,
    opened_at: SystemTime,
    state: Mutex<State>,
    events: broadcast::Sender<ShellEvent>,
    input: SyncSender<Vec<u8>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
    /// PTY 從端的終端機名稱(`ttys005`、`pts/3`;`ps` 的 tty 欄位格式)。結束時用它找出還掛在這個終端機上的程序。
    tty: Option<String>,
    /// 程序已被回收(之後不能再對 pid 送訊號)。
    exited: AtomicBool,
    /// 輸入或輸出的次數;記錄程序樹的執行緒看它有沒有變動,閒置的 Shell 不用再查程序表。
    activity: AtomicU64,
    /// Shell 還活著時定期記下的後代程序。Shell 自己結束後它們的 tty 變成 `??`、親子關係也被 init 接手,事後再也找不到(#208)。
    known_tree: Mutex<ProcessTree>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Inner {
    program: Option<ShellProgram>,
    home: Option<PathBuf>,
    idle_timeout: Duration,
    clock: ShellClock,
    audit: AuditLog,
    /// 完成訊號(#354):每個輸出分塊處理完記一筆 `shell_output`,記錄後代程序的每一輪記一筆 `shell_track`。
    signal: WorkSignal,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    sweeper: Mutex<Option<JoinHandle<()>>>,
    device_check: Mutex<Option<DeviceCheck>>,
}

/// 「這支裝置現在還是已核准、未撤銷」的核對(由主機服務以裝置檔實作)。
pub type DeviceCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 全主機共用的登入 Shell 登錄處。
#[derive(Clone)]
pub struct LoginShells {
    inner: Arc<Inner>,
}

impl LoginShells {
    /// 建立並啟動閒置掃描(要在 tokio runtime 裡呼叫)。
    pub fn start(options: LoginShellOptions, audit: AuditLog, home: Option<PathBuf>, signal: WorkSignal) -> LoginShells {
        let shells = LoginShells {
            inner: Arc::new(Inner {
                program: options.program,
                home,
                idle_timeout: options.idle_timeout,
                clock: options.clock,
                audit,
                signal,
                sessions: Mutex::new(HashMap::new()),
                sweeper: Mutex::new(None),
                device_check: Mutex::new(None),
            }),
        };
        let sweeping = shells.clone();
        let interval = options.sweep_interval;
        let sweeper = tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                sweeping.sweep();
            }
        });
        *lock(&shells.inner.sweeper) = Some(sweeper);
        shells
    }

    /// 設定裝置核對(沒設定就不核對)。
    pub fn set_device_check(&self, check: DeviceCheck) {
        *lock(&self.inner.device_check) = Some(check);
    }

    /// 結束 `device_id` 開的所有 Shell(撤銷、被拒、作廢):終止程序、釋放、稽核寫 `reason`。回傳結束了幾個。
    pub fn close_all(&self, device_id: &str, reason: &'static str) -> usize {
        let owned: Vec<Arc<Session>> = lock(&self.inner.sessions)
            .values()
            .filter(|session| session.owner == device_id)
            .cloned()
            .collect();
        let mut closed = 0;
        for session in owned {
            if self.finish(&session, reason, None) {
                Self::terminate(&session);
                closed += 1;
            }
        }
        closed
    }

    /// 每次動到 PTY 之前核對裝置;沒通過就結束它所有的 Shell。撤銷與下一個動作之間因此沒有空窗。
    fn authorized(&self, device_id: &str) -> bool {
        let check = lock(&self.inner.device_check).clone();
        match check {
            Some(check) if !check(device_id) => {
                self.close_all(device_id, DEVICE_REVOKED);
                false
            }
            _ => true,
        }
    }

    /// 為 `device_id` 開一個登入 Shell,並由呼叫者(開它的連線)attach。
    pub fn open(&self, device_id: &str, columns: usize, rows: usize) -> Result<Attachment, OpenFailure> {
        if !self.authorized(device_id) {
            return Err(OpenFailure::Revoked);
        }
        let mut sessions = lock(&self.inner.sessions);
        if sessions.values().filter(|session| session.owner == device_id).count() >= MAXIMUM_SHELLS_PER_DEVICE {
            return Err(OpenFailure::LimitReached);
        }
        let (session, events) = self.spawn(device_id, columns, rows).map_err(|error| OpenFailure::Spawn(error.to_string()))?;
        sessions.insert(session.id.clone(), session.clone());
        // 在放開登錄處的鎖之前記:Shell 立刻結束時，結束的稽核(要等這把鎖)不會排在開啟之前。
        self.inner.audit.record(
            AuditEvent::Shell {
                device_id: device_id.to_owned(),
                shell_id: session.id.clone(),
                action: "opened",
                reason: None,
            },
            SystemTime::now(),
        );
        drop(sessions);
        Ok(self.attachment(&session, events))
    }

    /// 接上 `device_id` 開的 Shell:在同一個臨界區取得重播與訂閱，之後的輸出不漏不重。`size` 有給時先調整尺寸。
    pub fn attach(&self, device_id: &str, shell_id: &str, size: Option<(usize, usize)>) -> Result<(Replay, Attachment), NotFound> {
        if !self.authorized(device_id) {
            return Err(NotFound);
        }
        let session = self.owned(device_id, shell_id)?;
        let mut state = lock(&session.state);
        if state.finished {
            return Err(NotFound);
        }
        if let Some((columns, rows)) = size {
            Self::resize_locked(&session, &mut state, columns, rows);
        }
        let replay = state.model.replay();
        let events = session.events.subscribe();
        state.attached += 1;
        drop(state);
        Ok((replay, self.attachment(&session, events)))
    }

    /// 這支裝置開的、還在跑的 Shell(別的裝置開的不在裡面)。
    pub fn list(&self, device_id: &str) -> Vec<ShellSummary> {
        self.reap_idle();
        let sessions: Vec<Arc<Session>> = lock(&self.inner.sessions)
            .values()
            .filter(|session| session.owner == device_id)
            .cloned()
            .collect();
        let mut summaries: Vec<ShellSummary> = sessions
            .iter()
            .filter_map(|session| {
                let state = lock(&session.state);
                let (columns, rows) = state.model.size();
                (!state.finished).then(|| ShellSummary {
                    shell_id: session.id.clone(),
                    opened_at: session.opened_at,
                    attached: state.attached > 0,
                    columns,
                    rows,
                })
            })
            .collect();
        summaries.sort_by(|left, right| (left.opened_at, &left.shell_id).cmp(&(right.opened_at, &right.shell_id)));
        summaries
    }

    /// 把按鍵 bytes 寫進 PTY(原樣，不是指令字串)。Shell 不讀輸入、緩衝滿了時丟掉。
    pub fn input(&self, device_id: &str, shell_id: &str, bytes: Vec<u8>) -> Result<(), NotFound> {
        if !self.authorized(device_id) {
            return Err(NotFound);
        }
        let session = self.owned(device_id, shell_id)?;
        session.activity.fetch_add(1, Ordering::Relaxed);
        let _ = session.input.try_send(bytes);
        Ok(())
    }

    /// 改 PTY 與 model 的格數。
    pub fn resize(&self, device_id: &str, shell_id: &str, columns: usize, rows: usize) -> Result<(), NotFound> {
        if !self.authorized(device_id) {
            return Err(NotFound);
        }
        let session = self.owned(device_id, shell_id)?;
        let mut state = lock(&session.state);
        if state.finished {
            return Err(NotFound);
        }
        Self::resize_locked(&session, &mut state, columns, rows);
        Ok(())
    }

    /// 手動關閉:終止 Shell 的程序並釋放。
    pub fn close(&self, device_id: &str, shell_id: &str) -> Result<(), NotFound> {
        let session = self.owned(device_id, shell_id)?;
        if self.finish(&session, "closed", None) {
            Self::terminate(&session);
        }
        Ok(())
    }

    /// 主機服務結束:全部結束，停掉閒置掃描。
    pub fn shutdown(&self) {
        if let Some(sweeper) = lock(&self.inner.sweeper).take() {
            sweeper.abort();
        }
        let sessions: Vec<Arc<Session>> = lock(&self.inner.sessions).values().cloned().collect();
        // 主機服務程序可能緊接著就結束，背景執行緒的升級來不及跑:全部先送終止訊號，短暫等待後在這裡同步強制結束。
        let mut trees = Vec::new();
        for session in sessions {
            if self.finish(&session, "shutdown", None) {
                let tree = Self::hang_up(&session);
                trees.push((session, tree));
            }
        }
        if !trees.is_empty() {
            std::thread::sleep(SHUTDOWN_GRACE);
            for (session, tree) in &trees {
                Self::force_kill(session, tree);
            }
        }
    }

    /// 定期掃描:(1) 擁有者已被撤銷的裝置(主機上的 `purrdr revoke` 是另一個程序，裝置沒連線時沒有連線層能發現)結束它所有的
    /// Shell;(2) 沒有裝置 attach **且** 閒置滿 `idle_timeout` 的結束。閒置從「最後一次沒人 attach」與「最後一次有輸出」較晚的算起，
    /// 所以沒人看但還在輸出的長指令不會被收。
    fn sweep(&self) {
        let mut owners: Vec<String> = lock(&self.inner.sessions).values().map(|session| session.owner.clone()).collect();
        owners.sort();
        owners.dedup();
        for owner in owners {
            self.authorized(&owner);
        }
        self.reap_idle();
    }

    /// 結束沒有裝置 attach 且閒置滿 `idle_timeout` 的 Shell。定期掃描與 `list` 都先做這件事:列出來的一定是已經判斷過閒置的,
    /// 所以測試推進時鐘後直接 `list` 就看得到結果,不必等下一輪掃描(#354)。
    ///
    /// 授權順序:結束的集合只由「沒人 attach 且已超時」決定,與請求者無關,也正是下一輪掃描會結束的那批;所以不必先對請求者授權。
    /// 呼叫端(`shell.list`)本來就在連線驗證裝置權杖之後才進來,且 `list` 只回請求者自己的 Shell(見 ADR-0010)。
    fn reap_idle(&self) {
        let now = self.inner.clock.now();
        let idle: Vec<Arc<Session>> = lock(&self.inner.sessions)
            .values()
            .filter(|session| {
                let state = lock(&session.state);
                let quiet_since = state.idle_since.max(state.last_output);
                !state.finished && state.attached == 0 && now.saturating_sub(quiet_since) >= self.inner.idle_timeout
            })
            .cloned()
            .collect();
        for session in idle {
            if self.finish(&session, "idle", None) {
                Self::terminate(&session);
            }
        }
    }

    fn attachment(&self, session: &Arc<Session>, events: broadcast::Receiver<ShellEvent>) -> Attachment {
        Attachment {
            shell_id: session.id.clone(),
            events,
            guard: AttachGuard {
                session: session.clone(),
                clock: self.inner.clock.clone(),
            },
        }
    }

    /// 找 `device_id` 開的 Shell;不是它開的與不存在一樣回 `NotFound`。
    fn owned(&self, device_id: &str, shell_id: &str) -> Result<Arc<Session>, NotFound> {
        lock(&self.inner.sessions)
            .get(shell_id)
            .filter(|session| session.owner == device_id)
            .cloned()
            .ok_or(NotFound)
    }

    fn resize_locked(session: &Session, state: &mut State, columns: usize, rows: usize) {
        state.model.resize(columns, rows);
        let (columns, rows) = state.model.size();
        let size = PtySize {
            rows: rows as u16,
            cols: columns as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        let _ = lock(&session.master).resize(size);
    }

    /// 標記結束(只有第一次有效):移出登錄處、寫稽核、**最後**才通知 attach 的連線。回傳是不是這次標記的。
    /// 通知排在最後:收到 `shell.closed` 的 app(與測試)馬上去查名額或稽核時，兩者都已經是結束後的樣子。
    fn finish(&self, session: &Arc<Session>, reason: &'static str, exit_code: Option<i64>) -> bool {
        {
            let mut state = lock(&session.state);
            if state.finished {
                return false;
            }
            state.finished = true;
        }
        lock(&self.inner.sessions).remove(&session.id);
        self.inner.audit.record(
            AuditEvent::Shell {
                device_id: session.owner.clone(),
                shell_id: session.id.clone(),
                action: "closed",
                reason: Some(reason),
            },
            SystemTime::now(),
        );
        let _ = session.events.send(ShellEvent::Closed { reason, exit_code });
        true
    }

    /// 終止 Shell **與它所有的後代程序**:先送終止訊號(Unix 是對 Shell、它的行程群組與每個後代送 SIGHUP;Windows 是
    /// TerminateProcess,見 [`ProcessTree`] 的說明),過了 [`KILL_ESCALATION`] 還在的再 SIGKILL。
    /// 只殺 Shell 自己的話，前景的長指令、`nohup` 與 `disown` 的工作(不理 SIGHUP、已不歸 Shell 管)會留在主機上。
    fn terminate(session: &Arc<Session>) {
        let tree = Self::hang_up(session);
        let session = session.clone();
        std::thread::spawn(move || {
            std::thread::sleep(KILL_ESCALATION);
            Self::force_kill(&session, &tree);
        });
    }

    /// Shell 還活著時,有輸入或輸出就(最多每 [`TRACK_INTERVAL`] 一次)重新記下它的後代程序,結束時才找得到握著 PTY 的背景工作。
    /// 閒置的 Shell 不查程序表;Shell 剛啟動的工作若在一個間隔內就跟著 Shell 一起結束,可能來不及記到(已知限制,ADR-0010)。
    fn track_descendants(session: &Arc<Session>, signal: &WorkSignal) {
        if !cfg!(unix) {
            return;
        }
        let session = session.clone();
        let signal = signal.clone();
        std::thread::spawn(move || {
            let mut seen = u64::MAX;
            while !session.exited.load(Ordering::SeqCst) {
                // 一輪(看活動有沒有變、必要時記下程序樹)做完才算一筆 `shell_track`。
                let round = signal.begin(RootKind::ShellTrack);
                let activity = session.activity.load(Ordering::Relaxed);
                if activity != seen {
                    seen = activity;
                    let tree = ProcessTree::snapshot(session.pid, session.tty.as_deref());
                    lock(&session.known_tree).replace_unless_empty(tree);
                }
                round.finish();
                std::thread::sleep(TRACK_INTERVAL);
            }
            // Shell 結束後才收尾:一次還在進行中的快照(系統忙時 `ps` 可能比 Shell 的結束還慢)要先存進來,不能漏掉。
            Self::terminate_leftovers(&session);
        });
    }

    /// Shell 已結束(自行 `exit` 或被關閉):握著 PTY 的背景工作與 `nohup` 工作要一起清掉(#208),否則它們不死,
    /// 讀取執行緒拿不到 EOF,會一直握著 session(master fd 與終端機模型)。對事先記下的後代程序送終止訊號,過了 [`KILL_ESCALATION`] 還在的再 SIGKILL。
    /// Shell 的 pid 已被回收(可能已是別人的),所以程序樹不含它,也不對它的行程群組送訊號。
    fn terminate_leftovers(session: &Arc<Session>) {
        let mut tree = ProcessTree::empty();
        tree.absorb(std::mem::replace(&mut *lock(&session.known_tree), ProcessTree::empty()));
        // 記錄可能是一陣子前的:只對現在還在跑、啟動時間相同的後代送訊號,已結束或 pid 被重用的不碰。
        let tree = tree.without_shell().still_running();
        tree.hang_up();
        std::thread::spawn(move || {
            std::thread::sleep(KILL_ESCALATION);
            tree.kill(false);
        });
    }

    /// 記下程序樹,對 Shell 與後代送終止訊號。
    fn hang_up(session: &Session) -> ProcessTree {
        // Shell 已被回收(`exited`)而 `finish` 還沒跑完的空檔(最多 OUTPUT_DRAIN)裡被關閉:它的 pid 可能已是別的程序,
        // 不能再對它或它的行程群組送訊號(同 `force_kill`),只處理後代。
        let shell_unreaped = !session.exited.load(Ordering::SeqCst);
        let tree = ProcessTree::snapshot(session.pid.filter(|_| shell_unreaped), session.tty.as_deref());
        if shell_unreaped {
            let _ = lock(&session.killer).kill();
        }
        tree.hang_up();
        tree
    }

    /// 強制結束還在的。Shell 已被回收(`exited`)就不再對它的 pid 送(pid 可能已是別人的)。
    fn force_kill(session: &Session, tree: &ProcessTree) {
        tree.kill(!session.exited.load(Ordering::SeqCst));
    }

    /// 開 PTY、啟動 Shell,並啟動讀輸出、寫輸入與等結束的執行緒。
    /// 回傳的接收端在啟動執行緒之前訂閱，開頭的輸出(提示字元)不會漏掉;一開始就算 attach 一次。
    fn spawn(&self, device_id: &str, columns: usize, rows: usize) -> std::io::Result<(Arc<Session>, broadcast::Receiver<ShellEvent>)> {
        let model = TerminalModel::clamped(columns, rows);
        let input_modes = model.input_modes();
        let (columns, rows) = model.size();
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: rows as u16,
                cols: columns as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(std::io::Error::other)?;
        let program = self.inner.program.clone().unwrap_or_else(|| {
            let (program, arguments) = resolve_from_process();
            ShellProgram {
                program,
                arguments,
                environment: None,
                directory: self.inner.home.clone(),
            }
        });
        let mut command = CommandBuilder::new(&program.program);
        command.args(&program.arguments);
        match &program.environment {
            Some(environment) => {
                command.env_clear();
                for (key, value) in environment {
                    command.env(key, value);
                }
            }
            None => {
                command.env("TERM", "xterm-256color");
                command.env("COLORTERM", "truecolor");
                command.env("SHELL", &program.program);
                // 主機服務自己的設定(測試用的覆寫等)不帶進使用者的 Shell。
                for (key, _) in std::env::vars_os() {
                    if key.to_string_lossy().starts_with("PURRDR_") {
                        command.env_remove(key);
                    }
                }
            }
        }
        if let Some(directory) = &program.directory {
            command.cwd(directory);
        }
        // `tty_name` 只有 Unix 有(Windows ConPTY 沒有 tty 名稱，`process_tree.rs` 在 Windows 也不清後代)。
        #[cfg(unix)]
        let tty = pair.master.tty_name().map(|name| name.to_string_lossy().trim_start_matches("/dev/").to_owned());
        #[cfg(not(unix))]
        let tty: Option<String> = None;
        let mut child = pair.slave.spawn_command(command).map_err(std::io::Error::other)?;
        // 主機服務這邊不能再握著 slave，否則 Shell 結束時讀不到 EOF。
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(std::io::Error::other)?;
        let mut writer = pair.master.take_writer().map_err(std::io::Error::other)?;
        let (events, first_events) = broadcast::channel(EVENT_BUFFER);
        let (input, input_queue) = mpsc::sync_channel::<Vec<u8>>(INPUT_BUFFER);
        let mut id_bytes = [0u8; 12];
        getrandom::fill(&mut id_bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
        let session = Arc::new(Session {
            id: hex(&id_bytes),
            owner: device_id.to_owned(),
            opened_at: SystemTime::now(),
            state: Mutex::new(State {
                model,
                input_modes,
                attached: 1,
                idle_since: self.inner.clock.now(),
                last_output: self.inner.clock.now(),
                finished: false,
            }),
            events,
            input,
            master: Mutex::new(pair.master),
            killer: Mutex::new(child.clone_killer()),
            pid: child.process_id(),
            tty,
            exited: AtomicBool::new(false),
            activity: AtomicU64::new(0),
            known_tree: Mutex::new(ProcessTree::empty()),
        });
        Self::track_descendants(&session, &self.inner.signal);

        std::thread::spawn(move || {
            for bytes in input_queue {
                if writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });
        let (output_done, output_finished) = mpsc::channel::<()>();
        let reading = session.clone();
        let clock = self.inner.clock.clone();
        let signal = self.inner.signal.clone();
        std::thread::spawn(move || {
            let _output_done = output_done;
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let chunk = signal.begin(RootKind::ShellOutput);
                        reading.activity.fetch_add(1, Ordering::Relaxed);
                        let bytes = &buffer[..count];
                        // 模型更新與廣播在同一個臨界區:attach 的「重播加訂閱」才不會漏掉或重複。
                        let mut state = lock(&reading.state);
                        state.model.feed_raw(bytes);
                        state.last_output = clock.now();
                        let _ = reading.events.send(ShellEvent::Output(Arc::from(bytes)));
                        let modes = state.model.input_modes();
                        if modes != state.input_modes {
                            state.input_modes = modes;
                            let _ = reading.events.send(ShellEvent::InputModes(modes));
                        }
                        drop(state);
                        chunk.finish();
                    }
                }
            }
        });
        let waiting = session.clone();
        let shells = self.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            waiting.exited.store(true, Ordering::SeqCst);
            // 讓剩下的輸出先送完，再通知結束。
            let _ = output_finished.recv_timeout(OUTPUT_DRAIN);
            let exit_code = status.ok().map(|status| i64::from(status.exit_code()));
            shells.finish(&waiting, "exited", exit_code);
        });
        Ok((session, first_events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(platform: HostPlatform, exists: &'a dyn Fn(&Path) -> bool) -> ShellLookup<'a> {
        ShellLookup {
            platform,
            shell_variable: None,
            path: vec![PathBuf::from("/opt/bin"), PathBuf::from("/usr/bin")],
            passwd: None,
            uid: Some(501),
            system_root: Some(PathBuf::from("/windows")),
            command_interpreter: Some(PathBuf::from("/windows/System32/cmd.exe")),
            exists,
        }
    }

    #[cfg(unix)] // 路徑 `/usr/...` 在 Windows 不是絕對路徑，Windows 另走 cmd.exe
    #[test]
    fn unix_prefers_the_shell_variable_as_a_login_shell() {
        let exists = |path: &Path| path == Path::new("/usr/local/bin/fish");
        let mut lookup = lookup(HostPlatform::Macos, &exists);
        lookup.shell_variable = Some("/usr/local/bin/fish".into());

        assert_eq!(lookup.resolve(), (PathBuf::from("/usr/local/bin/fish"), vec!["-l".to_owned()]));
    }

    #[test]
    fn unix_ignores_a_shell_variable_that_is_relative_or_missing() {
        let exists = |_: &Path| false;
        for value in ["zsh", "/nonexistent/shell", ""] {
            let mut lookup = lookup(HostPlatform::Linux, &exists);
            lookup.shell_variable = Some(value.into());
            assert_eq!(lookup.resolve().0, PathBuf::from("/bin/sh"), "{value:?}");
        }
    }

    #[cfg(unix)] // 路徑 `/usr/...` 在 Windows 不是絕對路徑，Windows 另走 cmd.exe
    #[test]
    fn linux_without_a_shell_variable_uses_the_passwd_entry_of_the_current_user() {
        let exists = |path: &Path| path == Path::new("/usr/bin/zsh");
        let mut lookup = lookup(HostPlatform::Linux, &exists);
        lookup.passwd = Some("root:x:0:0:root:/root:/bin/bash\nray:x:501:501::/home/ray:/usr/bin/zsh\n".into());

        assert_eq!(lookup.resolve(), (PathBuf::from("/usr/bin/zsh"), vec!["-l".to_owned()]));
    }

    #[test]
    fn macos_without_a_shell_variable_falls_back_to_zsh_then_sh() {
        let with_zsh = |path: &Path| path == Path::new("/bin/zsh");
        assert_eq!(lookup(HostPlatform::Macos, &with_zsh).resolve().0, PathBuf::from("/bin/zsh"));
        let without = |_: &Path| false;
        assert_eq!(lookup(HostPlatform::Macos, &without).resolve().0, PathBuf::from("/bin/sh"));
    }

    #[test]
    fn windows_prefers_pwsh_then_windows_powershell_then_cmd() {
        let everything = |_: &Path| true;
        let (program, arguments) = lookup(HostPlatform::Windows, &everything).resolve();
        assert_eq!(
            (program.file_name().unwrap().to_str().unwrap(), arguments),
            ("pwsh.exe", vec!["-NoLogo".to_owned()])
        );

        let only_builtin = |path: &Path| path.ends_with("powershell.exe");
        let (program, arguments) = lookup(HostPlatform::Windows, &only_builtin).resolve();
        assert_eq!(
            (program.file_name().unwrap().to_str().unwrap(), arguments),
            ("powershell.exe", vec!["-NoLogo".to_owned()])
        );

        let nothing = |_: &Path| false;
        let (program, arguments) = lookup(HostPlatform::Windows, &nothing).resolve();
        assert_eq!((program.file_name().unwrap().to_str().unwrap(), arguments), ("cmd.exe", Vec::<String>::new()));
    }
}
