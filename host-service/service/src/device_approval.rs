//! 新裝置待核准的通知與回答(raychiutw/purrdr.host#205,父票 raychiutw/purrdr.ios#890、purrdr.host#ADR-0026)。
//!
//! 授權邏輯(誰能核准、驗證碼、作廢)在 [`DeviceStore`];這裡負責「讓能核准的裝置知道」與「把結果記稽核、通知其他裝置」:
//! - 連線中且已訂閱的核准裝置收 `device_approval.opened`／`closed` 事件;
//! - 沒有在線訂閱的核准裝置(已核准、非唯讀、未撤銷)改走推播(它以 `push.install` 配對過時，記在裝置檔)。
//!
//! 事件只在記憶體裡廣播;待核准本身存在裝置檔，主機服務重啟後訂閱時從裝置檔取回。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::audit_log::{AuditEvent, AuditLog, RevokedBy};
use crate::connection::error;
use crate::device_store::{AnswerFailure, Approval, ApprovalDecision, Device, DeviceStore};
use crate::http::blocking;
use crate::protocol::{
    DeviceApprovalAnswer, DeviceApprovalAnswerResult, DeviceApprovalClosed, DeviceApprovalOpened, DeviceApprovalRequest, DeviceApprovalStatus,
    DeviceApprovalsSubscribe, DeviceApprovalsSubscribeResult, ErrorCode, ServerMessage,
};
use crate::push_delivery;
use crate::subscription_queue::SubscriptionQueues;
use crate::text_format::rfc3339;
use crate::update_push::{HttpPushTransport, PushTransport, pairings};

/// 掃描作廢的間隔(待核准的 10 分鐘期限不靠它判斷——權杖失效以時間比對為準，這裡只負責通知與稽核)。
pub(crate) const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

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

/// 全主機共用:廣播待核准的變化、記錄哪些核准裝置在線訂閱中、送推播。
#[derive(Clone)]
pub(crate) struct ApprovalHub {
    devices: DeviceStore,
    audit: AuditLog,
    changes: broadcast::Sender<Change>,
    /// 裝置 ID → 它在線訂閱中的連線數。
    online: Arc<Mutex<HashMap<String, usize>>>,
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
            push,
            home,
        }
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// 待核准的請求被管理端撤銷(視同拒絕):通知其他核准裝置這筆已關閉。
    pub fn cancelled(&self, approval_id: &str) {
        let _ = self.changes.send(Change::Closed {
            approval_id: approval_id.to_owned(),
            outcome: DeviceApprovalStatus::Denied,
        });
    }

    /// 純中繼配對在憑證送到之前中斷,沒有人握著權杖:收回這支裝置、記稽核、通知核准裝置卡片關閉。剛好被核准的也收回。
    /// 憑證送到了或已結束的不動(沒收回就不記稽核、不廣播)。
    pub async fn withdraw_undelivered(&self, device_id: &str) {
        let devices = self.devices.clone();
        let id = device_id.to_owned();
        let now = SystemTime::now();
        let Ok(Some(device)) = blocking(move || devices.withdraw_undelivered(&id, now)).await else {
            return;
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
        let _ = self.changes.send(Change::Closed {
            approval_id: device.approval_id().to_owned(),
            outcome: DeviceApprovalStatus::Denied,
        });
    }

    /// 啟動時收回上次執行留下的:配對連線跟著上一個行程結束了。
    pub async fn withdraw_interrupted(&self) {
        let devices = self.devices.clone();
        let Ok(interrupted) = blocking(move || devices.undelivered()).await else {
            return;
        };
        for device in interrupted {
            self.withdraw_undelivered(&device.device_id).await;
        }
    }

    /// 待核准的結果是在另一個行程(主機終端機的 `purrdr pair`)決定的:通知其他核准裝置這筆已關閉。
    pub fn closed_elsewhere(&self, approval_id: &str, outcome: DeviceApprovalStatus) {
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
        // 終端機配對畫面的行程當掉:它發的碼與待核准一併作廢(正常結束時它自己會作廢)。
        let devices = self.devices.clone();
        if let Ok(Ok(cancelled)) = tokio::task::spawn_blocking(move || devices.expire_dead_terminal_sessions(now)).await {
            for device in cancelled {
                self.audit
                    .record(AuditEvent::approval_cancelled(device.device_id.clone(), device.name.clone()), now);
                let _ = self.changes.send(Change::Closed {
                    approval_id: device.approval_id().to_owned(),
                    outcome: DeviceApprovalStatus::Denied,
                });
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
            let _ = self.changes.send(Change::Closed {
                approval_id: device.approval_id().to_owned(),
                outcome: DeviceApprovalStatus::Expired,
            });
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
                let _ = self.changes.send(Change::Closed {
                    approval_id: request.approval_id.clone(),
                    outcome,
                });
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
                let _ = self.changes.send(Change::Closed {
                    approval_id: request.approval_id,
                    outcome: DeviceApprovalStatus::Denied,
                });
                error(
                    Some(request.request_id),
                    ErrorCode::DeviceApprovalClosed,
                    "too many wrong verification codes; this approval was cancelled",
                )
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
    }
}
