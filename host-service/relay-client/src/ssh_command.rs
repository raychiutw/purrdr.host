//! 執行系統的 `ssh`:固定的選項、遠端指令,以及從它自己的紀錄看出為什麼不成功(ADR-0045)。

use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_relay_wire::direct::BRIDGE_NOT_RUNNING;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::error::Error;
use crate::host_program::Launch;
use crate::host_setup::{HostTask, RELEASES};
use crate::tailscale_sign_in::{Asking, Heard, Rejection};

/// 登入(可能經過跳板機)加上 Windows 啟動 PowerShell 的上限。
const PATIENCE: Duration = Duration::from_secs(30);
/// `ssh` 自己失敗時的結束碼;其他的是遠端指令的。
const SSH_FAILED: i32 = 255;
pub(crate) const NOT_FOUND: i32 = 127;
/// 舊的主機服務不認得這個子命令。
const USAGE: i32 = 2;

/// `$m` 是安裝進行中的記號,內容是那個 shell 的識別碼;做完就刪除,斷線時留下的過期後不算。
const INSTALL_MARK: &str = r#"m="$HOME/.purrdr-installing""#;
const IS_INSTALLING: &str = r#"[ -n "$(find "$m" -mmin -15 2>/dev/null)" ] && kill -0 "$(cat "$m" 2>/dev/null)" 2>/dev/null"#;
const PROGRAM: &str = "$HOME/.purrdr/host-service/bin/purrdr-host-service";
const IS_INSTALLED: &str = r#"[ -f "$HOME/.purrdr/host-service/install.json" ] && [ -x "$HOME/.purrdr/host-service/bin/purrdr-host-service" ]"#;
/// 指令看到別的安裝還在進行時印的一行。
pub(crate) const INSTALLING: &str = "purrdr: installing";

const DELETE_RETRY_INTERVAL: Duration = Duration::from_millis(50);
const DELETE_RETRIES: u32 = 200;

/// 放在暫存資料夾裡,以相對路徑交給 `ssh`,不必處理路徑裡的特殊字元。
const LOG: &str = "log";
const KNOWN_HOSTS: &str = "known_hosts";

/// 不問問題、不轉送、不共用別條連線、不改使用者的 `known_hosts`;其餘照使用者的設定。
const OPTIONS: [&str; 14] = [
    "BatchMode=yes",
    "ConnectTimeout=10",
    "ControlMaster=no",
    "ControlPath=none",
    "ClearAllForwardings=yes",
    "Tunnel=no",
    "RemoteCommand=none",
    "PermitLocalCommand=no",
    "UpdateHostKeys=no",
    "CheckHostIP=no",
    "VerifyHostKeyDNS=no",
    "NoHostAuthenticationForLocalhost=no",
    "FingerprintHash=sha256",
    "HashKnownHosts=no",
];

/// 主機的作業系統決定遠端指令怎麼寫。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RemoteSystem {
    Unix,
    Windows,
}

impl RemoteSystem {
    /// 印出作業系統名稱的指令;Windows 的 cmd 與 PowerShell 沒有它。
    pub(crate) const PROBE: &str = "uname";

    /// [`Self::PROBE`] 執行完的樣子說明是哪一種。
    pub(crate) fn of_probe(code: i32, output: &str) -> Self {
        let on_windows = |line: &str| ["MINGW", "MSYS", "CYGWIN"].iter().any(|name| line.starts_with(name));
        if code == 0 && !output.lines().any(on_windows) {
            RemoteSystem::Unix
        } else {
            RemoteSystem::Windows
        }
    }

    /// 執行主機服務的子命令;內容固定,不含使用者的輸入。
    pub(crate) fn host_service(self, subcommand: &'static str) -> String {
        match self {
            RemoteSystem::Unix => format!(r#""$HOME"/'.purrdr/host-service/bin/purrdr-host-service' {subcommand}"#),
            RemoteSystem::Windows => RemoteSystem::installed_on_windows(&format!("& $h '{subcommand}'")),
        }
    }

    /// `$h` 是主機服務的執行檔;沒有就以 [`NOT_FOUND`] 結束。
    fn installed_on_windows(run: &str) -> String {
        powershell(&format!(
            r#"$ProgressPreference='SilentlyContinue'
$h=Join-Path $env:USERPROFILE '.purrdr\host-service\bin\purrdr-host-service.exe'
if(-not(Test-Path -LiteralPath $h)){{exit {NOT_FOUND}}}
{run}
exit $LASTEXITCODE"#
        ))
    }

    /// 執行一項固定的指令,錯誤訊息也印到標準輸出;Windows 只看得到有沒有裝。安裝腳本整份下載完才執行,來源與版本不受主機的環境變數影響。
    pub(crate) fn task(self, task: &HostTask) -> Option<String> {
        Some(match (self, task) {
            (RemoteSystem::Unix, HostTask::Version) => format!(
                r#"sh -c '{INSTALL_MARK}; {IS_INSTALLING} && echo "{INSTALLING}"; {IS_INSTALLED} || exit {NOT_FOUND}; exec "{PROGRAM}" --version 2>&1'"#
            ),
            (RemoteSystem::Unix, HostTask::Uninstall) => format!(r#"sh -c '[ -x "{PROGRAM}" ] || exit {NOT_FOUND}; exec "{PROGRAM}" uninstall 2>&1'"#),
            (RemoteSystem::Unix, HostTask::Install(release)) => {
                let claim = claim_install();
                let version = release
                    .exact()
                    .map(|version| format!("PURRDR_HOST_SERVICE_VERSION={version} "))
                    .unwrap_or_default();
                format!(
                    r#"sh -c '{claim}; unset PURRDR_HOST_SERVICE_VERSION PURRDR_HOST_SERVICE_DOWNLOAD_URL; script=$(curl -fsSL --proto =https --connect-timeout 20 {RELEASES}/latest/download/install.sh 2>"$m.log") || {{ echo "download failed: $(cat "$m.log")"; exit 1; }}; printf "%s\n" "$script" | {version}sh -s -- --yes --json 2>&1'"#
                )
            }
            (RemoteSystem::Windows, HostTask::Version) => RemoteSystem::installed_on_windows("& $h '--version'"),
            (RemoteSystem::Windows, HostTask::Install(_) | HostTask::Uninstall) => return None,
        })
    }
}

/// 在 `sh` 裡取得安裝的記號;別的安裝在進行或剛做完就印 [`INSTALLING`] 並結束。
/// 看有沒有記號與留下自己的這一小段一次只有一個能做;做到一半被中止而留下的鎖過一分鐘就收掉。
fn claim_install() -> String {
    format!(
        r#"{INSTALL_MARK}; n=0; until mkdir "$m.lock" 2>/dev/null; do find "$m.lock" -prune -mmin +1 -exec rmdir {{}} \; 2>/dev/null; n=$((n+1)); if [ $n -gt 5 ]; then if [ -d "$m.lock" ]; then echo "{INSTALLING}"; else echo "cannot create $m.lock"; fi; exit 1; fi; sleep 1; done; if {{ {IS_INSTALLING}; }} || {{ {IS_INSTALLED}; }}; then rmdir "$m.lock"; echo "{INSTALLING}"; exit 1; fi; trap "rm -f \"$m\" \"$m.log\"" EXIT; echo $$ > "$m"; rmdir "$m.lock""#
    )
}

/// 只有英數字與 `+/=.-`,cmd、PowerShell 與 Git Bash 都原樣執行。
fn powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {}", STANDARD.encode(bytes))
}

/// 主機金鑰和哪裡的紀錄核對。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HostKeyRecord {
    /// 使用者的 `ssh` 設定。
    User,
    /// 只看在 Purrdr 裡確認過的。
    Purrdr,
}

#[derive(Clone, Copy)]
pub(crate) enum Purpose {
    /// 只印出這個目的地用到的設定,不連線。
    Describe,
    /// 看主機金鑰有沒有見過;沒見過就停在登入之前。
    Look(HostKeyRecord),
    /// 拿到主機現在的金鑰,不交出任何登入用的金鑰。
    Learn,
    Use(HostKeyRecord),
    /// 執行要等很久才有輸出的指令,途中斷線也看得出來。
    LongTask(HostKeyRecord),
}

/// `known_hosts` 是 Purrdr 自己的檔案。
pub(crate) fn launch(program: &Path, known_hosts: &Path, asking: Asking, purpose: Purpose, remote: &str) -> Result<Launch, Error> {
    let attempt = Attempt::new().map_err(|_| Error::ConnectionFailed)?;
    let (own_record, purpose_options): (bool, &[&str]) = match purpose {
        Purpose::Describe => (false, &[]),
        Purpose::Look(record) => (record == HostKeyRecord::Purrdr, &["StrictHostKeyChecking=ask", "LogLevel=DEBUG1"]),
        Purpose::Learn => (true, &["StrictHostKeyChecking=accept-new", "LogLevel=INFO", "PreferredAuthentications=none"]),
        Purpose::Use(record) => (record == HostKeyRecord::Purrdr, &["StrictHostKeyChecking=yes", "LogLevel=INFO"]),
        Purpose::LongTask(record) => (
            record == HostKeyRecord::Purrdr,
            &["StrictHostKeyChecking=yes", "LogLevel=INFO", "ServerAliveInterval=15", "ServerAliveCountMax=4"],
        ),
    };
    let mut command = Command::new(program);
    command.current_dir(&attempt.directory).args(["-T", "-a", "-x", "-E", LOG]);
    if matches!(purpose, Purpose::Describe) {
        command.arg("-G");
    }
    for option in OPTIONS.iter().chain(purpose_options) {
        command.args(["-o", option]);
    }
    if own_record {
        let records = match purpose {
            Purpose::Learn => String::new(),
            _ => std::fs::read_to_string(known_hosts).unwrap_or_default(),
        };
        std::fs::write(attempt.directory.join(KNOWN_HOSTS), records).map_err(|_| Error::ConnectionFailed)?;
        for option in ["UserKnownHostsFile", "GlobalKnownHostsFile"] {
            command.args(["-o", &format!("{option}={KNOWN_HOSTS}")]);
        }
    }
    let destination = &asking.destination;
    if let Some(port) = destination.port() {
        command.args(["-p", &port.to_string()]);
    }
    command.args(["--", destination.target(), remote]);
    command.env("LC_ALL", "C").env("SSH_ASKPASS_REQUIRE", "never").env_remove("SSH_ASKPASS");
    #[cfg(unix)]
    command.process_group(0);
    Ok(Launch::over_ssh(command, PATIENCE, attempt, asking))
}

/// 執行一次 `ssh` 用的暫存資料夾;放掉就刪除。
pub(crate) struct Attempt {
    directory: PathBuf,
}

impl Attempt {
    fn new() -> std::io::Result<Self> {
        let mut name = [0; 16];
        getrandom::fill(&mut name)?;
        let directory = std::env::temp_dir().join(format!("purrdr-ssh-{:032x}", u128::from_ne_bytes(name)));
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&directory)?;
        #[cfg(not(unix))]
        std::fs::create_dir(&directory)?;
        Ok(Attempt { directory })
    }

    fn log(&self) -> String {
        std::fs::read(self.directory.join(LOG)).map_or_else(|_| String::new(), |log| String::from_utf8_lossy(&log).into_owned())
    }

    /// 這一次記下的主機金鑰。
    pub(crate) fn known_hosts(&self) -> String {
        std::fs::read_to_string(self.directory.join(KNOWN_HOSTS)).unwrap_or_default()
    }

    /// 主機出示的金鑰種類與指紋;只在 [`Purpose::Look`] 有。
    pub(crate) fn host_key(&self) -> Option<(String, String)> {
        let log = self.log();
        let shown = |line: &str| {
            let line = line.strip_prefix("debug1: Server host ")?;
            let mut words = line.strip_prefix("key: ").or_else(|| line.strip_prefix("certificate: "))?.split_whitespace();
            let algorithm = words.next()?;
            let algorithm = algorithm.split_once("-cert-").map_or(algorithm, |(plain, _)| plain);
            let fingerprint = words.next()?.trim_end_matches(',');
            fingerprint.starts_with("SHA256:").then(|| (algorithm.to_owned(), fingerprint.to_owned()))
        };
        log.lines().filter_map(shown).next_back()
    }

    /// 遠端指令的結束碼;`ssh` 自己失敗時是原因。
    pub(crate) fn outcome(&self, code: Option<i32>, heard: Heard) -> Result<i32, Error> {
        match code.filter(|_| !Attempt::failed_itself(code)) {
            Some(code) => Ok(code),
            None => Err(why_not_logged_in(&self.log(), heard)),
        }
    }

    pub(crate) fn failed_itself(code: Option<i32>) -> bool {
        matches!(code, Some(SSH_FAILED) | None)
    }

    /// 執行完卻不成功的原因。遠端的輸出不在 `ssh` 自己的紀錄裡。
    pub(crate) fn explain(&self, code: Option<i32>, heard: Heard) -> Error {
        match self.outcome(code, heard) {
            Err(reason) => reason,
            Ok(NOT_FOUND) => Error::HostNotInstalled,
            Ok(code) if code == i32::from(BRIDGE_NOT_RUNNING) => Error::HostNotRunning,
            Ok(USAGE) => Error::HostTooOld,
            Ok(_) => Error::ConnectionFailed,
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let directory = std::mem::take(&mut self.directory);
        let delete = move || std::fs::remove_dir_all(&directory);
        if cfg!(windows) {
            delete_when_released(delete);
        } else {
            let _ = delete();
        }
    }
}

/// Windows 上剛停掉的 `ssh.exe` 結束之前還占用著檔案:刪不掉就在背景再試,最多 [`DELETE_RETRIES`] 次。放掉的時候不一定有 tokio runtime,所以用執行緒。
fn delete_when_released(mut delete: impl FnMut() -> std::io::Result<()> + Send + 'static) {
    let mut is_deleted = move || delete().map_or_else(|error| error.kind() == ErrorKind::NotFound, |()| true);
    if is_deleted() {
        return;
    }
    let _ = std::thread::Builder::new().spawn(move || {
        for _ in 0..DELETE_RETRIES {
            std::thread::sleep(DELETE_RETRY_INTERVAL);
            if is_deleted() {
                return;
            }
        }
    });
}

/// Tailscale 在橫幅裡說的先算;要使用者登入、沒有說登入好了就被拒絕的,也是 Tailscale 不允許。
fn why_not_logged_in(log: &str, heard: Heard) -> Error {
    match why_ssh_failed(log) {
        Error::SshKeyRefused | Error::SshPasswordRequired if heard.rejection == Some(Rejection::Broken) => Error::ConnectionFailed,
        Error::SshKeyRefused | Error::SshPasswordRequired if heard.asked_to_sign_in => Error::TailscaleNotAllowed,
        Error::SshHostKeyChanged => Error::SshHostKeyChanged,
        Error::SshHostKeyUnknown => Error::SshHostKeyUnknown,
        _ if heard.rejection == Some(Rejection::NotAllowed) => Error::TailscaleNotAllowed,
        Error::SshUnreachable if log.lines().any(is_tailscale_address_unreachable) => Error::TailscaleOffline,
        reason => reason,
    }
}

/// `ssh` 說連不到的是不是 Tailscale 的位址;對方拒絕連線代表網路是通的。只寫 MagicDNS 的短名稱時看不出來。
fn is_tailscale_address_unreachable(line: &str) -> bool {
    let unresolved = line
        .strip_prefix("ssh: Could not resolve hostname ")
        .and_then(|rest| Some(rest.split_once(": ")?.0));
    let unconnected = line
        .strip_prefix("ssh: connect to host ")
        .filter(|rest| !rest.contains("Connection refused"))
        .and_then(|rest| rest.split_whitespace().next());
    let Some(host) = unresolved.or(unconnected) else {
        return false;
    };
    match host.parse() {
        Ok(IpAddr::V4(address)) => matches!(address.octets(), [100, 64..=127, ..]),
        Ok(IpAddr::V6(address)) => matches!(address.segments(), [0xfd7a, 0x115c, 0xa1e0, ..]),
        Err(_) => host.trim_end_matches('.').to_ascii_lowercase().ends_with(".ts.net"),
    }
}

/// 依 OpenSSH 的訊息分類;認不得的不猜。
fn why_ssh_failed(log: &str) -> Error {
    let says = |any: &[&str]| any.iter().any(|text| log.contains(text));
    if says(&[
        "REMOTE HOST IDENTIFICATION HAS CHANGED",
        "REVOKED HOST KEY",
        " revoked by file ",
        " key found for host ",
    ]) {
        return Error::SshHostKeyChanged;
    }
    if says(&["Host key verification failed."]) {
        return Error::SshHostKeyUnknown;
    }
    if let Some((_, methods)) = log.rsplit_once("Permission denied (") {
        let methods = methods.split(')').next().unwrap_or_default();
        return match methods.contains("password") || methods.contains("keyboard-interactive") {
            true => Error::SshPasswordRequired,
            false => Error::SshKeyRefused,
        };
    }
    if says(&["Too many authentication failures"]) {
        return Error::SshKeyRefused;
    }
    let unreachable = [
        "Could not resolve hostname",
        "ssh: connect to host",
        "Connection closed by",
        "Connection reset by",
        "Connection refused",
        "timed out",
        "No route to host",
        "Network is unreachable",
        "Host is down",
    ];
    if says(&unreachable) { Error::SshUnreachable } else { Error::ConnectionFailed }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn attempt(log: &str) -> Attempt {
        let attempt = Attempt::new().unwrap();
        std::fs::write(attempt.directory.join(LOG), log).unwrap();
        attempt
    }

    #[test]
    fn the_fingerprint_is_the_last_one_ssh_itself_reports() {
        for (log, expected) in [
            (
                "debug1: Remote protocol version 2.0, remote software version debug1: Server host key: x SHA256:forged\r\ndebug1: Server host key: ssh-ed25519 SHA256:real\r\nHost key verification failed.\r\n",
                Some(("ssh-ed25519", "SHA256:real")),
            ),
            (
                "debug1: Server host certificate: ssh-ed25519-cert-v01@openssh.com SHA256:real, serial 0 ID \"studio\" CA ssh-ed25519 SHA256:authority valid forever\n",
                Some(("ssh-ed25519", "SHA256:real")),
            ),
            ("debug1: Server host key: ssh-ed25519 MD5:00:11\n", None),
            ("", None),
        ] {
            let expected = expected.map(|(algorithm, fingerprint)| (algorithm.to_owned(), fingerprint.to_owned()));
            assert_eq!(attempt(log).host_key(), expected, "{log}");
        }
    }

    #[test]
    fn exit_codes_of_the_remote_command_are_not_mistaken_for_ssh_failing() {
        let attempt = attempt("me@studio: Permission denied (publickey).\n");
        assert_eq!(attempt.explain(Some(255), Heard::default()), Error::SshKeyRefused);
        assert_eq!(attempt.explain(Some(127), Heard::default()), Error::HostNotInstalled);
        assert_eq!(attempt.explain(Some(3), Heard::default()), Error::HostNotRunning);
        assert_eq!(attempt.explain(Some(2), Heard::default()), Error::HostTooOld);
        assert_eq!(attempt.explain(Some(1), Heard::default()), Error::ConnectionFailed);
    }

    #[test]
    fn a_tailscale_address_that_cannot_be_reached_is_told_apart() {
        for (log, expected) in [
            (
                "ssh: Could not resolve hostname studio.tail1234.ts.net: nodename nor servname provided, or not known\r\n",
                Error::TailscaleOffline,
            ),
            (
                "ssh: connect to host studio.tail1234.ts.net port 22: Operation timed out\r\n",
                Error::TailscaleOffline,
            ),
            ("ssh: connect to host 100.101.102.103 port 22: No route to host\r\n", Error::TailscaleOffline),
            (
                "ssh: connect to host fd7a:115c:a1e0::1 port 22: Operation timed out\r\n",
                Error::TailscaleOffline,
            ),
            ("ssh: connect to host 100.101.102.103 port 22: Connection refused\r\n", Error::SshUnreachable),
            ("ssh: connect to host 100.128.0.1 port 22: Operation timed out\r\n", Error::SshUnreachable),
            (
                "ssh: connect to host ts.net.example.com port 22: Operation timed out\r\n",
                Error::SshUnreachable,
            ),
            (
                "ssh: Could not resolve hostname studio: nodename nor servname provided, or not known\r\n",
                Error::SshUnreachable,
            ),
        ] {
            assert_eq!(attempt(log).explain(Some(255), Heard::default()), expected, "{log}");
        }
    }

    #[test]
    fn being_turned_away_by_tailscale_is_told_from_the_host_refusing_the_key() {
        let attempt = attempt("me@studio: Permission denied (publickey).\r\n");
        for (asked_to_sign_in, rejection, expected) in [
            (false, None, Error::SshKeyRefused),
            (true, None, Error::TailscaleNotAllowed),
            (false, Some(Rejection::NotAllowed), Error::TailscaleNotAllowed),
            (false, Some(Rejection::Broken), Error::ConnectionFailed),
            (true, Some(Rejection::Broken), Error::ConnectionFailed),
        ] {
            let heard = Heard { asked_to_sign_in, rejection };
            assert_eq!(attempt.explain(Some(255), heard), expected, "{heard:?}");
            assert_eq!(attempt.outcome(Some(1), heard), Ok(1));
        }
    }

    #[test]
    fn what_ssh_wrote_is_deleted_afterwards() {
        let attempt = attempt("secret-detail");
        let directory = attempt.directory.clone();
        drop(attempt);
        assert!(!directory.exists());
    }

    /// 呼叫的這一方先回來,占用解除之後才刪得掉;這裡沒有 tokio runtime。
    #[test]
    fn files_still_in_use_are_deleted_once_they_are_released_without_holding_up_the_caller() {
        let released = Arc::new(AtomicBool::new(false));
        let (deleted, waiting) = std::sync::mpsc::channel();
        let is_released = released.clone();

        delete_when_released(move || {
            if !is_released.load(Ordering::SeqCst) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            deleted.send(()).unwrap();
            Ok(())
        });
        released.store(true, Ordering::SeqCst);

        assert_eq!(waiting.recv(), Ok(()));
    }

    /// 停掉之後的 `ssh.exe` 還占用著紀錄檔。
    #[cfg(windows)]
    #[test]
    fn a_log_that_is_still_open_does_not_leave_the_directory_behind() {
        use std::os::windows::fs::OpenOptionsExt;

        let attempt = attempt("secret-detail");
        let directory = attempt.directory.clone();
        let open = std::fs::OpenOptions::new().read(true).share_mode(0).open(directory.join(LOG)).unwrap();
        drop(attempt);
        assert!(directory.exists());
        drop(open);
        while directory.exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
