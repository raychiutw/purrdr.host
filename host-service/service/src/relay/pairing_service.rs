//! 經中繼的配對連線(raychiutw/purrdr.host#256、ADR-0030):握手後第一個加密訊息是種類 11(配對請求),
//! 這裡兌換配對碼(與 `POST /v1/pair` 同一個 `redeem_pairing_code_for_approval`)、走 ADR-0026 的待核准,
//! 並讓這條連線只送種類 12(配對狀態)。核准、拒絕、作廢沿用既有的核准機制(`ApprovalHub` 的廣播與推播),這裡只負責把結果轉成種類 12。
//! 核准時把新權杖經這條加密連線交給 app(`approved` 多帶 `device_token`);app 之後以種類 5 重連。
//! #257:沒有已核准裝置時在兌換之前拒絕(中繼永遠不自動核准)、未啟用中繼直接拒絕、中繼專屬的全域猜碼限流(`Guard`)、
//! 每個結果都寫稽核(不含配對碼、驗證碼、權杖)。

use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TryRecvError;

use super::PairingClock;
use super::frame::Frame;
use super::pairing_wire::{FailureReason, PairingRequest, PairingStatus, PairingThrottle};
use super::session::{FrameLink, deliver_pairing, finish_pairing};
use super::supervisor::RelayControl;
use crate::audit_log::AuditEvent;
use crate::device_approval::{ApprovalHub, Change};
use crate::device_store::{Approval, PairingFailure, TokenRejection};
use crate::http::{ServiceContext, blocking, sanitized_device_name};
use crate::protocol::DeviceApprovalStatus;
use crate::text_format::rfc3339;

/// 等待核准期間查裝置檔的間隔(終端機核准發生在另一個行程)。
const OUTCOME_POLL: std::time::Duration = std::time::Duration::from_millis(500);

fn failed(reason: FailureReason) -> PairingStatus {
    PairingStatus::Failed { reason, retry_after_ms: None }
}

/// 純中繼配對的全域猜碼限流:`PairingThrottle` 加可注入的時鐘(預設是開機後經過的真實毫秒)。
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

    /// 檢查並保留一次猜碼名額(在同一把鎖下,並行連線不會各拿一次免費猜碼);被限流回要等的毫秒。
    /// 名額在 [`Attempt`] 放掉時歸還:呼叫 `failed()` 才計入失敗,其餘(含連線中途被丟掉)只歸還。
    fn reserve(&self) -> Result<Attempt<'_>, u64> {
        let now = (self.clock)();
        match self.throttle.lock().expect("未中毒").reserve(now) {
            0 => Ok(Attempt { guard: self, failed: false }),
            wait => Err(wait),
        }
    }
}

/// 一次已保留的猜碼嘗試。
struct Attempt<'a> {
    guard: &'a Guard,
    failed: bool,
}

impl Attempt<'_> {
    fn failed(mut self) {
        self.failed = true;
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let now = (self.guard.clock)();
        self.guard.throttle.lock().expect("未中毒").release(now, self.failed);
    }
}

/// 兌換之前的拒絕:沒啟用中繼、或被限流(`wait_ms` 是 `Guard::reserve` 回的等待毫秒)。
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

pub(crate) async fn serve(context: ServiceContext, request: Result<PairingRequest, FailureReason>, mut link: FrameLink) {
    // 格式壞掉的請求:不碰限流與兌換(沒有碼可猜),但仍是配對動作失敗,寫稽核(reason 固定字串,不含請求內容)後回 failed。
    let request = match request {
        Ok(request) => request,
        Err(reason) => {
            audit_failure(
                &context,
                match reason {
                    FailureReason::UnsupportedVersion => "pairing_request_unsupported_version",
                    _ => "pairing_request_invalid_message",
                },
            );
            return finish_pairing(link, failed(reason)).await;
        }
    };
    let enabled = context.relay.enabled();
    // 不啟用就不碰限流狀態;啟用時檢查與保留名額是同一個動作(並行連線不能各拿一次免費猜碼)。
    let (attempt, wait_ms) = if enabled {
        match context.relay_pairing_guard.reserve() {
            Ok(attempt) => (Some(attempt), 0),
            Err(wait) => (None, wait),
        }
    } else {
        (None, 0)
    };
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
            if let Some(attempt) = attempt {
                attempt.failed();
            }
            audit_failure(&context, "pairing_code_invalid");
            return finish_pairing(link, failed(FailureReason::InvalidPairingCode)).await;
        }
        Err(PairingFailure::Expired) => {
            audit_failure(&context, "pairing_code_expired");
            drop(attempt);
            return finish_pairing(link, failed(FailureReason::InvalidPairingCode)).await;
        }
        Err(PairingFailure::NoApprovedDevice) => {
            audit_failure(&context, "no_approved_device");
            drop(attempt);
            return finish_pairing(link, failed(FailureReason::NoApprovedDevice)).await;
        }
        Err(PairingFailure::NoApproverAvailable) => {
            audit_failure(&context, "no_approver_available");
            drop(attempt);
            return finish_pairing(link, failed(FailureReason::NoApproverAvailable)).await;
        }
        Err(PairingFailure::Storage(_)) => {
            audit_failure(&context, "pairing_unavailable");
            drop(attempt);
            return finish_pairing(link, failed(FailureReason::PairingUnavailable)).await;
        }
    };
    // 兌換成功(不是猜錯):歸還名額,不計失敗。
    drop(attempt);
    let device = issued.device;
    let device_token = issued.device_token;
    // 這個 task 可能被中止(主機自己的中繼連線被回收、配對被移除),所以以 Drop 收回;要在送出待核准之前就建立,否則 app 已收到待核准、guard 還沒建立的空檔中止就漏了。
    let mut undelivered = Undelivered {
        approvals: context.approvals.clone(),
        relay: context.relay.clone(),
        device_id: device.device_id.clone(),
    };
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
        // 沒有驗證碼或期限:這筆待核准無法完成,不能留著讓人核准出沒人持有權杖的孤兒。
        undelivered.withdraw().await;
        return finish_pairing(link, failed(FailureReason::PairingUnavailable)).await;
    };
    let pending = PairingStatus::Pending {
        verification_code,
        expires_at: rfc3339(expires_at),
        approval_id: Some(device.approval_id().to_owned()),
    };
    if link.outgoing.send(Frame::PairingStatus(pending)).await.is_err() {
        return undelivered.withdraw().await;
    }
    context.approvals.opened(&device).await;

    let mut poll = tokio::time::interval(OUTCOME_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let outcome = tokio::select! {
            change = changes.recv() => match change {
                Ok(Change::Closed { approval_id, outcome }) if approval_id == device.approval_id() => Some(outcome),
                Ok(_) => None,
                // 廣播落後漏了訊息:改查裝置檔裡這筆現在的狀態。
                Err(RecvError::Lagged(_)) => current_outcome(&context, &device_token).await,
                Err(RecvError::Closed) => return undelivered.withdraw().await,
            },
            // 主機終端機(另一個行程)核准或作廢時沒有廣播,靠定時查裝置檔;期限到了的過期由定時掃描作廢並廣播(稽核記 expired),這裡不搶先。
            _ = poll.tick() => {
                let outcome = current_outcome(&context, &device_token)
                    .await
                    .filter(|outcome| *outcome != DeviceApprovalStatus::Expired);
                if let Some(outcome) = outcome {
                    context.approvals.closed_elsewhere(&device.device_id, outcome);
                }
                outcome
            }
            frame = link.incoming.recv() => {
                match frame {
                    // app 離開:沒有人會拿到這支權杖了,收回這支裝置(剛好被核准的也是),核准裝置的卡片跟著關閉。
                    None | Some(Frame::Close { .. }) => return undelivered.withdraw().await,
                    // 協定 ping 已由收的 task 回 pong;這不算訊息。
                    Some(Frame::Ping | Frame::Pong) => {}
                    // 待核准期間其他訊息一律拒絕(ADR-0030):回 failed／invalid_message 後關閉。
                    Some(_) => {
                        // 拒絕後這條連線就關了,app 拿不到權杖:同樣作廢。
                        undelivered.withdraw().await;
                        return finish_pairing(link, failed(FailureReason::InvalidMessage)).await;
                    }
                }
                None
            }
        };
        let status = match outcome {
            Some(DeviceApprovalStatus::Approved) => {
                // 先讓房間認得新的 app 金鑰,再送核准事件:app 收到後馬上用新金鑰重連(ADR-0032)。
                let devices = context.devices.clone();
                let device_id = device.device_id.clone();
                let app_key = blocking(move || devices.rotate_app_key(&device_id)).await.ok().flatten();
                context.relay.publish_app_keys().await;
                let approved = PairingStatus::ApprovedWithToken { device_token, app_key };
                if has_left(&mut link) || !deliver_pairing(link, approved).await {
                    return undelivered.withdraw().await;
                }
                return undelivered.delivered(&context).await;
            }
            Some(DeviceApprovalStatus::Denied) => PairingStatus::Denied,
            Some(DeviceApprovalStatus::Expired) => PairingStatus::Expired,
            Some(DeviceApprovalStatus::Pending | DeviceApprovalStatus::Unrecognized) | None => continue,
        };
        return finish_pairing(link, status).await;
    }
}

fn has_left(link: &mut FrameLink) -> bool {
    loop {
        match link.incoming.try_recv() {
            Ok(Frame::Close { .. }) | Err(TryRecvError::Disconnected) => return true,
            Ok(_) => {}
            Err(TryRecvError::Empty) => return false,
        }
    }
}

/// 憑證還沒送到的新裝置。放掉它(不論正常結束、回錯誤或被中止)就收回這支裝置。
struct Undelivered {
    approvals: ApprovalHub,
    relay: RelayControl,
    device_id: String,
}

impl Undelivered {
    async fn withdraw(self) {
        withdraw(&self.approvals, &self.relay, &self.device_id).await;
    }

    async fn delivered(&mut self, context: &ServiceContext) {
        let device_id = std::mem::take(&mut self.device_id);
        let devices = context.devices.clone();
        if let Err(error) = blocking(move || devices.credentials_delivered(&device_id)).await {
            context.log.record(&format!("the delivery of the device credentials was not saved: {error}"));
        }
    }
}

async fn withdraw(approvals: &ApprovalHub, relay: &RelayControl, device_id: &str) {
    approvals.withdraw_undelivered(device_id).await;
    relay.publish_app_keys().await;
}

impl Drop for Undelivered {
    fn drop(&mut self) {
        if self.device_id.is_empty() {
            return;
        }
        // Drop 不能 await;沒有 runtime(關機中)就不做,下次啟動時會收回。
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (approvals, relay) = (self.approvals.clone(), self.relay.clone());
        let device_id = std::mem::take(&mut self.device_id);
        runtime.spawn(async move { withdraw(&approvals, &relay, &device_id).await });
    }
}

async fn current_outcome(context: &ServiceContext, device_token: &str) -> Option<DeviceApprovalStatus> {
    let devices = context.devices.clone();
    let token = device_token.to_owned();
    // 讀檔失敗是暫時的,下次再查;查不到(已撤銷、不認得)才當終態的拒絕,否則廣播漏了訊息之後會一直等不到結果。
    let state = match blocking(move || devices.approval_status(&token, SystemTime::now())).await {
        Ok(state) => state,
        Err(TokenRejection::Storage(_)) => return None,
        Err(_) => return Some(DeviceApprovalStatus::Denied),
    };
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

    fn guard_at(now: &std::sync::Arc<std::sync::atomic::AtomicU64>) -> Guard {
        let now = now.clone();
        Guard::new(Some(std::sync::Arc::new(move || now.load(std::sync::atomic::Ordering::SeqCst))))
    }

    #[test]
    fn only_one_of_many_parallel_attempts_is_admitted_and_the_rest_are_refused_at_once() {
        let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
        let guard = guard_at(&now);
        // 同一毫秒、第一次的結果還沒回來:其餘 7 條並行連線立刻被限流(不排隊),帶要等的毫秒。
        let results: Vec<_> = (0..8).map(|_| guard.reserve()).collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1, "並行連線合計只有一次猜碼");
        assert!(results[1..].iter().all(|result| result.as_ref().err().is_some_and(|wait| *wait > 0)));
        drop(results);
        // 結果回來(沒猜錯)之後窗口放開。
        assert!(guard.reserve().is_ok());
    }

    #[test]
    fn a_finished_attempt_releases_its_reservation_and_a_failure_is_recorded_once() {
        let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
        let guard = guard_at(&now);
        // 結果不是猜錯(例如兌換成功)就歸還名額,不留下失敗。
        for _ in 0..10 {
            drop(guard.reserve().expect("放行"));
        }
        // 4 次猜錯之後(第 4 次失敗才開始延遲):第 5 次要等。
        for _ in 0..4 {
            guard.reserve().expect("放行").failed();
        }
        assert_eq!(guard.reserve().err(), Some(500));
        now.fetch_add(500, std::sync::atomic::Ordering::SeqCst);
        assert!(guard.reserve().is_ok());
    }
}
