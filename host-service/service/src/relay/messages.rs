//! app 協定的中繼配對金鑰訊息:`relay.status`、`relay.access`、`relay.install`、`relay.remove`(後三者是寫入類，唯讀裝置在通用的檢查就被拒)。

use std::time::SystemTime;

use super::pairing::{Pairing, RelayKey};
use super::supervisor::RelayControl;
use crate::audit_log::{AuditEvent, AuditLog};
use crate::connection::error;
use crate::connection_transport::ConnectionTransport;
use crate::device_store::{Device, DeviceStore};
use crate::http::blocking;
use crate::protocol::{ClientMessage, ErrorCode, RelayAccessResult, RelayInstallResult, RelayRemoveResult, RelayStatusResult, ServerMessage};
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

pub(crate) async fn handle(
    control: &RelayControl,
    transport: ConnectionTransport,
    devices: &DeviceStore,
    audit: &AuditLog,
    log: &ServiceLog,
    message: ClientMessage,
    device: &Device,
) -> ServerMessage {
    let store = control.store().clone();
    match message {
        ClientMessage::RelayAccess(request) => {
            if transport == ConnectionTransport::Relay {
                return error(
                    Some(request.request_id),
                    ErrorCode::InvalidMessage,
                    "relay.access is only available over HTTPS or SSH, not over the relay",
                );
            }
            let pairing = blocking(move || store.load()).await.ok().flatten().filter(|_| control.enabled());
            let Some(pairing) = pairing else {
                return ServerMessage::RelayAccessResult(RelayAccessResult {
                    request_id: request.request_id,
                    paired: false,
                    relay_url: None,
                    room_id: None,
                    app_key: None,
                });
            };
            let rotating_devices = devices.clone();
            let device_id = device.device_id.clone();
            let app_key = match blocking(move || rotating_devices.rotate_app_key(&device_id)).await {
                Ok(Some(app_key)) => app_key,
                Ok(None) => {
                    return error(
                        Some(request.request_id),
                        ErrorCode::InvalidMessage,
                        "this device cannot receive a relay app key",
                    );
                }
                Err(failure) => {
                    log.record(&format!("cannot issue a relay app key: {failure}"));
                    return error(Some(request.request_id), ErrorCode::InternalError, "host service cannot issue a relay app key");
                }
            };
            // 先讓房間認得新金鑰、換掉舊的,再回給裝置。
            control.publish_app_keys().await;
            ServerMessage::RelayAccessResult(RelayAccessResult {
                request_id: request.request_id,
                paired: true,
                relay_url: Some(pairing.relay_url.clone()),
                room_id: pairing.key_hash(),
                app_key: Some(app_key),
            })
        }
        ClientMessage::RelayStatus(request) => {
            let pairing = blocking(move || store.load()).await.ok().flatten();
            let (paired, state, last_error, apps, key_hash) = snapshot(control, pairing.as_ref());
            let usage = control.enabled().then(|| control.status());
            ServerMessage::RelayStatusResult(RelayStatusResult {
                request_id: request.request_id,
                paired,
                state,
                last_error,
                apps,
                key_hash,
                update_required: None,
                min_relay_version: None,
                usage_date: usage.as_ref().map(|status| status.usage_date.clone()),
                messages_received_today: usage.as_ref().map(|status| i64::try_from(status.usage.received).unwrap_or(i64::MAX)),
                messages_sent_today: usage.as_ref().map(|status| i64::try_from(status.usage.sent).unwrap_or(i64::MAX)),
            })
        }
        ClientMessage::RelayInstall(request) => {
            let key = match RelayKey::parse(&request.pairing.key) {
                Ok(key) => key,
                Err(reason) => return error(Some(request.request_id), ErrorCode::InvalidMessage, reason),
            };
            // 舊版 app 只送 ticket_endpoint、沒有中繼服務網址:無從連線,請它改用設定碼。
            let Some(relay_url) = request.pairing.relay_url else {
                return error(
                    Some(request.request_id),
                    ErrorCode::InvalidMessage,
                    "relay_url is required; set up the relay with a setup code (`purrdr relay set` on the host)",
                );
            };
            let pairing = Pairing { key, relay_url };
            if let Err(reason) = pairing.validate() {
                return error(Some(request.request_id), ErrorCode::InvalidMessage, reason);
            }
            let to_save = pairing.clone();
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
            control.pairing_changed();
            let (paired, state, last_error, apps, key_hash) = snapshot(control, Some(&pairing));
            ServerMessage::RelayInstallResult(RelayInstallResult {
                request_id: request.request_id,
                paired,
                // 監督者還沒來得及重讀:剛設定的配對視為連線中(沒有啟用中繼模式的主機維持 disabled)。
                state: if state == "not_configured" { "connecting".to_owned() } else { state },
                last_error,
                apps,
                key_hash,
                update_required: None,
                min_relay_version: None,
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
