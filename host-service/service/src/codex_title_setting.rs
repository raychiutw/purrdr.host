//! Codex 標題帶 thread ID 的設定(raychiutw/purrdr.host#229、ADR-0028):`codex_pane_title.status`／`install`／`restore`。
//!
//! 主機服務把 Codex 的 Pane 對到 thread 靠 Pane 標題裡的 thread ID,所以要讓 Codex 在 `config.toml` 的 `[tui] terminal_title`
//! 帶 `thread-id`。這裡代使用者直接改 `${CODEX_HOME:-~/.codex}/config.toml`(不用 `-c`:帶 `-c` 的 Codex 不連 daemon):
//! - 有 `terminal_title` 陣列:在最後加一項 `"thread-id"`;
//! - 沒有這個鍵:Codex 預設顯示「spinner、project」(實測 0.174.0,見 AGENTS.md),所以寫入 `["spinner", "project", "thread-id"]`,
//!   標題不會少掉使用者原本看到的項目;
//! - 其餘的鍵、註解、順序原樣保留:只在原文的位置插入或刪除文字(以 `toml` 解析出的位置為準),改完重新解析、
//!   與預期的結構逐項比對，對不上就不寫(`codex_pane_title_config_unsafe`)。
//!
//! 安裝紀錄(`~/.purrdr/codex-pane-title/journal.json`)記「加之前」的狀態:原本就有 `thread-id` 的是使用者自己設的，
//! 還原只清紀錄不動檔案;還原只移除我們加的那一項。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use toml::de::{DeTable, DeValue};

use crate::agent_integration::{home_relative, summarize};
use crate::atomic_file::write_atomically;
use crate::connection::error;
use crate::protocol::{
    ClientMessage, CodexPaneTitleInstallResult, CodexPaneTitleRestoreResult, CodexPaneTitleRestoreSkipped, CodexPaneTitleSetting, CodexPaneTitleState,
    CodexPaneTitleStatusResult, ErrorCode, ServerMessage,
};
use crate::transcript::{TranscriptEnvironment, codex_home};

const FEATURE_DIRECTORY: &str = ".purrdr/codex-pane-title";
const ITEM: &str = "thread-id";
/// 沒有 `terminal_title` 鍵時 Codex 顯示的項目(實測 Codex 0.174.0)。
const DEFAULT_ITEMS: [&str; 2] = ["spinner", "project"];
const AGENT: &str = "codex";
const NOT_ENABLED: &str = "not_enabled";
const ENABLED: &str = "enabled";

/// 同一個行程裡一次只動一次設定檔。
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug)]
enum Failure {
    ConfigNotFound(String),
    Unsafe(String),
    PermissionDenied(String),
    Failed(String),
    /// 安裝紀錄壞了或寫不進去。
    JournalFailed(String),
    Internal(String),
}

// MARK: - 設定檔文字的解析與編輯(純函式)

/// `terminal_title` 陣列在原文裡的位置。
struct Title {
    /// 陣列(含 `[` 與 `]`)的範圍。
    array: std::ops::Range<usize>,
    /// 每一項的範圍(含引號)與字串值。
    items: Vec<(std::ops::Range<usize>, String)>,
}

struct Located {
    title: Option<Title>,
    /// 該有的 `[tui]` 表頭那一行(整行含換行)的結尾位置;沒有表頭行時 None。
    tui_header_line_end: Option<usize>,
}

impl Located {
    fn has_thread_id(&self) -> bool {
        self.title.as_ref().is_some_and(|title| title.items.iter().any(|(_, value)| value == ITEM))
    }
}

/// 解析設定檔並找出 `[tui] terminal_title`;不是合法 TOML、`tui` 不是表、`terminal_title` 不是字串陣列都回 `Err(原因)`。
fn locate(text: &str) -> Result<Located, String> {
    let document = DeTable::parse(text).map_err(|error| format!("config.toml is not valid TOML: {}", error.message()))?;
    let tui = document
        .get_ref()
        .iter()
        .find(|(key, _)| key.get_ref().as_ref() == "tui")
        .map(|(_, value)| value);
    let mut title = None;
    if let Some(tui) = tui {
        let Some(table) = tui.get_ref().as_table() else {
            return Err("config.toml: tui is not a table".to_owned());
        };
        if let Some((_, value)) = table.iter().find(|(key, _)| key.get_ref().as_ref() == "terminal_title") {
            let DeValue::Array(array) = value.get_ref() else {
                return Err("config.toml: tui.terminal_title is not an array".to_owned());
            };
            let span = value.span();
            if text.as_bytes().get(span.start) != Some(&b'[') || span.end == 0 || text.as_bytes().get(span.end - 1) != Some(&b']') {
                return Err("config.toml: cannot locate the tui.terminal_title array".to_owned());
            }
            let mut items = Vec::new();
            for item in array.iter() {
                let Some(string) = item.get_ref().as_str() else {
                    return Err("config.toml: tui.terminal_title has an item that is not a string".to_owned());
                };
                items.push((item.span(), string.to_owned()));
            }
            title = Some(Title { array: span, items });
        }
    }
    Ok(Located {
        title,
        tui_header_line_end: find_tui_header(text),
    })
}

/// 單獨一行的 `[tui]`(後面只可有空白或註解)。
fn find_tui_header(text: &str) -> Option<usize> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[tui]")
            && (rest.trim().is_empty() || rest.trim_start().starts_with('#'))
        {
            return Some(end);
        }
        start = end;
    }
    None
}

fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// 從 `from` 起跳過空白與註解，回傳下一個有內容的位置。
fn skip_trivia(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        match bytes[index] {
            b' ' | b'\t' | b'\r' | b'\n' => index += 1,
            b'#' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            _ => break,
        }
    }
    index
}

fn line_start(text: &str, index: usize) -> usize {
    text[..index].rfind('\n').map_or(0, |position| position + 1)
}

fn insert(text: &mut String, index: usize, inserted: &str) {
    text.insert_str(index, inserted);
}

/// 在標題項目最後加一項 `"thread-id"`(已含時呼叫端不會呼叫)。回新文字;改完與預期結構不符回 `Err`。
fn add_thread_id(text: &str) -> Result<String, String> {
    let located = locate(text)?;
    let mut result = text.to_owned();
    match &located.title {
        Some(title) => match title.items.last() {
            None => insert(&mut result, title.array.start + 1, &format!("\"{ITEM}\"")),
            Some((last, _)) => {
                let close = title.array.end - 1;
                let multiline = text[title.array.clone()].contains('\n');
                let close_line = line_start(text, close);
                if multiline && close_line > last.end && text[close_line..close].trim().is_empty() {
                    let has_comma = text.as_bytes().get(skip_trivia(text, last.end)) == Some(&b',');
                    let last_line = line_start(text, last.start);
                    let indent = if text[last_line..last.start].trim().is_empty() {
                        &text[last_line..last.start]
                    } else {
                        "    "
                    };
                    insert(&mut result, close_line, &format!("{indent}\"{ITEM}\",{}", eol(text)));
                    if !has_comma {
                        insert(&mut result, last.end, ",");
                    }
                } else {
                    insert(&mut result, last.end, &format!(", \"{ITEM}\""));
                }
            }
        },
        None => {
            let newline = eol(text);
            let line = format!(
                "terminal_title = [{}]{newline}",
                DEFAULT_ITEMS
                    .iter()
                    .chain(std::iter::once(&ITEM))
                    .map(|item| format!("\"{item}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            match located.tui_header_line_end {
                Some(end) => {
                    let mut at = end;
                    if !text[..end].ends_with('\n') {
                        // 表頭是最後一行且沒有換行。
                        result.push_str(newline);
                        at = result.len();
                    }
                    insert(&mut result, at, &line);
                }
                None => {
                    if !text.is_empty() {
                        if !text.ends_with('\n') {
                            result.push_str(newline);
                        }
                        result.push_str(newline);
                    }
                    result.push_str(&format!("[tui]{newline}{line}"));
                }
            }
        }
    }
    let mut expected: toml::Table = text.parse().map_err(|_| "config.toml is not valid TOML".to_owned())?;
    let tui = expected.entry("tui").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let toml::Value::Table(tui) = tui else {
        return Err("config.toml: tui is not a table".to_owned());
    };
    let mut items: Vec<toml::Value> = match &located.title {
        Some(title) => title.items.iter().map(|(_, value)| toml::Value::String(value.clone())).collect(),
        None => DEFAULT_ITEMS.iter().map(|item| toml::Value::String((*item).to_owned())).collect(),
    };
    items.push(toml::Value::String(ITEM.to_owned()));
    tui.insert("terminal_title".to_owned(), toml::Value::Array(items));
    verify(&result, &expected)?;
    Ok(result)
}

/// 移除最後一個 `"thread-id"`。回新文字;改完與預期結構不符回 `Err`。
fn remove_thread_id(text: &str) -> Result<String, String> {
    let located = locate(text)?;
    let title = located.title.as_ref().ok_or("config.toml has no tui.terminal_title")?;
    let position = title
        .items
        .iter()
        .rposition(|(_, value)| value == ITEM)
        .ok_or("tui.terminal_title has no thread-id")?;
    let (element, _) = &title.items[position];
    let mut edits: Vec<std::ops::Range<usize>> = Vec::new();
    let close = title.array.end - 1;
    let after = skip_spaces(text, element.end);
    if text.as_bytes().get(after) == Some(&b',') {
        // 有尾端逗號:移除「項目與它的逗號」，後面的空白一起(下一項貼上來);後面直接是 `]` 時改吃前面的空白。
        let mut end = after + 1;
        let mut start = element.start;
        let next = skip_spaces(text, end);
        if next == close {
            start = text[..start].trim_end_matches([' ', '\t']).len();
        } else if text[end..next].chars().all(|character| character == ' ' || character == '\t') {
            end = next;
        }
        edits.push(whole_line_or(text, start, end));
    } else if position > 0 {
        // 最後一項、沒有尾端逗號:連同前一項後面的逗號一起移除。
        let previous_end = title.items[position - 1].0.end;
        let comma = skip_spaces_and_newlines(text, previous_end);
        if text.as_bytes().get(comma) != Some(&b',') {
            return Err("cannot find the comma before thread-id".to_owned());
        }
        if !text[comma..element.start].contains('\n') {
            edits.push(comma..element.end);
        } else {
            edits.push(comma..comma + 1);
            edits.push(whole_line_or(text, element.start, element.end));
        }
    } else {
        edits.push(whole_line_or(text, element.start, element.end));
    }
    edits.sort_by_key(|range| std::cmp::Reverse(range.start));
    let mut result = text.to_owned();
    for range in edits {
        result.replace_range(range, "");
    }
    let mut expected: toml::Table = text.parse().map_err(|_| "config.toml is not valid TOML".to_owned())?;
    if let Some(toml::Value::Table(tui)) = expected.get_mut("tui")
        && let Some(toml::Value::Array(items)) = tui.get_mut("terminal_title")
    {
        let last = items
            .iter()
            .rposition(|item| item.as_str() == Some(ITEM))
            .ok_or("tui.terminal_title has no thread-id")?;
        items.remove(last);
    }
    verify(&result, &expected)?;
    Ok(result)
}

fn skip_spaces(text: &str, from: usize) -> usize {
    from + text[from..].len() - text[from..].trim_start_matches([' ', '\t']).len()
}

fn skip_spaces_and_newlines(text: &str, from: usize) -> usize {
    from + text[from..].len() - text[from..].trim_start_matches([' ', '\t', '\r', '\n']).len()
}

/// 刪掉 `start..end`;刪完該行只剩空白就整行(含換行)一起刪。
fn whole_line_or(text: &str, start: usize, end: usize) -> std::ops::Range<usize> {
    let line = line_start(text, start);
    let line_end = text[end..].find('\n').map_or(text.len(), |position| end + position + 1);
    let rest_of_line = &text[end..line_end];
    if text[line..start].trim().is_empty() && rest_of_line.trim().is_empty() {
        line..line_end
    } else {
        start..end
    }
}

fn verify(result: &str, expected: &toml::Table) -> Result<(), String> {
    match result.parse::<toml::Table>() {
        Ok(actual) if &actual == expected => Ok(()),
        _ => Err("config.toml has a layout Purrdr cannot change safely".to_owned()),
    }
}

// MARK: - 安裝紀錄

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    agent: String,
    /// 加之前的狀態:`not_enabled`(之後可還原)或 `enabled`(使用者自己設的，不移除)。
    before_state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<Entry>,
}

impl Journal {
    fn entry(&self) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.agent == AGENT)
    }
}

// MARK: - 主程式

pub(crate) struct CodexTitleSetting {
    home: Option<PathBuf>,
    codex_home: PathBuf,
}

/// 設定檔現況(沒有資料夾與壞掉另有狀態)。
enum Reading {
    NoCodexFolder,
    Unreadable,
    Config { text: String, located: Located },
}

impl CodexTitleSetting {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        CodexTitleSetting {
            home: environment.home.clone(),
            codex_home: codex_home(environment),
        }
    }

    fn config_path(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }

    fn journal_path(&self) -> Result<PathBuf, Failure> {
        let home = self
            .home
            .as_deref()
            .ok_or_else(|| Failure::Internal("the home directory is unknown".to_owned()))?;
        Ok(home.join(FEATURE_DIRECTORY).join("journal.json"))
    }

    fn summary(&self, text: &str) -> String {
        summarize(text, self.home.as_deref())
    }

    fn io_failure(&self, action: &str, error: &std::io::Error) -> Failure {
        let message = self.summary(&format!("{action}: {error}"));
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            Failure::PermissionDenied(message)
        } else {
            Failure::Failed(message)
        }
    }

    fn read_journal(&self) -> Result<Journal, Failure> {
        let path = self.journal_path()?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Journal>(&bytes).map_err(|_| Failure::JournalFailed("the install journal is unreadable".to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Journal::default()),
            Err(error) => Err(Failure::JournalFailed(self.summary(&format!("the install journal cannot be read: {error}")))),
        }
    }

    /// 寫安裝紀錄;沒有項目時刪掉紀錄檔(與這次才建的資料夾)。
    fn write_journal(&self, journal: &Journal) -> Result<(), Failure> {
        let path = self.journal_path()?;
        if journal.entries.is_empty() {
            let _ = std::fs::remove_file(&path);
            if let Some(directory) = path.parent() {
                let _ = std::fs::remove_dir(directory);
            }
            return Ok(());
        }
        let journal = Journal { version: 1, ..journal.clone() };
        let contents = serde_json::to_vec(&journal).map_err(|error| Failure::Internal(error.to_string()))?;
        write_atomically(&path, &contents).map_err(|error| Failure::JournalFailed(self.summary(&format!("cannot write the install journal: {error}"))))
    }

    fn read_config(&self) -> Result<Reading, Failure> {
        if !self.codex_home.is_dir() {
            return Ok(Reading::NoCodexFolder);
        }
        let text = match std::fs::read(self.config_path()) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => return Ok(Reading::Unreadable),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(self.io_failure("cannot read config.toml", &error)),
        };
        Ok(match locate(&text) {
            Ok(located) => Reading::Config { text, located },
            Err(_) => Reading::Unreadable,
        })
    }

    fn view(&self, reading: &Reading, journal: &Journal) -> CodexPaneTitleSetting {
        let enabled = matches!(reading, Reading::Config { located, .. } if located.has_thread_id());
        let state = match reading {
            Reading::NoCodexFolder => CodexPaneTitleState::CodexNotFound,
            Reading::Unreadable => CodexPaneTitleState::ConfigUnreadable,
            Reading::Config { .. } if enabled => CodexPaneTitleState::Enabled,
            Reading::Config { .. } => CodexPaneTitleState::NotEnabled,
        };
        let path = self.config_path().to_string_lossy().into_owned();
        CodexPaneTitleSetting {
            state,
            installed_by_purrdr: enabled && journal.entry().is_some_and(|entry| entry.before_state == NOT_ENABLED),
            path: Some(self.home.as_deref().map_or(path.clone(), |home| home_relative(&path, home))),
        }
    }

    fn status(&self) -> Result<CodexPaneTitleSetting, Failure> {
        // 唯讀:紀錄壞了不擋查詢，當作沒有紀錄。
        let journal = self.read_journal().unwrap_or_default();
        let reading = self.read_config().or_else(|failure| match failure {
            Failure::PermissionDenied(_) | Failure::Failed(_) => Ok(Reading::Unreadable),
            other => Err(other),
        })?;
        Ok(self.view(&reading, &journal))
    }

    fn install(&self) -> Result<CodexPaneTitleSetting, Failure> {
        self.journal_path()?;
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let original = self.read_journal()?;
        let (text, located) = match self.read_config()? {
            Reading::NoCodexFolder => {
                return Err(Failure::ConfigNotFound(self.summary(&format!(
                    "the Codex folder {} does not exist; install Codex first",
                    self.codex_home.display()
                ))));
            }
            Reading::Unreadable => return Err(self.unsafe_failure()),
            Reading::Config { text, located } => (text, located),
        };
        let mut journal = original.clone();
        if located.has_thread_id() {
            // 設定裡已經有(使用者自己設的，或之前裝過):不改檔;沒有紀錄時記成使用者自己設的。
            if journal.entry().is_none() {
                journal.entries.push(Entry {
                    agent: AGENT.to_owned(),
                    before_state: ENABLED.to_owned(),
                });
                self.write_journal(&journal)?;
            }
            return self.reread(&journal);
        }
        let updated = add_thread_id(&text).map_err(|reason| Failure::Unsafe(self.summary(&reason)))?;
        journal.entries.retain(|entry| entry.agent != AGENT);
        journal.entries.push(Entry {
            agent: AGENT.to_owned(),
            before_state: NOT_ENABLED.to_owned(),
        });
        self.write_journal(&journal)?;
        if let Err(error) = write_atomically(&self.config_path(), updated.as_bytes()) {
            let _ = self.write_journal(&original);
            return Err(self.io_failure("cannot write config.toml", &error));
        }
        self.reread(&journal)
    }

    fn unsafe_failure(&self) -> Failure {
        let reason = std::fs::read_to_string(self.config_path())
            .map_err(|_| "config.toml cannot be read as UTF-8 text".to_owned())
            .and_then(|text| locate(&text).map(|_| String::new()))
            .unwrap_or_else(|reason| reason);
        Failure::Unsafe(self.summary(&reason))
    }

    fn reread(&self, journal: &Journal) -> Result<CodexPaneTitleSetting, Failure> {
        Ok(self.view(&self.read_config()?, journal))
    }

    fn restore(&self) -> Result<(bool, Option<CodexPaneTitleRestoreSkipped>, CodexPaneTitleSetting), Failure> {
        self.journal_path()?;
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut journal = self.read_journal()?;
        let reading = self.read_config()?;
        let Some(entry) = journal.entry().cloned() else {
            return Ok((false, Some(CodexPaneTitleRestoreSkipped::NotInstalledByPurrdr), self.view(&reading, &journal)));
        };
        let skipped = |reason, this: &Self, mut journal: Journal| -> Result<_, Failure> {
            journal.entries.retain(|entry| entry.agent != AGENT);
            this.write_journal(&journal)?;
            Ok((false, Some(reason), this.view(&this.read_config()?, &journal)))
        };
        if entry.before_state != NOT_ENABLED {
            return skipped(CodexPaneTitleRestoreSkipped::UserConfigured, self, journal);
        }
        let text = match reading {
            Reading::Config { text, located } if located.has_thread_id() => text,
            Reading::Unreadable => return Err(self.unsafe_failure()),
            _ => return skipped(CodexPaneTitleRestoreSkipped::AlreadyRemoved, self, journal),
        };
        let updated = remove_thread_id(&text).map_err(|reason| Failure::Unsafe(self.summary(&reason)))?;
        write_atomically(&self.config_path(), updated.as_bytes()).map_err(|error| self.io_failure("cannot write config.toml", &error))?;
        journal.entries.retain(|entry| entry.agent != AGENT);
        self.write_journal(&journal)?;
        Ok((true, None, self.reread(&journal)?))
    }

    /// 啟用 Agent 用:設定檔現況。
    pub(crate) fn activation_status(&self) -> Result<CodexPaneTitleSetting, crate::agent_setup::ItemFailure> {
        self.status().map_err(|failure| failure.item_failure())
    }

    pub(crate) fn activation_install(&self) -> Result<CodexPaneTitleSetting, crate::agent_setup::ItemFailure> {
        self.install().map_err(|failure| failure.item_failure())
    }

    pub(crate) fn activation_restore(&self) -> Result<(), crate::agent_setup::ItemFailure> {
        self.restore().map(|_| ()).map_err(|failure| failure.item_failure())
    }

    /// config.toml 存在且是唯讀(使用者鎖住):Purrdr 不寫。
    pub(crate) fn config_is_readonly(&self) -> bool {
        std::fs::metadata(self.config_path()).is_ok_and(|metadata| metadata.permissions().readonly())
    }

    pub fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::CodexPaneTitleStatus(request) => match self.status() {
                Ok(setting) => ServerMessage::CodexPaneTitleStatusResult(CodexPaneTitleStatusResult {
                    request_id: request.request_id,
                    setting,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::CodexPaneTitleInstall(request) => match self.install() {
                Ok(setting) => ServerMessage::CodexPaneTitleInstallResult(CodexPaneTitleInstallResult {
                    request_id: request.request_id,
                    setting,
                    restart_required: true,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            ClientMessage::CodexPaneTitleRestore(request) => match self.restore() {
                Ok((restored, reason, setting)) => ServerMessage::CodexPaneTitleRestoreResult(CodexPaneTitleRestoreResult {
                    request_id: request.request_id,
                    restored,
                    reason,
                    setting,
                }),
                Err(failure) => failure_reply(request.request_id, failure),
            },
            _ => error(None, ErrorCode::InternalError, "not a Codex pane title request"),
        }
    }
}

impl Failure {
    /// 啟用 Agent 用的分類:設定檔讀不懂或無法安全修改是 `Locked`,其餘 `Failed`。
    fn item_failure(&self) -> crate::agent_setup::ItemFailure {
        use crate::agent_setup::ItemFailure;
        match self {
            Failure::ConfigNotFound(message) => ItemFailure::failed("codex_pane_title_config_not_found", message.clone()),
            Failure::Unsafe(message) => ItemFailure::locked("codex_pane_title_config_unsafe", message.clone()),
            Failure::PermissionDenied(message) => ItemFailure::failed("codex_pane_title_permission_denied", message.clone()),
            Failure::Failed(message) => ItemFailure::failed("codex_pane_title_failed", message.clone()),
            Failure::JournalFailed(message) => ItemFailure::failed("codex_pane_title_journal_failed", message.clone()),
            Failure::Internal(message) => ItemFailure::failed("codex_pane_title_internal_error", message.clone()),
        }
    }
}

fn failure_reply(request_id: String, failure: Failure) -> ServerMessage {
    let request_id = Some(request_id);
    match failure {
        Failure::ConfigNotFound(message) => error(request_id, ErrorCode::CodexPaneTitleConfigNotFound, &message),
        Failure::Unsafe(message) => error(request_id, ErrorCode::CodexPaneTitleConfigUnsafe, &message),
        Failure::PermissionDenied(message) => error(request_id, ErrorCode::CodexPaneTitlePermissionDenied, &message),
        Failure::Failed(message) => error(request_id, ErrorCode::CodexPaneTitleFailed, &message),
        Failure::JournalFailed(message) => error(request_id, ErrorCode::HostWriteFailed, &message),
        Failure::Internal(message) => error(request_id, ErrorCode::InternalError, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_failures_are_classified_in_one_place() {
        use crate::agent_setup::ItemFailure::{Failed, Locked};
        let table = [
            (Failure::ConfigNotFound("x".into()), ("failed", "codex_pane_title_config_not_found")),
            (Failure::Unsafe("x".into()), ("locked", "codex_pane_title_config_unsafe")),
            (Failure::PermissionDenied("x".into()), ("failed", "codex_pane_title_permission_denied")),
            (Failure::Failed("x".into()), ("failed", "codex_pane_title_failed")),
            (Failure::JournalFailed("x".into()), ("failed", "codex_pane_title_journal_failed")),
            (Failure::Internal("x".into()), ("failed", "codex_pane_title_internal_error")),
        ];
        for (failure, expected) in table {
            let actual = failure.item_failure();
            let (kind, reason) = match &actual {
                Locked { reason, .. } => ("locked", *reason),
                Failed { reason, .. } => ("failed", *reason),
            };
            assert_eq!((kind, reason), expected, "{failure:?}");
        }
    }
}
