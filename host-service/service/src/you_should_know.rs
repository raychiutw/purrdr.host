//! You Should Know 註記的主機端(raychiutw/purrdr.host#167;對照 app 的 `YouShouldKnowHost`,行為規格 F17、purrdr.ios#ADR-0002)。
//!
//! - store:`~/.claude/plugins/store/cc-plugin-you-should-know_<marketplace>-<hash>.json` 裡最新的可讀檔
//!   (固定 `~/.claude`,不看 `CLAUDE_CONFIG_DIR`,同 app);
//! - 寫入(加入／移除 `known` 句子)是 compare-and-swap:app 帶讀到的版本(store 位元組的 SHA-256),
//!   不是目前的版本、或寫入前檔案被 plugin 改過就不寫，回可重試的 `you_should_know_conflict`;
//! - 註記動作(#168 knew_it、#172 dismiss／learn_more)同一套 compare-and-swap 與安裝紀錄:
//!   dismiss 只移除 view;learn_more 把帶說明的 offer 換成 explained;兩者都不動 `known`;
//! - 安裝紀錄在 `~/.purrdr/you-should-know/`:`journal.json`(app 的 `HostWriteJournal`,記第一次寫入前的位元組)
//!   與 `added-known.json`(Purrdr 加進 `known` 的句子，`[String]`);
//! - 還原:store 仍是最後一次寫入的樣子 → 換回第一次寫入前的位元組;plugin 又改過 → 只拿掉 Purrdr 加的句子。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{FileState, Journal, hex_digest, home_relative_path, json_object, write_unless_changed};
use crate::connection::error;
use crate::protocol::{
    ClientMessage, ErrorCode, ServerMessage, YouShouldKnowAddKnownResult, YouShouldKnowDismissResult, YouShouldKnowKnewItResult, YouShouldKnowLearnMoreResult,
    YouShouldKnowReadResult, YouShouldKnowRemoveKnownResult, YouShouldKnowRestoreResult,
};

const STORE_DIRECTORY: &str = ".claude/plugins/store";
const STORE_PREFIX: &str = "cc-plugin-you-should-know_";
const STORE_SUFFIX: &str = ".json";
const FEATURE_DIRECTORY: &str = ".purrdr/you-should-know";
/// plugin 的上限:`known` 最多保留的句數。
const KNOWN_LIMIT: usize = 50;
/// 單一句子的長度上限(字元;plugin 的句子是一行提示)。
const SENTENCE_LIMIT: usize = 2000;

/// 同一個行程裡一次只動一次 store。
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug)]
enum Failure {
    InvalidRequest(&'static str),
    /// store 不是 JSON 物件，不改它。
    InvalidStore,
    /// 版本對不上或寫入前被改過，沒寫入;重讀再試即可。
    Conflict,
    /// 該 session 的註記已不是 app 畫面上那則。
    NoteChanged,
    NotFound,
    WriteFailed(String),
    Internal(String),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure::WriteFailed(error.to_string())
    }
}

/// knew_it 指的那則註記(app 畫面上的 kind、line、shownAt)。
struct Note {
    session_id: String,
    kind: String,
    line: String,
    shown_at: Option<f64>,
}

impl Note {
    /// 該列現在的 view 還是這一則(kind、line、shownAt 都相同)。
    fn matches(&self, view: Option<&Value>) -> bool {
        let Some(view) = view.and_then(Value::as_object) else { return false };
        view.get("kind").and_then(Value::as_str) == Some(self.kind.as_str())
            && view.get("line").and_then(Value::as_str) == Some(self.line.as_str())
            && view.get("shownAt").and_then(Value::as_f64) == self.shown_at
    }
}

/// 找到的 store。
struct Store {
    /// 相對家目錄、以 `/` 分隔的路徑(安裝紀錄與協定都用這個)。
    relative: String,
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Store {
    fn version(&self) -> String {
        hex_digest(&self.bytes)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct YouShouldKnow {
    home: Option<PathBuf>,
}

impl YouShouldKnow {
    pub fn new(home: Option<PathBuf>) -> Self {
        YouShouldKnow { home }
    }

    fn home(&self) -> Result<&Path, Failure> {
        self.home
            .as_deref()
            .ok_or_else(|| Failure::Internal("the home directory is unknown".to_owned()))
    }

    fn feature_directory(&self) -> Result<PathBuf, Failure> {
        Ok(self.home()?.join(FEATURE_DIRECTORY))
    }

    /// 最新的可讀 store(修改時間新→舊;同時間以檔名)。沒有 `~/.claude` 或 plugin 沒開過是 `None`。
    fn locate(&self) -> Result<Option<Store>, Failure> {
        let directory = self.home()?.join(STORE_DIRECTORY);
        let Ok(listing) = fs::read_dir(&directory) else { return Ok(None) };
        let mut candidates: Vec<(SystemTime, String)> = listing
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !(name.starts_with(STORE_PREFIX) && name.ends_with(STORE_SUFFIX)) {
                    return None;
                }
                let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
                Some((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), name))
            })
            .collect();
        candidates.sort_by(|left, right| right.cmp(left));
        for (_, name) in candidates {
            let path = directory.join(&name);
            if let FileState::File(bytes) = FileState::read(&path) {
                return Ok(Some(Store {
                    relative: format!("{STORE_DIRECTORY}/{name}"),
                    path,
                    bytes,
                }));
            }
        }
        Ok(None)
    }

    // MARK: - 讀

    fn read(&self, request_id: String, known_version: Option<&str>) -> Result<YouShouldKnowReadResult, Failure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(store) = self.locate()? else {
            return Ok(read_result(request_id, false, None, None, None, None));
        };
        let version = store.version();
        if known_version == Some(version.as_str()) {
            return Ok(read_result(request_id, true, Some(true), Some(version), Some(store.relative), None));
        }
        json_object(&store.bytes).ok_or(Failure::InvalidStore)?;
        let text = String::from_utf8(store.bytes).map_err(|_| Failure::InvalidStore)?;
        Ok(read_result(request_id, true, None, Some(version), Some(store.relative), Some(text)))
    }

    // MARK: - 寫

    /// 加入(`add`)或移除一句 `known`。回 `(有沒有寫入, 目前的版本)`。
    fn change_known(&self, sentence: &str, expected_version: &str, add: bool) -> Result<(bool, String), Failure> {
        let sentence = sentence.trim();
        if sentence.is_empty() {
            return Err(Failure::InvalidRequest("sentence must not be empty"));
        }
        if sentence.chars().count() > SENTENCE_LIMIT {
            return Err(Failure::InvalidRequest("sentence is too long"));
        }
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let store = self.locate()?.ok_or(Failure::NotFound)?;
        let version = store.version();
        if version != expected_version {
            return Err(Failure::Conflict);
        }
        let mut object = json_object(&store.bytes).ok_or(Failure::InvalidStore)?;
        let mut known = known_sentences(&object);
        let wanted = sentence.to_lowercase();
        let present = known.iter().any(|line| line.to_lowercase() == wanted);
        let mut added = self.read_added()?;
        if add {
            if present {
                return Ok((false, version));
            }
            known.push(sentence.to_owned());
            if known.len() > KNOWN_LIMIT {
                known.drain(..known.len() - KNOWN_LIMIT);
            }
            added.push(sentence.to_owned());
        } else {
            if !present {
                return Ok((false, version));
            }
            known.retain(|line| line.to_lowercase() != wanted);
            added.retain(|line| line.to_lowercase() != wanted);
        }
        object.insert("known".to_owned(), Value::Array(known.into_iter().map(Value::String).collect()));
        self.commit(&store, &object, &added).map(|version| (true, version))
    }

    /// 「早就知道」(app 的 `YouShouldKnowAction.knewIt`):移除該 session 的 view、句子加入 `known`、
    /// store 裡有的計數器歸零。該 session 的註記已不是指定那則就不寫(`NoteChanged`)。回目前的版本。
    fn knew_it(&self, note: &Note, expected_version: &str) -> Result<String, Failure> {
        let line = note.line.trim();
        if line.is_empty() {
            return Err(Failure::InvalidRequest("line must not be empty"));
        }
        if line.chars().count() > SENTENCE_LIMIT {
            return Err(Failure::InvalidRequest("line is too long"));
        }
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let store = self.locate()?.ok_or(Failure::NotFound)?;
        if store.version() != expected_version {
            return Err(Failure::Conflict);
        }
        let mut object = json_object(&store.bytes).ok_or(Failure::InvalidStore)?;
        let mut sessions = object.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
        let row = sessions
            .iter_mut()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(note.session_id.as_str()))
            .and_then(Value::as_object_mut)
            .filter(|row| note.matches(row.get("view")))
            .ok_or(Failure::NoteChanged)?;
        row.remove("view");
        object.insert("sessions".to_owned(), Value::Array(sessions));

        let mut known = known_sentences(&object);
        let mut added = self.read_added()?;
        let wanted = note.line.to_lowercase();
        if !known.iter().any(|existing| existing.to_lowercase() == wanted) {
            known.push(note.line.clone());
            added.push(note.line.clone());
        }
        if known.len() > KNOWN_LIMIT {
            known.drain(..known.len() - KNOWN_LIMIT);
        }
        object.insert("known".to_owned(), Value::Array(known.into_iter().map(Value::String).collect()));
        for counter in ["typedPastInARow", "looksToSkip"] {
            if object.contains_key(counter) {
                object.insert(counter.to_owned(), json!(0));
            }
        }
        self.commit(&store, &object, &added)
    }

    /// 「略過」(`learn == false`,app 的 `YouShouldKnowAction.dismiss`):只移除該 session 的 view。
    /// 「深入了解」(`learn == true`,`.learnMore`):帶說明的 offer 換成 explained view。兩者都不動 `known` 與計數器。
    /// 該 session 的註記已不是指定那則(或不能深入了解)就不寫(`NoteChanged`)。回目前的版本。
    fn change_view(&self, note: &Note, expected_version: &str, learn: bool) -> Result<String, Failure> {
        let line = note.line.trim();
        if line.is_empty() {
            return Err(Failure::InvalidRequest("line must not be empty"));
        }
        if line.chars().count() > SENTENCE_LIMIT {
            return Err(Failure::InvalidRequest("line is too long"));
        }
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let store = self.locate()?.ok_or(Failure::NotFound)?;
        if store.version() != expected_version {
            return Err(Failure::Conflict);
        }
        let mut object = json_object(&store.bytes).ok_or(Failure::InvalidStore)?;
        let mut sessions = object.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
        let row = sessions
            .iter_mut()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(note.session_id.as_str()))
            .and_then(Value::as_object_mut)
            .filter(|row| note.matches(row.get("view")))
            .ok_or(Failure::NoteChanged)?;
        if learn {
            let view = row.get("view").and_then(Value::as_object).ok_or(Failure::NoteChanged)?;
            let explanation = view
                .get("explanation")
                .and_then(Value::as_str)
                .filter(|text| view.get("kind").and_then(Value::as_str) == Some("offer") && !text.trim().is_empty())
                .ok_or(Failure::NoteChanged)?;
            let shown_at = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as i64);
            let explained = json!({"kind": "explained", "line": note.line, "text": explanation, "iteration": 1, "shownAt": shown_at});
            row.insert("view".to_owned(), explained);
        } else {
            row.remove("view");
        }
        object.insert("sessions".to_owned(), Value::Array(sessions));
        let added = self.read_added()?;
        self.commit(&store, &object, &added)
    }

    /// 寫安裝紀錄與 store(compare-and-swap)。失敗時這次才建的紀錄資料夾一併清掉。回寫入後的版本。
    fn commit(&self, store: &Store, object: &Map<String, Value>, added: &[String]) -> Result<String, Failure> {
        let contents = serde_json::to_vec(&Value::Object(object.clone())).map_err(|error| Failure::Internal(error.to_string()))?;

        let directory = self.feature_directory()?;
        let had_directory = directory.exists();
        let written = self
            .write_records(store, &contents, added)
            .and_then(|()| write_unless_changed(&store.path, &FileState::File(store.bytes.clone()), &contents).map_err(|_| Failure::Conflict));
        if let Err(failure) = written {
            if !had_directory {
                let _ = fs::remove_dir_all(&directory);
            }
            return Err(failure);
        }
        Ok(hex_digest(&contents))
    }

    /// 安裝紀錄:沿用已有的項目(保住第一次寫入前的位元組),只更新這個 store 寫入後的雜湊;`added-known.json` 同步。
    fn write_records(&self, store: &Store, installed: &[u8], added: &[String]) -> Result<(), Failure> {
        let directory = self.feature_directory()?;
        let journal_path = directory.join("journal.json");
        let mut entries: Vec<Value> = match FileState::read(&journal_path) {
            FileState::File(bytes) => {
                let journal: Value = serde_json::from_slice(&bytes).map_err(|_| unreadable_journal())?;
                journal["entries"].as_array().cloned().ok_or_else(unreadable_journal)?
            }
            FileState::Unusable => return Err(unreadable_journal()),
            FileState::Missing | FileState::MissingDirectory => Vec::new(),
        };
        let digest = hex_digest(installed);
        match entries.iter_mut().find(|entry| entry["path"] == store.relative.as_str()) {
            Some(entry) => {
                entry["installedDigest"] = json!(digest);
                if let Some(object) = entry.as_object_mut() {
                    object.remove("installed");
                }
            }
            None => entries.push(json!({"path": store.relative, "installedDigest": digest, "original": STANDARD.encode(&store.bytes)})),
        }
        let journal = json!({"version": 1, "entries": entries, "createdDirectories": []});
        write_atomically(&directory.join("added-known.json"), json!(added).to_string().as_bytes())?;
        write_atomically(&journal_path, journal.to_string().as_bytes())?;
        Ok(())
    }

    /// Purrdr 加進 `known` 的句子;檔案不見或壞了當作沒有(還原時就不會誤拿掉別人的)。
    fn read_added(&self) -> Result<Vec<String>, Failure> {
        let path = self.feature_directory()?.join("added-known.json");
        Ok(FileState::read(&path)
            .contents()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(bytes).ok())
            .unwrap_or_default())
    }

    // MARK: - 還原

    fn restore(&self) -> Result<bool, Failure> {
        let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = self.feature_directory()?;
        let journal = match FileState::read(&directory.join("journal.json")) {
            FileState::File(bytes) => serde_json::from_slice::<Journal>(&bytes)
                .ok()
                .filter(|journal| {
                    journal
                        .entries
                        .iter()
                        .all(|entry| entry.installed.is_some() || entry.installed_digest.is_some())
                })
                .ok_or_else(unreadable_journal)?,
            FileState::Unusable => return Err(unreadable_journal()),
            FileState::Missing | FileState::MissingDirectory => return Ok(false),
        };
        let added: Vec<String> = self.read_added()?.iter().map(|line| line.to_lowercase()).collect();
        // 先算好每個檔案要變成什麼，全部算得出來才動手。
        let mut changes: Vec<(PathBuf, FileState, Option<Vec<u8>>)> = Vec::new();
        for entry in &journal.entries {
            let path = self.entry_path(&entry.path)?;
            let state = FileState::read(&path);
            let current = match &state {
                FileState::File(current) => current,
                // 安裝後使用者自己刪掉了:尊重使用者，不再建立。
                FileState::Missing | FileState::MissingDirectory => continue,
                FileState::Unusable => return Err(Failure::WriteFailed("the store is not a regular file or cannot be read".to_owned())),
            };
            // 外層 None:不動;內層 None:刪除(安裝前檔案不存在)。
            let target: Option<Option<Vec<u8>>> = if entry.matches_installed(current) {
                Some(entry.original.clone())
            } else {
                remove_added(current, &added).map(Some)
            };
            if let Some(target) = target
                && target.as_deref() != Some(current.as_slice())
            {
                changes.push((path, state.clone(), target));
            }
        }
        for (path, expected, target) in changes {
            match target {
                Some(contents) => write_unless_changed(&path, &expected, &contents).map_err(|_| Failure::Conflict)?,
                None => {
                    if FileState::read(&path) != expected {
                        return Err(Failure::Conflict);
                    }
                    fs::remove_file(&path)?;
                }
            }
        }
        match fs::remove_dir_all(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(true)
    }

    /// 安裝紀錄裡的路徑換成要還原的檔案:只能是 plugin store 資料夾裡的 You Should Know 檔。
    fn entry_path(&self, text: &str) -> Result<PathBuf, Failure> {
        let named = text
            .strip_prefix(STORE_DIRECTORY)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|name| name.starts_with(STORE_PREFIX) && name.ends_with(STORE_SUFFIX) && !name.contains('/'));
        if !named {
            return Err(Failure::WriteFailed(
                "the install journal names a file that is not a You Should Know store".to_owned(),
            ));
        }
        home_relative_path(self.home.as_deref(), text).ok_or_else(|| Failure::Internal("the home directory is unknown".to_owned()))
    }

    // MARK: - 協定

    pub async fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::YouShouldKnowRead(request) => {
                let request_id = request.request_id;
                match self.read(request_id.clone(), request.known_version.as_deref()) {
                    Ok(result) => ServerMessage::YouShouldKnowReadResult(result),
                    Err(failure) => failure_reply(request_id, failure),
                }
            }
            ClientMessage::YouShouldKnowAddKnown(request) => match self.change_known(&request.sentence, &request.expected_version, true) {
                Ok((changed, version)) => ServerMessage::YouShouldKnowAddKnownResult(YouShouldKnowAddKnownResult {
                    request_id: request.request_id,
                    changed,
                    version,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::YouShouldKnowRemoveKnown(request) => match self.change_known(&request.sentence, &request.expected_version, false) {
                Ok((changed, version)) => ServerMessage::YouShouldKnowRemoveKnownResult(YouShouldKnowRemoveKnownResult {
                    request_id: request.request_id,
                    changed,
                    version,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::YouShouldKnowKnewIt(request) => {
                let note = Note {
                    session_id: request.session_id,
                    kind: request.kind,
                    line: request.line,
                    shown_at: request.shown_at.map(|value| value as f64),
                };
                match self.knew_it(&note, &request.expected_version) {
                    Ok(version) => ServerMessage::YouShouldKnowKnewItResult(YouShouldKnowKnewItResult {
                        request_id: request.request_id,
                        version,
                    }),
                    Err(failure) => failure_reply(request.request_id, failure),
                }
            }
            ClientMessage::YouShouldKnowDismiss(request) => {
                let note = Note {
                    session_id: request.session_id,
                    kind: request.kind,
                    line: request.line,
                    shown_at: request.shown_at.map(|value| value as f64),
                };
                match self.change_view(&note, &request.expected_version, false) {
                    Ok(version) => ServerMessage::YouShouldKnowDismissResult(YouShouldKnowDismissResult {
                        request_id: request.request_id,
                        version,
                    }),
                    Err(failure) => failure_reply(request.request_id, failure),
                }
            }
            ClientMessage::YouShouldKnowLearnMore(request) => {
                let note = Note {
                    session_id: request.session_id,
                    kind: request.kind,
                    line: request.line,
                    shown_at: request.shown_at.map(|value| value as f64),
                };
                match self.change_view(&note, &request.expected_version, true) {
                    Ok(version) => ServerMessage::YouShouldKnowLearnMoreResult(YouShouldKnowLearnMoreResult {
                        request_id: request.request_id,
                        version,
                    }),
                    Err(failure) => failure_reply(request.request_id, failure),
                }
            }
            ClientMessage::YouShouldKnowRestore(request) => match self.restore() {
                Ok(restored) => ServerMessage::YouShouldKnowRestoreResult(YouShouldKnowRestoreResult {
                    request_id: request.request_id,
                    restored,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not a You Should Know request"),
        }
    }
}

fn read_result(
    request_id: String,
    found: bool,
    unchanged: Option<bool>,
    version: Option<String>,
    path: Option<String>,
    store: Option<String>,
) -> YouShouldKnowReadResult {
    YouShouldKnowReadResult {
        request_id,
        found,
        unchanged,
        version,
        path,
        store,
    }
}

fn unreadable_journal() -> Failure {
    Failure::WriteFailed("the install journal is unreadable".to_owned())
}

fn known_sentences(object: &Map<String, Value>) -> Vec<String> {
    object
        .get("known")
        .and_then(Value::as_array)
        .map(|known| known.iter().filter_map(|line| line.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// plugin 之後又改過 store:只拿掉 Purrdr 加的句子(小寫比對)，其餘原樣保留。沒有要拿的、或不是 JSON 物件時 `None`(不動)。
fn remove_added(current: &[u8], added_lowercase: &[String]) -> Option<Vec<u8>> {
    let mut object = json_object(current)?;
    let known = object.get("known")?.as_array()?.clone();
    let kept: Vec<Value> = known
        .iter()
        .filter(|line| !line.as_str().is_some_and(|text| added_lowercase.contains(&text.to_lowercase())))
        .cloned()
        .collect();
    if kept.len() == known.len() {
        return None;
    }
    object.insert("known".to_owned(), Value::Array(kept));
    serde_json::to_vec(&Value::Object(object)).ok()
}

fn failure_reply(request_id: String, failure: Failure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        Failure::InvalidRequest(message) => error(request_id, ErrorCode::InvalidMessage, message),
        Failure::InvalidStore => error(
            request_id,
            ErrorCode::YouShouldKnowInvalidStore,
            "the You Should Know store is not a valid JSON object",
        ),
        Failure::Conflict => error(
            request_id,
            ErrorCode::YouShouldKnowConflict,
            "the store changed since it was read; read it again and retry",
        ),
        Failure::NoteChanged => error(
            request_id,
            ErrorCode::YouShouldKnowNoteChanged,
            "the note is no longer the one shown for that session; read the store again",
        ),
        Failure::NotFound => error(request_id, ErrorCode::YouShouldKnowNotFound, "no You Should Know store was found"),
        Failure::WriteFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        Failure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}
