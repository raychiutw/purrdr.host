//! 更新事件推播(raychiutw/purrdr.host#22、purrdr.ios#ADR-0004):對 `~/.purrdr/push-<裝置>/pairing` 的每支裝置送主機服務事件。
//! 只帶密鑰、事件與版本;密鑰只放在 HTTP 本文。

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::push_delivery;
use crate::push_plugin::PairingCredentials;
use crate::update::UpdateEvent;

/// 送一則推播;回 HTTP 狀態碼，連不上時回錯誤。
pub trait PushTransport: Send {
    fn post_json(&mut self, endpoint: &str, body: &str) -> Result<u16, String>;

    /// 送一則推播，回狀態碼與回應本文;沒有本文的 transport 回空字串。
    fn post_json_with_reply(&mut self, endpoint: &str, body: &str) -> Result<(u16, String), String> {
        self.post_json(endpoint, body).map(|status| (status, String::new()))
    }
}

/// 以 HTTP 送(正式)。
#[derive(Clone)]
pub struct HttpPushTransport {
    agent: ureq::Agent,
}

impl Default for HttpPushTransport {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            // 不跟隨轉址：配對密鑰在本文裡，不能被轉送到別的主機。
            .max_redirects(0)
            .user_agent(concat!("purrdr-host-service/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        HttpPushTransport { agent }
    }
}

/// 測試通知讀回應本文的上限(後台的錯誤本文很短)。
const MAXIMUM_REPLY_BYTES: u64 = 4096;

impl PushTransport for HttpPushTransport {
    fn post_json(&mut self, endpoint: &str, body: &str) -> Result<u16, String> {
        self.post_json_with_reply(endpoint, body).map(|(status, _)| status)
    }

    /// 回狀態碼與本文(最多 `MAXIMUM_REPLY_BYTES`,讀不了是空字串);連不上時回錯誤。
    fn post_json_with_reply(&mut self, endpoint: &str, body: &str) -> Result<(u16, String), String> {
        let mut response = self
            .agent
            .post(endpoint)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let reply = response
            .body_mut()
            .with_config()
            .limit(MAXIMUM_REPLY_BYTES)
            .read_to_string()
            .unwrap_or_default();
        Ok((status, reply))
    }
}

/// 送過的事件紀錄(狀態資料夾裡)。
const SENT_RECORD: &str = "update-push.json";
/// 紀錄只留最近幾個事件。
const MAXIMUM_SENT_EVENTS: usize = 20;
/// 某個家目錄的推播配對。
pub struct UpdateEventPush<'transport> {
    purrdr_directory: PathBuf,
    sent_record: PathBuf,
    transport: &'transport mut dyn PushTransport,
}

impl<'transport> UpdateEventPush<'transport> {
    pub fn new(home: &Path, transport: &'transport mut dyn PushTransport) -> Self {
        UpdateEventPush {
            purrdr_directory: home.join(".purrdr"),
            sent_record: crate::state_directory::default_state_directory(home).join(SENT_RECORD),
            transport,
        }
    }

    /// 同一事件與版本每支裝置只送一次;連不上的下次觸發再送，其他失敗不重試。都不影響呼叫端。
    pub fn send(&mut self, event: &UpdateEvent) {
        let event_id = format!("{}@{}", event.name(), event.version());
        let mut sent = self.read_sent();
        let already_sent = sent
            .iter()
            .find(|entry| entry.event == event_id)
            .map(|entry| entry.devices.clone())
            .unwrap_or_default();
        let mut delivered = Vec::new();
        for pairing in self.pairings() {
            let device = pairing.device_name();
            if already_sent.contains(&device) {
                continue;
            }
            let body = serde_json::json!({"event": event.name(), "version": event.version().to_string()});
            match push_delivery::deliver(self.transport, &pairing, body, push_delivery::EVENT_TTL) {
                Ok((push_delivery::REVOKED, _)) => {}
                Ok(_) => delivered.push(device),
                Err(_) => {}
            }
        }
        if delivered.is_empty() {
            return;
        }
        sent.retain(|entry| entry.event != event_id);
        sent.push(SentEvent {
            event: event_id,
            devices: already_sent.into_iter().chain(delivered).collect(),
        });
        let overflow = sent.len().saturating_sub(MAXIMUM_SENT_EVENTS);
        sent.drain(..overflow);
        let _ = std::fs::write(&self.sent_record, serde_json::to_string_pretty(&SentRecord { sent }).expect("可序列化"));
    }

    fn read_sent(&self) -> Vec<SentEvent> {
        std::fs::read_to_string(&self.sent_record)
            .ok()
            .and_then(|text| serde_json::from_str::<SentRecord>(&text).ok())
            .map(|record| record.sent)
            .unwrap_or_default()
    }

    fn pairings(&self) -> Vec<Pairing> {
        pairings(&self.purrdr_directory)
    }
}

/// `<purrdr 資料夾>/push-*/pairing` 的每支裝置，依資料夾名稱排序。
pub(crate) fn pairings(purrdr_directory: &Path) -> Vec<Pairing> {
    let Ok(entries) = std::fs::read_dir(purrdr_directory) else {
        return Vec::new();
    };
    let mut pairings: Vec<Pairing> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("push-"))
        .filter_map(|entry| Pairing::read(&entry.path()))
        .collect();
    pairings.sort_by(|left, right| left.directory.cmp(&right.directory));
    pairings
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SentRecord {
    sent: Vec<SentEvent>,
}

/// 一個事件(`<event>@<版本>`)已送到的裝置資料夾名稱。
#[derive(serde::Serialize, serde::Deserialize)]
struct SentEvent {
    event: String,
    devices: Vec<String>,
}

/// 一支裝置的配對檔(格式同 app 的 `PushPairingFile`)。
pub(crate) struct Pairing {
    directory: PathBuf,
    pub(crate) endpoint: String,
    pub(crate) key: String,
    /// 這支裝置靜音的聊天(Agent 的 session 值)。
    pub(crate) muted: Vec<String>,
    /// 這支裝置開了「帶內容」(`preview=1`;預設關，raychiutw/purrdr.host#215):done／blocked 才帶最後回覆的開頭。
    pub(crate) include_preview: bool,
    /// 這支裝置收 shell 指令完成推播(預設開;`shell_done=off` 才關,raychiutw/purrdr.host#246)。只管純 shell Pane,不影響 Agent 的 done／blocked。
    pub(crate) notify_shell_done: bool,
}

impl Pairing {
    pub(crate) fn read(directory: &Path) -> Option<Pairing> {
        let credentials = PairingCredentials::parse(&std::fs::read_to_string(directory.join("pairing")).ok()?)?;
        if credentials.endpoint.is_empty() || credentials.key.is_empty() {
            return None;
        }
        let contents = std::fs::read_to_string(directory.join("pairing")).ok()?;
        Some(Pairing {
            directory: directory.to_owned(),
            endpoint: credentials.endpoint,
            key: credentials.key,
            muted: contents.lines().filter_map(|line| line.strip_prefix("muted=")).map(str::to_owned).collect(),
            include_preview: contents.lines().any(|line| line == "preview=1"),
            notify_shell_done: !contents.lines().any(|line| line == "shell_done=off"),
        })
    }

    /// 送出期間重新配對了(密鑰換了)就不是被撤銷的那一組，不刪(同主機外掛)。
    pub(crate) fn remove_if_unchanged(&self) {
        if Pairing::read(&self.directory).is_some_and(|current| current.key == self.key) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    /// 裝置資料夾名稱(`push-<推播裝置 id>`)。
    pub(crate) fn directory_name(&self) -> String {
        self.device_name()
    }

    pub(crate) fn push_device_id(&self) -> Option<String> {
        self.device_name().strip_prefix("push-").map(str::to_owned)
    }

    fn device_name(&self) -> String {
        self.directory.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    }
}
