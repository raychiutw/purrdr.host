//! 在場回報(raychiutw/purrdr.host#174):`pane.report_presence` 轉成 herdr 的 `pane.report_metadata`。
//!
//! 請求形狀照 app 原本直接送給 herdr 的(`HerdrClient.reportPresence`)，並以 herdr 0.9.5 實測確認
//! (`fixtures/herdr-0.9.5/pane.report-metadata.exchange.*`):`tokens` 至少要有一個欄位、`ttl_ms` 至少 1、`seq` 是非負整數，
//! herdr 對不大於上次的 `seq` 不報錯、直接忽略,所以這裡不判斷 seq 新舊。

use serde_json::{Value, json};

use crate::connection::{error, herdr_error};
use crate::herdr_client::HerdrClient;
use crate::pane_terminal;
use crate::protocol::{ErrorCode, PaneReportPresence, PaneReportPresenceResult, ServerMessage};

/// herdr 側欄上這個來源的識別。
const SOURCE: &str = "purrdr:presence";

/// 在場回報多久沒更新就失效(app 每 20 秒左右回報一次)。
const TTL_MS: u64 = 45_000;

/// model token 最多幾個字元(app 原本就截到 80)。
const MAXIMUM_MODEL_CHARACTERS: usize = 80;

pub(crate) async fn report(herdr: &HerdrClient, request: PaneReportPresence) -> ServerMessage {
    if !pane_terminal::is_valid_target(&request.pane_id) {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "invalid pane_id");
    }
    let Ok(seq) = u64::try_from(request.seq) else {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "seq must not be negative");
    };
    match herdr
        .request("pane.report_metadata", params(&request.pane_id, request.model.as_deref(), seq))
        .await
    {
        Ok(_) => ServerMessage::PaneReportPresenceResult(PaneReportPresenceResult {
            request_id: request.request_id,
        }),
        Err(failure) => herdr_error(request.request_id, "pane.report_metadata", failure),
    }
}

fn params(pane_id: &str, model: Option<&str>, seq: u64) -> Value {
    let mut tokens = json!({"phone": "on"});
    // 模型未知時省略 token:空 token 在 herdr 側欄是空欄。
    if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
        tokens["model"] = json!(model.chars().take(MAXIMUM_MODEL_CHARACTERS).collect::<String>());
    }
    json!({"pane_id": pane_id, "source": SOURCE, "tokens": tokens, "ttl_ms": TTL_MS, "seq": seq})
}
