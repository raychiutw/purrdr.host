//! Agent 狀態類推播(raychiutw/purrdr.host#31,purrdr.ios#ADR-0004):可能卡住(`stuck`)、仍在等你(`reminder`)。
//!
//! 形狀與主機外掛相同(後台 `POST /v1/push`):只帶密鑰、workspace 名稱、狀態、pane id 與選用的 `tab`(done 另可帶選用的 `workSeconds`:工作秒數,算不出就省略,raychiutw/purrdr.host#96),不帶對話內容與終端機標題;
//! 密鑰只放在 HTTP 本文。靜音了這個聊天的裝置跳過，410 的處理在 `push_delivery`。
//!
//! 「帶內容」(raychiutw/purrdr.host#215):只有這支裝置的配對開了 `preview=1`、且狀態是 done／blocked 時，才多帶選用的 `preview`
//! (Agent 最後一則回覆的開頭，經 `push_preview::summarize` 去標記、截短、過機密偵測;疑似機密就不帶)。
//! 舊後台不認得 `preview`(未知欄位)回 400 時，拿掉它重送一次。摘要內容不寫進任何日誌或稽核。

use std::path::Path;

use crate::push_delivery;
use crate::push_preview;
use crate::update_push::{Pairing, PushTransport, pairings};

/// 舊後台不認得 `preview` 時的回應。
const UNKNOWN_FIELD: u16 = 400;

/// 對每支配對的裝置送一則;失敗不重試(每個狀態期間只送一次)。`tab` 是 Tab label 或 Agent 名稱,沒有就省略這個欄位。
/// `is_shell_completion` 為 true 表示這是純 shell Pane 指令跑完的 done(agent_observer 的 shell 檢查送出),此時 `shell_done=off` 的裝置不送。
/// `preview_source` 給 Agent 最後一則回覆的文字;只有第一支開了「帶內容」的裝置才會呼叫它(最多一次)。
#[allow(clippy::too_many_arguments)]
pub(crate) fn send(
    home: &Path,
    transport: &mut dyn PushTransport,
    status: &str,
    workspace: &str,
    pane_id: &str,
    session: Option<&str>,
    tab: Option<&str>,
    work_seconds: Option<u64>,
    is_shell_completion: bool,
    preview_source: &mut dyn FnMut() -> Option<String>,
) {
    let pairings = pairings(&home.join(".purrdr"));
    send_to(
        &pairings,
        transport,
        status,
        workspace,
        pane_id,
        session,
        tab,
        work_seconds,
        is_shell_completion,
        preview_source,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn send_to(
    pairings: &[Pairing],
    transport: &mut dyn PushTransport,
    status: &str,
    workspace: &str,
    pane_id: &str,
    session: Option<&str>,
    tab: Option<&str>,
    work_seconds: Option<u64>,
    is_shell_completion: bool,
    preview_source: &mut dyn FnMut() -> Option<String>,
) {
    let carries_preview = matches!(status, "done" | "blocked");
    let mut summary: Option<Option<String>> = None;
    for pairing in pairings {
        if session.is_some_and(|session| pairing.muted.iter().any(|muted| muted == session)) {
            continue;
        }
        // 純 shell Pane 指令完成推播(#246):關了 shell_done 的裝置跳過;Agent 的 done／blocked 不看這個開關。
        if is_shell_completion && !pairing.notify_shell_done {
            continue;
        }
        let mut body = serde_json::json!({"workspace": workspace, "status": status, "pane": pane_id});
        if let Some(tab) = tab {
            body["tab"] = serde_json::json!(tab);
        }
        if let Some(work_seconds) = work_seconds {
            body["workSeconds"] = serde_json::json!(work_seconds);
        }
        let preview = if carries_preview && pairing.include_preview {
            summary
                .get_or_insert_with(|| preview_source().and_then(|text| push_preview::summarize(&text)))
                .clone()
        } else {
            None
        };
        let Some(preview) = preview else {
            let _ = push_delivery::deliver(transport, pairing, body, push_delivery::STATUS_TTL);
            continue;
        };
        let mut with_preview = body.clone();
        with_preview["preview"] = serde_json::json!(preview);
        if let Ok((UNKNOWN_FIELD, _)) = push_delivery::deliver(transport, pairing, with_preview, push_delivery::STATUS_TTL) {
            let _ = push_delivery::deliver(transport, pairing, body, push_delivery::STATUS_TTL);
        }
    }
}
