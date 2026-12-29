//! 帶 idempotency_key 的 prompt 與啟動(raychiutw/purrdr.host#133):同一支裝置重送同一個識別碼不再做一次，回第一次的結果;第一次確定沒送到 herdr 時才重新執行。
//!
//! 識別碼與結果存在主機服務資料夾的 `accepted-requests.json`(不存 prompt 原文),重啟後仍有效;重啟前沒做完的回 request_interrupted。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::protocol::{ClientMessage, ErrorCode, ServerMessage};
use crate::text_format::hex;

const ACCEPTED_REQUESTS_FILE: &str = "accepted-requests.json";

/// 識別碼保留多久。
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// 最多記幾筆;超過時先丟最舊的已完成項目。
const MAXIMUM_ENTRIES: usize = 1000;

/// 協定上識別碼的長度上限。
pub(crate) const MAXIMUM_KEY_LENGTH: usize = 128;

/// 全主機共用(重送常在另一條連線上)。
#[derive(Clone)]
pub(crate) struct AcceptedRequests {
    entries: Arc<Mutex<HashMap<EntryKey, Entry>>>,
    file: PathBuf,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct EntryKey {
    device_id: String,
    idempotency_key: String,
}

struct Entry {
    fingerprint: String,
    accepted_at: u64,
    outcome: Outcome,
}

#[derive(Clone)]
enum Outcome {
    Running(watch::Receiver<Option<Value>>),
    Finished(Value),
    Interrupted,
}

/// 收下一個帶識別碼的請求的結果。
pub(crate) enum Admission {
    /// 第一次收到：呼叫端要執行，並以 `Completion` 交回結果。
    Fresh(Completion, Pending),
    /// 重送：不執行，等第一次的結果。
    Repeated(Pending),
    /// 同一個識別碼用在內容不同的請求。
    Conflict,
}

/// 第一次執行的結果要交回這裡;沒交回就 drop(被中止)時記成 interrupted。
pub(crate) struct Completion {
    registry: AcceptedRequests,
    entry_key: EntryKey,
    sender: Option<watch::Sender<Option<Value>>>,
}

/// 等某個識別碼的結果。
pub(crate) struct Pending(Outcome);

#[derive(Serialize, Deserialize)]
struct StoredEntry {
    device_id: String,
    idempotency_key: String,
    fingerprint: String,
    accepted_at: u64,
    /// 結果訊息;還沒做完或被中斷時是 null。
    outcome: Option<Value>,
}

impl AcceptedRequests {
    /// 讀主機服務資料夾裡的紀錄;讀不到或格式不對時從空的開始。
    pub fn load(state_directory: &Path) -> AcceptedRequests {
        let file = state_directory.join(ACCEPTED_REQUESTS_FILE);
        let stored: Vec<StoredEntry> = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let entries = stored
            .into_iter()
            .map(|stored| {
                let entry_key = EntryKey {
                    device_id: stored.device_id,
                    idempotency_key: stored.idempotency_key,
                };
                let outcome = stored.outcome.map_or(Outcome::Interrupted, Outcome::Finished);
                let entry = Entry {
                    fingerprint: stored.fingerprint,
                    accepted_at: stored.accepted_at,
                    outcome,
                };
                (entry_key, entry)
            })
            .collect();
        AcceptedRequests {
            entries: Arc::new(Mutex::new(entries)),
            file,
        }
    }

    /// 收下 `message`(帶識別碼的 agent.prompt／agent.start)。
    pub fn admit(&self, device_id: &str, idempotency_key: &str, message: &ClientMessage) -> Admission {
        let fingerprint = fingerprint(message);
        let entry_key = EntryKey {
            device_id: device_id.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let now = unix_seconds(SystemTime::now());
        let mut entries = self.lock();
        forget_expired(&mut entries, now);
        if let Some(existing) = entries.get(&entry_key) {
            if existing.fingerprint != fingerprint {
                return Admission::Conflict;
            }
            return Admission::Repeated(Pending(existing.outcome.clone()));
        }
        let (sender, receiver) = watch::channel(None);
        entries.insert(
            entry_key.clone(),
            Entry {
                fingerprint,
                accepted_at: now,
                outcome: Outcome::Running(receiver.clone()),
            },
        );
        self.save(&entries);
        drop(entries);
        let completion = Completion {
            registry: self.clone(),
            entry_key,
            sender: Some(sender),
        };
        Admission::Fresh(completion, Pending(Outcome::Running(receiver)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<EntryKey, Entry>> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn settle(&self, entry_key: &EntryKey, outcome: Outcome) {
        let mut entries = self.lock();
        if let Some(entry) = entries.get_mut(entry_key) {
            entry.outcome = outcome;
        }
        self.save(&entries);
    }

    fn forget(&self, entry_key: &EntryKey) {
        let mut entries = self.lock();
        entries.remove(entry_key);
        self.save(&entries);
    }

    /// 存檔失敗只少了重啟後的保護，不影響這次請求。
    fn save(&self, entries: &HashMap<EntryKey, Entry>) {
        let file = &self.file;
        let stored: Vec<StoredEntry> = entries
            .iter()
            .map(|(entry_key, entry)| StoredEntry {
                device_id: entry_key.device_id.clone(),
                idempotency_key: entry_key.idempotency_key.clone(),
                fingerprint: entry.fingerprint.clone(),
                accepted_at: entry.accepted_at,
                outcome: match &entry.outcome {
                    Outcome::Finished(reply) => Some(reply.clone()),
                    Outcome::Running(_) | Outcome::Interrupted => None,
                },
            })
            .collect();
        let Ok(bytes) = serde_json::to_vec(&stored) else { return };
        let Some(directory) = file.parent() else { return };
        let temporary = file.with_extension("json.tmp");
        let _ = crate::device_store::create_private_directory(directory)
            .and_then(|()| crate::device_store::write_private_file(&temporary, &bytes))
            .and_then(|()| std::fs::rename(&temporary, file));
    }
}

impl Completion {
    /// 記下結果並交給所有在等的連線;確定沒送到 herdr 的不記,同一個識別碼再送時重新執行。
    pub fn finish(mut self, reply: &ServerMessage) {
        let never_reached = matches!(reply, ServerMessage::ErrorMessage(error) if error.may_have_reached_herdr == Some(false));
        let Ok(reply) = serde_json::to_value(reply) else { return };
        if never_reached {
            self.registry.forget(&self.entry_key);
        } else {
            self.registry.settle(&self.entry_key, Outcome::Finished(reply.clone()));
        }
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(Some(reply));
        }
    }
}

impl Drop for Completion {
    fn drop(&mut self) {
        if self.sender.is_some() {
            self.registry.settle(&self.entry_key, Outcome::Interrupted);
        }
    }
}

impl Pending {
    /// 第一次的結果，換成這次請求的 request_id。
    pub async fn reply(self, request_id: String) -> ServerMessage {
        let finished = match self.0 {
            Outcome::Finished(reply) => Some(reply),
            Outcome::Interrupted => None,
            Outcome::Running(mut receiver) => loop {
                if let Some(reply) = receiver.borrow_and_update().clone() {
                    break Some(reply);
                }
                if receiver.changed().await.is_err() {
                    break receiver.borrow().clone();
                }
            },
        };
        finished
            .and_then(|mut reply| {
                reply["request_id"] = Value::String(request_id.clone());
                serde_json::from_value(reply).ok()
            })
            .unwrap_or_else(|| {
                crate::connection::error(
                    Some(request_id),
                    ErrorCode::RequestInterrupted,
                    "the host service restarted or stopped before this request finished",
                )
            })
    }
}

/// 請求內容(不含 request_id)的雜湊，認出「同一個識別碼、不同內容」。
fn fingerprint(message: &ClientMessage) -> String {
    let mut content = serde_json::to_value(message).unwrap_or_default();
    if let Some(fields) = content.as_object_mut() {
        fields.remove("request_id");
    }
    hex(&Sha256::digest(content.to_string().as_bytes()))
}

fn forget_expired(entries: &mut HashMap<EntryKey, Entry>, now: u64) {
    let oldest_kept = now.saturating_sub(RETENTION.as_secs());
    entries.retain(|_, entry| matches!(entry.outcome, Outcome::Running(_)) || entry.accepted_at >= oldest_kept);
    while entries.len() >= MAXIMUM_ENTRIES {
        let oldest_settled = entries
            .iter()
            .filter(|(_, entry)| !matches!(entry.outcome, Outcome::Running(_)))
            .min_by_key(|(_, entry)| entry.accepted_at)
            .map(|(entry_key, _)| entry_key.clone());
        let Some(oldest_settled) = oldest_settled else { break };
        entries.remove(&oldest_settled);
    }
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or_default()
}
