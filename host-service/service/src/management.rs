//! 主機上的管理指令(與執行中的主機服務共用 `devices.json`):
//! - `pair [--read-only] [--address <https 位址>] [--wait]`:顯示 QR code、HTTPS 位址與一次性配對碼;
//!   `--wait` 印完後等使用者按 Enter 才結束(herdr 快捷鍵的 popup 在指令結束時就關掉，raychiutw/purrdr.host#47)
//! - `devices`:列出裝置與最後連線時間
//! - `revoke <裝置 ID>`:撤銷裝置
//! - `relay set --key-stdin --ticket-endpoint <https 網址>`／`relay remove`／`relay status`:中繼配對金鑰(#219，比照推播配對);
//!   金鑰只從 stdin 收(命令列參數會出現在行程清單與 shell 歷史，#224)
//! - `file-roots list|add <path>|remove <path>`:主機檔案管理允許的根目錄(只能在主機上改，預設家目錄;ADR-0031)
//! - `bypass-permissions allow|deny`:允許或關閉 app 以 Claude 的略過權限啟動 Agent(只能在主機上改，預設允許)
//!
//! 每個指令都接受 `--state-dir <資料夾>`(預設 `~/.purrdr/host-service`)。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;

use crate::audit_log::{AuditEvent, AuditLog, RevokedBy};
use crate::device_store::{Approval, Device, DeviceStore, PAIRING_CODE_LIFETIME, RevokeFailure};
use crate::herdr_socket::{Platform, SocketEnvironment};
use crate::state_directory::resolve_state_directory;

/// 命令列上的金鑰一律拒絕(`--key <hex>`、`--key=<hex>` 都是);訊息不含那個值,它就是金鑰。
const KEY_ARGUMENT_REFUSED: &str =
    "--key is not accepted: a key on the command line shows in the process list and the shell history; use --key-stdin and give the key on stdin";

const USAGE: &str = "usage: purrdr pair [--read-only] [--address <https address>] [--wait] | devices | revoke <device id> | relay set --key-stdin --ticket-endpoint <https url>|remove|status | bypass-permissions allow|deny | file-roots list|add <path>|remove <path>  [--state-dir <dir>]";

#[derive(Default)]
struct Options {
    state_directory: Option<PathBuf>,
    address: Option<String>,
    read_only: bool,
    wait: bool,
    /// 只有 `relay set` 用的選項。
    relay_set: RelaySetOptions,
    positionals: Vec<String>,
}

/// `relay set` 專用的選項(別的指令收到就拒絕,見 `run_with_input`)。
#[derive(Default)]
struct RelaySetOptions {
    /// `--key-stdin`:金鑰從 stdin 讀(命令列參數會出現在行程清單與 shell 歷史)。
    key_from_stdin: bool,
    ticket_endpoint: Option<String>,
}

impl RelaySetOptions {
    /// 一個 `relay set` 專用的選項都沒給。
    fn is_unset(&self) -> bool {
        !self.key_from_stdin && self.ticket_endpoint.is_none()
    }

    /// `relay set` 需要的全部都給了才回憑證網址(金鑰要從 stdin 讀)。
    fn ticket_endpoint_if_complete(&self) -> Option<&str> {
        match (self.key_from_stdin, &self.ticket_endpoint) {
            (true, Some(ticket)) => Some(ticket),
            _ => None,
        }
    }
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
                // 不收命令列上的金鑰,也不把後面那個值印出來(它就是金鑰)。
                "--key" => return Err(KEY_ARGUMENT_REFUSED.to_owned()),
                flag if flag.starts_with("--key=") => return Err(KEY_ARGUMENT_REFUSED.to_owned()),
                "--key-stdin" => options.relay_set.key_from_stdin = true,
                "--ticket-endpoint" => options.relay_set.ticket_endpoint = Some(value()?),
                "--read-only" => options.read_only = true,
                "--wait" => options.wait = true,
                flag if flag.starts_with("--") => return Err(format!("unknown argument: {flag}\n{USAGE}")),
                positional => options.positionals.push(positional.to_owned()),
            }
        }
        Ok(options)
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
    if stdin.is_terminal() {
        // 手動在終端機打:沒有提示、貼上的金鑰還會被終端機回顯在畫面與捲動紀錄。不從終端機讀,請人用管線或檔案導入。
        return run_with_input(arguments, platform, environment, now, &mut std::io::empty());
    }
    run_with_input(arguments, platform, environment, now, &mut stdin.lock())
}

/// 同 [`run`],stdin 由呼叫端給(`relay set --key-stdin` 從這裡讀金鑰;測試注入)。
pub fn run_with_input(
    arguments: &[String],
    platform: Platform,
    environment: &SocketEnvironment,
    now: SystemTime,
    input: &mut dyn std::io::BufRead,
) -> Result<String, String> {
    let (command, rest) = arguments.split_first().ok_or(USAGE)?;
    let options = Options::parse(rest)?;
    let state_directory = options
        .state_directory
        .clone()
        .or_else(|| resolve_state_directory(platform, environment))
        .ok_or("cannot find the home directory; pass --state-dir")?;
    // 只有 `relay set` 用的選項:別的指令收到就明確拒絕,不能默默忽略(例如 `relay remove --key-stdin` 其實沒讀金鑰)。
    let is_relay_set = command == "relay" && options.positionals.first().is_some_and(|action| action == "set");
    if !is_relay_set && !options.relay_set.is_unset() {
        return Err(USAGE.to_owned());
    }
    let accepts_only = |allowed_positionals: usize, allows_pair_flags: bool| {
        if options.positionals.len() != allowed_positionals || (!allows_pair_flags && (options.read_only || options.wait || options.address.is_some())) {
            Err(USAGE.to_owned())
        } else {
            Ok(())
        }
    };
    match command.as_str() {
        "pair" => {
            accepts_only(0, true)?;
            let printed = pair(&state_directory, options.address, options.read_only, now)?;
            Ok(if options.wait {
                format!("{printed}\nPress Enter to close.\n")
            } else {
                printed
            })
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
        "file-roots" => {
            if options.read_only || options.wait || options.address.is_some() {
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

fn pair(state_directory: &Path, address: Option<String>, read_only: bool, now: SystemTime) -> Result<String, String> {
    let address = match address {
        Some(address) => address,
        None => saved_address(state_directory).ok_or("no HTTPS address configured; pass --address https://<host>.<tailnet>.ts.net")?,
    };
    let address = address.trim_end_matches('/').to_owned();
    let host = address.strip_prefix("https://").unwrap_or_default();
    if host.is_empty() || host.contains(['/', ' ', '?', '#']) {
        return Err(format!("address must look like https://<host>.<tailnet>.ts.net, got {address}"));
    }

    let pairing_code = DeviceStore::new(state_directory)
        .create_pairing_code(read_only, now)
        .map_err(|error| format!("cannot save pairing code in {}: {error}", state_directory.display()))?;
    AuditLog::new(state_directory).record(AuditEvent::PairingCodeCreated { read_only }, now);

    let (invitation_fields, warning) = relay_invitation_fields(state_directory);
    let (url_scheme, app_name) = pairing_app(state_directory);
    let invitation = format!(
        "{url_scheme}://pair?address={}&code={}{}",
        percent_encoded(&address),
        pairing_code.code,
        invitation_fields
    );
    let qr_code = QrCode::new(invitation.as_bytes()).map_err(|error| format!("cannot render QR code: {error}"))?;
    // 終端機多半是深色背景：反轉顏色，讓 QR code 以淺底深點呈現。
    let rendered = qr_code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    let access = if read_only { "read-only" } else { "full access" };
    let minutes = PAIRING_CODE_LIFETIME.as_secs() / 60;
    let mut output = String::new();
    let _ = writeln!(output, "{rendered}");
    let _ = writeln!(output, "Scan with {app_name} (Add host → HTTPS), or enter manually:");
    let _ = writeln!(output, "  Address:      {address}");
    let _ = writeln!(
        output,
        "  Pairing code: {}  ({access}; single use, expires in {minutes} minutes)",
        pairing_code.code
    );
    let _ = writeln!(output, "  Link:         {invitation}");
    if let Some(warning) = warning {
        let _ = writeln!(output, "{warning}");
    }
    Ok(output)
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

/// 主機已啟用中繼時,連結多帶的兩個選填欄位(中繼定位與主機 Noise 公鑰指紋,ADR-0030);沒啟用或配對檔讀不出來回空字串,連結維持原樣(HTTPS／SSH 配對照常)。
/// 身分金鑰只做唯讀載入,不會因為印配對連結而建立(身分由主機服務啟動時建立);已啟用中繼卻讀不到指紋時,欄位照樣省略,
/// 但回一行警告讓使用者看得到(而不是悄悄少掉純中繼配對)。
fn relay_invitation_fields(state_directory: &Path) -> (String, Option<String>) {
    use crate::relay::PairingStore;
    use crate::relay::pairing_wire::{host_fingerprint, invitation_suffix};
    let Some(key_hash) = PairingStore::new(state_directory).load().ok().flatten().and_then(|pairing| pairing.key_hash()) else {
        return (String::new(), None);
    };
    match crate::host_identity::load(state_directory) {
        Ok(Some(identity)) => (invitation_suffix(&key_hash, &host_fingerprint(identity.noise_public())), None),
        Ok(None) => (
            String::new(),
            Some(
                "Warning: relay is enabled but the host identity key does not exist yet (start the host service once); the link has no relay fields."
                    .to_owned(),
            ),
        ),
        Err(error) => (
            String::new(),
            Some(format!(
                "Warning: relay is enabled but the host identity key cannot be read ({error}); the link has no relay fields."
            )),
        ),
    }
}

/// 安裝流程寫在 `config.json` 的 `https_address`。
fn saved_address(state_directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(state_directory.join("config.json")).ok()?;
    let config: serde_json::Value = serde_json::from_str(&text).ok()?;
    config["https_address"].as_str().map(str::to_owned)
}

fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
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

/// 從 stdin 讀金鑰:第一行、去掉前後空白。空的或讀不到都回明確錯誤,錯誤訊息不含讀到的內容(它可能就是金鑰)。
fn read_key(input: &mut dyn std::io::BufRead) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Read};
    let mut line = String::new();
    // 金鑰只有 64 個字元:最多讀 1 KiB,避免被餵一個沒完沒了的 stdin。
    BufReader::new(input.take(1024))
        .read_line(&mut line)
        .map_err(|_| "cannot read the key from stdin".to_owned())?;
    let key = line.trim_start_matches('\u{feff}').trim();
    if key.is_empty() {
        return Err("no key on stdin; pipe the 64-character hex key into `purrdr relay set --key-stdin`".to_owned());
    }
    Ok(key.to_owned())
}

/// 中繼配對金鑰:`set`(金鑰只從 stdin 收，輸出不回顯)、`remove`、`status`(只印雜湊與網址，不印金鑰)。
fn relay(state_directory: &Path, options: &Options, now: SystemTime, input: &mut dyn std::io::BufRead) -> Result<String, String> {
    use crate::relay::pairing::RelayKey;
    use crate::relay::{Pairing, PairingStore};
    let store = PairingStore::new(state_directory);
    let audit = AuditLog::new(state_directory);
    match options.positionals.first().map(String::as_str) {
        Some("set") if options.positionals.len() == 1 => {
            let Some(ticket_endpoint) = options.relay_set.ticket_endpoint_if_complete() else {
                return Err(USAGE.to_owned());
            };
            let key = RelayKey::parse(&read_key(input)?).map_err(str::to_owned)?;
            let pairing = Pairing {
                key,
                ticket_endpoint: ticket_endpoint.to_owned(),
            };
            pairing.validate().map_err(str::to_owned)?;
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
            Ok("Relay pairing saved. The running host service picks it up within 10 seconds.\n".to_owned())
        }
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
            Ok(Some(pairing)) => Ok(format!(
                "Relay pairing set (key hash {}).\n  Ticket endpoint: {}\n",
                pairing.key_hash().unwrap_or_default(),
                pairing.ticket_endpoint
            )),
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
            Err(error @ RootError::Storage(_)) => Err(error.to_string()),
            Err(error) => Err(format!("{path}: {error}")),
        },
        ["remove", path] => match file_roots::remove(state_directory, home, path) {
            Ok(removed) => {
                audit("removed", &removed);
                Ok(format!("Allowed root removed: {}\n", removed.display()))
            }
            Err(error @ RootError::Storage(_)) => Err(error.to_string()),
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
        Err(RevokeFailure::Storage(error)) => Err(format!("cannot update devices in {}: {error}", state_directory.display())),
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
