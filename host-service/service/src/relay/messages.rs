//! app 協定的中繼配對金鑰訊息:`relay.status`、`relay.install`、`relay.remove`(後兩者是寫入類，唯讀裝置在通用的檢查就被拒)。

use std::time::SystemTime;

use super::pairing::{Pairing, RelayKey};
use super::supervisor::RelayControl;
use crate::audit_log::{AuditEvent, AuditLog};
use crate::connection::error;
use crate::device_store::Device;
use crate::http::blocking;
use crate::protocol::{ClientMessage, ErrorCode, RelayInstallResult, RelayRemoveResult, RelayStatusResult, ServerMessage};
use crate::service_log::ServiceLog;

/// 目前的狀態(欄位同三種回覆);`key_hash` 讀不到配對時省略。
fn snapshot(control: &RelayControl, pairing: Option<&Pairing>) -> (bool, String, Option<String>, i64, Option<String>) {
    let status = control.status();
    (
        pairing.is_some(),
        status.state.as_str().to_owned(),
        status.last_error.map(str::to_owned),
        i64::try_from(status.apps).unwrap_or(i64::MAX),
        pairing.and_then(Pairing::key_hash),
    )
}

/// 後台的「中繼需要更新」標註(欄位同三種回覆)。
fn update_notice(control: &RelayControl) -> (Option<bool>, Option<String>) {
    match control.status().update {
        Some(notice) => (Some(true), Some(notice.min_relay_version)),
        None => (None, None),
    }
}

pub(crate) async fn handle(control: &RelayControl, audit: &AuditLog, log: &ServiceLog, message: ClientMessage, device: &Device) -> ServerMessage {
    let store = control.store().clone();
    match message {
        ClientMessage::RelayStatus(request) => {
            let pairing = blocking(move || store.load()).await.ok().flatten();
            let (paired, state, last_error, apps, key_hash) = snapshot(control, pairing.as_ref());
            let (update_required, min_relay_version) = update_notice(control);
            ServerMessage::RelayStatusResult(RelayStatusResult {
                request_id: request.request_id,
                paired,
                state,
                last_error,
                apps,
                key_hash,
                update_required,
                min_relay_version,
            })
        }
        ClientMessage::RelayInstall(request) => {
            let key = match RelayKey::parse(&request.pairing.key) {
                Ok(key) => key,
                Err(reason) => return error(Some(request.request_id), ErrorCode::InvalidMessage, reason),
            };
            let pairing = Pairing {
                key,
                ticket_endpoint: request.pairing.ticket_endpoint,
            };
            if let Err(reason) = pairing.validate() {
                return error(Some(request.request_id), ErrorCode::InvalidMessage, reason);
            }
            let to_save = pairing.clone();
            let previous_store = store.clone();
            let previous = blocking(move || previous_store.load()).await.ok().flatten();
            if let Err(failure) = blocking(move || store.save(&to_save)).await {
                log.record(&format!("cannot save the relay pairing: {failure}"));
                return error(Some(request.request_id), ErrorCode::InternalError, "host service cannot save the relay pairing");
            }
            audit.record(
                AuditEvent::RelayPairing {
                    action: "set",
                    by_device_id: Some(device.device_id.clone()),
                },
                SystemTime::now(),
            );
            if previous.as_ref() != Some(&pairing) {
                control.clear_update_notice();
            }
            control.pairing_changed();
            let (paired, state, last_error, apps, key_hash) = snapshot(control, Some(&pairing));
            let (update_required, min_relay_version) = update_notice(control);
            ServerMessage::RelayInstallResult(RelayInstallResult {
                request_id: request.request_id,
                paired,
                // 監督者還沒來得及重讀:剛設定的配對視為連線中(沒有啟用中繼模式的主機維持 disabled)。
                state: if state == "not_configured" { "connecting".to_owned() } else { state },
                last_error,
                apps,
                key_hash,
                update_required,
                min_relay_version,
            })
        }
        ClientMessage::RelayRemove(request) => {
            match blocking(move || store.remove()).await {
                Ok(had_pairing) => {
                    if had_pairing {
                        audit.record(
                            AuditEvent::RelayPairing {
                                action: "removed",
                                by_device_id: Some(device.device_id.clone()),
                            },
                            SystemTime::now(),
                        );
                    }
                }
                Err(failure) => {
                    log.record(&format!("cannot remove the relay pairing: {failure}"));
                    return error(
                        Some(request.request_id),
                        ErrorCode::InternalError,
                        "host service cannot remove the relay pairing",
                    );
                }
            }
            control.pairing_changed();
            let (paired, state, _, apps, key_hash) = snapshot(control, None);
            ServerMessage::RelayRemoveResult(RelayRemoveResult {
                request_id: request.request_id,
                paired,
                state: if state == "disabled" { state } else { "not_configured".to_owned() },
                last_error: None,
                apps,
                key_hash,
                update_required: None,
                min_relay_version: None,
            })
        }
        _ => unreachable!("只有中繼配對金鑰訊息會進來"),
    }
}
