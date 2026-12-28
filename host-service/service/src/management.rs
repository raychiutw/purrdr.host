//! 主機上的管理指令(與執行中的主機服務共用 `devices.json`):
//! - `pair [--phone | --computer] [--read-only] [--address <https 位址>] [--wait]`:給手機的 QR code 或給電腦的連結,與一次性配對碼;
//!   在終端機裡沒指定手機或電腦時先問。`--wait` 印完後等使用者按 Enter 才結束(herdr 快捷鍵的 popup 在指令結束時就關掉，raychiutw/purrdr.host#47)
//! - `devices`:列出裝置與最後連線時間
//! - `revoke <裝置 ID>`:撤銷裝置
//! - `relay set`／`relay remove`／`relay status`:以 app 產生的設定碼啟用中繼(#331，ADR-0032);
//!   設定碼只從 stdin 收(終端機互動時提示貼上、不回顯;命令列參數會出現在行程清單與 shell 歷史，#224)
//! - `file-roots list|add <path>|remove <path>`:主機檔案管理允許的根目錄(只能在主機上改，預設家目錄;ADR-0031)
//! - `bypass-permissions allow|deny`:允許或關閉 app 以 Claude 的略過權限啟動 Agent(只能在主機上改，預設允許)
//!
//! 每個指令都接受 `--state-dir <資料夾>`(預設 `~/.purrdr/host-service`)。

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::time::{Duration, SystemTime};

use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};

use crate::audit_log::{AuditEvent, AuditLog, RevokedBy};
use crate::device_store::{
    AnswerFailure, Approval, ApprovalDecision, Device, DeviceStore, MAX_FAILED_APPROVAL_CODE_ATTEMPTS, NewPairingCode, PAIRING_CODE_LIFETIME, RevokeFailure,
    app_key_sha256, new_app_key, new_terminal_session_id,
};
use crate::herdr_socket::{Platform, SocketEnvironment};
use crate::prompter::{LinePrompter, Prompter};
use crate::state_directory::resolve_state_directory;
use purrdr_relay_wire::device_link::{LinkAddress, device_link};

/// 命令列上的金鑰、設定碼與已移除的舊參數一律拒絕;訊息不含那個值(它可能就是金鑰)。
const SETUP_CODE_ARGUMENT_REFUSED: &str = "this option is not accepted: run `purrdr relay set` and paste the setup code from the app (a code or key on the command line shows in the process list and the shell history)";

/// 沒有裝置能核准、又沒有終端機可以輸入驗證碼時,不發一支沒有人能核准的配對碼(ADR-0043)。
const NEEDS_TERMINAL_APPROVAL: &str = "no paired device can approve a new one yet, so the first device is approved here with the 6-digit code it shows; run `purrdr pair --wait` in a terminal on this computer";

const USAGE: &str = "usage: purrdr pair [--phone | --computer] [--read-only] [--address <https address>] [--wait] | devices | revoke <device id> | relay set|remove|status | orca connect|status|disconnect | bypass-permissions allow|deny | file-roots list|add <path>|remove <path>  [--state-dir <dir>]";

#[derive(Default)]
struct Options {
    state_directory: Option<PathBuf>,
    address: Option<String>,
    read_only: bool,
    wait: bool,
    phone: bool,
    computer: bool,
    positionals: Vec<String>,
}

impl Options {
    fn parse(arguments: &[String]) -> Result<Options, String> {
        let mut options = Options::default();
        let mut remaining = arguments.iter();
        while let Some(argument) = remaining.next() {
            let mut value = || remaining.next().cloned().ok_or_else(|| format!("{argument} needs a value"));
            match argument.as_str() {
                "--state-dir" => options.state_directory = Some(PathBuf::from(value()?)),
                "--address" => options.address = Some(value()?),
                // 不收命令列上的金鑰,也不把後面那個值印出來;舊的 `--key-stdin`／`--ticket-endpoint` 一併明確拒絕。
                "--key" | "--key-stdin" | "--ticket-endpoint" | "--setup-code" => return Err(SETUP_CODE_ARGUMENT_REFUSED.to_owned()),
                flag if flag.starts_with("--key=") || flag.starts_with("--ticket-endpoint=") || flag.starts_with("--setup-code=") => {
                    return Err(SETUP_CODE_ARGUMENT_REFUSED.to_owned());
                }
                "--read-only" => options.read_only = true,
                "--wait" => options.wait = true,
                "--phone" => options.phone = true,
                "--computer" => options.computer = true,
                flag if flag.starts_with("--") => return Err(format!("unknown argument: {flag}\n{USAGE}")),
                positional => options.positionals.push(positional.to_owned()),
            }
        }
        if options.phone && options.computer {
            return Err(format!("--phone and --computer cannot be used together\n{USAGE}"));
        }
        Ok(options)
    }

    fn has_pair_flags(&self) -> bool {
        self.read_only || self.wait || self.phone || self.computer || self.address.is_some()
    }
}

/// 指令要求印完後等使用者按 Enter(`pair --wait`)。
pub fn waits_for_enter(arguments: &[String]) -> bool {
    arguments.first().is_some_and(|command| command == "pair") && arguments.iter().any(|argument| argument == "--wait")
}

/// 執行管理指令，回傳要印到 stdout 的內容;錯誤時回傳要印到 stderr 的訊息。
pub fn run(arguments: &[String], platform: Platform, environment: &SocketEnvironment, now: SystemTime) -> Result<String, String> {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    // `relay set` 是接管畫面的指令(見 `is_screen_command`),貼上提示在那條路徑;這裡的指令都不讀 stdin,互動時給空輸入。
    if stdin.is_terminal() {
        return run_with_input(arguments, platform, environment, now, &mut std::io::empty());
    }
    run_with_input(arguments, platform, environment, now, &mut stdin.lock())
}

/// 同 [`run`],stdin 由呼叫端給(`relay set` 從這裡讀設定碼;測試注入)。
pub fn run_with_input(
    arguments: &[String],
    platform: Platform,
    environment: &SocketEnvironment,
    now: SystemTime,
    input: &mut dyn std::io::BufRead,
) -> Result<String, String> {
    let (command, rest) = arguments.split_first().ok_or(USAGE)?;
    if command == "orca" {
        crate::orca::command::check(rest)?;
    }
    let options = Options::parse(rest)?;
    let state_directory = options
        .state_directory
        .clone()
        .or_else(|| resolve_state_directory(platform, environment))
        .ok_or("cannot find the home directory; pass --state-dir")?;
    let accepts_only = |allowed_positionals: usize, allows_pair_flags: bool| {
        if options.positionals.len() != allowed_positionals || (!allows_pair_flags && options.has_pair_flags()) {
            Err(USAGE.to_owned())
        } else {
            Ok(())
        }
    };
    match command.as_str() {
        "pair" => {
            accepts_only(0, true)?;
            let ways = if options.computer {
                WaysToConnect::All
            } else if options.phone {
                WaysToConnect::Only(phone_routes(&state_directory, options.address.as_deref())?.remove(0))
            } else {
                WaysToConnect::Default
            };
            pair(&state_directory, ways, options.address, options.read_only, now, None)
        }
        "devices" => {
            accepts_only(0, false)?;
            devices(&state_directory)
        }
        "revoke" => {
            accepts_only(1, false)?;
            revoke(&state_directory, &options.positionals[0], now)
        }
        "relay" => relay(&state_directory, &options, now, input),
        "orca" => crate::orca::command::run(&state_directory, &options.positionals[0], now, input),
        "file-roots" => {
            if options.has_pair_flags() {
                return Err(USAGE.to_owned());
            }
            let home = match platform {
                Platform::Unix => environment.home.as_deref(),
                Platform::Windows => environment.user_profile.as_deref(),
            }
            .filter(|home| !home.is_empty())
            .map(Path::new);
            file_roots_command(&state_directory, home, &options.positionals, now)
        }
        "bypass-permissions" => {
            accepts_only(1, false)?;
            bypass_permissions(&state_directory, &options.positionals[0])
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// 主機已啟用中繼時,配對連結多帶的欄位用到的資訊(ADR-0032)。
struct RelayInvite {
    key_hash: String,
    fingerprint: String,
    relay_url: String,
}

/// 主機已啟用中繼且身分金鑰讀得到時回 `RelayInvite`;讀不到身分金鑰回一行警告(連結不帶中繼欄位,而不是悄悄少掉純中繼配對)。
/// 身分金鑰只做唯讀載入,不會因為印配對連結而建立(身分由主機服務啟動時建立)。
fn relay_invite(state_directory: &Path) -> (Option<RelayInvite>, Option<String>) {
    use crate::relay::PairingStore;
    use crate::relay::pairing_wire::host_fingerprint;
    let Some(pairing) = PairingStore::new(state_directory).load().ok().flatten() else {
        return (None, None);
    };
    let Some(key_hash) = pairing.key_hash() else {
        return (None, None);
    };
    match crate::host_identity::load(state_directory) {
        Ok(Some(identity)) => (
            Some(RelayInvite {
                key_hash,
                fingerprint: host_fingerprint(identity.noise_public()),
                relay_url: pairing.relay_url,
            }),
            None,
        ),
        Ok(None) => (
            None,
            Some(
                "Warning: relay is enabled but the host identity key does not exist yet (start the host service once); the link has no relay fields."
                    .to_owned(),
            ),
        ),
        Err(error) => (
            None,
            Some(format!(
                "Warning: relay is enabled but the host identity key cannot be read ({error}); the link has no relay fields."
            )),
        ),
    }
}

/// 等服務把配對用金鑰推到房間的上限與輪詢間隔(服務每秒對房間同步一次)。
const PUBLISH_WAIT: Duration = Duration::from_secs(5);
const PUBLISH_POLL: Duration = Duration::from_millis(100);

fn has_approver(state_directory: &Path) -> Result<bool, String> {
    let approvers = DeviceStore::new(state_directory)
        .approvers()
        .map_err(|error| format!("cannot read devices in {}: {error}", state_directory.display()))?;
    Ok(!approvers.is_empty())
}

/// 配對連結要帶哪些連線方式。
enum WaysToConnect {
    /// 不問的時候(腳本):指定的或第一個 HTTPS 位址,加上中繼。
    Default,
    /// 手機:只帶一種,QR code 比較小。
    Only(Route),
    /// 電腦:全部。
    All,
}

enum Route {
    Https(String),
    Relay,
}

impl Route {
    fn label(&self) -> String {
        match self {
            Route::Https(address) => format!("HTTPS: {address}"),
            Route::Relay => "Relay Mode (works from any network)".to_owned(),
        }
    }
}

const NO_ADDRESS: &str = "no HTTPS address configured; pass --address https://<host>.<tailnet>.ts.net";

/// 手機可以用的連線方式,至少一種;指定了位址就只有它。
fn phone_routes(state_directory: &Path, address: Option<&str>) -> Result<Vec<Route>, String> {
    if let Some(address) = address {
        return Ok(vec![Route::Https(address.to_owned())]);
    }
    let addresses = crate::https::addresses(state_directory)?;
    let mut routes: Vec<Route> = addresses.into_iter().map(|published| Route::Https(published.address)).collect();
    let (relay, warning) = relay_invite(state_directory);
    if relay.is_some() {
        routes.push(Route::Relay);
    }
    if routes.is_empty() {
        return Err(warning.unwrap_or_else(|| NO_ADDRESS.to_owned()));
    }
    Ok(routes)
}

/// 指定的位址排第一,其餘照主機的順序;不能配對的位址不放。
fn every_address(state_directory: &Path, first: Option<&str>) -> Result<Vec<String>, String> {
    use purrdr_relay_wire::https_pairing::canonical_address;
    let mut addresses: Vec<String> = first.map(str::to_owned).into_iter().collect();
    for published in crate::https::addresses(state_directory)? {
        let canonical = canonical_address(&published.address);
        if canonical.is_some() && addresses.iter().all(|address| canonical_address(address) != canonical) {
            addresses.push(published.address);
        }
    }
    Ok(addresses)
}

/// `terminal_session` 有值時,配對碼屬於正在執行的終端機配對畫面:沒有已核准裝置也能配對,由這個終端機核准(ADR-0032、ADR-0043)。
fn pair(
    state_directory: &Path,
    ways: WaysToConnect,
    address: Option<String>,
    read_only: bool,
    now: SystemTime,
    terminal_session: Option<&str>,
) -> Result<String, String> {
    let (relay, warning) = relay_invite(state_directory);
    let address = address.map(|address| address.trim_end_matches('/').to_owned());
    let (addresses, relay) = match &ways {
        WaysToConnect::Default => (address.or_else(|| saved_address(state_directory)).into_iter().collect(), relay),
        WaysToConnect::Only(Route::Https(address)) => (vec![address.trim_end_matches('/').to_owned()], None),
        WaysToConnect::Only(Route::Relay) => {
            let missing = || warning.clone().unwrap_or_else(|| "Relay Mode is not set up; run `purrdr relay set`".to_owned());
            (Vec::new(), Some(relay.ok_or_else(missing)?))
        }
        WaysToConnect::All => (every_address(state_directory, address.as_deref())?, relay),
    };
    if addresses.is_empty() && relay.is_none() {
        return Err(NO_ADDRESS.to_owned());
    }
    // 只靠中繼連線時沒有 HTTPS 位址:`address` 留空,app 以中繼欄位配對。
    let address = addresses.first().cloned().unwrap_or_default();
    let host = address.strip_prefix("https://").unwrap_or_default();
    if !address.is_empty() && (host.is_empty() || host.contains(['/', ' ', '?', '#'])) {
        return Err(format!("address must look like https://<host>.<tailnet>.ts.net, got {address}"));
    }
    let unpublished_address = if address.is_empty() {
        None
    } else {
        let binding = crate::https::address_binding(state_directory, &address)?.ok_or_else(|| {
            format!("the app cannot pair with {address}; use an ASCII host name or IP address (xn-- for international names) and a port from 1 to 65535")
        })?;
        (!crate::https::published_bindings(state_directory).contains(&binding)).then_some(binding)
    };
    if terminal_session.is_none() && !has_approver(state_directory)? {
        return Err(NEEDS_TERMINAL_APPROVAL.to_owned());
    }

    let pairing_app_key = match &relay {
        Some(_) => Some(new_app_key().map_err(|error| format!("cannot create a pairing key: {error}"))?),
        None => None,
    };
    let pairing_app_key_sha256 = pairing_app_key.as_deref().and_then(app_key_sha256);
    let pairing_code = DeviceStore::new(state_directory)
        .create_pairing_code_with(
            &NewPairingCode {
                read_only,
                terminal_session: terminal_session.map(str::to_owned),
                pairing_app_key_sha256: pairing_app_key_sha256.clone(),
                unpublished_address,
            },
            now,
        )
        .map_err(|error| format!("cannot save pairing code in {}: {error}", state_directory.display()))?;
    AuditLog::new(state_directory).record(AuditEvent::PairingCodeCreated { read_only }, now);
    // 服務連著中繼時,等配對用金鑰到房間才印 QR:手機一掃就連,金鑰沒到會被房間擋下。
    let published = match &pairing_app_key_sha256 {
        Some(key_hash) if crate::relay::published_keys::exists(state_directory) => {
            crate::relay::published_keys::wait_for(state_directory, key_hash, PUBLISH_WAIT, PUBLISH_POLL)
        }
        _ => true,
    };

    let relay_fields = match (&relay, &pairing_app_key) {
        (Some(relay), Some(pairing_app_key)) => Some((
            relay.key_hash.as_str(),
            relay.fingerprint.as_str(),
            relay.relay_url.as_str(),
            pairing_app_key.as_str(),
        )),
        _ => None,
    };
    let (url_scheme, app_name) = pairing_app(state_directory);
    let first_fingerprint = crate::https::pinned_fingerprint(state_directory, &address)?;
    let mut link_addresses = Vec::new();
    for address in &addresses {
        let tls_fingerprint = crate::https::pinned_fingerprint(state_directory, address)?;
        link_addresses.extend(LinkAddress::new(address, tls_fingerprint.as_deref()));
    }
    let invitation = device_link(url_scheme, &link_addresses, &pairing_code.code, relay_fields);
    let access = if read_only { "read-only" } else { "full access" };
    let minutes = PAIRING_CODE_LIFETIME.as_secs() / 60;
    let code_line = format!("  Pairing code: {}  ({access}; single use, expires in {minutes} minutes)\n", pairing_code.code);
    let mut output = String::new();
    if matches!(ways, WaysToConnect::All) {
        let _ = writeln!(
            output,
            "On the computer you want to add, open Purrdr, add a host, and paste this whole link:\n\n{invitation}\n"
        );
        if !address.is_empty() {
            let _ = writeln!(output, "If you cannot copy it, type these instead:\n  Address:      {address}");
        }
        if let Some(fingerprint) = first_fingerprint {
            let _ = writeln!(output, "  TLS fingerprint: {fingerprint}");
        }
        output.push_str(&code_line);
    } else {
        let _ = write!(output, "{}", qr_code(&invitation)?);
        if address.is_empty() {
            let _ = writeln!(output, "Scan with {app_name} (Add host → Relay mode), or enter manually:");
        } else {
            let _ = writeln!(output, "Scan with {app_name} (Add host → HTTPS), or enter manually:");
            let _ = writeln!(output, "  Address:      {address}");
        }
        output.push_str(&code_line);
        let _ = writeln!(output, "  Link:         {invitation}");
    }
    if let Some(warning) = warning {
        let _ = writeln!(output, "{warning}");
    }
    if !published {
        let _ = writeln!(output, "The relay has not confirmed the pairing key yet; wait a few seconds before using it.");
    }
    if terminal_session.is_none() {
        let _ = writeln!(
            output,
            "Approve the new device on a paired device. To approve it from this terminal, run `purrdr pair --wait` instead."
        );
    }
    Ok(output)
}

fn qr_code(text: &str) -> Result<String, String> {
    let qr_code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).map_err(|error| format!("cannot render QR code: {error}"))?;
    // 終端機多半是深色背景：反轉顏色，讓 QR code 以淺底深點呈現。
    let rendered = qr_code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    Ok(format!("{rendered}\n"))
}

/// 配對連結開哪顆 App(raychiutw/purrdr.host#327,purrdr.ios ADR-0035):beta 更新頻道的主機搭 Purrdr Beta
/// (`purrdr-beta://`),其餘是正式的 Purrdr(`purrdr://`)。頻道取自安裝紀錄 `install.json`(與狀態資料夾同一處);
/// 沒有安裝紀錄、讀不出來或沒有 `channel` 欄位都當 stable,維持原連結。位址與配對碼的格式兩邊相同。
fn pairing_app(state_directory: &Path) -> (&'static str, &'static str) {
    let channel = std::fs::read_to_string(state_directory.join("install.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|record| record.get("channel").and_then(|channel| channel.as_str().map(str::to_owned)));
    match channel.as_deref() {
        Some("beta") => ("purrdr-beta", "Purrdr Beta"),
        _ => ("purrdr", "Purrdr"),
    }
}

/// 主機的第一個 HTTPS 位址。
fn saved_address(state_directory: &Path) -> Option<String> {
    crate::https::first_address(state_directory).ok().flatten()
}

fn cannot_update_devices(state_directory: &Path, error: &dyn std::fmt::Display) -> String {
    format!("cannot update devices in {}: {error}", state_directory.display())
}

fn devices(state_directory: &Path) -> Result<String, String> {
    let devices = DeviceStore::new(state_directory)
        .devices()
        .map_err(|error| format!("cannot read devices in {}: {error}", state_directory.display()))?;
    if devices.is_empty() {
        return Ok("No paired devices. Run `purrdr pair` to add one.\n".to_owned());
    }
    let time = |time: SystemTime| humantime::format_rfc3339_seconds(time).to_string();
    let mut output = format!(
        "{:<16}  {:<9}  {:<7}  {:<20}  {:<20}  NAME\n",
        "DEVICE ID", "ACCESS", "STATUS", "PAIRED", "LAST CONNECTED"
    );
    for device in devices {
        let _ = writeln!(
            output,
            "{:<16}  {:<9}  {:<7}  {:<20}  {:<20}  {}",
            device.device_id,
            if device.read_only { "read-only" } else { "full" },
            device_status(&device),
            time(device.paired_at),
            device.last_connected_at.map(time).unwrap_or_else(|| "never".to_owned()),
            device.name
        );
    }
    Ok(output)
}

/// 從 stdin 讀設定碼:第一行、去掉前後空白。空的或讀不到都回明確錯誤,錯誤訊息不含讀到的內容(它含金鑰)。
fn read_setup_code(input: &mut dyn std::io::BufRead) -> Result<String, String> {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    // 設定碼約 120 個字元:最多讀 8 KiB,避免被餵一個沒完沒了的 stdin;只讀到換行,後面的輸入留給配對畫面。
    Read::take(&mut *input, 8192)
        .read_line(&mut line)
        .map_err(|_| "cannot read the setup code from stdin".to_owned())?;
    let code = line.trim_start_matches('\u{feff}').trim();
    if code.is_empty() {
        return Err("no setup code on stdin; run `purrdr relay set` and paste the setup code from the app".to_owned());
    }
    Ok(code.to_owned())
}

/// 中繼:`set`(設定碼只從 stdin 收，輸出不回顯)、`remove`、`status`(只印雜湊與網址，不印金鑰)。
fn relay(state_directory: &Path, options: &Options, now: SystemTime, input: &mut dyn std::io::BufRead) -> Result<String, String> {
    use crate::relay::PairingStore;
    let store = PairingStore::new(state_directory);
    let audit = AuditLog::new(state_directory);
    match options.positionals.first().map(String::as_str) {
        Some("set") if options.positionals.len() == 1 => {
            let pairing = crate::relay::setup_code::parse(&read_setup_code(input)?).map_err(|error| error.to_string())?;
            store
                .save(&pairing)
                .map_err(|error| format!("cannot save the relay pairing in {}: {error}", state_directory.display()))?;
            audit.record(
                AuditEvent::RelayPairing {
                    action: "set",
                    by_device_id: None,
                },
                now,
            );
            Ok("Relay set up. The running host service connects within 10 seconds.\n".to_owned())
        }
        Some("set") => Err(SETUP_CODE_ARGUMENT_REFUSED.to_owned()),
        Some("remove") if options.positionals.len() == 1 => {
            let removed = store
                .remove()
                .map_err(|error| format!("cannot remove the relay pairing in {}: {error}", state_directory.display()))?;
            if removed {
                audit.record(
                    AuditEvent::RelayPairing {
                        action: "removed",
                        by_device_id: None,
                    },
                    now,
                );
                Ok("Relay pairing removed. The running host service disconnects within 10 seconds.\n".to_owned())
            } else {
                Ok("No relay pairing is set.\n".to_owned())
            }
        }
        Some("status") if options.positionals.len() == 1 => match store.load() {
            Ok(Some(pairing)) => {
                let (date, usage) = crate::relay::usage::read_day(state_directory, now);
                Ok(format!(
                    "Relay pairing set (key hash {}).\n  Relay service: {}\n  Today (UTC {date}): {} received, {} sent\n",
                    pairing.key_hash().unwrap_or_default(),
                    pairing.relay_url,
                    usage.received,
                    usage.sent
                ))
            }
            Ok(None) if store.is_legacy() => {
                Ok("The relay pairing is in an old format and is not used; run `purrdr relay set` and paste a new setup code from the app.\n".to_owned())
            }
            Ok(None) => Ok("No relay pairing is set; the host service makes no relay connection.\n".to_owned()),
            Err(error) => Err(format!("cannot read the relay pairing in {}: {error}", state_directory.display())),
        },
        _ => Err(USAGE.to_owned()),
    }
}

fn file_roots_command(state_directory: &Path, home: Option<&Path>, positionals: &[String], now: SystemTime) -> Result<String, String> {
    use crate::file_roots::{self, RootError};
    let audit = |action: &'static str, path: &Path| {
        AuditLog::new(state_directory).record(
            AuditEvent::FileRoots {
                action,
                path: path.to_string_lossy().into_owned(),
            },
            now,
        );
    };
    match positionals.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => {
            file_roots::check_readable(state_directory).map_err(|error| error.to_string())?;
            let roots = file_roots::load(state_directory, home);
            if roots.is_empty() {
                return Ok("No allowed roots: the app cannot manage any file on this host. Add one with `purrdr file-roots add <path>`.\n".to_owned());
            }
            Ok(roots
                .iter()
                .map(|root| format!("{}{}\n", root.path.display(), if root.is_default { "  (default)" } else { "" }))
                .collect())
        }
        ["add", path] => match file_roots::add(state_directory, home, path) {
            Ok(added) => {
                audit("added", &added);
                Ok(format!("Allowed root added: {}\n", added.display()))
            }
            Err(error @ (RootError::Storage(_) | RootError::Unreadable(_))) => Err(error.to_string()),
            Err(error) => Err(format!("{path}: {error}")),
        },
        ["remove", path] => match file_roots::remove(state_directory, home, path) {
            Ok(removed) => {
                audit("removed", &removed);
                Ok(format!("Allowed root removed: {}\n", removed.display()))
            }
            Err(error @ (RootError::Storage(_) | RootError::Unreadable(_))) => Err(error.to_string()),
            Err(error) => Err(format!("{path}: {error}")),
        },
        _ => Err(USAGE.to_owned()),
    }
}

fn bypass_permissions(state_directory: &Path, setting: &str) -> Result<String, String> {
    let allowed = match setting {
        "allow" => true,
        "deny" => false,
        _ => return Err(USAGE.to_owned()),
    };
    crate::host_policy::set_bypass_permissions(state_directory, allowed)
        .map_err(|error| format!("cannot save the setting in {}: {error}", state_directory.display()))?;
    Ok(if allowed {
        "Purrdr may start Claude with --permission-mode bypassPermissions (the app still asks every time).
"
        .to_owned()
    } else {
        "Purrdr can no longer start Claude with --permission-mode bypassPermissions.
"
        .to_owned()
    })
}

fn revoke(state_directory: &Path, device_id: &str, now: SystemTime) -> Result<String, String> {
    match DeviceStore::new(state_directory).revoke(device_id, now) {
        Ok(device) => {
            AuditLog::new(state_directory).record(
                AuditEvent::Revoked {
                    device_id: device.device_id.clone(),
                    by: RevokedBy::Host,
                    by_device_id: None,
                },
                now,
            );
            Ok(format!(
                "Revoked {} ({}). Its open connections close within 15 seconds.\n",
                device.device_id, device.name
            ))
        }
        Err(RevokeFailure::UnknownDevice) => Err(format!("no device with id {device_id}; run `purrdr devices`")),
        Err(RevokeFailure::Storage(error)) => Err(cannot_update_devices(state_directory, &error)),
    }
}

/// `devices` 的狀態欄:待核准、被拒絕、過期、已撤銷、使用中。
fn device_status(device: &Device) -> &'static str {
    match (device.approval, device.revoked_at.is_some()) {
        (Approval::Pending, false) => "pending",
        (Approval::Denied, _) => "denied",
        (Approval::Expired, _) => "expired",
        (_, true) => "revoked",
        _ => "active",
    }
}

/// 指令要接管終端機畫面,由 [`run_screen`] 執行:在終端機執行的 `pair`(先問再顯示)、`pair --wait`,以及設定碼貼上後接著進入配對畫面的 `relay set`。
pub fn is_screen_command(arguments: &[String], in_terminal: bool) -> bool {
    let Some((command, rest)) = arguments.split_first() else { return false };
    let Ok(options) = Options::parse(rest) else { return false };
    match command.as_str() {
        "pair" => options.wait || in_terminal,
        "relay" => options.positionals.first().is_some_and(|action| action == "set"),
        _ => false,
    }
}

/// 要顯示什麼:沒指定手機或電腦時先問,手機有好幾種連線方式時再選一種;輸入結束回 `None`。不在終端機時不問。
fn choose_ways(
    state_directory: &Path,
    options: &Options,
    in_terminal: bool,
    input: &mut dyn std::io::BufRead,
    output: &mut dyn std::io::Write,
) -> Result<Option<WaysToConnect>, String> {
    let mut prompter = LinePrompter::new(input, output);
    let is_phone = if options.phone || options.computer {
        options.phone
    } else if in_terminal {
        prompter.say("What do you want to add?");
        match prompter.choose(&["A phone or tablet".to_owned(), "A computer".to_owned()], 0) {
            Some(chosen) => chosen == 0,
            None => return Ok(None),
        }
    } else {
        return Ok(Some(WaysToConnect::Default));
    };
    if !is_phone {
        return Ok(Some(WaysToConnect::All));
    }
    let mut routes = phone_routes(state_directory, options.address.as_deref())?;
    let chosen = if in_terminal && routes.len() > 1 {
        prompter.say("How will it connect?");
        let labels: Vec<String> = routes.iter().map(Route::label).collect();
        match prompter.choose(&labels, 0) {
            Some(chosen) => chosen,
            None => return Ok(None),
        }
    } else {
        0
    };
    Ok(Some(WaysToConnect::Only(routes.swap_remove(chosen))))
}

/// 一行輸出就立即送出(提示沒有換行也要讓人看得到)。
fn emit(output: &mut dyn std::io::Write, text: &str) {
    let _ = output.write_all(text.as_bytes());
    let _ = output.flush();
}

/// 配對畫面(`pair`;`relay set` 成功後接著進入同一個畫面,直接是手機加中繼):顯示 QR code 或連結與配對碼,新裝置配對時提示輸入它顯示的
/// 6 位數驗證碼核准(沒有已核准裝置也行,ADR-0032);按 Enter 或輸入結束時關閉,它發的碼與待核准一併作廢。`input` 的第一行在 `relay set` 時是設定碼。
/// 給手機、沒帶 `--wait` 而且已有能核准的裝置時,印完就結束。
pub fn run_screen(
    arguments: &[String],
    platform: Platform,
    environment: &SocketEnvironment,
    in_terminal: bool,
    mut input: Box<dyn std::io::BufRead + Send>,
    output: &mut dyn std::io::Write,
    poll_interval: Duration,
) -> Result<(), String> {
    let (command, rest) = arguments.split_first().ok_or(USAGE)?;
    let options = Options::parse(rest)?;
    let state_directory = options
        .state_directory
        .clone()
        .or_else(|| resolve_state_directory(platform, environment))
        .ok_or("cannot find the home directory; pass --state-dir")?;
    let after_relay_set = match (command.as_str(), options.positionals.as_slice()) {
        ("pair", []) => false,
        ("relay", [action]) if action == "set" => {
            emit(output, &relay(&state_directory, &options, SystemTime::now(), &mut *input)?);
            true
        }
        _ => return Err(USAGE.to_owned()),
    };
    let ways = if after_relay_set {
        WaysToConnect::Only(Route::Relay)
    } else {
        match choose_ways(&state_directory, &options, in_terminal, &mut *input, output)? {
            Some(ways) => ways,
            None => return Ok(()),
        }
    };
    let stays_open = after_relay_set || options.wait || matches!(ways, WaysToConnect::All) || !has_approver(&state_directory)?;
    let now = SystemTime::now();
    if !stays_open {
        let printed = pair(&state_directory, ways, options.address, options.read_only, now, None)?;
        emit(output, &printed);
        return Ok(());
    }
    let session = new_terminal_session_id().map_err(|error| format!("cannot start the pairing screen: {error}"))?;
    // 心跳要先於配對碼存在:碼一印出來新裝置就可能兌換,那時這個畫面必須已算在執行中。
    DeviceStore::new(&state_directory)
        .touch_terminal_session(&session, now)
        .map_err(|error| cannot_update_devices(&state_directory, &error))?;
    let printed = match pair(&state_directory, ways, options.address, options.read_only, now, Some(&session)) {
        Ok(printed) => printed,
        // 設定碼已經存好:畫面起不來不算 `relay set` 失敗。
        Err(error) if after_relay_set => {
            emit(
                output,
                &format!("Could not show the pairing screen: {error}\nRun `purrdr pair --wait` once the host service is running.\n"),
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    emit(output, &printed);
    emit(
        output,
        "\nWaiting for the new device to connect. When it shows a 6-digit verification code, type that code here to approve it. Press Enter to close.\n",
    );
    let outcome = terminal_approval_loop(&state_directory, &session, input, output, poll_interval);
    let store = DeviceStore::new(&state_directory);
    let audit = AuditLog::new(&state_directory);
    let ended_at = SystemTime::now();
    for device in store.end_terminal_session(&session, ended_at).unwrap_or_default() {
        audit.record(AuditEvent::approval_cancelled(device.device_id, device.name), ended_at);
    }
    outcome
}

/// 等新裝置配對、提示輸入驗證碼,直到使用者按 Enter(空行)或輸入結束。
fn terminal_approval_loop(
    state_directory: &Path,
    session: &str,
    input: Box<dyn std::io::BufRead + Send>,
    output: &mut dyn std::io::Write,
    poll_interval: Duration,
) -> Result<(), String> {
    let store = DeviceStore::new(state_directory);
    let audit = AuditLog::new(state_directory);
    let (typed, lines) = std::sync::mpsc::channel::<String>();
    // 讀輸入的執行緒卡在 read_line 時沒辦法中止:畫面結束後行程隨即結束,不等它。
    std::thread::spawn(move || {
        let mut input = input;
        let mut line = String::new();
        loop {
            line.clear();
            match input.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if typed.send(line.trim().to_owned()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut queued: VecDeque<String> = VecDeque::new();
    let mut input_ended = false;
    let mut prompted_for: Option<String> = None;
    let mut wrong_codes = 0u32;
    loop {
        let now = SystemTime::now();
        store
            .touch_terminal_session(session, now)
            .map_err(|error| cannot_update_devices(state_directory, &error))?;
        let pending = store
            .terminal_pending(session, now)
            .map_err(|error| format!("cannot read devices in {}: {error}", state_directory.display()))?
            .into_iter()
            .next();
        loop {
            match lines.try_recv() {
                Ok(line) => queued.push_back(line),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    input_ended = true;
                    break;
                }
            }
        }
        match pending {
            Some(device) => {
                if prompted_for.as_deref() != Some(device.device_id.as_str()) {
                    prompted_for = Some(device.device_id.clone());
                    wrong_codes = 0;
                    emit(
                        output,
                        &format!(
                            "\n\"{}\" wants to pair ({}). Type the 6-digit verification code shown on the new device, or press Enter to close.\n",
                            device.name,
                            if device.read_only { "read-only" } else { "full access" }
                        ),
                    );
                }
                if let Some(line) = queued.pop_front() {
                    if line.is_empty() {
                        return Ok(());
                    }
                    let outcome = answer_with_typed_code(&store, &audit, state_directory, &device, line, &mut wrong_codes)?;
                    if outcome.pairing_ended {
                        prompted_for = None;
                    }
                    emit(output, &outcome.message);
                    continue;
                }
                if input_ended {
                    return Ok(());
                }
            }
            None => {
                if prompted_for.take().is_some() {
                    emit(
                        output,
                        "The pairing request ended (the new device left or it timed out). Press Enter to close.\n",
                    );
                }
                if input_ended || queued.front().is_some_and(String::is_empty) {
                    return Ok(());
                }
                // 沒有待核准時輸入的內容沒有對象:丟掉,免得之後的驗證碼被它擠後面。
                queued.clear();
            }
        }
        if input_ended {
            std::thread::sleep(poll_interval);
            continue;
        }
        match lines.recv_timeout(poll_interval) {
            Ok(line) => queued.push_back(line),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => input_ended = true,
        }
    }
}

/// 輸入一行驗證碼後的結果。
struct TypedCodeOutcome {
    message: String,
    /// 這筆待核准已結束(核准、猜錯太多次或已關閉),不必再提示。
    pairing_ended: bool,
}

/// 以輸入的驗證碼核准待核准的裝置並記稽核;`wrong_codes` 累計這筆待核准猜錯的次數。
fn answer_with_typed_code(
    store: &DeviceStore,
    audit: &AuditLog,
    state_directory: &Path,
    device: &Device,
    line: String,
    wrong_codes: &mut u32,
) -> Result<TypedCodeOutcome, String> {
    let decision = ApprovalDecision::Approve { verification_code: line };
    let (result, message, pairing_ended) = match store.answer_approval(&device.device_id, &decision, SystemTime::now()) {
        Ok(approved) => (
            Some("approved"),
            format!("Approved \"{}\". It can connect now. Press Enter to close.\n", approved.name),
            true,
        ),
        Err(AnswerFailure::CodeMismatch) => {
            *wrong_codes += 1;
            (
                Some("code_mismatch"),
                format!(
                    "The code does not match ({wrong_codes} of {MAX_FAILED_APPROVAL_CODE_ATTEMPTS}). Type the code shown on the new device, or press Enter to close.\n"
                ),
                false,
            )
        }
        Err(AnswerFailure::AttemptsExceeded) => (
            Some("code_attempts_exceeded"),
            "Too many wrong codes; the pairing was cancelled. Run `purrdr pair --wait` again.\n".to_owned(),
            true,
        ),
        Err(AnswerFailure::Closed) => (None, "That pairing request has already ended. Press Enter to close.\n".to_owned(), true),
        Err(AnswerFailure::Storage(error)) => return Err(cannot_update_devices(state_directory, &error)),
    };
    if let Some(result) = result {
        audit.record(
            AuditEvent::DeviceApproval {
                device_id: device.device_id.clone(),
                device_name: device.name.clone(),
                result,
                by_device_id: None,
            },
            SystemTime::now(),
        );
    }
    Ok(TypedCodeOutcome { message, pairing_ended })
}
