//! 經中繼的配對連線(raychiutw/purrdr.host#256、ADR-0030):握手後第一個加密訊息是種類 11(配對請求),
//! 這裡兌換配對碼(與 `POST /v1/pair` 同一個 `redeem_pairing_code_for_approval`)、走 ADR-0026 的待核准,
//! 並讓這條連線只送種類 12(配對狀態)。核准、拒絕、作廢沿用既有的核准機制(`ApprovalHub` 的廣播與推播),這裡只負責把結果轉成種類 12。
//! 核准時把新權杖經這條加密連線交給 app(`approved` 多帶 `device_token`);app 之後以種類 5 重連。
//! #257:沒有已核准裝置時在兌換之前拒絕(中繼永遠不自動核准)、未啟用中繼直接拒絕、中繼專屬的全域猜碼限流(`Guard`)、
//! 每個結果都寫稽核(不含配對碼、驗證碼、權杖)。

use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use tokio::sync::broadcast::error::RecvError;

use super::PairingClock;
use super::handshake::Frame;
use super::pairing_wire::{FailureReason, PairingRequest, PairingStatus, PairingThrottle};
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

/// 中繼配對的全域猜碼限流:`PairingThrottle` 加可注入的時鐘(預設是開機後經過的真實毫秒)。
pub struct Guard {
    throttle: Mutex<PairingThrottle>,
    clock: PairingClock,
}

impl Guard {
    pub fn new(clock: Option<PairingClock>) -> Self {
        let clock = clock.unwrap_or_else(|| {
            let start = Instant::now();
            // 從 1 開始,避免「剛開機的 0 毫秒」與預設狀態混淆。
            std::sync::Arc::new(move || start.elapsed().as_millis() as u64 + 1)
        });
        Guard {
            throttle: Mutex::new(PairingThrottle::default()),
            clock,
        }
    }

    /// 還要等幾毫秒才能再試;0 表示可以。
    fn wait_ms(&self) -> u64 {
        let now = (self.clock)();
        self.throttle.lock().expect("未中毒").wait_ms(now)
    }

    fn record_failure(&self) {
        let now = (self.clock)();
        self.throttle.lock().expect("未中毒").record_failure(now);
    }
}

/// 兌換之前的拒絕:沒啟用中繼、或被限流。
fn precheck(enabled: bool, wait_ms: u64) -> Option<PairingStatus> {
    if !enabled {
        return Some(failed(FailureReason::PairingUnavailable));
    }
    (wait_ms > 0).then_some(PairingStatus::Failed {
        reason: FailureReason::RateLimited,
        retry_after_ms: Some(wait_ms),
    })
}

fn audit_failure(context: &ServiceContext, reason: &'static str) {
    context.audit.record(AuditEvent::PairingFailed { reason }, SystemTime::now());
}

pub(crate) async fn serve(context: ServiceContext, request: PairingRequest, mut link: FrameLink) {
    let enabled = context.relay.enabled();
    // 不啟用就不碰限流狀態。
    let wait_ms = if enabled { context.relay_pairing_guard.wait_ms() } else { 0 };
    if let Some(refusal) = precheck(enabled, wait_ms) {
        audit_failure(&context, if enabled { "relay_rate_limited" } else { "relay_not_enabled" });
        return finish_pairing(link, refusal).await;
    }
    // 先訂閱再兌換:核准可能在送出待核准之前就發生,不能漏掉。
    let mut changes = context.approvals.subscribe_changes();
    let device_name = sanitized_device_name(&request.device_name);
    let devices = context.devices.clone();
    let redeemed = blocking(move || devices.redeem_pairing_code_for_relay(&request.pairing_code, &device_name, SystemTime::now())).await;
    let issued = match redeemed {
        Ok(issued) => issued,
        Err(PairingFailure::Invalid) => {
            // 只有猜錯(不認得的碼)計入限流;與 HTTP 共用的全域 5 次清碼在兌換裡。
            context.relay_pairing_guard.record_failure();
            audit_failure(&context, "pairing_code_invalid");
            return finish_pairing(link, failed(FailureReason::InvalidPairingCode)).await;
        }
        Err(PairingFailure::Expired) => {
            audit_failure(&context, "pairing_code_expired");
            return finish_pairing(link, failed(FailureReason::InvalidPairingCode)).await;
        }
        Err(PairingFailure::NoApprovedDevice) => {
            audit_failure(&context, "no_approved_device");
            return finish_pairing(link, failed(FailureReason::NoApprovedDevice)).await;
        }
        Err(PairingFailure::Storage(_)) => {
            audit_failure(&context, "pairing_unavailable");
            return finish_pairing(link, failed(FailureReason::PairingUnavailable)).await;
        }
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
    // 中繼兌換在沒有已核准裝置時已回 NoApprovedDevice,走到這裡一定是待核准。
    debug_assert_eq!(device.approval, Approval::Pending);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_without_relay_mode_refuses_before_anything_else() {
        assert_eq!(precheck(false, 0), Some(failed(FailureReason::PairingUnavailable)));
        assert_eq!(precheck(false, 900), Some(failed(FailureReason::PairingUnavailable)), "未啟用優先於限流");
    }

    #[test]
    fn throttled_replies_carry_the_wait_and_otherwise_proceed() {
        assert_eq!(
            precheck(true, 750),
            Some(PairingStatus::Failed {
                reason: FailureReason::RateLimited,
                retry_after_ms: Some(750)
            })
        );
        assert_eq!(precheck(true, 0), None);
    }
}
