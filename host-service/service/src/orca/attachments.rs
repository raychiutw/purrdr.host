//! 把 app 上傳到主機的檔案交給 Orca(raychiutw/purrdr.host#626):圖片傳進 Orca 的附件庫、以圖片送給 Agent,
//! 其他檔案把主機路徑各寫一行接在文字後面(與 herdr 的聊天同一種寫法,對話讀回來一樣是上傳清單)。

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::calls::{CallFailure, OrcaCalls};
use crate::agent_source::ActFailure;

/// Orca 一塊上傳的大小。
const CHUNK: usize = 384 * 1024;
/// Orca 一則訊息的圖片張數與總大小上限。
const MAXIMUM_IMAGES: usize = 20;
const MAXIMUM_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Agent 直接看得到的圖片格式;其他(例如 heic)當一般檔案。
const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];
const NOT_HANDED_OVER: &str = "the attachment could not be handed to Orca, so the message was not sent";
const UNREADABLE: &str = "the attachment can no longer be read";

/// 要送進 Orca 的一則訊息。
pub(super) struct Outgoing {
    pub text: String,
    /// Orca 附件庫裡的路徑。
    pub images: Vec<String>,
}

/// 超過上限在上傳任何東西之前就拒絕。失敗時訊息還沒送出。
pub(super) async fn hand_over(calls: &OrcaCalls, session_id: &str, text: &str, attachments: &[PathBuf]) -> Result<Outgoing, ActFailure> {
    let (images, files): (Vec<&PathBuf>, Vec<&PathBuf>) = attachments.iter().partition(|path| is_image(path));
    check_limits(&images).await?;
    let mut stored = Vec::new();
    for image in images {
        stored.push(upload(calls, session_id, image).await?);
    }
    let named = files.iter().map(|file| file.to_string_lossy().into_owned());
    let lines: Vec<String> = Some(text.trim_end().to_owned())
        .filter(|text| !text.is_empty())
        .into_iter()
        .chain(named)
        .collect();
    Ok(Outgoing {
        text: lines.join("\n"),
        images: stored,
    })
}

/// 讀檔不佔住 async 執行緒。
async fn off_the_runtime<T: Send + 'static>(read: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Result<T, ActFailure> {
    let read = tokio::task::spawn_blocking(read).await.ok().and_then(Result::ok);
    read.ok_or_else(|| ActFailure::Refused(UNREADABLE.to_owned()))
}

fn is_image(path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
}

async fn check_limits(images: &[&PathBuf]) -> Result<(), ActFailure> {
    if images.len() > MAXIMUM_IMAGES {
        return Err(ActFailure::Refused(format!("Orca takes up to {MAXIMUM_IMAGES} images in one message")));
    }
    let images: Vec<PathBuf> = images.iter().map(|&image| image.clone()).collect();
    let sizes = off_the_runtime(move || images.iter().map(|image| Ok(std::fs::metadata(image)?.len())).sum::<std::io::Result<u64>>());
    if sizes.await? > MAXIMUM_IMAGE_BYTES {
        let mebibytes = MAXIMUM_IMAGE_BYTES / (1024 * 1024);
        return Err(ActFailure::Refused(format!("the images in one message can add up to {mebibytes} MiB at most")));
    }
    Ok(())
}

async fn upload(calls: &OrcaCalls, session_id: &str, path: &Path) -> Result<String, ActFailure> {
    let file = path.to_owned();
    let bytes = off_the_runtime(move || std::fs::read(file)).await?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let params = json!({ "sessionId": session_id, "name": name, "byteLength": bytes.len() });
    let started = call(calls, "agentSessionAttachment.uploadStart", params).await?;
    let id = started["uploadId"].as_str().ok_or_else(not_handed_over)?;
    let stored = send_bytes(calls, id, &bytes).await;
    if stored.is_err() {
        // 收拾半途的上傳;收不掉 Orca 自己也會清。
        let _ = calls.call("agentSessionAttachment.uploadAbort", json!({ "uploadId": id })).await;
    }
    stored
}

async fn send_bytes(calls: &OrcaCalls, id: &str, bytes: &[u8]) -> Result<String, ActFailure> {
    for (number, chunk) in bytes.chunks(CHUNK).enumerate() {
        let params = json!({ "uploadId": id, "offset": number * CHUNK, "contentBase64": STANDARD.encode(chunk) });
        call(calls, "agentSessionAttachment.uploadAppend", params).await?;
    }
    let committed = call(calls, "agentSessionAttachment.uploadCommit", json!({ "uploadId": id })).await?;
    committed["path"].as_str().map(str::to_owned).ok_or_else(not_handed_over)
}

/// 訊息還沒送出,所以上傳結果不明也是「沒有送出」,不是送出結果不明。
async fn call(calls: &OrcaCalls, method: &'static str, params: Value) -> Result<Value, ActFailure> {
    calls.call(method, params).await.map_err(|failure| match failure {
        CallFailure::NotSent => ActFailure::Unavailable,
        CallFailure::Refused(_) | CallFailure::Disconnected | CallFailure::NoAnswer => not_handed_over(),
    })
}

fn not_handed_over() -> ActFailure {
    ActFailure::Refused(NOT_HANDED_OVER.to_owned())
}
