//! 經中繼的配對連線(raychiutw/purrdr.host#256、ADR-0030):握手後第一個加密訊息是種類 11(配對請求),
//! 這裡兌換配對碼(與 `POST /v1/pair` 同一個 `redeem_pairing_code_for_approval`)、走 ADR-0026 的待核准,
//! 並讓這條連線只送種類 12(配對狀態)。核准、拒絕、作廢沿用既有的核准機制(`ApprovalHub` 的廣播與推播),這裡只負責把結果轉成種類 12。
//! 核准時把新權杖經這條加密連線交給 app(`approved` 多帶 `device_token`);app 之後以種類 5 重連。
//! 還沒做的(#257):沒有已核准裝置時拒絕、中繼專屬的猜碼限流、額外稽核事件。

use std::time::SystemTime;

use tokio::sync::broadcast::error::RecvError;

use super::handshake::Frame;
use super::pairing_wire::{FailureReason, PairingRequest, PairingStatus};
use super::session::{FrameLink, finish_pairing};
use crate::audit_log::AuditEvent;
use crate::device_approval::Change;
use crate::device_store::{Approval, PairingFailure};
use crate::http::{ServiceContext, blocking, sanitized_device_name};
use crate::protocol::DeviceApprovalStatus;
use crate::text_format::rfc3339;

fn failed(reason: FailureReason) -> PairingStatus {
    PairingStatus::Failed { reason, retry_after_ms: None }
}

pub(crate) async fn serve(context: ServiceContext, request: PairingRequest, mut link: FrameLink) {
    // 先訂閱再兌換:核准可能在送出待核准之前就發生,不能漏掉。
    let mut changes = context.approvals.subscribe_changes();
    let device_name = sanitized_device_name(&request.device_name);
    let devices = context.devices.clone();
    let redeemed = blocking(move || devices.redeem_pairing_code_for_approval(&request.pairing_code, &device_name, SystemTime::now())).await;
    let issued = match redeemed {
        Ok(issued) => issued,
        Err(PairingFailure::Invalid | PairingFailure::Expired) => return finish_pairing(link, failed(FailureReason::InvalidPairingCode)).await,
        Err(PairingFailure::Storage(_)) => return finish_pairing(link, failed(FailureReason::PairingUnavailable)).await,
    };
    let device = issued.device;
    let device_token = issued.device_token;
    let now = SystemTime::now();
    context.audit.record(
        AuditEvent::Paired {
            device_id: device.device_id.clone(),
            device_name: device.name.clone(),
            read_only: device.read_only,
        },
        now,
    );
    if device.approval != Approval::Pending {
        // 主機上沒有已核准裝置(第一台):自動核准。ADR-0030 規定中繼路徑要拒絕這種情況,那是 #257。
        context.audit.record(
            AuditEvent::DeviceApproval {
                device_id: device.device_id.clone(),
                device_name: device.name.clone(),
                result: "auto_approved_first_device",
                by_device_id: None,
            },
            now,
        );
        return finish_pairing(link, PairingStatus::ApprovedWithToken { device_token }).await;
    }
    context.audit.record(
        AuditEvent::DeviceApproval {
            device_id: device.device_id.clone(),
            device_name: device.name.clone(),
            result: "pending",
            by_device_id: None,
        },
        now,
    );
    let (Some(verification_code), Some(expires_at)) = (device.verification_code.clone(), device.approval_expires_at) else {
        return finish_pairing(link, failed(FailureReason::PairingUnavailable)).await;
    };
    let pending = PairingStatus::Pending {
        verification_code,
        expires_at: rfc3339(expires_at),
    };
    if link.outgoing.send(Frame::PairingStatus(pending)).await.is_err() {
        return;
    }
    context.approvals.opened(&device).await;

    loop {
        tokio::select! {
            change = changes.recv() => {
                let outcome = match change {
                    Ok(Change::Closed { approval_id, outcome }) if approval_id == device.device_id => Some(outcome),
                    Ok(_) => None,
                    // 廣播落後漏了訊息:改查裝置檔裡這筆現在的狀態。
                    Err(RecvError::Lagged(_)) => current_outcome(&context, &device_token).await,
                    Err(RecvError::Closed) => return,
                };
                let status = match outcome {
                    Some(DeviceApprovalStatus::Approved) => PairingStatus::ApprovedWithToken { device_token },
                    Some(DeviceApprovalStatus::Denied) => PairingStatus::Denied,
                    Some(DeviceApprovalStatus::Expired) => PairingStatus::Expired,
                    Some(DeviceApprovalStatus::Pending | DeviceApprovalStatus::Unrecognized) | None => continue,
                };
                return finish_pairing(link, status).await;
            }
            frame = link.incoming.recv() => match frame {
                // app 離開:待核准照舊留著,到期作廢。
                None | Some(Frame::Close { .. }) => return,
                // 協定 ping 已由收的 task 回 pong;這不算訊息。
                Some(Frame::Ping | Frame::Pong) => {}
                // 待核准期間其他訊息一律拒絕(ADR-0030):回 failed／invalid_message 後關閉。
                Some(_) => return finish_pairing(link, failed(FailureReason::InvalidMessage)).await,
            },
        }
    }
}

async fn current_outcome(context: &ServiceContext, device_token: &str) -> Option<DeviceApprovalStatus> {
    let devices = context.devices.clone();
    let token = device_token.to_owned();
    let state = blocking(move || devices.approval_status(&token, SystemTime::now())).await.ok()?;
    match state.approval {
        Approval::Pending => None,
        Approval::Approved => Some(DeviceApprovalStatus::Approved),
        Approval::Denied => Some(DeviceApprovalStatus::Denied),
        Approval::Expired => Some(DeviceApprovalStatus::Expired),
    }
}
