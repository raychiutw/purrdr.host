//! `purrdr tailscale set|off|status`:Tailscale 設定(ADR-0035)。
//!
//! 設好 `tailscale serve` 並把 HTTPS 位址寫進 `config.json`(`purrdr pair` 讀它);自己的紀錄放在 `tailscale.json`,`off` 只還原紀錄裡的東西。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{DEFAULT_HTTPS_PORT, OwnServe, PortUse, ServeStatus, Tailscale, TailscaleError, certificate_transparency_notice, https_address};
use crate::install::InstallPlatform;
use crate::install::system::HostSystem;

/// Tailscale 設定的紀錄(`<狀態資料夾>/tailscale.json`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleRecord {
    /// 設了 serve 的 HTTPS 埠。
    pub https_port: u16,
    /// serve 轉到的本機埠。
    pub port: u16,
    /// 寫入 `config.json` 的 HTTPS 位址。
    pub https_address: String,
}

impl TailscaleRecord {
    fn own_serve(&self) -> OwnServe {
        OwnServe {
            https_port: self.https_port,
            port: self.port,
        }
    }

    /// 位址裡的主機名稱。
    fn host_name(&self) -> &str {
        let address = self.https_address.strip_prefix("https://").unwrap_or(&self.https_address);
        address.split([':', '/']).next().unwrap_or_default()
    }
}

/// CT 說明怎麼取得同意。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// `--yes`:直接同意。
    Agreed,
    /// 有終端機:顯示說明並詢問。
    Ask,
    /// 沒辦法詢問(沒有終端機、CI、`--json`):需要同意就停止。
    Unavailable,
}

/// `purrdr tailscale set` 的參數。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetRequest {
    /// `--https-port`;沒指定時用上次設定的埠，沒有就 443。
    pub https_port: Option<u16>,
    pub consent: Consent,
}

/// `set` 成功。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetOutcome {
    pub https_address: String,
    pub https_port: u16,
    /// 沒能完成、但不影響結果的項目(例如關掉換埠前的舊 HTTPS 埠)。
    pub warnings: Vec<String>,
}

/// `off` 的結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OffOutcome {
    /// 原本有 Tailscale 設定。
    pub was_set: bool,
    /// 移除了自己設的 serve。
    pub serve_removed: bool,
    /// serve 已被改成別的服務而保留(`路徑 -> 目標`)。
    pub serve_left: Option<String>,
    /// 清掉了自己寫入的 HTTPS 位址。
    pub address_cleared: bool,
}

/// `status` 的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusReport {
    NotSet,
    Set {
        https_address: String,
        https_port: u16,
        serve: ServeStatus,
    },
}

/// Tailscale 設定;`system` 是外部指令的接縫(測試用假系統)。
pub struct TailscaleSetup<S: HostSystem> {
    platform: InstallPlatform,
    state_directory: PathBuf,
    system: S,
}

impl<S: HostSystem> TailscaleSetup<S> {
    pub fn new(platform: InstallPlatform, state_directory: PathBuf, system: S) -> Self {
        TailscaleSetup {
            platform,
            state_directory,
            system,
        }
    }

    /// 取回系統(測試檢查假系統狀態)。
    pub fn system(&self) -> &S {
        &self.system
    }

    /// 取回系統(測試調整假系統狀態)。
    pub fn system_mut(&mut self) -> &mut S {
        &mut self.system
    }

    /// 設好 serve、寫入 HTTPS 位址與紀錄。`prompt` 在 `Consent::Ask` 時顯示 CT 說明並回答是否同意。
    pub fn set(&mut self, request: &SetRequest, mut prompt: impl FnMut(&str) -> bool) -> Result<SetOutcome, TailscaleError> {
        let previous = current_record(&self.state_directory)?;
        let port = crate::install::installed_port(&self.state_directory).unwrap_or(crate::DEFAULT_PORT);
        let tailscale = Tailscale::locate(&mut self.system, self.platform)?;
        let host_name = tailscale.host_name(&mut self.system)?;
        let https_port = request
            .https_port
            .or(previous.as_ref().map(|record| record.https_port))
            .unwrap_or(DEFAULT_HTTPS_PORT);
        let own = previous.as_ref().map(TailscaleRecord::own_serve);
        let in_place = match tailscale.check_https_port(&mut self.system, https_port, port, own)? {
            PortUse::Free => false,
            PortUse::Ours { in_place } => in_place,
            PortUse::Taken(handlers) => {
                let suggestion = tailscale.suggest_https_port(&mut self.system, port, own)?;
                return Err(TailscaleError::ServePortTaken {
                    https_port,
                    handlers,
                    available: suggestion.port.filter(|candidate| *candidate != https_port),
                });
            }
        };
        // 主機名稱和上次相同就不再提醒。
        if previous.as_ref().is_none_or(|record| record.host_name() != host_name) {
            let notice = certificate_transparency_notice(&host_name);
            match request.consent {
                Consent::Agreed => {}
                Consent::Ask if prompt(&notice) => {}
                Consent::Ask => return Err(TailscaleError::Declined),
                Consent::Unavailable => return Err(TailscaleError::ConsentRequired { notice }),
            }
        }

        if !in_place {
            tailscale.serve(&mut self.system, https_port, port)?;
        }
        let record = TailscaleRecord {
            https_port,
            port,
            https_address: https_address(&host_name, https_port),
        };
        write_record(&self.state_directory, &record)?;
        write_https_address(&self.state_directory, Some(&record.https_address))?;

        let mut warnings = Vec::new();
        // 換了 HTTPS 埠:關掉上次設的舊埠。
        if let Some(previous) = previous.filter(|previous| previous.https_port != https_port)
            && let Err(error) = tailscale.remove_serve(&mut self.system, previous.https_port, previous.port)
        {
            warnings.push(format!("the previous HTTPS {} was not removed: {error}", previous.https_port));
        }
        Ok(SetOutcome {
            https_address: record.https_address,
            https_port,
            warnings,
        })
    }

    /// 取消 Tailscale 設定:只移除紀錄裡自己設的 serve;HTTPS 位址等於自己寫入的值才清除。
    pub fn off(&mut self) -> Result<OffOutcome, TailscaleError> {
        let Some(record) = current_record(&self.state_directory)? else {
            return Ok(OffOutcome::default());
        };
        let mut outcome = OffOutcome {
            was_set: true,
            ..OffOutcome::default()
        };
        match Tailscale::locate(&mut self.system, self.platform) {
            Ok(tailscale) => {
                let had_serve = !tailscale.https_handlers(&mut self.system, record.https_port)?.is_empty();
                match tailscale.remove_serve(&mut self.system, record.https_port, record.port) {
                    Ok(()) => outcome.serve_removed = had_serve,
                    Err(TailscaleError::ServeChanged { handlers, .. }) => outcome.serve_left = Some(handlers),
                    Err(error) => return Err(error),
                }
            }
            // Tailscale 已移除:serve 也跟著沒了,只清自己的紀錄。
            Err(TailscaleError::Missing) => {}
            Err(error) => return Err(error),
        }
        if read_https_address(&self.state_directory)?.as_deref() == Some(record.https_address.as_str()) {
            write_https_address(&self.state_directory, None)?;
            outcome.address_cleared = true;
        }
        remove_record(&self.state_directory)?;
        Ok(outcome)
    }

    /// 目前的 Tailscale 設定與 serve 狀態。
    pub fn status(&mut self) -> Result<StatusReport, TailscaleError> {
        let Some(record) = current_record(&self.state_directory)? else {
            return Ok(StatusReport::NotSet);
        };
        let serve = match Tailscale::locate(&mut self.system, self.platform) {
            Ok(tailscale) => tailscale.serve_status(&mut self.system, record.https_port, record.port),
            Err(error) => ServeStatus::Unavailable(error.to_string()),
        };
        Ok(StatusReport::Set {
            https_address: record.https_address,
            https_port: record.https_port,
            serve,
        })
    }
}

/// 自己的紀錄;沒有時讀舊安裝紀錄裡由安裝設的 serve(尚未移轉的主機)。
fn current_record(state_directory: &Path) -> Result<Option<TailscaleRecord>, TailscaleError> {
    if let Some(record) = read_record(state_directory)? {
        return Ok(Some(record));
    }
    Ok(
        crate::install::installed_serve(state_directory).map(|(https_port, port, https_address)| TailscaleRecord {
            https_port,
            port,
            https_address,
        }),
    )
}

/// 目前的 Tailscale 設定(狀態顯示用);沒有設定時 None。
pub(crate) fn recorded_setup(state_directory: &Path) -> Option<TailscaleRecord> {
    current_record(state_directory).ok().flatten()
}

/// 舊安裝紀錄設的 serve 轉進自己的紀錄,serve 與 HTTPS 位址不動;已有紀錄時不覆蓋。
pub(crate) fn adopt_installer_serve(state_directory: &Path, record: &TailscaleRecord) -> Result<(), TailscaleError> {
    if read_record(state_directory)?.is_some() {
        return Ok(());
    }
    write_record(state_directory, record)
}

/// 解除安裝用:移除紀錄裡 Purrdr 自己設的 serve;沒有紀錄時什麼都不做。
pub(crate) fn remove_recorded_serve(system: &mut impl HostSystem, platform: InstallPlatform, state_directory: &Path) -> Result<(), TailscaleError> {
    let Some(record) = current_record(state_directory)? else {
        return Ok(());
    };
    match Tailscale::locate(system, platform) {
        Ok(tailscale) => tailscale.remove_serve(system, record.https_port, record.port),
        // Tailscale 已移除:serve 也跟著沒了。
        Err(TailscaleError::Missing) => Ok(()),
        Err(error) => Err(error),
    }
}

fn record_file(state_directory: &Path) -> PathBuf {
    state_directory.join("tailscale.json")
}

fn config_file(state_directory: &Path) -> PathBuf {
    state_directory.join("config.json")
}

fn io_error(path: &Path, error: impl std::fmt::Display) -> TailscaleError {
    TailscaleError::Io(format!("{}: {error}", path.display()))
}

fn read_record(state_directory: &Path) -> Result<Option<TailscaleRecord>, TailscaleError> {
    let path = record_file(state_directory);
    match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(&path, error)),
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|error| io_error(&path, error)),
    }
}

fn write_record(state_directory: &Path, record: &TailscaleRecord) -> Result<(), TailscaleError> {
    let path = record_file(state_directory);
    let text = serde_json::to_string_pretty(record).expect("可序列化");
    crate::atomic_file::write_atomically(&path, text.as_bytes()).map_err(|error| io_error(&path, error))
}

fn remove_record(state_directory: &Path) -> Result<(), TailscaleError> {
    let path = record_file(state_directory);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io_error(&path, error)),
        _ => Ok(()),
    }
}

/// `config.json` 的內容;沒有檔案時是空物件。
fn read_config(state_directory: &Path) -> Result<serde_json::Map<String, Value>, TailscaleError> {
    let path = config_file(state_directory);
    let text = match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(serde_json::Map::new()),
        Err(error) => return Err(io_error(&path, error)),
        Ok(text) => text,
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(config)) => Ok(config),
        Ok(_) => Err(io_error(&path, "not a JSON object")),
        Err(error) => Err(io_error(&path, error)),
    }
}

fn read_https_address(state_directory: &Path) -> Result<Option<String>, TailscaleError> {
    Ok(read_config(state_directory)?.get("https_address").and_then(Value::as_str).map(str::to_owned))
}

/// 改 `config.json` 的 `https_address`(None 移除),其他欄位不動。
fn write_https_address(state_directory: &Path, address: Option<&str>) -> Result<(), TailscaleError> {
    let mut config = read_config(state_directory)?;
    match address {
        Some(address) => {
            config.insert("https_address".into(), Value::String(address.to_owned()));
        }
        None => {
            config.remove("https_address");
        }
    }
    let path = config_file(state_directory);
    let text = serde_json::to_string_pretty(&config).expect("可序列化");
    crate::atomic_file::write_atomically(&path, text.as_bytes()).map_err(|error| io_error(&path, error))
}
