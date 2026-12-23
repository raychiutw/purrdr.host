//! 稽核紀錄 `audit.log`(JSON Lines):配對、連線、撤銷、寫入類操作、主機取檔與登入 Shell 的開關。不記 prompt、按鍵、終端機與檔案內容。

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::connection_transport::ConnectionTransport;
use crate::service_log::RotatingLog;

/// 一筆稽核事件。欄位只放識別資訊，不放操作內容。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditEvent {
    PairingCodeCreated {
        read_only: bool,
    },
    Paired {
        device_id: String,
        device_name: String,
        read_only: bool,
    },
    /// SSH 登入後以 `ssh-pair` 換得裝置權杖(purrdr.ios#ADR-0018)。
    PairedOverSsh {
        device_id: String,
        device_name: String,
        read_only: bool,
    },
    PairingFailed {
        reason: &'static str,
    },
    Connected {
        device_id: String,
        /// 這條連線的傳輸(#318):`https`、`ssh`(主機橋接)或 `relay`;之後新增傳輸時擴充。
        transport: &'static str,
    },
    ConnectionRejected {
        reason: &'static str,
        device_id: Option<String>,
    },
    /// 被拒絕的連線太多時，超過上限沒逐筆記的合併成一筆(上一個視窗內被略過的 `count` 筆 `ConnectionRejected`)。
    ConnectionRejectionsSuppressed {
        count: u32,
    },
    Revoked {
        device_id: String,
        by: RevokedBy,
        /// `by` 是 `app` 時，發出撤銷的裝置。
        #[serde(skip_serializing_if = "Option::is_none")]
        by_device_id: Option<String>,
    },
    Write {
        device_id: String,
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pane_id: Option<String>,
        /// agent.start 的 args 旗標名稱(認不得的記成 `?`),不記值。
        #[serde(skip_serializing_if = "Option::is_none")]
        arguments: Option<Vec<String>>,
        allowed: bool,
    },
    /// 主機取檔(raychiutw/purrdr.ios#227):路徑、結果(`FileStatus` 或 `changed`)與大小，不記內容。
    FileAccess {
        device_id: String,
        operation: &'static str,
        path: String,
        result: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    /// 允許的根目錄被增減(主機上的 `purrdr file-roots`;`action` 是 `added` 或 `removed`):記路徑，沒有裝置(只能在主機上改)。
    FileRoots {
        action: &'static str,
        path: String,
    },
    /// 主機檔案管理(raychiutw/purrdr.host#295、ADR-0031):哪支裝置、什麼動作(`download`、`delete`、`delete_dry_run`、`rename`、`mkdir`、`move`、`copy`、`text_write`、`upload`)、
    /// 路徑(`destination_path` 是 move／copy／rename 的目的)、結果(`ok` 或 `files_*` 錯誤碼)與時間;**不記檔案內容**。批次動作每個項目一筆。
    FilesAction {
        device_id: String,
        action: &'static str,
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        destination_path: Option<String>,
        result: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    /// 上傳(raychiutw/purrdr.host#16):存成的路徑、宣告的大小與結果(stored、too_large、invalid、failed),不記內容。
    Upload {
        device_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        size: u64,
        result: &'static str,
    },
    /// 新裝置待核准的結果(raychiutw/purrdr.host#205)。`result`:`auto_approved_first_device`(主機上沒有已核准裝置)、
    /// `legacy_app_approved`(不認得待核准流程的舊 app，權杖立刻可用)、`pending`、`approved`、`denied`、`expired`、`cancelled`(純中繼配對的 app 在核准前離開，待核准作廢)、
    /// `code_mismatch`(核准時驗證碼不符，沒核准;此時 device_name 為空)。`by_device_id` 是核准或拒絕的裝置。
    DeviceApproval {
        device_id: String,
        device_name: String,
        result: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        by_device_id: Option<String>,
    },
    /// 中繼配對金鑰(raychiutw/purrdr.host#219):只記設定與移除、誰做的,**不記金鑰與網址**。`action` 是 `set` 或 `removed`;主機上以指令操作時沒有 `by_device_id`。
    RelayPairing {
        action: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        by_device_id: Option<String>,
    },
    OrcaPairing {
        action: &'static str,
    },
    /// 登入 Shell(raychiutw/purrdr.host#208):只記開啟與關閉(誰、哪個 Shell、關閉原因)，不記任何輸入輸出。
    Shell {
        device_id: String,
        shell_id: String,
        /// `opened` 或 `closed`。
        action: &'static str,
        /// `closed` 時的原因:`closed`(手動)、`exited`(Shell 自己結束)、`idle`、`shutdown`(主機服務結束)。
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'static str>,
    },
}

/// 誰撤銷的。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokedBy {
    /// 主機上的管理指令。
    Host,
    /// 裝置自己(app 刪除主機時)。
    Device,
    /// 某支裝置的 app 以 devices.revoke 撤銷。
    App,
    /// 主機服務:經中繼核准了,但憑證沒有送到那支裝置。
    Undelivered,
}

#[derive(Serialize)]
struct AuditLine<'a> {
    time: String,
    #[serde(flatten)]
    event: &'a AuditEvent,
    /// 只有 TLS 對外監聽的連線才記(本機與中繼沒有有意義的來源)。
    #[serde(skip_serializing_if = "Option::is_none")]
    source_ip: Option<String>,
}

#[derive(Deserialize)]
struct PairingLine {
    event: String,
    device_id: String,
    transport: Option<String>,
    source_ip: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstConnection {
    None,
    OverRelay,
    OtherOrUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingTrace {
    paired_over: Option<ConnectionTransport>,
    first_connection: FirstConnection,
}

impl PairingTrace {
    pub fn proven_transport(self, has_app_key: bool) -> Option<ConnectionTransport> {
        let relay_only = has_app_key && self.first_connection != FirstConnection::OtherOrUnknown;
        self.paired_over.or(relay_only.then_some(ConnectionTransport::Relay))
    }
}

/// 稽核紀錄的大小上限;超過就輪替成 `.1`(比服務 log 大:事後查「誰做了什麼」要能回溯得久一點)。
pub const AUDIT_LOG_MAXIMUM_BYTES: u64 = 5 * 1024 * 1024;

/// 主機服務資料夾裡的 `logs/audit.log`(舊版在資料夾根層的 `audit.log`,第一次開啟時搬進來)。
#[derive(Debug, Clone)]
pub struct AuditLog {
    log: RotatingLog,
    source_ip: Option<IpAddr>,
}

impl AuditEvent {
    /// 待核准作廢(`cancelled`):配對畫面結束、純中繼配對的 app 先離開,或畫面行程當掉。
    pub fn approval_cancelled(device_id: String, device_name: String) -> AuditEvent {
        AuditEvent::DeviceApproval {
            device_id,
            device_name,
            result: "cancelled",
            by_device_id: None,
        }
    }
}

impl AuditLog {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self::with_maximum_bytes(directory, AUDIT_LOG_MAXIMUM_BYTES)
    }

    /// 指定輪替上限(測試用很小的值)。
    pub fn with_maximum_bytes(directory: impl Into<PathBuf>, maximum_bytes: u64) -> Self {
        let directory = directory.into();
        let log = RotatingLog::new(directory.join("logs").join("audit.log"), maximum_bytes);
        if let Err(error) = log.absorb(&directory.join("audit.log")) {
            eprintln!("cannot move the old audit log into {}: {error}", directory.join("logs").display());
        }
        AuditLog { log, source_ip: None }
    }

    /// 之後記的每一筆都帶來源 IP(TLS 對外監聽的連線)。
    pub fn with_source_ip(&self, source_ip: IpAddr) -> AuditLog {
        AuditLog {
            log: self.log.clone(),
            source_ip: Some(source_ip),
        }
    }

    pub fn pairing_traces(&self) -> HashMap<String, PairingTrace> {
        let mut traces: HashMap<String, PairingTrace> = HashMap::new();
        self.log.for_each_line(|line| {
            if !line.contains(r#""event":"paired"#) && !line.contains(r#""event":"connected""#) {
                return;
            }
            let Ok(line) = serde_json::from_str::<PairingLine>(line) else {
                return;
            };
            let paired_over = match line.event.as_str() {
                "paired_over_ssh" => Some(ConnectionTransport::Ssh),
                "paired" => line.source_ip.map(|_| ConnectionTransport::Https),
                "connected" => {
                    if let Some(trace) = traces.get_mut(&line.device_id)
                        && trace.first_connection == FirstConnection::None
                    {
                        trace.first_connection = match line.transport.as_deref().and_then(ConnectionTransport::parse) {
                            Some(ConnectionTransport::Relay) => FirstConnection::OverRelay,
                            _ => FirstConnection::OtherOrUnknown,
                        };
                    }
                    return;
                }
                _ => return,
            };
            let trace = PairingTrace {
                paired_over,
                first_connection: FirstConnection::None,
            };
            traces.insert(line.device_id, trace);
        });
        traces
    }

    /// 附加一筆;寫不進去只印到 stderr,不影響請求本身。
    pub fn record(&self, event: AuditEvent, now: SystemTime) {
        let line = AuditLine {
            time: humantime::format_rfc3339_seconds(now).to_string(),
            event: &event,
            source_ip: self.source_ip.map(|address| address.to_string()),
        };
        let line = serde_json::to_string(&line).expect("稽核事件可序列化");
        if let Err(error) = self.log.append_line(&line) {
            eprintln!("cannot write audit log: {error}");
        }
    }
}
