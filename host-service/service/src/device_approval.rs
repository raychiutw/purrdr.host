//! 新裝置待核准的通知與回答(raychiutw/purrdr.host#205,父票 raychiutw/purrdr.ios#890、purrdr.host#ADR-0026)。
//!
//! 授權邏輯(誰能核准、驗證碼、作廢)在 [`DeviceStore`];這裡負責「讓能核准的裝置知道」與「把結果記稽核、通知其他裝置」:
//! - 連線中且已訂閱的核准裝置收 `device_approval.opened`／`closed` 事件;
//! - 沒有在線訂閱的核准裝置(已核准、非唯讀、未撤銷)改走推播(它以 `push.install` 配對過時，記在裝置檔)。
//!
//! 事件只在記憶體裡廣播;待核准本身存在裝置檔，主機服務重啟後訂閱時從裝置檔取回。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::audit_log::{AuditEvent, AuditLog, RevokedBy};
use crate::connection::error;
use crate::device_store::{AnswerFailure, Approval, ApprovalDecision, Device, DeviceStore};
use crate::files_api::error_message;
use crate::http::blocking;
use crate::protocol::{
    DeviceApprovalAnswer, DeviceApprovalAnswerResult, DeviceApprovalClosed, DeviceApprovalOpened, DeviceApprovalRequest, DeviceApprovalStatus,
    DeviceApprovalsSubscribe, DeviceApprovalsSubscribeResult, ErrorCode, ErrorMessage, ServerMessage,
};
use crate::push_delivery;
use crate::subscription_queue::SubscriptionQueues;
use crate::text_format::rfc3339;
use crate::update_push::{HttpPushTransport, PushTransport, pairings};

/// 掃描作廢的間隔(待核准的 10 分鐘期限不靠它判斷——權杖失效以時間比對為準，這裡只負責通知與稽核)。
pub(crate) const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// 重新啟動後,已核准但不確定憑證送到了沒有的中繼裝置,有這麼久可以連線證明它拿到了。
const DELIVERY_GRACE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// 送待核准推播用的 transport(正式是 HTTP;測試換成記錄用的)。
#[derive(Clone)]
pub struct ApprovalPush(Arc<Mutex<dyn PushTransport>>);

impl ApprovalPush {
    pub fn new(transport: impl PushTransport + 'static) -> Self {
        ApprovalPush(Arc::new(Mutex::new(transport)))
    }
}

impl Default for ApprovalPush {
    fn default() -> Self {
        ApprovalPush::new(HttpPushTransport::default())
    }
}

impl std::fmt::Debug for ApprovalPush {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ApprovalPush")
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Change {
    Opened(DeviceApprovalRequest),
    Closed { approval_id: String, outcome: DeviceApprovalStatus },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Watched {
    /// 上次執行留下的,從裝置檔列出來;這次執行還沒通知過。
    LeftOver,
    /// 這次執行通知過。
    Announced,
}

/// 全主機共用:廣播待核准的變化、記錄哪些核准裝置在線訂閱中、送推播。
#[derive(Clone)]
pub(crate) struct ApprovalHub {
    devices: DeviceStore,
    audit: AuditLog,
    changes: broadcast::Sender<Change>,
    /// 裝置 ID → 它在線訂閱中的連線數。
    online: Arc<Mutex<HashMap<String, usize>>>,
    /// 已通知過核准裝置、還沒結束的請求(經 HTTPS 配對的,以及上次執行留下的):主機終端機(另一個行程)也能核准,掃描時對照裝置檔才知道。
    watched: Arc<Mutex<HashMap<String, Watched>>>,
    /// 主機服務啟動的時間;列出上次執行留下的裝置之後是 `None`。
    leftovers_from: Arc<Mutex<Option<Instant>>>,
    /// 上次執行留下、沒有送達紀錄的中繼裝置與收回的期限。
    unconfirmed: Arc<Mutex<HashMap<String, Instant>>>,
    /// 憑證送到了、但還沒寫進裝置檔的裝置。
    unsaved_deliveries: Arc<Mutex<HashSet<String>>>,
    push: ApprovalPush,
    home: Option<PathBuf>,
}

/// 一條連線的訂閱存活期間在 hub 登記「這支裝置在線」;drop 時取消。
pub(crate) struct OnlineGuard {
    hub: ApprovalHub,
    device_id: String,
}

impl Drop for OnlineGuard {
    fn drop(&mut self) {
        let mut online = self.hub.online.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = online.get_mut(&self.device_id) {
            *count -= 1;
            if *count == 0 {
                online.remove(&self.device_id);
            }
        }
    }
}

impl ApprovalHub {
    pub fn new(devices: DeviceStore, audit: AuditLog, push: ApprovalPush, home: Option<PathBuf>) -> Self {
        ApprovalHub {
            devices,
            audit,
            changes: broadcast::channel(64).0,
            online: Arc::default(),
            watched: Arc::default(),
            leftovers_from: Arc::new(Mutex::new(Some(Instant::now()))),
            unconfirmed: Arc::default(),
            unsaved_deliveries: Arc::default(),
            push,
            home,
        }
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// 待核准的請求被管理端撤銷(視同拒絕):通知其他核准裝置這筆已關閉。
    pub fn cancelled(&self, approval_id: &str) {
        self.closed_elsewhere(approval_id, DeviceApprovalStatus::Denied);
    }

    /// 純中繼配對在憑證送到之前中斷,沒有人握著權杖:收回這支裝置、記稽核、通知核准裝置卡片關閉。剛好被核准的也收回。
    /// 憑證送到了或已結束的不動(沒收回就不記稽核、不廣播)。裝置檔讀寫失敗回錯誤。
    pub async fn withdraw_undelivered(&self, device_id: &str) -> std::io::Result<()> {
        let devices = self.devices.clone();
        let id = device_id.to_owned();
        let now = SystemTime::now();
        let Some((device, announced)) = blocking(move || devices.withdraw_undelivered(&id, now)).await? else {
            return Ok(());
        };
        let event = if device.approval == Approval::Approved {
            AuditEvent::Revoked {
                device_id: device.device_id.clone(),
                by: RevokedBy::Undelivered,
                by_device_id: None,
            }
        } else {
            AuditEvent::approval_cancelled(device.device_id.clone(), device.name.clone())
        };
        self.audit.record(event, now);
        if announced {
            self.cancelled(device.approval_id());
        }
        Ok(())
    }

    /// 經 HTTPS 配對的新裝置沒有照承諾揭露(ADR-0043),這筆已作廢:記稽核;`announced` 是核准的人已經看過這筆,卡片要關閉。
    pub fn refused_reveal(&self, device: Device, reason: &'static str, announced: bool, now: SystemTime) {
        self.audit.record(AuditEvent::PairingFailed { reason }, now);
        if announced {
            self.cancelled(device.approval_id());
        }
        self.audit.record(AuditEvent::approval_cancelled(device.device_id, device.name), now);
    }

    /// 待核准的新裝置自己離開:作廢它那一筆、記稽核,看過的核准裝置卡片關閉。不是待核准的不動,回 `false`。
    pub async fn cancel_own_pending(&self, device_token: String, now: SystemTime) -> std::io::Result<bool> {
        let devices = self.devices.clone();
        let Some((device, announced)) = blocking(move || devices.cancel_own_pending(&device_token, now)).await? else {
            return Ok(false);
        };
        if announced {
            self.cancelled(device.approval_id());
        }
        self.audit.record(AuditEvent::approval_cancelled(device.device_id, device.name), now);
        Ok(true)
    }

    /// 啟動時處理上次執行留下的(配對連線跟著上一個行程結束了):還沒核准的憑證一定沒送出,立刻收回;
    /// 已核准的可能送出了、只是來不及記下,從啟動起給 [`DELIVERY_GRACE`],期間連上過就留著(連線時清掉記號),到期由掃描收回。
    /// 裝置檔讀寫失敗回錯誤,沒做完的由掃描重試。
    pub async fn withdraw_interrupted(&self) -> std::io::Result<()> {
        self.settle_deliveries().await
    }

    /// 列出上次執行留下的,成功一次為止。新的中繼配對兌換之前要先成功,才不會被當成上次留下的。
    pub fn list_leftovers(&self) -> std::io::Result<()> {
        let mut leftovers_from = self.leftovers_from.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(started) = *leftovers_from else {
            return Ok(());
        };
        let leftovers = self.devices.undelivered()?.into_iter().map(|device| {
            let grace = if device.approval == Approval::Approved {
                DELIVERY_GRACE
            } else {
                std::time::Duration::ZERO
            };
            (device.device_id, started + grace)
        });
        let announced = self.devices.announced_approvals()?;
        self.unconfirmed.lock().unwrap_or_else(PoisonError::into_inner).extend(leftovers);
        let mut watched = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        for device in announced {
            watched.entry(device.approval_id().to_owned()).or_insert(Watched::LeftOver);
        }
        *leftovers_from = None;
        Ok(())
    }

    /// 記下裝置連上了;寫不進裝置檔時,「拿到憑證了」由掃描重試。
    pub async fn record_connection(&self, device_id: &str, now: SystemTime) -> std::io::Result<()> {
        self.save_delivery(device_id, move |devices, device_id| devices.record_connection(device_id, now))
            .await
    }

    /// 經中繼配對的裝置拿到憑證了;寫不進裝置檔時由掃描重試。
    pub async fn credentials_delivered(&self, device_id: &str) -> std::io::Result<()> {
        self.save_delivery(device_id, DeviceStore::credentials_delivered).await
    }

    async fn save_delivery(&self, device_id: &str, save: impl FnOnce(&DeviceStore, &str) -> std::io::Result<()> + Send + 'static) -> std::io::Result<()> {
        let hub = self.clone();
        let device_id = device_id.to_owned();
        blocking(move || {
            let saved = save(&hub.devices, &device_id);
            let mut unsaved = hub.unsaved_deliveries.lock().unwrap_or_else(PoisonError::into_inner);
            if saved.is_ok() {
                unsaved.remove(&device_id);
            } else {
                unsaved.insert(device_id);
            }
            saved
        })
        .await
    }

    /// 重試沒寫成的送達紀錄,收回期限到了仍沒有送達紀錄的裝置;失敗的留到下次掃描,有失敗就回錯誤。
    async fn settle_deliveries(&self) -> std::io::Result<()> {
        let hub = self.clone();
        let mut outcome = blocking(move || hub.list_leftovers()).await;
        let unsaved: Vec<String> = self.unsaved_deliveries.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
        for device_id in unsaved {
            outcome = self.credentials_delivered(&device_id).await.and(outcome);
        }
        let now = Instant::now();
        let overdue: Vec<String> = {
            let unsaved = self.unsaved_deliveries.lock().unwrap_or_else(PoisonError::into_inner);
            let unconfirmed = self.unconfirmed.lock().unwrap_or_else(PoisonError::into_inner);
            let overdue = unconfirmed
                .iter()
                .filter(|(device_id, deadline)| **deadline <= now && !unsaved.contains(*device_id));
            overdue.map(|(device_id, _)| device_id.clone()).collect()
        };
        for device_id in overdue {
            let withdrawn = self.withdraw_undelivered(&device_id).await;
            if withdrawn.is_ok() {
                self.unconfirmed.lock().unwrap_or_else(PoisonError::into_inner).remove(&device_id);
            }
            outcome = withdrawn.and(outcome);
        }
        outcome
    }

    /// 待核准的結果是在另一個行程(主機終端機的 `purrdr pair`)決定的:通知其他核准裝置這筆已關閉。
    pub fn closed_elsewhere(&self, approval_id: &str, outcome: DeviceApprovalStatus) {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).remove(approval_id);
        let _ = self.changes.send(Change::Closed {
            approval_id: approval_id.to_owned(),
            outcome,
        });
    }

    fn register_online(&self, device_id: &str) -> OnlineGuard {
        *self
            .online
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(device_id.to_owned())
            .or_default() += 1;
        OnlineGuard {
            hub: self.clone(),
            device_id: device_id.to_owned(),
        }
    }

    fn is_online(&self, device_id: &str) -> bool {
        self.online.lock().unwrap_or_else(PoisonError::into_inner).contains_key(device_id)
    }

    /// 經 HTTPS 配對的待核准裝置:同 [`Self::opened`],並記住它,結果在別的行程決定時才知道要關閉卡片。這次執行已經通知過的不再通知;上次執行留下的會再通知一次。
    pub async fn opened_over_https(&self, device: &Device) {
        let known = self
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device.approval_id().to_owned(), Watched::Announced);
        if known != Some(Watched::Announced) {
            self.opened(device).await;
        }
    }

    /// 經 HTTPS 配對的新裝置揭露了(重送的也算):還沒通知過核准的人就通知。認領寫不進裝置檔時照樣通知。
    pub async fn revealed(&self, device: &Device) {
        let devices = self.devices.clone();
        let device_id = device.device_id.clone();
        if !matches!(blocking(move || devices.claim_announcement(&device_id)).await, Ok(false)) {
            self.opened_over_https(device).await;
        }
    }

    /// 新的待核准裝置:廣播給在線的核准裝置，沒在線訂閱的改以推播通知。推播在 blocking 執行緒送，失敗不影響配對。
    pub async fn opened(&self, device: &Device) {
        let request = request_of(device);
        let _ = self.changes.send(Change::Opened(request));
        let hub = self.clone();
        let _ = blocking(move || hub.push_to_offline_approvers()).await;
    }

    fn push_to_offline_approvers(&self) {
        let (Some(home), Ok(approvers)) = (self.home.as_ref(), self.devices.approvers()) else {
            return;
        };
        let offline_push_ids: Vec<String> = approvers
            .iter()
            .filter(|approver| !self.is_online(&approver.device_id))
            .filter_map(|approver| self.devices.push_device(&approver.device_id).ok().flatten())
            .collect();
        if offline_push_ids.is_empty() {
            return;
        }
        let mut transport = self.push.0.lock().unwrap_or_else(PoisonError::into_inner);
        for pairing in pairings(&home.join(".purrdr")) {
            if !offline_push_ids.iter().any(|id| pairing.directory_name() == format!("push-{id}")) {
                continue;
            }
            // 只帶根層 event(app 依它分流點擊);不帶驗證碼、新裝置名稱與主機名稱:推播只叫人打開 app，細節由訂閱取得
            // (raychiutw/purrdr.host#234)。配對身分由 deliver 補的 key 表示。
            let body = serde_json::json!({"event": "device_approval"});
            let _ = push_delivery::deliver(&mut *transport, &pairing, body, push_delivery::STATUS_TTL);
        }
    }

    /// 掃描過期的待核准:標成作廢、記稽核、通知核准裝置。
    pub async fn sweep(&self, now: SystemTime) {
        let _ = self.settle_deliveries().await;
        // 終端機配對畫面的行程當掉:它發的碼與待核准一併作廢(正常結束時它自己會作廢)。
        let devices = self.devices.clone();
        if let Ok(Ok(cancelled)) = tokio::task::spawn_blocking(move || devices.expire_dead_terminal_sessions(now)).await {
            for device in cancelled {
                self.audit
                    .record(AuditEvent::approval_cancelled(device.device_id.clone(), device.name.clone()), now);
                self.cancelled(device.approval_id());
            }
        }
        let devices = self.devices.clone();
        if let Ok(Ok(unrevealed)) = tokio::task::spawn_blocking(move || devices.cancel_unrevealed(now)).await {
            for device in unrevealed {
                self.refused_reveal(device, "pairing_reveal_timed_out", false, now);
            }
        }
        let devices = self.devices.clone();
        let Ok(Ok(expired)) = tokio::task::spawn_blocking(move || devices.expire_pending(now)).await else {
            return;
        };
        for device in expired {
            self.audit.record(
                AuditEvent::DeviceApproval {
                    device_id: device.device_id.clone(),
                    device_name: device.name.clone(),
                    result: "expired",
                    by_device_id: None,
                },
                now,
            );
            self.closed_elsewhere(device.approval_id(), DeviceApprovalStatus::Expired);
        }
        self.close_answered_on_the_host().await;
    }

    /// 通知過的請求若已在別的行程(主機終端機、`purrdr revoke`)有了結果,通知核准裝置關閉卡片。
    async fn close_answered_on_the_host(&self) {
        let watched: Vec<String> = self.watched.lock().unwrap_or_else(PoisonError::into_inner).keys().cloned().collect();
        if watched.is_empty() {
            return;
        }
        let devices = self.devices.clone();
        let Ok(Ok(devices)) = tokio::task::spawn_blocking(move || devices.devices()).await else {
            return;
        };
        for approval_id in watched {
            let outcome = match devices.iter().find(|device| device.approval_id() == approval_id) {
                Some(device) if device.approval == Approval::Pending && device.revoked_at.is_none() => continue,
                Some(device) if device.approval == Approval::Approved => DeviceApprovalStatus::Approved,
                Some(device) if device.approval == Approval::Expired => DeviceApprovalStatus::Expired,
                _ => DeviceApprovalStatus::Denied,
            };
            self.closed_elsewhere(&approval_id, outcome);
        }
    }

    /// 背景定時掃描。
    pub fn spawn_sweeper(&self) -> JoinHandle<()> {
        let hub = self.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(SWEEP_INTERVAL);
            loop {
                ticks.tick().await;
                hub.sweep(SystemTime::now()).await;
            }
        })
    }

    /// 核准的裝置回答(核准或拒絕):驗證碼(使用者輸入新裝置畫面上的碼)不符不核准，錯太多次作廢;結果立即生效、記稽核、通知其他核准裝置。呼叫前已確認 `answerer` 能核准。
    pub async fn answer(&self, request: DeviceApprovalAnswer, answerer: &Device) -> ServerMessage {
        // 唯讀裝置在入口(x-write)就被拒，這裡再擋一次:授權不只靠上游的檢查。
        if answerer.read_only {
            return error(
                Some(request.request_id),
                ErrorCode::ReadOnlyDevice,
                "a read-only device cannot approve new devices",
            );
        }
        let now = SystemTime::now();
        self.sweep(now).await;
        let decision = if request.approve {
            let Some(verification_code) = request.verification_code.clone() else {
                return error(
                    Some(request.request_id),
                    ErrorCode::InvalidMessage,
                    "approving needs the verification_code shown on the new device",
                );
            };
            ApprovalDecision::Approve { verification_code }
        } else {
            ApprovalDecision::Deny
        };
        let devices = self.devices.clone();
        let approval_id = request.approval_id.clone();
        let answered = blocking({
            let decision = decision.clone();
            move || devices.answer_approval(&approval_id, &decision, now)
        })
        .await;
        match answered {
            Ok(device) => {
                let (outcome, result) = match decision {
                    ApprovalDecision::Approve { .. } => (DeviceApprovalStatus::Approved, "approved"),
                    ApprovalDecision::Deny => (DeviceApprovalStatus::Denied, "denied"),
                };
                self.audit.record(
                    AuditEvent::DeviceApproval {
                        device_id: device.device_id.clone(),
                        device_name: device.name.clone(),
                        result,
                        by_device_id: Some(answerer.device_id.clone()),
                    },
                    now,
                );
                self.closed_elsewhere(&request.approval_id, outcome);
                ServerMessage::DeviceApprovalAnswerResult(DeviceApprovalAnswerResult {
                    request_id: request.request_id,
                    approval_id: request.approval_id,
                    outcome,
                })
            }
            Err(AnswerFailure::Closed) => error(Some(request.request_id), ErrorCode::DeviceApprovalClosed, "this approval is closed or unknown"),
            Err(AnswerFailure::CodeMismatch) => {
                self.audit.record(
                    AuditEvent::DeviceApproval {
                        device_id: request.approval_id,
                        device_name: String::new(),
                        result: "code_mismatch",
                        by_device_id: Some(answerer.device_id.clone()),
                    },
                    now,
                );
                error(
                    Some(request.request_id),
                    ErrorCode::DeviceApprovalCodeMismatch,
                    "the verification code does not match",
                )
            }
            Err(AnswerFailure::AttemptsExceeded) => {
                self.audit.record(
                    AuditEvent::DeviceApproval {
                        device_id: request.approval_id.clone(),
                        device_name: String::new(),
                        result: "code_attempts_exceeded",
                        by_device_id: Some(answerer.device_id.clone()),
                    },
                    now,
                );
                self.cancelled(&request.approval_id);
                ServerMessage::ErrorMessage(ErrorMessage {
                    code_attempts_exceeded: Some(true),
                    ..error_message(
                        Some(request.request_id),
                        ErrorCode::DeviceApprovalClosed,
                        "too many wrong verification codes; this approval was cancelled",
                    )
                })
            }
            Err(AnswerFailure::Storage(_)) => error(
                Some(request.request_id),
                ErrorCode::InternalError,
                "host service cannot update its device store",
            ),
        }
    }
}

/// 協定的待核准請求。
pub(crate) fn request_of(device: &Device) -> DeviceApprovalRequest {
    DeviceApprovalRequest {
        approval_id: device.approval_id().to_owned(),
        device_name: device.name.clone(),
        read_only: device.read_only,
        requested_at: rfc3339(device.paired_at),
        expires_at: device.approval_expires_at.map(rfc3339).unwrap_or_default(),
    }
}

/// 一條連線的待核准訂閱(只有已核准且非唯讀的裝置能訂閱)。
pub(crate) struct ApprovalStreams {
    hub: ApprovalHub,
    queues: SubscriptionQueues,
    /// 串流識別碼 → 轉送的 task 與在線登記。
    streams: HashMap<String, (JoinHandle<()>, OnlineGuard)>,
    accepted: Option<(String, broadcast::Receiver<Change>, OnlineGuard)>,
}

impl ApprovalStreams {
    pub fn new(hub: ApprovalHub, queues: SubscriptionQueues) -> Self {
        ApprovalStreams {
            hub,
            queues,
            streams: HashMap::new(),
            accepted: None,
        }
    }

    /// 接受訂閱:結果帶目前在等的請求;先開始聽變化再取清單，兩者之間的變化不會漏(app 以 approval_id 去重)。
    pub async fn subscribe(&mut self, request: DeviceApprovalsSubscribe, device: &Device) -> ServerMessage {
        if device.read_only {
            return error(
                Some(request.request_id),
                ErrorCode::ReadOnlyDevice,
                "a read-only device cannot approve new devices",
            );
        }
        if self.streams.contains_key(&request.stream_id) {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "stream_id is already used on this connection",
            );
        }
        let now = SystemTime::now();
        self.hub.sweep(now).await;
        let changes = self.hub.subscribe_changes();
        let guard = self.hub.register_online(&device.device_id);
        let devices = self.hub.devices.clone();
        let pending = match blocking(move || devices.pending_approvals(now)).await {
            Ok(pending) => pending.iter().map(request_of).collect(),
            Err(_) => return error(Some(request.request_id), ErrorCode::InternalError, "host service cannot read its device store"),
        };
        self.accepted = Some((request.stream_id.clone(), changes, guard));
        ServerMessage::DeviceApprovalsSubscribeResult(DeviceApprovalsSubscribeResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
            pending,
        })
    }

    /// 訂閱結果送出後才呼叫:開始轉送。
    pub fn start_accepted(&mut self) {
        let Some((stream_id, changes, guard)) = self.accepted.take() else {
            return;
        };
        let queue = self.queues.open();
        let id = stream_id.clone();
        let forwarding = tokio::spawn(async move {
            let mut changes = changes;
            loop {
                match changes.recv().await {
                    Ok(change) => {
                        queue.offer(&message(&id, change), true);
                    }
                    // 落後而漏掉變化:app 重新訂閱即可取回(訂閱結果帶完整清單)。
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        self.streams.insert(stream_id, (forwarding, guard));
    }
}

impl Drop for ApprovalStreams {
    fn drop(&mut self) {
        for (forwarding, _) in self.streams.values() {
            forwarding.abort();
        }
    }
}

fn message(stream_id: &str, change: Change) -> ServerMessage {
    match change {
        Change::Opened(approval) => ServerMessage::DeviceApprovalOpened(DeviceApprovalOpened {
            stream_id: stream_id.to_owned(),
            approval,
        }),
        Change::Closed { approval_id, outcome } => ServerMessage::DeviceApprovalClosed(DeviceApprovalClosed {
            stream_id: stream_id.to_owned(),
            approval_id,
            outcome,
        }),
    }
}

/// `PairApproval` 的狀態(待核准才帶驗證碼與期限)。
pub(crate) fn pair_approval(device: &Device) -> crate::protocol::PairApproval {
    let status = match device.approval {
        Approval::Pending => DeviceApprovalStatus::Pending,
        Approval::Approved => DeviceApprovalStatus::Approved,
        Approval::Denied => DeviceApprovalStatus::Denied,
        Approval::Expired => DeviceApprovalStatus::Expired,
    };
    crate::protocol::PairApproval {
        status,
        verification_code: device.verification_code.clone(),
        expires_at: (device.approval == Approval::Pending)
            .then(|| device.approval_expires_at.map(rfc3339))
            .flatten(),
        approval_id: (device.approval == Approval::Pending).then(|| device.approval_id().to_owned()),
        host_nonce: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::device_store::{IssuedDevice, TokenRejection};

    struct Host {
        directory: tempfile::TempDir,
        devices: DeviceStore,
    }

    impl Host {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let devices = DeviceStore::new(directory.path());
            devices.issue_device("第一台", false, SystemTime::now()).unwrap();
            Host { directory, devices }
        }

        /// 主機服務每次啟動都是新的 hub。
        async fn start(&self) -> ApprovalHub {
            let hub = ApprovalHub::new(self.devices.clone(), AuditLog::new(self.directory.path()), ApprovalPush::default(), None);
            let _ = hub.withdraw_interrupted().await;
            hub
        }

        fn pair_over_relay(&self) -> IssuedDevice {
            let code = self.devices.create_pairing_code(false, SystemTime::now()).unwrap().code;
            self.devices.redeem_pairing_code_for_relay(&code, "新的 iPhone", SystemTime::now()).unwrap()
        }

        fn approved_over_relay(&self) -> IssuedDevice {
            let issued = self.pair_over_relay();
            let verification_code = issued.device.verification_code.clone().unwrap();
            let decision = ApprovalDecision::Approve { verification_code };
            self.devices.answer_approval(&issued.device.device_id, &decision, SystemTime::now()).unwrap();
            issued
        }

        fn is_usable(&self, issued: &IssuedDevice) -> bool {
            match self.devices.authenticate(&issued.device_token) {
                Ok(_) => true,
                Err(TokenRejection::Revoked(_)) => false,
                Err(other) => panic!("{other:?}"),
            }
        }

        fn audit(&self) -> String {
            std::fs::read_to_string(self.directory.path().join("logs/audit.log")).unwrap_or_default()
        }
    }

    fn announced(host: &Host) -> IssuedDevice {
        let code = host.devices.create_pairing_code(false, SystemTime::now()).unwrap().code;
        let issued = host.devices.redeem_pairing_code_for_approval(&code, "新的 iPad", SystemTime::now(), None);
        issued.unwrap()
    }

    fn closed(changes: &mut broadcast::Receiver<Change>) -> Vec<(String, DeviceApprovalStatus)> {
        std::iter::from_fn(|| changes.try_recv().ok())
            .map(|change| match change {
                Change::Closed { approval_id, outcome } => (approval_id, outcome),
                Change::Opened(opened) => panic!("不該再通知一次:{opened:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn a_request_from_before_a_restart_is_closed_once_whatever_ends_it() {
        let host = Host::new();
        let [approved, denied, expired, left] = std::array::from_fn(|_| announced(&host));
        let hub = host.start().await;
        let mut changes = hub.subscribe_changes();
        hub.sweep(SystemTime::now()).await;
        assert!(closed(&mut changes).is_empty(), "還在等的不動");

        let verification_code = approved.device.verification_code.clone().unwrap();
        let approve = ApprovalDecision::Approve { verification_code };
        host.devices.answer_approval(&approved.device.device_id, &approve, SystemTime::now()).unwrap();
        host.devices
            .answer_approval(&denied.device.device_id, &ApprovalDecision::Deny, SystemTime::now())
            .unwrap();
        assert!(hub.cancel_own_pending(left.device_token.clone(), SystemTime::now()).await.unwrap());
        hub.sweep(SystemTime::now()).await;
        hub.sweep(SystemTime::now() + Duration::from_secs(11 * 60)).await;
        hub.sweep(SystemTime::now() + Duration::from_secs(11 * 60)).await;

        let mut seen = closed(&mut changes);
        seen.sort_by_key(|(approval_id, _)| approval_id.clone());
        let mut expected = [
            (approved, DeviceApprovalStatus::Approved),
            (denied, DeviceApprovalStatus::Denied),
            (expired, DeviceApprovalStatus::Expired),
            (left, DeviceApprovalStatus::Denied),
        ]
        .map(|(issued, outcome)| (issued.device.approval_id().to_owned(), outcome));
        expected.sort_by_key(|(approval_id, _)| approval_id.clone());
        assert_eq!(seen, expected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_device_file_at_startup_does_not_silence_a_new_request() {
        let host = Host::new();
        let devices_file = host.directory.path().join("devices.json");
        set_mode(&devices_file, 0o000);
        let hub = host.start().await;
        set_mode(&devices_file, 0o600);
        let mut changes = hub.subscribe_changes();
        let issued = announced(&host);
        hub.sweep(SystemTime::now()).await;

        hub.opened_over_https(&issued.device).await;
        hub.opened_over_https(&issued.device).await;

        assert!(matches!(changes.try_recv(), Ok(Change::Opened(_))));
        assert!(changes.try_recv().is_err(), "只通知一次");
    }

    const ALMOST_ALL_OF_THE_GRACE: Duration = Duration::from_secs(10 * 60 - 1);

    #[tokio::test(start_paused = true)]
    async fn an_approved_device_whose_delivery_is_unknown_has_ten_minutes_after_a_restart_to_connect() {
        let host = Host::new();
        let pending = host.pair_over_relay();
        let silent = host.approved_over_relay();
        let connecting = host.approved_over_relay();

        let hub = host.start().await;
        assert!(!host.is_usable(&pending), "還沒核准的立刻收回");
        tokio::time::advance(ALMOST_ALL_OF_THE_GRACE).await;
        hub.sweep(SystemTime::now()).await;
        assert!(host.is_usable(&silent) && host.is_usable(&connecting));
        host.devices.record_connection(&connecting.device.device_id, SystemTime::now()).unwrap();

        tokio::time::advance(Duration::from_secs(1)).await;
        hub.sweep(SystemTime::now()).await;

        assert!(!host.is_usable(&silent), "一直沒連線的收回");
        assert!(host.is_usable(&connecting), "連上過的留著");
        assert_eq!(host.audit().matches("\"undelivered\"").count(), 1, "{}", host.audit());
    }

    #[tokio::test(start_paused = true)]
    async fn the_grace_after_a_restart_does_not_touch_a_pairing_still_in_progress() {
        let host = Host::new();
        let hub = host.start().await;
        let delivering = host.approved_over_relay();

        tokio::time::advance(ALMOST_ALL_OF_THE_GRACE * 2).await;
        hub.sweep(SystemTime::now()).await;

        assert!(host.is_usable(&delivering));
    }

    #[cfg(unix)]
    fn set_mode(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_device_that_connected_is_kept_even_when_that_could_not_be_saved() {
        let host = Host::new();
        let connected = host.approved_over_relay();
        let hub = host.start().await;
        set_mode(host.directory.path(), 0o500);
        assert!(hub.record_connection(&connected.device.device_id, SystemTime::now()).await.is_err());
        tokio::time::advance(ALMOST_ALL_OF_THE_GRACE * 2).await;
        hub.sweep(SystemTime::now()).await;
        set_mode(host.directory.path(), 0o700);

        hub.sweep(SystemTime::now()).await;

        assert!(host.is_usable(&connected));
        assert!(host.devices.undelivered().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn an_unreadable_device_file_at_startup_only_delays_the_withdrawal() {
        let host = Host::new();
        let pending = host.pair_over_relay();
        let silent = host.approved_over_relay();
        let devices_file = host.directory.path().join("devices.json");
        set_mode(&devices_file, 0o000);
        let hub = host.start().await;
        tokio::time::advance(ALMOST_ALL_OF_THE_GRACE).await;
        set_mode(&devices_file, 0o600);

        hub.sweep(SystemTime::now()).await;
        assert!(!host.is_usable(&pending), "讀得到就收回");
        assert!(host.is_usable(&silent));

        tokio::time::advance(Duration::from_secs(1)).await;
        hub.sweep(SystemTime::now()).await;
        assert!(!host.is_usable(&silent), "寬限從啟動起算");
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn an_unwritable_device_file_at_startup_only_delays_the_withdrawal() {
        let host = Host::new();
        let pending = host.pair_over_relay();
        set_mode(host.directory.path(), 0o500);
        let hub = host.start().await;
        set_mode(host.directory.path(), 0o700);

        hub.sweep(SystemTime::now()).await;

        assert!(!host.is_usable(&pending));
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_delivery_that_could_not_be_saved_is_saved_later() {
        let host = Host::new();
        let hub = host.start().await;
        let delivered = host.approved_over_relay();
        set_mode(host.directory.path(), 0o500);
        assert!(hub.credentials_delivered(&delivered.device.device_id).await.is_err());
        hub.sweep(SystemTime::now()).await;
        set_mode(host.directory.path(), 0o700);

        hub.sweep(SystemTime::now()).await;

        assert!(host.devices.undelivered().unwrap().is_empty());
        assert!(host.is_usable(&delivered));
    }
}
