//! 使用者訊息裡的上傳清單(圖片與檔案)由主機標出(raychiutw/purrdr.host#349、purrdr.ios spec #1401、ADR-0024)。
//!
//! 規則搬自 app 的 `UploadedImages`(`extract`、`filePaths`、`removingFilePaths`;行為規格 F6.5、F6.6、F7、#429),
//! app 不再比對 `[Image #N]` 與上傳路徑行:使用者訊息多帶 `uploads`——拿掉標記與路徑行後使用者打的字、圖片張數、上傳清單。
//!
//! - Claude 把送出的路徑行換成 `[Image #N]`,另在 `isMeta` 紀錄記 `[Image: source: <路徑>]`(主機已併回 prompt);
//!   Codex 保留原來的路徑行。兩種都認。
//! - 上傳路徑行:一整行是上傳資料夾(暫存目錄底下的 `purrdr-uploads`、Unix 後接 `-<uid>`,或舊的家目錄 `.purrdr/uploads`)
//!   底下的絕對路徑;副檔名是圖片的是 `image`,其餘是 `file`(檔案卡片,#429)。資料夾外的路徑、句中的路徑都留在文字裡。
//! - `items` 依出現順序、不重複(同一個路徑只列一次);`image_count` 是圖片區塊數與圖片路徑數的較大者
//!   (Claude 同一張圖有區塊也有來源註記,不重複計算)。
//! - 看起來是 `[Image: source: …]` 註記卻抽不出路徑(空的、沒有結尾 `]`)是 `unknown`:主機記診斷(只記類別),
//!   app 退回顯示原文。沒有任何上傳相關內容時不帶(正常狀態)。
//!
//! 純函式;共用案例在 `protocol/upload-list-cases.json`。

use serde::Serialize;
use serde_json::{Value, json};

use crate::claude_transcript::{Role, TranscriptMessage, TranscriptPart, is_absolute};
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::protocol::StructuredReadingState;

const SOURCE_PREFIX: &str = "[Image: source: ";
const MARKER_PREFIX: &str = "[Image #";
const IMAGE_EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "heic", "webp"];
/// 上傳資料夾名稱(協定 schema 的 `x-upload-folder`)。
const UPLOAD_FOLDER: &str = crate::protocol::UPLOAD_FOLDER;
/// 舊版的上傳資料夾(家目錄底下的 `.purrdr/uploads`)。
const LEGACY_PARENT: &str = ".purrdr";
const LEGACY_FOLDER: &str = "uploads";

/// 上傳項目的種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadKind {
    Image,
    File,
}

/// 一個上傳項目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadItem {
    pub kind: UploadKind,
    pub path: String,
}

/// 訊息多帶的 `uploads`。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UploadsReading {
    pub state: StructuredReadingState,
    /// 拿掉標記與上傳路徑行後,使用者打的字(只有 found 才有)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 圖片張數(只有 found 才有)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_count: Option<usize>,
    /// 上傳清單,依出現順序、不重複(只有 found 才有,可以是空的)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<UploadItem>>,
}

/// 使用者訊息的判讀;其他角色、沒有上傳相關內容回 `None`。看不懂時順手記診斷。
pub(crate) fn of_message(message: &TranscriptMessage) -> Option<UploadsReading> {
    if message.role != Role::User {
        return None;
    }
    let mut texts: Vec<&str> = Vec::new();
    let mut image_blocks = 0;
    for part in &message.parts {
        match part {
            TranscriptPart::Text { text } => texts.push(text),
            TranscriptPart::Images { count } => image_blocks += count,
            _ => {}
        }
    }
    let reading = read(&texts, image_blocks)?;
    if reading.state == StructuredReadingState::Unknown {
        // 訊息層沒有 Agent 版本;只記類別。
        note_unknown(Interpretation::Uploads, None);
    }
    Some(reading)
}

/// `texts` 是使用者訊息的文字片段,`image_blocks` 是圖片區塊(`images` 片段)的總數。
pub fn read(texts: &[&str], image_blocks: usize) -> Option<UploadsReading> {
    let joined = texts.join("\n");
    let mut kept: Vec<String> = Vec::new();
    let mut items: Vec<UploadItem> = Vec::new();
    let mut touched = image_blocks > 0;
    let mut unreadable = false;
    for line in joined.split('\n') {
        let trimmed = trim_horizontal(line);
        let upload = source_path(trimmed)
            .map(|path| (UploadKind::Image, path))
            .or_else(|| upload_kind(trimmed).map(|kind| (kind, trimmed)));
        if let Some((kind, path)) = upload {
            touched = true;
            if !items.iter().any(|item| item.path == path) {
                items.push(UploadItem { kind, path: path.to_owned() });
            }
            continue;
        }
        if trimmed.starts_with(SOURCE_PREFIX) {
            unreadable = true;
        }
        let stripped = if line.contains(MARKER_PREFIX) {
            remove_markers(line)
        } else {
            line.to_owned()
        };
        if stripped != line {
            touched = true;
            if trim_horizontal(&stripped).is_empty() {
                continue;
            }
        }
        kept.push(stripped);
    }
    if unreadable {
        return Some(UploadsReading {
            state: StructuredReadingState::Unknown,
            text: None,
            image_count: None,
            items: None,
        });
    }
    if !touched {
        return None;
    }
    let image_paths = items.iter().filter(|item| item.kind == UploadKind::Image).count();
    Some(UploadsReading {
        state: StructuredReadingState::Found,
        text: Some(kept.join("\n").trim().to_owned()),
        image_count: Some(image_blocks.max(image_paths)),
        items: Some(items),
    })
}

/// 共用案例(`protocol/upload-list-cases.json`)比對用:`parts` 是訊息的片段(JSON,只用 `text` 與 `images`),
/// 回主機會多帶的 `uploads`(不帶時 `null`)。
pub fn describe(role: &str, parts: &Value) -> Value {
    let mut texts: Vec<&str> = Vec::new();
    let mut image_blocks = 0;
    for part in parts.as_array().into_iter().flatten() {
        match part["type"].as_str() {
            Some("text") => texts.extend(part["text"].as_str()),
            Some("images") => image_blocks += part["count"].as_u64().unwrap_or(0) as usize,
            _ => {}
        }
    }
    if role != "user" {
        return Value::Null;
    }
    match read(&texts, image_blocks) {
        Some(reading) => json!(reading),
        None => Value::Null,
    }
}

/// 只去水平空白(空格、tab 與其他 Zs):換行字元不算,與 app 的 `CharacterSet.whitespaces` 一致。
fn trim_horizontal(text: &str) -> &str {
    text.trim_matches(|character: char| {
        character == '\t' || (character.is_whitespace() && !matches!(character, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'))
    })
}

/// `[Image: source: <路徑>]`(整行)的路徑;路徑是空的不算。
fn source_path(line: &str) -> Option<&str> {
    let path = line.strip_prefix(SOURCE_PREFIX)?.strip_suffix(']')?;
    (!path.is_empty()).then_some(path)
}

/// 拿掉所有 `[Image #<數字>]`。
fn remove_markers(line: &str) -> String {
    let mut output = String::new();
    let mut rest = line;
    while let Some(start) = rest.find(MARKER_PREFIX) {
        let after = &rest[start + MARKER_PREFIX.len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            output.push_str(&rest[..start]);
            rest = &after[digits + 1..];
        } else {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
        }
    }
    output.push_str(rest);
    output
}

/// 路徑分段:Windows 磁碟機路徑以 `/` 與 `\` 分,其他只以 `/` 分。
fn components(path: &str) -> Vec<&str> {
    if is_windows_drive(path) {
        path.split(['/', '\\']).filter(|part| !part.is_empty()).collect()
    } else {
        path.split('/').filter(|part| !part.is_empty()).collect()
    }
}

fn is_windows_drive(path: &str) -> bool {
    let mut characters = path.chars();
    matches!(
        (characters.next(), characters.next(), characters.next()),
        (Some(drive), Some(':'), Some('\\' | '/')) if drive.is_ascii_alphabetic()
    )
}

/// 一整行是上傳資料夾底下的絕對路徑:副檔名是圖片的是 `image`,其餘(含沒有副檔名)是 `file`;不是上傳路徑回 `None`。
/// Windows 的使用者資料夾名稱可以有空白(POSIX 路徑不接受空白)。
fn upload_kind(line: &str) -> Option<UploadKind> {
    if !is_absolute(line) || !(is_windows_drive(line) || !line.contains(' ')) {
        return None;
    }
    let parts = components(line);
    let name = parts.last().filter(|_| parts.len() >= 3)?;
    let parent = parts[parts.len() - 2];
    if !(is_upload_folder_name(parent) || (parts.len() >= 4 && parent == LEGACY_FOLDER && parts[parts.len() - 3] == LEGACY_PARENT)) {
        return None;
    }
    let extension = name.contains('.').then(|| name.rsplit('.').find(|piece| !piece.is_empty())).flatten();
    if extension.is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_lowercase().as_str())) {
        Some(UploadKind::Image)
    } else {
        Some(UploadKind::File)
    }
}

/// `purrdr-uploads` 或 `purrdr-uploads-<uid>`(uid 是一到多個 ASCII 數字)。
fn is_upload_folder_name(name: &str) -> bool {
    if name == UPLOAD_FOLDER {
        return true;
    }
    name.strip_prefix(UPLOAD_FOLDER)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|byte| byte.is_ascii_digit()))
}
