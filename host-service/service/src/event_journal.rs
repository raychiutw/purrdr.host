//! 事件日誌(raychiutw/purrdr.host#123、ADR-0019):把對話紀錄解析成有序號的事件存在主機服務資料夾的 `journal/`,
//! app 帶主機 ID、日誌 ID 與序號續讀。內容以對話紀錄為準：同 id 的訊息變了就記一筆修正。
//!
//! 每段對話一個 `<路徑雜湊>.jsonl`,一行一筆事件;`journal-id` 不在就是新日誌，舊檔一併清掉。檔案只有本人可讀。

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::claude_transcript;
use crate::connection::error;
use crate::device_store::{create_private_directory, write_private_file};
use crate::http::blocking;
use crate::protocol::{ErrorCode, JournalEvent, JournalEventKind, JournalRead, JournalReadResult, ServerMessage};
use crate::text_format::hex;
use crate::transcript::{self, LongLineScan, Tail, TranscriptFailure};

const JOURNAL_FOLDER: &str = "journal";
const JOURNAL_ID_FILE: &str = "journal-id";
/// `{"enabled": false}` 關閉日誌(期限與容量由 raychiutw/purrdr.host#138 擴充)。
const SETTINGS_FILE: &str = "journal-settings.json";
const JOURNAL_ID_BYTES: usize = 16;
/// 一次收進對話紀錄的上限;落後更多時分段接著收。
const INGEST_STEP_BYTES: u64 = 8 << 20;
/// `journal.read` 沒帶 limit 時最多回幾筆。
const DEFAULT_READ_LIMIT: usize = 500;

/// 主機上的事件日誌;各連線共用。
#[derive(Clone)]
pub(crate) struct EventJournal {
    inner: Arc<JournalInner>,
}

struct JournalInner {
    folder: PathBuf,
    journal_id: String,
    conversations: Mutex<HashMap<String, Conversation>>,
}

/// 一段對話在這次執行中的狀態：已收到對話紀錄的哪裡、各訊息目前內容的雜湊。
struct Conversation {
    file: PathBuf,
    last_seq: u64,
    message_digests: HashMap<String, [u8; 32]>,
    cursor: u64,
    anchor: Vec<u8>,
    scan: LongLineScan,
}

#[derive(Serialize, Deserialize)]
struct StoredEvent {
    seq: u64,
    kind: StoredKind,
    message: String,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredKind {
    Message,
    Correction,
}

#[derive(Deserialize)]
struct Settings {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl EventJournal {
    /// 開啟主機服務資料夾裡的日誌;設定關閉時刪掉既有日誌並回 `None`。
    pub fn open(state_directory: &Path) -> io::Result<Option<EventJournal>> {
        let folder = state_directory.join(JOURNAL_FOLDER);
        if !is_enabled(state_directory) {
            match std::fs::remove_dir_all(&folder) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => return Ok(None),
            }
        }
        let journal_id = load_or_create_journal_id(&folder)?;
        Ok(Some(EventJournal {
            inner: Arc::new(JournalInner {
                folder,
                journal_id,
                conversations: Mutex::new(HashMap::new()),
            }),
        }))
    }

    pub fn journal_id(&self) -> &str {
        &self.inner.journal_id
    }

    /// 收進對話紀錄新增的內容，回傳 `after` 之後最多 `limit` 筆事件與目前最後的序號。
    fn read(&self, transcript_path: &str, after: Option<u64>, limit: usize) -> Result<Page, TranscriptFailure> {
        let mut conversations = self.inner.conversations.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let conversation = match conversations.entry(transcript_path.to_owned()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let file = self.inner.folder.join(format!("{}.jsonl", conversation_file_stem(transcript_path)));
                entry.insert(Conversation::load(file).map_err(|_| TranscriptFailure::Unreadable)?)
            }
        };
        conversation.ingest(Path::new(transcript_path))?;
        let last_seq = conversation.last_seq;
        let start_after = after.filter(|seq| *seq <= last_seq);
        let mut events: Vec<StoredEvent> = stored_events(&conversation.file)
            .map_err(|_| TranscriptFailure::Unreadable)?
            .into_iter()
            .filter(|event| event.seq > start_after.unwrap_or(0))
            .collect();
        let more = events.len() > limit;
        events.truncate(limit);
        Ok(Page {
            events,
            last_seq,
            reset: after.is_some() && start_after.is_none(),
            more,
        })
    }
}

struct Page {
    events: Vec<StoredEvent>,
    last_seq: u64,
    reset: bool,
    more: bool,
}

impl Conversation {
    /// 讀回這段對話已存的事件(重啟後續用序號與去重狀態);寫到一半的尾行截掉。
    fn load(file: PathBuf) -> io::Result<Conversation> {
        let mut conversation = Conversation {
            file,
            last_seq: 0,
            message_digests: HashMap::new(),
            cursor: 0,
            anchor: Vec::new(),
            scan: LongLineScan::default(),
        };
        let bytes = match std::fs::read(&conversation.file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(conversation),
            Err(error) => return Err(error),
        };
        let complete = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |index| index + 1);
        if complete < bytes.len() {
            write_private_file(&conversation.file, &bytes[..complete])?;
        }
        for event in parse_events(&bytes[..complete]) {
            conversation.last_seq = conversation.last_seq.max(event.seq);
            conversation.message_digests.insert(message_id(&event.message), digest(&event.message));
        }
        Ok(conversation)
    }

    /// 從上次的位置收進對話紀錄的完整行;檔案變小或被換掉時從頭再收一次(已記過且沒變的訊息不重記)。
    fn ingest(&mut self, transcript_path: &Path) -> Result<(), TranscriptFailure> {
        loop {
            match transcript::tail(transcript_path, self.cursor, INGEST_STEP_BYTES, &self.anchor, &mut self.scan)? {
                Tail::Lines { chunk, anchor, .. } => {
                    let reached_end = chunk.records.is_empty() || chunk.end == self.cursor;
                    for record in &chunk.records {
                        for message in claude_transcript::messages(&record.text) {
                            self.record(&message).map_err(|_| TranscriptFailure::Unreadable)?;
                        }
                    }
                    self.cursor = chunk.end;
                    self.anchor = anchor;
                    if reached_end {
                        return Ok(());
                    }
                }
                Tail::Shrank { .. } | Tail::Replaced { .. } => {
                    self.cursor = 0;
                    self.anchor = Vec::new();
                    self.scan = LongLineScan::default();
                }
            }
        }
    }

    /// 新的訊息記一筆 message;同 id 而內容不同記一筆 correction;一樣的不記。
    fn record(&mut self, message: &claude_transcript::TranscriptMessage) -> io::Result<()> {
        let text = serde_json::to_string(message).expect("訊息可序列化");
        let message_digest = digest(&text);
        let kind = match self.message_digests.get(&message.id) {
            None => StoredKind::Message,
            Some(known) if *known == message_digest => return Ok(()),
            Some(_) => StoredKind::Correction,
        };
        let event = StoredEvent {
            seq: self.last_seq + 1,
            kind,
            message: text,
        };
        let mut line = serde_json::to_vec(&event).expect("事件可序列化");
        line.push(b'\n');
        append_private(&self.file, &line)?;
        self.last_seq = event.seq;
        self.message_digests.insert(message.id.clone(), message_digest);
        Ok(())
    }
}

/// 處理 `journal.read`:路徑要是這條連線可讀的;主機 ID 或日誌 ID 對不上時從頭給並標 reset。
pub(crate) async fn respond(journal: Option<EventJournal>, host_id: Option<String>, readable: bool, request: JournalRead) -> ServerMessage {
    let Some(journal) = journal else {
        return error(Some(request.request_id), ErrorCode::JournalDisabled, "event journal is turned off");
    };
    if !readable {
        return error(Some(request.request_id), ErrorCode::TranscriptNotAllowed, "session reference is not allowed");
    }
    let limit = match request.limit.map(usize::try_from) {
        None => DEFAULT_READ_LIMIT,
        Some(Ok(limit)) if limit > 0 => limit,
        Some(_) => return error(Some(request.request_id), ErrorCode::InvalidMessage, "limit must be positive"),
    };
    let after = match &request.position {
        None => None,
        Some(position) => {
            let same_journal = Some(&position.host_id) == host_id.as_ref() && position.journal_id == journal.journal_id();
            // 對不上時給一個比任何序號都新的位置，讓 read 判為 reset。
            Some(if same_journal {
                u64::try_from(position.seq).unwrap_or(u64::MAX)
            } else {
                u64::MAX
            })
        }
    };
    let reading = journal.clone();
    let path = request.path.clone();
    match blocking(move || reading.read(&path, after, limit)).await {
        Ok(page) => ServerMessage::JournalReadResult(JournalReadResult {
            request_id: request.request_id,
            host_id,
            journal_id: journal.journal_id().to_owned(),
            reset: page.reset,
            events: page
                .events
                .into_iter()
                .map(|event| JournalEvent {
                    seq: event.seq as i64,
                    kind: match event.kind {
                        StoredKind::Message => JournalEventKind::Message,
                        StoredKind::Correction => JournalEventKind::Correction,
                    },
                    message: event.message,
                })
                .collect(),
            last_seq: page.last_seq as i64,
            more: page.more,
        }),
        Err(TranscriptFailure::Absent) => error(Some(request.request_id), ErrorCode::TranscriptAbsent, "transcript does not exist yet"),
        Err(_) => error(
            Some(request.request_id),
            ErrorCode::TranscriptUnreadable,
            "transcript or journal is not readable",
        ),
    }
}

fn is_enabled(state_directory: &Path) -> bool {
    std::fs::read(state_directory.join(SETTINGS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .is_none_or(|settings| settings.enabled)
}

/// 讀日誌 ID;沒有時是新日誌：清掉舊的對話檔，產生新的 ID。
fn load_or_create_journal_id(folder: &Path) -> io::Result<String> {
    let path = folder.join(JOURNAL_ID_FILE);
    match std::fs::read_to_string(&path) {
        Ok(saved) if !saved.trim().is_empty() => return Ok(saved.trim().to_owned()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    create_private_directory(folder)?;
    let mut random = [0u8; JOURNAL_ID_BYTES];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let journal_id = hex(&random);
    let temporary = folder.join(format!("{JOURNAL_ID_FILE}.tmp"));
    write_private_file(&temporary, journal_id.as_bytes())?;
    std::fs::rename(&temporary, &path)?;
    Ok(journal_id)
}

fn conversation_file_stem(transcript_path: &str) -> String {
    hex(&Sha256::digest(transcript_path.as_bytes())[..16])
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn message_id(message: &str) -> String {
    serde_json::from_str::<serde_json::Value>(message)
        .ok()
        .and_then(|value| value["id"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn stored_events(file: &Path) -> io::Result<Vec<StoredEvent>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(parse_events(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn parse_events(bytes: &[u8]) -> Vec<StoredEvent> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect()
}

#[cfg(unix)]
fn append_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)?.write_all(bytes)
}

#[cfg(not(unix))]
fn append_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
}
