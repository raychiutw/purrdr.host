//! 長輸出分頁讀取(raychiutw/purrdr.host#200):工具結果在訊息裡只留摘錄時,帶一個不透明的「來源位置」;app 以它向主機服務
//! 分頁取回全文。
//!
//! 來源位置 `v1.<行起點>.<行長度>.<序號>.<驗證碼>`:指向「對話紀錄檔內」的一行與那一行裡第幾個工具結果。app 不解析它。
//! 防越界與完整性檢查:
//! - 來源位置只能指向請求的 `path`(呼叫端先驗證這條連線可讀)那個檔案裡的一行,沒有任何路徑欄位,不會讀到別的檔案。
//! - 讀之前驗證範圍:位置加長度在檔案內、長度不超過上限、行的前後都是換行、行裡沒有換行(不會跨行讀到鄰近的行)。
//! - 驗證碼是**完整性檢查(沒有金鑰的雜湊,不是防偽)**:知道路徑與欄位的人算得出前半段,所以它只用來擋格式錯誤、被改壞的欄位與
//!   對話紀錄被改寫,不當作授權(授權在呼叫端驗證 `path`)。分兩段:前半(16 hex)綁定「路徑、位置、長度、序號」,**讀檔之前**
//!   先比對,沒通過連檔案都不開;後半(24 hex)再綁定「那一行的內容」,讀了行之後比對,那一行被改寫過就對不上。
//!   對不上一律回無效而不是回別的內容。

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::agent_kind::AgentKind;
use crate::claude_transcript::{TranscriptPart, with_full_tool_results};
use crate::message_text;
use crate::text_format::hex;
use crate::transcript::{TranscriptFailure, read_range, strip_images};

/// 單頁最多回的 bytes(`max_bytes` 超過時夾到這個數)。
pub(crate) const MAX_PAGE_BYTES: u64 = 1 << 20;
/// 單頁至少回的 bytes(`max_bytes` 太小時抬到這個數,不讓一頁幾個 bytes 的來回放大 CPU;也大於最長的 UTF-8 字元 4 bytes)。
const MIN_PAGE_BYTES: u64 = 4096;
/// 來源位置指向的一行最長多少 bytes(對話通道只送 8 MiB 內的行,所以不必更大;也不讓偽造的長度配出巨大緩衝)。
const MAX_SOURCE_LINE_BYTES: u64 = 8 << 20;
const VERSION: &str = "v1";
/// 驗證碼前半(綁欄位,讀檔前比對)與後半(綁行內容,讀行後比對)的 hex 長度。
const FIELD_TAG_HEX_LENGTH: usize = 16;
const CONTENT_TAG_HEX_LENGTH: usize = 24;
const TAG_HEX_LENGTH: usize = FIELD_TAG_HEX_LENGTH + CONTENT_TAG_HEX_LENGTH;
/// 最近解析過的整行結果(翻頁時不必每頁重讀、重解析整行):最多幾筆、單筆全文最多多少 bytes。
const CACHE_ENTRIES: usize = 4;
const CACHE_MAX_TEXT_BYTES: usize = 16 << 20;

// 測試用:這個執行緒解析了幾次整行(驗證翻頁只解析一次)。
#[cfg(test)]
thread_local! {
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn parse_count() -> usize {
    PARSES.with(std::cell::Cell::get)
}

/// 讀取失敗:對話紀錄本身的問題,或來源位置不合格。
#[derive(Debug)]
pub(crate) enum Failure {
    Transcript(TranscriptFailure),
    Invalid(&'static str),
}

/// 一頁全文(已遮蔽機密)。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Page {
    pub text: String,
    pub offset: u64,
    /// 下一頁的起點;沒有表示讀完了。
    pub next_offset: Option<u64>,
    /// 遮蔽後全文的 bytes。
    pub total_bytes: u64,
}

fn fields_hasher(path: &Path, offset: u64, length: u64, ordinal: u64) -> Sha256 {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    for number in [offset, length, ordinal] {
        hasher.update([0]);
        hasher.update(number.to_be_bytes());
    }
    hasher
}

/// 驗證碼前半:只綁欄位(不必讀檔就能比對)。
fn field_tag(path: &Path, offset: u64, length: u64, ordinal: u64) -> String {
    hex(&fields_hasher(path, offset, length, ordinal).finalize()[..FIELD_TAG_HEX_LENGTH / 2])
}

/// 驗證碼後半:欄位加上那一行的內容。
fn content_tag(path: &Path, offset: u64, length: u64, ordinal: u64, line_text: &[u8]) -> String {
    let mut hasher = fields_hasher(path, offset, length, ordinal);
    hasher.update([0]);
    hasher.update(line_text);
    hex(&hasher.finalize()[..CONTENT_TAG_HEX_LENGTH / 2])
}

/// 發出來源位置。`line_text` 是那一行剝除圖片後的文字(與讀取時重算的相同)。
pub(crate) fn issue(path: &Path, offset: u64, length: u64, ordinal: usize, line_text: &str) -> String {
    let ordinal = ordinal as u64;
    let field = field_tag(path, offset, length, ordinal);
    let content = content_tag(path, offset, length, ordinal, line_text.as_bytes());
    format!("{VERSION}.{offset}.{length}.{ordinal}.{field}{content}")
}

struct Source {
    offset: u64,
    length: u64,
    ordinal: u64,
    tag: String,
}

fn parse_source(source: &str) -> Result<Source, Failure> {
    let invalid = || Failure::Invalid("source is not valid");
    let fields: Vec<&str> = source.split('.').collect();
    let [version, offset, length, ordinal, tag] = fields[..] else {
        return Err(invalid());
    };
    let number = |text: &str| -> Result<u64, Failure> {
        if text.is_empty() || text.len() > 20 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        text.parse().map_err(|_| invalid())
    };
    let well_formed_tag = tag.len() == TAG_HEX_LENGTH && tag.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if version != VERSION || !well_formed_tag {
        return Err(invalid());
    }
    Ok(Source {
        offset: number(offset)?,
        length: number(length)?,
        ordinal: number(ordinal)?,
        tag: tag.to_owned(),
    })
}

/// 一筆快取:這個檔案(大小與修改時間沒變)的這個來源位置,遮蔽後的全文。
struct CachedResult {
    path: std::path::PathBuf,
    source: String,
    size: u64,
    modified: Option<std::time::SystemTime>,
    text: std::sync::Arc<str>,
}

/// 最近解析過的結果,最舊的先被擠掉;有界(筆數與單筆大小)。授權不靠它:`read_page` 的呼叫端每次都先驗證 `path`。
static CACHE: std::sync::Mutex<Vec<CachedResult>> = std::sync::Mutex::new(Vec::new());

fn cached(path: &Path, source: &str, size: u64, modified: Option<std::time::SystemTime>) -> Option<std::sync::Arc<str>> {
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let index = cache
        .iter()
        .position(|entry| entry.path == path && entry.source == source && entry.size == size && entry.modified == modified)?;
    // 最近用過的移到最後。
    let entry = cache.remove(index);
    let text = entry.text.clone();
    cache.push(entry);
    Some(text)
}

fn remember(path: &Path, source: &str, size: u64, modified: Option<std::time::SystemTime>, text: &std::sync::Arc<str>) {
    if text.len() > CACHE_MAX_TEXT_BYTES {
        return;
    }
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|entry| !(entry.path == path && entry.source == source));
    if cache.len() >= CACHE_ENTRIES {
        cache.remove(0);
    }
    cache.push(CachedResult {
        path: path.to_owned(),
        source: source.to_owned(),
        size,
        modified,
        text: text.clone(),
    });
}

/// 讀 `path` 裡 `source` 指的那個工具結果的全文(遮蔽機密後)第 `offset` bytes 起最多 `max_bytes` bytes。
/// `path` 必須已由呼叫端驗證是這條連線可讀的對話紀錄;`agent` 是寫它的 Agent。
pub(crate) fn read_page(path: &Path, agent: AgentKind, source_text: &str, offset: u64, max_bytes: u64) -> Result<Page, Failure> {
    let source = parse_source(source_text)?;
    // 先比對驗證碼前半(只綁欄位):沒通過連檔案都不開、不讀。
    if field_tag(path, source.offset, source.length, source.ordinal) != source.tag[..FIELD_TAG_HEX_LENGTH] {
        return Err(Failure::Invalid("source does not match the transcript"));
    }
    let out_of_range = Failure::Invalid("source is out of range");
    if source.length == 0 || source.length > MAX_SOURCE_LINE_BYTES {
        return Err(out_of_range);
    }
    let mut file = File::open(path).map_err(|error| {
        Failure::Transcript(match error.kind() {
            ErrorKind::NotFound => TranscriptFailure::Absent,
            _ => TranscriptFailure::Unreadable,
        })
    })?;
    let metadata = file.metadata().map_err(|_| Failure::Transcript(TranscriptFailure::Unreadable))?;
    let size = metadata.len();
    let modified = metadata.modified().ok();
    // 翻頁時同一個來源位置連續被讀:檔案沒變就直接用上次解析、遮蔽好的全文。
    if let Some(text) = cached(path, source_text, size, modified) {
        return page_of(&text, offset, max_bytes);
    }
    // 行後面一定有換行(發出時只取完整的行),所以結尾位置必須落在檔案內。
    let end = source.offset.checked_add(source.length).filter(|end| *end < size).ok_or(out_of_range)?;
    let read_from = source.offset.saturating_sub(1);
    let bytes = read_range(&mut file, read_from, end + 1).map_err(Failure::Transcript)?;
    let (before_ok, line) = if source.offset == 0 {
        (true, &bytes[..bytes.len().saturating_sub(1)])
    } else {
        (bytes.first() == Some(&b'\n'), &bytes[1..bytes.len().saturating_sub(1)])
    };
    let after_ok = bytes.last() == Some(&b'\n');
    if !before_ok || !after_ok || line.len() as u64 != source.length || line.contains(&b'\n') {
        return Err(Failure::Invalid("source does not match the transcript"));
    }
    let text = String::from_utf8_lossy(&strip_images(line)).into_owned();
    if content_tag(path, source.offset, source.length, source.ordinal, text.as_bytes()) != source.tag[FIELD_TAG_HEX_LENGTH..] {
        return Err(Failure::Invalid("source does not match the transcript"));
    }
    #[cfg(test)]
    PARSES.with(|count| count.set(count.get() + 1));
    let full = with_full_tool_results(|| agent.parse_lines([text.as_str()]))
        .into_iter()
        .flat_map(|(_, message)| message.parts)
        .filter_map(|part| match part {
            TranscriptPart::ToolResult { text, .. } => Some(text),
            _ => None,
        })
        .nth(usize::try_from(source.ordinal).map_err(|_| Failure::Invalid("source is out of range"))?)
        .ok_or(Failure::Invalid("source does not point to a tool result"))?;
    // 先對全文遮蔽,再以遮蔽後的 bytes 分頁:機密被頁界切開也不會各留一半。
    let redacted: std::sync::Arc<str> = message_text::redact(&full).into();
    remember(path, source_text, size, modified, &redacted);
    page_of(&redacted, offset, max_bytes)
}

fn page_of(text: &str, offset: u64, max_bytes: u64) -> Result<Page, Failure> {
    let total = text.len();
    let max = max_bytes.clamp(MIN_PAGE_BYTES, MAX_PAGE_BYTES) as usize;
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start > total || !text.is_char_boundary(start) {
        return Err(Failure::Invalid("offset is past the end or inside a character"));
    }
    let mut end = (start + max).min(total);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(Page {
        text: text[start..end].to_owned(),
        offset,
        next_offset: (end < total).then_some(end as u64),
        total_bytes: total as u64,
    })
}

#[cfg(test)]
mod tests {
    //! 驗證碼自己是對的(模擬簽發端出錯或攻擊者握有驗證碼)時,範圍與行界檢查仍擋得住:不跨行、不越過檔尾、不從行中間讀。

    use super::*;

    const FIRST: &str = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"first"}]}}"#;
    const SECOND: &str = r#"{"type":"user","uuid":"u2","message":{"role":"user","content":"NEIGHBOR-LINE"}}"#;

    struct Transcript {
        _folder: tempfile::TempDir,
        path: std::path::PathBuf,
        bytes: Vec<u8>,
    }

    fn transcript() -> Transcript {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let bytes = format!("{FIRST}\n{SECOND}\n").into_bytes();
        std::fs::write(&path, &bytes).unwrap();
        Transcript { _folder: folder, path, bytes }
    }

    /// 對 `[offset, offset+length)` 這段檔案內容簽發(驗證碼與內容一致)的來源位置。
    fn signed(transcript: &Transcript, offset: u64, length: u64) -> String {
        let end = ((offset + length) as usize).min(transcript.bytes.len());
        let text = String::from_utf8_lossy(&transcript.bytes[(offset as usize).min(end)..end]).into_owned();
        issue(&transcript.path, offset, length, 0, &text)
    }

    fn read(transcript: &Transcript, source: &str) -> Result<Page, Failure> {
        read_page(&transcript.path, AgentKind::Claude, source, 0, MAX_PAGE_BYTES)
    }

    #[test]
    fn a_correctly_signed_source_for_the_real_line_reads_the_result() {
        let transcript = transcript();
        let page = read(&transcript, &signed(&transcript, 0, FIRST.len() as u64)).unwrap();
        assert_eq!(page.text, "first");
    }

    #[test]
    fn a_signed_range_that_spans_into_the_next_line_is_refused() {
        let transcript = transcript();
        let length = (FIRST.len() + 1 + SECOND.len()) as u64;
        assert!(matches!(read(&transcript, &signed(&transcript, 0, length)), Err(Failure::Invalid(_))));
    }

    #[test]
    fn a_signed_range_that_starts_inside_a_line_is_refused() {
        let transcript = transcript();
        assert!(matches!(
            read(&transcript, &signed(&transcript, 5, (FIRST.len() - 5) as u64)),
            Err(Failure::Invalid(_))
        ));
    }

    /// 內容本身能解析成工具結果(不靠 JSON 解析失敗擋下):行中間開始的區段,與開頭是空行、跨進下一行的區段。
    #[test]
    fn a_signed_range_that_parses_on_its_own_but_breaks_the_line_boundaries_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let bytes = format!("GARBAGE{FIRST}\n\n{FIRST}\n").into_bytes();
        std::fs::write(&path, &bytes).unwrap();
        let transcript = Transcript { _folder: folder, path, bytes };

        // 從行中間(GARBAGE 之後)讀到行尾:前一個 byte 不是換行。
        assert!(matches!(
            read(&transcript, &signed(&transcript, 7, FIRST.len() as u64)),
            Err(Failure::Invalid(_))
        ));
        // 從空行開始、含換行再接下一行:區段裡有換行。
        let blank = (7 + FIRST.len() + 1) as u64;
        assert!(matches!(
            read(&transcript, &signed(&transcript, blank, 1 + FIRST.len() as u64)),
            Err(Failure::Invalid(_))
        ));
        // 對照:真正的那一行讀得到。
        let real = blank + 1;
        assert_eq!(read(&transcript, &signed(&transcript, real, FIRST.len() as u64)).unwrap().text, "first");
    }

    #[test]
    fn a_signed_range_past_the_end_of_the_file_is_refused() {
        let transcript = transcript();
        let offset = (FIRST.len() + 1) as u64;
        assert!(matches!(
            read(&transcript, &signed(&transcript, offset, SECOND.len() as u64 + 500)),
            Err(Failure::Invalid(_))
        ));
    }

    #[test]
    fn a_signed_range_larger_than_the_limit_is_refused() {
        let transcript = transcript();
        let source = issue(&transcript.path, 0, MAX_SOURCE_LINE_BYTES + 1, 0, "");
        assert!(matches!(read(&transcript, &source), Err(Failure::Invalid(_))));
    }

    #[test]
    fn a_signed_ordinal_beyond_the_tool_results_in_the_line_is_refused() {
        let transcript = transcript();
        let source = issue(&transcript.path, 0, FIRST.len() as u64, 1, FIRST);
        assert!(matches!(read(&transcript, &source), Err(Failure::Invalid(_))));
    }

    #[test]
    fn a_signed_source_for_a_line_that_is_not_a_tool_result_is_refused() {
        let transcript = transcript();
        let offset = (FIRST.len() + 1) as u64;
        assert!(matches!(
            read(&transcript, &signed(&transcript, offset, SECOND.len() as u64)),
            Err(Failure::Invalid(_))
        ));
    }

    /// 一份只有一行長工具結果的對話紀錄(結果是 `length` bytes 的一般文字;太像 base64 的長字串會被當圖片剝掉)。
    fn long_transcript(length: usize) -> (Transcript, String) {
        let line = format!(
            r#"{{"type":"user","uuid":"u1","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"a","content":"{}"}}]}}}}"#,
            "abc de ".repeat(length / 7 + 1)[..length].to_owned()
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let bytes = format!("{line}\n{SECOND}\n").into_bytes();
        std::fs::write(&path, &bytes).unwrap();
        (Transcript { _folder: folder, path, bytes }, line)
    }

    /// 驗證碼在讀檔之前就比對:欄位對不上的來源位置連檔案都不開(檔案不存在時回「無效」而不是「找不到」)。
    #[test]
    fn a_source_whose_tag_does_not_match_its_fields_is_refused_before_the_file_is_touched() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing.jsonl");
        let forged = format!("v1.0.10.0.{}", "0".repeat(40));
        assert!(matches!(
            read_page(&missing, AgentKind::Claude, &forged, 0, MAX_PAGE_BYTES),
            Err(Failure::Invalid(_))
        ));
        // 對照:驗證碼是對的、檔案卻不存在,才是「找不到」。
        let real = issue(&missing, 0, 10, 0, "0123456789");
        assert!(matches!(
            read_page(&missing, AgentKind::Claude, &real, 0, MAX_PAGE_BYTES),
            Err(Failure::Transcript(TranscriptFailure::Absent))
        ));
    }

    /// 單行上限 8 MiB:9 MiB 的行即使驗證碼對也拒絕(不為它配置巨大緩衝)。
    #[test]
    fn a_line_longer_than_8_mib_is_refused_even_when_signed() {
        let (transcript, line) = long_transcript(9 << 20);
        let source = issue(&transcript.path, 0, line.len() as u64, 0, &line);
        assert!(matches!(read(&transcript, &source), Err(Failure::Invalid(_))));
        // 對照:8 MiB 以內的照讀。
        let (small, line) = long_transcript(1 << 20);
        let source = issue(&small.path, 0, line.len() as u64, 0, &line);
        assert_eq!(read(&small, &source).unwrap().total_bytes, 1 << 20);
    }

    /// 頁面最小 4 KiB:再小的 max_bytes 也不會把 CPU 花在一頁幾個 bytes 的來回上。
    #[test]
    fn a_tiny_max_bytes_is_raised_to_the_minimum_page() {
        let (transcript, line) = long_transcript(20_000);
        let source = issue(&transcript.path, 0, line.len() as u64, 0, &line);
        let page = read_page(&transcript.path, AgentKind::Claude, &source, 0, 4).unwrap();
        assert_eq!(page.text.len(), 4096);
        assert_eq!(page.next_offset, Some(4096));
    }

    /// 連續翻頁只解析一次整行(快取最近的結果),不是每頁重讀、重解析。
    #[test]
    fn paging_through_a_long_result_parses_the_line_once() {
        let (transcript, line) = long_transcript(100_000);
        let source = issue(&transcript.path, 0, line.len() as u64, 0, &line);
        let before = parse_count();
        let (mut offset, mut pages) = (0, 0);
        loop {
            let page = read_page(&transcript.path, AgentKind::Claude, &source, offset, 4096).unwrap();
            pages += 1;
            match page.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert!(pages >= 24, "{pages}");
        // 其他測試同時讀檔可能擠掉快取而多解析一兩次,但不會是每頁一次。
        assert!(parse_count() - before <= 3, "解析了 {} 次", parse_count() - before);
    }

    /// 快取不讓檔案被改寫之後還回舊內容。
    #[test]
    fn a_cached_result_is_not_served_after_the_file_changes() {
        let (transcript, line) = long_transcript(5_000);
        let source = issue(&transcript.path, 0, line.len() as u64, 0, &line);
        assert_eq!(read(&transcript, &source).unwrap().total_bytes, 5_000);
        let modified_before = std::fs::metadata(&transcript.path).unwrap().modified().unwrap();
        // 同樣長度、不同內容改寫(驗證碼綁行內容,所以對不上);大小不變,快取靠修改時間分辨。
        let rewritten = line.replace('a', "z");
        std::fs::write(&transcript.path, format!("{rewritten}\n{SECOND}\n")).unwrap();
        // 明確拉開修改時間,不靠時鐘剛好走動:Windows 的檔案時間解析度粗,兩次寫入可能落在同一刻而被快取當成沒變。
        std::fs::File::options()
            .write(true)
            .open(&transcript.path)
            .unwrap()
            .set_modified(modified_before + std::time::Duration::from_secs(2))
            .unwrap();
        assert!(matches!(read(&transcript, &source), Err(Failure::Invalid(_))));
    }
}
