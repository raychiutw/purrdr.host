//! 事件日誌(raychiutw/purrdr.host#123、ADR-0019):把對話紀錄解析成有序號的事件存在主機服務資料夾的 `journal/`,
//! app 帶主機 ID、日誌 ID 與序號續讀。內容以對話紀錄為準：同 id 的訊息變了就記一筆修正。
//!
//! 每段對話一個 `<路徑雜湊>.jsonl`,一行一筆事件;`journal-id` 不在就是新日誌，舊檔一併清掉。檔案只有本人可讀。
//! 保存期限、容量上限、清除(raychiutw/purrdr.host#138):超過期限或容量時整段對話刪掉，留下 `<路徑雜湊>.base`
//! 記住刪掉時的最後序號，之後序號接著往後、舊位置回 reset。

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent_kind::AgentKind;
use crate::claude_transcript;
use crate::connection::error;
use crate::device_store::{create_private_directory, write_private_file};
use crate::http::blocking;
use crate::journal_privacy;
use crate::protocol::{
    ErrorCode, JournalClear, JournalClearResult, JournalEvent, JournalEventKind, JournalRead, JournalReadResult, JournalRetention, JournalSetRetention,
    JournalSetRetentionResult, JournalState, JournalStatus, JournalStatusResult, ServerMessage,
};
use crate::text_format::hex;
use crate::transcript::{self, LongLineScan, Tail, TranscriptFailure};

const JOURNAL_FOLDER: &str = "journal";
const JOURNAL_ID_FILE: &str = "journal-id";
const SETTINGS_FILE: &str = "journal-settings.json";
const CONVERSATION_EXTENSION: &str = "jsonl";
const BASE_EXTENSION: &str = "base";
const JOURNAL_ID_BYTES: usize = 16;
/// 一次收進對話紀錄的上限;落後更多時分段接著收。
const INGEST_STEP_BYTES: u64 = 8 << 20;
/// `journal.read` 沒帶 limit 時最多回幾筆。
const DEFAULT_READ_LIMIT: usize = 500;
const DEFAULT_CAPACITY_BYTES: u64 = 2 << 30;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// 沒有人讀時也定期套用保存期限。
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 主機上的事件日誌;各連線共用。關閉時仍存在，只是沒有日誌 ID。
#[derive(Clone)]
pub(crate) struct EventJournal {
    inner: Arc<JournalInner>,
}

struct JournalInner {
    state_directory: PathBuf,
    folder: PathBuf,
    state: Mutex<OpenState>,
}

struct OpenState {
    settings: Settings,
    /// 關閉時 `None`。
    journal_id: Option<String>,
    conversations: HashMap<String, Conversation>,
}

/// 一段對話在這次執行中的狀態：已收到對話紀錄的哪裡、各訊息目前內容的雜湊。
struct Conversation {
    file: PathBuf,
    /// 這段對話曾被刪掉時，刪掉當下的最後序號;不大於它的位置要從頭讀。
    base_seq: u64,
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

/// `journal-settings.json`;壞掉或沒有時用預設(開啟、30 天、2 GiB)。
#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    #[serde(default)]
    retention: StoredRetention,
    #[serde(default = "default_capacity_bytes")]
    capacity_bytes: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredRetention {
    Days7,
    #[default]
    Days30,
    Days90,
    Forever,
}

impl StoredRetention {
    fn period(self) -> Option<Duration> {
        match self {
            StoredRetention::Days7 => Some(DAY * 7),
            StoredRetention::Days30 => Some(DAY * 30),
            StoredRetention::Days90 => Some(DAY * 90),
            StoredRetention::Forever => None,
        }
    }
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            enabled: true,
            retention: StoredRetention::default(),
            capacity_bytes: DEFAULT_CAPACITY_BYTES,
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

fn default_capacity_bytes() -> u64 {
    DEFAULT_CAPACITY_BYTES
}

struct Page {
    journal_id: String,
    events: Vec<StoredEvent>,
    last_seq: u64,
    reset: bool,
    more: bool,
}

impl EventJournal {
    /// 開啟主機服務資料夾裡的日誌並套用保存期限與容量;設定關閉時刪掉既有日誌。
    pub fn open(state_directory: &Path) -> io::Result<EventJournal> {
        let settings = load_settings(state_directory);
        let folder = state_directory.join(JOURNAL_FOLDER);
        let journal_id = if settings.enabled {
            Some(load_or_create_journal_id(&folder)?)
        } else {
            remove_folder(&folder)?;
            None
        };
        let journal = EventJournal {
            inner: Arc::new(JournalInner {
                state_directory: state_directory.to_owned(),
                folder,
                state: Mutex::new(OpenState {
                    settings,
                    journal_id,
                    conversations: HashMap::new(),
                }),
            }),
        };
        journal.maintain()?;
        Ok(journal)
    }

    /// 日誌 ID;關閉時 `None`。
    pub fn journal_id(&self) -> Option<String> {
        self.lock().journal_id.clone()
    }

    fn lock(&self) -> MutexGuard<'_, OpenState> {
        self.inner.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 刪掉超過保存期限或容量上限的對話。
    pub fn maintain(&self) -> io::Result<()> {
        let mut state = self.lock();
        self.prune(&mut state, SystemTime::now())
    }

    /// 收進對話紀錄新增的內容(hook 事件觸發，分批文字);日誌關閉時什麼都不做。
    pub(crate) fn ingest(&self, transcript_path: &str, agent: AgentKind) -> Result<(), TranscriptFailure> {
        let mut state = self.lock();
        if state.journal_id.is_none() {
            return Ok(());
        }
        self.conversation(&mut state, transcript_path)?.ingest(Path::new(transcript_path), agent)?;
        self.prune(&mut state, SystemTime::now()).map_err(|_| TranscriptFailure::Unreadable)
    }

    fn conversation<'state>(&self, state: &'state mut OpenState, transcript_path: &str) -> Result<&'state mut Conversation, TranscriptFailure> {
        Ok(match state.conversations.entry(transcript_path.to_owned()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let stem = conversation_file_stem(transcript_path);
                entry.insert(Conversation::load(&self.inner.folder, &stem).map_err(|_| TranscriptFailure::Unreadable)?)
            }
        })
    }

    /// 收進對話紀錄新增的內容，回傳 `after` 之後最多 `limit` 筆事件;日誌關閉時 `Ok(None)`。
    fn read(&self, transcript_path: &str, agent: AgentKind, after: Option<u64>, limit: usize) -> Result<Option<Page>, TranscriptFailure> {
        let mut state = self.lock();
        let Some(journal_id) = state.journal_id.clone() else {
            return Ok(None);
        };
        let conversation = self.conversation(&mut state, transcript_path)?;
        conversation.ingest(Path::new(transcript_path), agent)?;
        let last_seq = conversation.last_seq;
        let start_after = after.filter(|seq| *seq <= last_seq && (conversation.base_seq == 0 || *seq > conversation.base_seq));
        let mut events: Vec<StoredEvent> = stored_events(&conversation.file)
            .map_err(|_| TranscriptFailure::Unreadable)?
            .into_iter()
            .filter(|event| event.seq > start_after.unwrap_or(0))
            .collect();
        let more = events.len() > limit;
        events.truncate(limit);
        self.prune(&mut state, SystemTime::now()).map_err(|_| TranscriptFailure::Unreadable)?;
        Ok(Some(Page {
            journal_id,
            events,
            last_seq,
            reset: after.is_some() && start_after.is_none(),
            more,
        }))
    }

    fn state(&self) -> io::Result<JournalState> {
        let state = self.lock();
        self.describe(&state)
    }

    fn describe(&self, state: &OpenState) -> io::Result<JournalState> {
        let used_bytes = if state.journal_id.is_some() {
            folder_files(&self.inner.folder)?.iter().map(|file| file.length).sum()
        } else {
            0
        };
        Ok(JournalState {
            retention: if state.settings.enabled {
                match state.settings.retention {
                    StoredRetention::Days7 => JournalRetention::Days7,
                    StoredRetention::Days30 => JournalRetention::Days30,
                    StoredRetention::Days90 => JournalRetention::Days90,
                    StoredRetention::Forever => JournalRetention::Forever,
                }
            } else {
                JournalRetention::Off
            },
            journal_id: state.journal_id.clone(),
            used_bytes: i64::try_from(used_bytes).unwrap_or(i64::MAX),
            capacity_bytes: i64::try_from(state.settings.capacity_bytes).unwrap_or(i64::MAX),
        })
    }

    /// 改保存期限;`None` 是關閉(刪掉日誌)。從關閉改回來是新的日誌。
    fn set_retention(&self, retention: Option<StoredRetention>) -> io::Result<JournalState> {
        let mut state = self.lock();
        let mut settings = state.settings.clone();
        match retention {
            None => settings.enabled = false,
            Some(retention) => {
                settings.enabled = true;
                settings.retention = retention;
            }
        }
        save_settings(&self.inner.state_directory, &settings)?;
        state.settings = settings;
        match retention {
            None => {
                state.journal_id = None;
                state.conversations.clear();
                remove_folder(&self.inner.folder)?;
            }
            Some(_) => {
                if state.journal_id.is_none() {
                    state.journal_id = Some(load_or_create_journal_id(&self.inner.folder)?);
                }
                self.prune(&mut state, SystemTime::now())?;
            }
        }
        self.describe(&state)
    }

    /// 刪掉全部內容並換新的日誌 ID;關閉時 `Ok(None)`。
    fn clear(&self) -> io::Result<Option<JournalState>> {
        let mut state = self.lock();
        if state.journal_id.is_none() {
            return Ok(None);
        }
        state.conversations.clear();
        state.journal_id = None;
        remove_folder(&self.inner.folder)?;
        state.journal_id = Some(load_or_create_journal_id(&self.inner.folder)?);
        self.describe(&state).map(Some)
    }

    /// 最久沒寫入的對話先刪：超過保存期限的一律刪，之後總量仍超過容量上限就繼續刪。
    fn prune(&self, state: &mut OpenState, now: SystemTime) -> io::Result<()> {
        if state.journal_id.is_none() {
            return Ok(());
        }
        let files = folder_files(&self.inner.folder)?;
        let mut used_bytes: u64 = files.iter().map(|file| file.length).sum();
        let expiry = state.settings.retention.period().and_then(|period| now.checked_sub(period));
        let mut conversations: Vec<&FolderFile> = files
            .iter()
            .filter(|file| file.path.extension().is_some_and(|extension| extension == CONVERSATION_EXTENSION))
            .collect();
        conversations.sort_by_key(|file| file.modified);
        for file in conversations {
            let expired = expiry.is_some_and(|expiry| file.modified < expiry);
            if !expired && used_bytes <= state.settings.capacity_bytes {
                break;
            }
            let cached_last_seq = state
                .conversations
                .iter()
                .find(|(_, conversation)| conversation.file == file.path)
                .map(|(_, conversation)| conversation.last_seq);
            state.conversations.retain(|_, conversation| conversation.file != file.path);
            let last_seq = match cached_last_seq {
                Some(last_seq) => last_seq,
                None => saved_last_seq(&file.path)?,
            };
            let base_bytes = last_seq.to_string().into_bytes();
            write_private_file(&file.path.with_extension(BASE_EXTENSION), &base_bytes)?;
            std::fs::remove_file(&file.path)?;
            used_bytes = used_bytes.saturating_sub(file.length) + base_bytes.len() as u64;
        }
        Ok(())
    }
}

impl Conversation {
    /// 讀回這段對話已存的事件(重啟後續用序號與去重狀態);寫到一半的尾行截掉。
    fn load(folder: &Path, stem: &str) -> io::Result<Conversation> {
        let file = folder.join(format!("{stem}.{CONVERSATION_EXTENSION}"));
        let base_seq = match std::fs::read_to_string(folder.join(format!("{stem}.{BASE_EXTENSION}"))) {
            Ok(saved) => saved.trim().parse().unwrap_or(0),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error),
        };
        let mut conversation = Conversation {
            file,
            base_seq,
            last_seq: base_seq,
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
    fn ingest(&mut self, transcript_path: &Path, agent: AgentKind) -> Result<(), TranscriptFailure> {
        loop {
            match transcript::tail(transcript_path, self.cursor, INGEST_STEP_BYTES, &self.anchor, &mut self.scan)? {
                Tail::Lines { chunk, anchor, .. } => {
                    let reached_end = chunk.records.is_empty() || chunk.end == self.cursor;
                    for record in &chunk.records {
                        for message in agent.messages(&record.text) {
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
        let text = journal_privacy::journal_text(message);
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
pub(crate) async fn respond(journal: Option<EventJournal>, host_id: Option<String>, agent: Option<AgentKind>, request: JournalRead) -> ServerMessage {
    let Some((journal, journal_id)) = journal.and_then(|journal| journal.journal_id().map(|journal_id| (journal, journal_id))) else {
        return disabled(request.request_id);
    };
    let Some(agent) = agent else {
        return error(Some(request.request_id), ErrorCode::TranscriptNotAllowed, "session reference is not allowed");
    };
    let limit = match request.limit.map(usize::try_from) {
        None => DEFAULT_READ_LIMIT,
        Some(Ok(limit)) if limit > 0 => limit,
        Some(_) => return error(Some(request.request_id), ErrorCode::InvalidMessage, "limit must be positive"),
    };
    let after = match &request.position {
        None => None,
        Some(position) => {
            let same_journal = Some(&position.host_id) == host_id.as_ref() && position.journal_id == journal_id;
            // 對不上時給一個比任何序號都新的位置，讓 read 判為 reset。
            Some(if same_journal {
                u64::try_from(position.seq).unwrap_or(u64::MAX)
            } else {
                u64::MAX
            })
        }
    };
    let path = request.path.clone();
    match blocking(move || journal.read(&path, agent, after, limit)).await {
        Ok(Some(page)) => ServerMessage::JournalReadResult(JournalReadResult {
            request_id: request.request_id,
            host_id,
            reset: page.reset || page.journal_id != journal_id,
            journal_id: page.journal_id,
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
        Ok(None) => disabled(request.request_id),
        Err(TranscriptFailure::Absent) => error(Some(request.request_id), ErrorCode::TranscriptAbsent, "transcript does not exist yet"),
        Err(_) => error(
            Some(request.request_id),
            ErrorCode::TranscriptUnreadable,
            "transcript or journal is not readable",
        ),
    }
}

/// 處理 `journal.status`。
pub(crate) async fn status(journal: Option<EventJournal>, request: JournalStatus) -> ServerMessage {
    let Some(journal) = journal else {
        return unavailable(request.request_id);
    };
    match blocking(move || journal.state()).await {
        Ok(state) => ServerMessage::JournalStatusResult(JournalStatusResult {
            request_id: request.request_id,
            journal: state,
        }),
        Err(failure) => storage_error(request.request_id, &failure),
    }
}

/// 處理 `journal.set_retention`。
pub(crate) async fn set_retention(journal: Option<EventJournal>, request: JournalSetRetention) -> ServerMessage {
    let Some(journal) = journal else {
        return unavailable(request.request_id);
    };
    let retention = match request.retention {
        JournalRetention::Days7 => Some(StoredRetention::Days7),
        JournalRetention::Days30 => Some(StoredRetention::Days30),
        JournalRetention::Days90 => Some(StoredRetention::Days90),
        JournalRetention::Forever => Some(StoredRetention::Forever),
        JournalRetention::Off => None,
        JournalRetention::Unrecognized => {
            return error(Some(request.request_id), ErrorCode::InvalidMessage, "retention is not recognized");
        }
    };
    match blocking(move || journal.set_retention(retention)).await {
        Ok(state) => ServerMessage::JournalSetRetentionResult(JournalSetRetentionResult {
            request_id: request.request_id,
            journal: state,
        }),
        Err(failure) => storage_error(request.request_id, &failure),
    }
}

/// 處理 `journal.clear`。
pub(crate) async fn clear(journal: Option<EventJournal>, request: JournalClear) -> ServerMessage {
    let Some(journal) = journal else {
        return unavailable(request.request_id);
    };
    match blocking(move || journal.clear()).await {
        Ok(Some(state)) => ServerMessage::JournalClearResult(JournalClearResult {
            request_id: request.request_id,
            journal: state,
        }),
        Ok(None) => disabled(request.request_id),
        Err(failure) => storage_error(request.request_id, &failure),
    }
}

/// 定期套用保存期限;服務停止時 abort。
pub(crate) fn spawn_maintenance(journal: EventJournal) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(MAINTENANCE_INTERVAL);
        interval.tick().await;
        loop {
            interval.tick().await;
            let maintained = journal.clone();
            let _ = blocking(move || maintained.maintain()).await;
        }
    })
}

fn disabled(request_id: String) -> ServerMessage {
    error(Some(request_id), ErrorCode::JournalDisabled, "event journal is turned off")
}

fn unavailable(request_id: String) -> ServerMessage {
    error(Some(request_id), ErrorCode::InternalError, "event journal is not available")
}

fn storage_error(request_id: String, failure: &io::Error) -> ServerMessage {
    error(Some(request_id), ErrorCode::InternalError, &format!("event journal storage failed: {failure}"))
}

fn load_settings(state_directory: &Path) -> Settings {
    std::fs::read(state_directory.join(SETTINGS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .unwrap_or_default()
}

fn save_settings(state_directory: &Path, settings: &Settings) -> io::Result<()> {
    let path = state_directory.join(SETTINGS_FILE);
    let temporary = state_directory.join(format!("{SETTINGS_FILE}.tmp"));
    write_private_file(&temporary, &serde_json::to_vec(settings).expect("設定可序列化"))?;
    std::fs::rename(&temporary, &path)
}

fn remove_folder(folder: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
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
    remove_folder(folder)?;
    create_private_directory(folder)?;
    let mut random = [0u8; JOURNAL_ID_BYTES];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let journal_id = hex(&random);
    let temporary = folder.join(format!("{JOURNAL_ID_FILE}.tmp"));
    write_private_file(&temporary, journal_id.as_bytes())?;
    std::fs::rename(&temporary, &path)?;
    Ok(journal_id)
}

struct FolderFile {
    path: PathBuf,
    length: u64,
    modified: SystemTime,
}

/// 日誌資料夾裡的檔案(不含子資料夾);資料夾不在時是空的。
fn folder_files(folder: &Path) -> io::Result<Vec<FolderFile>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_file() {
            files.push(FolderFile {
                path: entry.path(),
                length: metadata.len(),
                modified: metadata.modified()?,
            });
        }
    }
    Ok(files)
}

/// 對話檔裡最後的序號(含先前刪掉時記下的)。
fn saved_last_seq(file: &Path) -> io::Result<u64> {
    let base_seq = std::fs::read_to_string(file.with_extension(BASE_EXTENSION))
        .ok()
        .and_then(|saved| saved.trim().parse().ok())
        .unwrap_or(0);
    Ok(stored_events(file)?.iter().map(|event| event.seq).fold(base_seq, u64::max))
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
