//! 主機服務的 HTTP 入口:WSS 升級、連線配對與裝置自行撤銷。

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::body::Body;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::header::{AUTHORIZATION, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use purrdr_relay_wire::direct;
use purrdr_relay_wire::pairing_code::{Commitment, Nonce};
use serde::Deserialize;
use tokio::io::DuplexStream;

use crate::Heartbeat;
use crate::audit_log::{AuditEvent, AuditLog};
use crate::connection;
use crate::connection_transport::{BRIDGE_HEADER, ConnectionTransport};
use crate::device_store::{Approval, Device, DeviceStore, HttpsCommitment, HttpsReveal, PairingFailure, RevokeFailure, TokenRejection};
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::https::guard::{HelloProof, PeerInfo};
use crate::protocol::{ErrorCode, PairRequest, PairResponse, PairReveal};
use crate::rate_limit::{Admission, AttemptLimiter, AttemptLimiterConfig, EventThrottle};
use crate::relay::pairing_service::fresh_nonce;
use crate::transcript::TranscriptEnvironment;

/// app 連線的 WebSocket 路徑。
pub const WEBSOCKET_PATH: &str = "/v1/ws";

/// 以配對碼換裝置權杖(POST,本文 `PairRequest`)。
pub const PAIR_PATH: &str = "/v1/pair";

/// 裝置撤銷自己的權杖(POST,`Authorization: Bearer`);待核准的裝置以它作廢自己。
pub const REVOKE_PATH: &str = "/v1/revoke";

/// 裝置查詢自己權杖的核准狀態(GET,`Authorization: Bearer`);待核准的權杖能用的入口之一(#205)。
pub const PAIR_STATUS_PATH: &str = "/v1/pair/status";

/// 新裝置揭露配對時承諾過的亂數(ADR-0043)。
pub const PAIR_REVEAL_PATH: &str = "/v1/pair/reveal";

const MAX_DEVICE_NAME_LENGTH: usize = 64;

const IN_MEMORY_BUFFER: usize = 64 * 1024;

/// 被拒絕寫稽核的視窗與每個視窗最多逐筆記幾筆。
const REJECTION_AUDIT_WINDOW: Duration = Duration::from_secs(60);
const REJECTION_AUDIT_LIMIT: u32 = 20;

pub(crate) fn new_rejection_throttle() -> Arc<EventThrottle> {
    Arc::new(EventThrottle::new(REJECTION_AUDIT_WINDOW, REJECTION_AUDIT_LIMIT))
}

/// `GET /v1/pair/status` 的限流:比照 paseo,全域一個、只懲罰查不到的權杖(`purrdr#ADR-0026`)。
pub(crate) fn new_pair_status_limiter() -> Arc<AttemptLimiter> {
    Arc::new(AttemptLimiter::new(AttemptLimiterConfig::default()))
}

/// 進行中配對的揭露自己一個:不和不認得的權杖共用名額與退避(ADR-0043)。
pub(crate) fn new_pair_reveal_limiter() -> Arc<AttemptLimiter> {
    Arc::new(AttemptLimiter::new(AttemptLimiterConfig::default()))
}

/// 每條連線共用的依賴。
#[derive(Clone)]
pub(crate) struct ServiceContext {
    /// 啟用 Agent 的登記與執行(#378)。
    pub agent_setup: crate::agent_setup::AgentSetup,
    pub herdr_setup: crate::herdr_setup::HerdrSetup,
    pub herdr_update: crate::herdr_update::HerdrUpdate,
    pub herdr: HerdrClient,
    /// herdr 狀態(snapshot 一律經這裡讀)。
    pub agent_state: crate::herdr_state::HerdrState,
    pub agent_sessions: crate::agent_sessions::AgentSessions,
    pub herdr_cli: HerdrCli,
    /// 方案用量(整個主機服務共用節流與上次的值)。
    pub plan_usage: crate::plan_usage::PlanUsage,
    /// slash.list 的 session 層對話紀錄解析快取(全主機共用)。
    pub slash_transcripts: crate::slash_list::TranscriptCache,
    /// agent.launch_options 的 Antigravity 模型清單(執行 agy models,有快取)。
    pub antigravity_models: crate::antigravity_models::AntigravityModels,
    pub devices: DeviceStore,
    /// 新裝置待核准的通知與回答(#205)。
    pub approvals: crate::device_approval::ApprovalHub,
    pub audit: AuditLog,
    /// 被拒絕的連線／請求寫稽核的上限(全主機共用)。
    pub rejection_throttle: Arc<EventThrottle>,
    /// `GET /v1/pair/status`(未驗證入口)的速率限制。
    pub pair_status_limiter: Arc<AttemptLimiter>,
    /// 進行中配對的 `POST /v1/pair/reveal`。
    pub pair_reveal_limiter: Arc<AttemptLimiter>,
    /// 主機服務自己的 log(`logs/host-service.log`)。
    pub log: crate::service_log::ServiceLog,
    pub heartbeat: Heartbeat,
    pub herdr_version_deadline: crate::HerdrVersionDeadline,
    pub transcripts: TranscriptEnvironment,
    /// 主機取檔的家目錄、暫存目錄與主機服務資料夾。
    pub files: crate::host_files::FileAccessEnvironment,
    /// 上傳資料夾(暫存目錄底下);拿不到暫存目錄時不能上傳。
    pub uploads: Option<crate::uploads::UploadDirectory>,
    /// 推播外掛代裝(`~/.purrdr/push-*`)。
    pub push: crate::push_plugin::PushPlugin,
    /// 從 app 管理主機服務;None 時不能管理。
    pub service_management: Option<crate::remote_management::ServiceManagement>,
    /// Send When Done 佇列;觀察者沒啟動時 None。
    pub observer: Option<crate::agent_observer::AgentObserver>,
    /// Pane 終端機的 headless model(全主機共用，斷線重連後以 pane.terminal.replay 取回)。
    pub terminal_models: crate::terminal_model::TerminalModels,
    /// 登入 Shell(#208):全主機共用，由主機服務持有 PTY，斷線不結束。
    pub login_shells: crate::login_shell::LoginShells,
    /// 同一 Pane 的寫入排隊(全主機共用，跨連線也不交錯)。
    pub pane_locks: crate::pane_lock::PaneLocks,
    /// 帶 idempotency_key 的請求(全主機共用，重送常在另一條連線上)。
    pub accepted_requests: crate::accepted_requests::AcceptedRequests,
    /// 主機 ID;存不了時 None,welcome 省略。
    pub host_id: Option<String>,
    /// 主機身分金鑰(#204);存不了或檔案壞了時 None,welcome 省略身分與功能旗標。
    pub host_identity: Option<std::sync::Arc<crate::host_identity::HostIdentity>>,
    /// Claude hook 的權杖(`hook-token`);存不了時 None，hook 事件一律回 503。
    pub hook_token: Option<String>,
    /// 橋接權杖(`bridge-token`,#318):本機連線帶對它才算 SSH 橋接;存不了時 None,一律算 HTTPS。
    pub bridge_token: Option<String>,
    /// 目前連著的 app 連線(依裝置),`devices.list` 回報用。
    pub live_connections: crate::connection_transport::LiveConnections,
    /// 等裝置回答的請求(Claude 的權限請求;之後的提問共用)。
    pub agent_requests: crate::agent_requests::AgentRequests,
    pub agent_answers: crate::agent_answers::AgentAnswers,
    /// 權限請求等裝置回答的上限。
    pub approval_wait: std::time::Duration,
    /// Codex 即時層(#206)。
    pub codex_live: crate::codex_live::CodexLiveOptions,
    /// 這個程序裡撤銷的裝置 ID;連線收到自己的就主動關閉。
    pub revocations: tokio::sync::broadcast::Sender<String>,
    /// 背景工作的完成訊號(#354);連線結束時記一筆 `connection_closed`。
    pub work_signal: crate::work_signal::WorkSignal,
    /// 中繼模式(#219):查狀態、設定或移除配對後通知監督者。
    pub relay: crate::relay::RelayControl,
    /// 純中繼配對的全域猜碼限流(ADR-0030)。
    pub relay_pairing_guard: std::sync::Arc<crate::relay::pairing_service::Guard>,
    /// 中繼配對等核准時查裝置檔的間隔。
    pub relay_pairing_poll: Duration,
    /// TLS 對外監聽的連線才有:這條連線以有效權杖完成 `hello` 時標記(時限內沒標記就斷線)。
    pub hello_proof: Option<HelloProof>,
}

impl ServiceContext {
    /// 這條連線以有效的裝置權杖完成了 `hello`(TLS 對外監聽的時限不再適用)。
    pub(crate) fn prove_hello(&self) {
        if let Some(proof) = &self.hello_proof {
            proof.mark();
        }
    }

    /// 驗證裝置權杖;被拒絕時記入稽核紀錄。
    pub async fn authenticate(&self, device_token: Option<&str>) -> Result<Device, ErrorCode> {
        let Some(device_token) = device_token else {
            self.audit_rejection(ErrorCode::DeviceTokenInvalid, None);
            return Err(ErrorCode::DeviceTokenInvalid);
        };
        let devices = self.devices.clone();
        let device_token = device_token.to_owned();
        match blocking(move || devices.authenticate(&device_token)).await {
            Ok(device) => Ok(device),
            Err(TokenRejection::Invalid) => {
                self.audit_rejection(ErrorCode::DeviceTokenInvalid, None);
                Err(ErrorCode::DeviceTokenInvalid)
            }
            Err(TokenRejection::Revoked(device)) => {
                self.audit_rejection(ErrorCode::DeviceTokenRevoked, Some(device.device_id));
                Err(ErrorCode::DeviceTokenRevoked)
            }
            Err(TokenRejection::PendingApproval(device)) => {
                self.audit_rejection(ErrorCode::DevicePendingApproval, Some(device.device_id));
                Err(ErrorCode::DevicePendingApproval)
            }
            Err(TokenRejection::Storage(error)) => {
                self.log.record(&format!("cannot read device store: {error}"));
                Err(ErrorCode::InternalError)
            }
        }
    }

    fn audit_rejection(&self, code: ErrorCode, device_id: Option<String>) {
        let reason = match code {
            ErrorCode::DeviceTokenRevoked => "device_token_revoked",
            ErrorCode::DevicePendingApproval => "device_pending_approval",
            _ => "device_token_invalid",
        };
        // 任何人都能帶任意權杖打進來:逐筆記會被洗掉稽核檔，所以每個視窗限筆數，超過的合併成一筆摘要。
        let now = SystemTime::now();
        match self.rejection_throttle.admit(Instant::now()) {
            Admission::Suppress => {}
            Admission::Record { suppressed_before } => {
                if suppressed_before > 0 {
                    self.audit.record(AuditEvent::ConnectionRejectionsSuppressed { count: suppressed_before }, now);
                }
                self.audit.record(AuditEvent::ConnectionRejected { reason, device_id }, now);
            }
        }
    }
}

/// 在 blocking 執行緒做檔案讀寫。
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.expect("blocking 工作沒有 panic")
}

/// 把請求做完:對方沒等回應就斷線時,axum 會丟掉處理中的請求,寫入之後該做的通知與稽核就漏了。
async fn to_the_end<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    tokio::spawn(work).await.expect("請求的處理沒有 panic")
}

/// `Authorization: Bearer <權杖>`。
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim().to_owned())
}

pub(crate) fn router(context: ServiceContext) -> Router {
    Router::new()
        .route(WEBSOCKET_PATH, get(websocket))
        .route(PAIR_PATH, post(local_pair))
        .route(PAIR_STATUS_PATH, get(local_pair_status))
        .route(PAIR_REVEAL_PATH, post(local_pair_reveal))
        .route(REVOKE_PATH, post(local_revoke_self))
        .route(crate::hook_events::HOOK_PATH, post(crate::hook_events::hook))
        .route(crate::hook_events::PERMISSION_PATH, post(crate::hook_events::permission))
        .route(
            crate::hook_events::ANTIGRAVITY_PERMISSION_PATH,
            post(crate::hook_events::antigravity_permission),
        )
        .with_state(context)
}

struct InMemoryListener(Option<DuplexStream>);

impl axum::serve::Listener for InMemoryListener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.take() {
            Some(stream) => (stream, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(())
    }
}

pub(crate) fn serve_in_memory(context: ServiceContext) -> DuplexStream {
    let (app, host) = tokio::io::duplex(IN_MEMORY_BUFFER);
    tokio::spawn(axum::serve(InMemoryListener(Some(host)), router(context)).into_future());
    app
}

/// 對外 TLS 監聽(ADR-0036)只開 app 連線、配對、配對狀態、揭露亂數與撤銷自己;其他路由(hook、權限請求等本機專用)一律 404。
pub(crate) fn external_router(context: ServiceContext) -> Router {
    Router::new()
        .route(WEBSOCKET_PATH, get(external_websocket))
        .route(PAIR_PATH, post(external_pair))
        .route(PAIR_STATUS_PATH, get(external_pair_status))
        .route(PAIR_REVEAL_PATH, post(external_pair_reveal))
        .route(REVOKE_PATH, post(external_revoke_self))
        .with_state(context)
}

/// TLS 對外監聽的連線:稽核事件帶來源 IP,本機連線維持原狀。
fn for_peer(mut context: ServiceContext, peer: Option<&PeerInfo>) -> ServiceContext {
    if let Some(peer) = peer {
        context.audit = context.audit.with_source_ip(peer.source_ip);
        context.hello_proof = Some(peer.hello.clone());
    }
    context
}

fn throttled_response() -> Response {
    let mut response = error_response(StatusCode::TOO_MANY_REQUESTS, ErrorCode::InternalError, "too many requests, retry later");
    response.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("5"));
    response
}

async fn local_pair(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let transport = ConnectionTransport::of_local_pairing(header(BRIDGE_HEADER), context.bridge_token.as_deref(), header("x-forwarded-proto"));
    pair(context, None, transport, body).await
}

async fn external_pair(State(context): State<ServiceContext>, ConnectInfo(peer): ConnectInfo<PeerInfo>, body: Bytes) -> Response {
    pair(context, Some(peer), Some(ConnectionTransport::Https), body).await
}

/// `POST /v1/pair` 的本文與選填的承諾(ADR-0043);`commitment` 有這個鍵就必須合法,`null` 不當成沒帶。
fn pair_request(body: &[u8]) -> serde_json::Result<(PairRequest, Option<Commitment>)> {
    let body: serde_json::Value = serde_json::from_slice(body)?;
    let commitment = body.get("commitment").map(Commitment::deserialize).transpose()?;
    Ok((serde_json::from_value(body)?, commitment))
}

/// 以配對碼換裝置權杖。
async fn pair(context: ServiceContext, peer: Option<PeerInfo>, transport: Option<ConnectionTransport>, body: Bytes) -> Response {
    let context = for_peer(context, peer.as_ref());
    let invalid = |message| error_response(StatusCode::BAD_REQUEST, ErrorCode::InvalidMessage, message);
    let Ok((request, commitment)) = pair_request(&body) else {
        return invalid("body must be a pairing request");
    };
    if commitment.is_some() && request.device_approval != Some(true) {
        return invalid("a commitment needs device_approval");
    }
    let committed = match commitment.map(|commitment| fresh_nonce().map(|host_nonce| HttpsCommitment { commitment, host_nonce })) {
        Some(None) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::InternalError,
                "host service cannot create a random number",
            );
        }
        committed => committed.flatten(),
    };
    let host_nonce = committed.as_ref().map(|committed| committed.host_nonce.clone());
    let device_name = sanitized_device_name(&request.device_name);
    let devices = context.devices.clone();
    // 認得待核准流程的 app 才帶 device_approval(#205);沒帶的(舊 app)顯示不了驗證碼，只比對配對碼、不發權杖(ADR-0043)。
    let with_approval = request.device_approval == Some(true);
    let redeem = blocking(move || {
        let now = SystemTime::now();
        if !with_approval {
            return devices.check_pairing_code(&request.pairing_code, now).map(|()| None);
        }
        match &committed {
            Some(committed) => devices.redeem_pairing_code_with_commitment(&request.pairing_code, &device_name, committed, now, transport),
            None => devices.redeem_pairing_code_for_approval(&request.pairing_code, &device_name, now, transport),
        }
        .map(Some)
    });
    // TLS 對外監聽:配對碼嘗試依來源 IP 限速,錯碼與過期算失敗(退避);另有不分來源的錯碼額度,用完就不再兌換。
    let redeemed = match &peer {
        None => redeem.await,
        Some(peer) => {
            let budget = &peer.limiters.pairing_failures;
            let mut outcome = None;
            let admitted = peer
                .limiters
                .pair
                .for_source(peer.source_ip)
                .run(async {
                    if !budget.try_spend() {
                        return false;
                    }
                    let redeemed = redeem.await;
                    let accepted = !matches!(redeemed, Err(PairingFailure::Invalid | PairingFailure::Expired));
                    if accepted {
                        budget.refund();
                    }
                    outcome = Some(redeemed);
                    accepted
                })
                .await;
            match outcome.filter(|_| admitted.is_ok()) {
                Some(redeemed) => redeemed,
                None => return throttled_response(),
            }
        }
    };
    match redeemed {
        Ok(None) => {
            context.audit.record(AuditEvent::PairingFailed { reason: "app_too_old" }, SystemTime::now());
            error_response(
                StatusCode::UPGRADE_REQUIRED,
                ErrorCode::ProtocolVersionUnsupported,
                "update the Purrdr app to pair with this host",
            )
        }
        Ok(Some(issued)) => {
            context.audit.record(
                AuditEvent::Paired {
                    device_id: issued.device.device_id.clone(),
                    device_name: issued.device.name.clone(),
                    read_only: issued.device.read_only,
                },
                SystemTime::now(),
            );
            context.audit.record(
                AuditEvent::DeviceApproval {
                    device_id: issued.device.device_id.clone(),
                    device_name: issued.device.name.clone(),
                    result: "pending",
                    by_device_id: None,
                },
                SystemTime::now(),
            );
            let mut approval = crate::device_approval::pair_approval(&issued.device);
            if issued.device.approval == Approval::Pending {
                match &host_nonce {
                    Some(host_nonce) => approval.host_nonce = Some(host_nonce.to_hex()),
                    None => context.approvals.opened_over_https(&issued.device).await,
                }
            }
            Json(PairResponse {
                device_id: issued.device.device_id.clone(),
                device_token: issued.device_token,
                read_only: issued.device.read_only,
                approval: Some(approval),
            })
            .into_response()
        }
        Err(PairingFailure::Invalid) => {
            context.audit.record(
                AuditEvent::PairingFailed {
                    reason: "pairing_code_invalid",
                },
                SystemTime::now(),
            );
            error_response(StatusCode::UNAUTHORIZED, ErrorCode::PairingCodeInvalid, "unknown or used pairing code")
        }
        Err(PairingFailure::Expired) => {
            context.audit.record(
                AuditEvent::PairingFailed {
                    reason: "pairing_code_expired",
                },
                SystemTime::now(),
            );
            error_response(StatusCode::UNAUTHORIZED, ErrorCode::PairingCodeExpired, "pairing code expired")
        }
        Err(failure @ (PairingFailure::NoApprovedDevice | PairingFailure::NoApproverAvailable)) => {
            let reason = match failure {
                PairingFailure::NoApprovedDevice => "no_approved_device",
                _ => "no_approver_available",
            };
            context.audit.record(AuditEvent::PairingFailed { reason }, SystemTime::now());
            error_response(
                StatusCode::UNAUTHORIZED,
                ErrorCode::PairingCodeInvalid,
                "nobody can approve this device; run `purrdr pair --wait` in a terminal on the host and use the code it shows",
            )
        }
        Err(PairingFailure::Storage(error)) => {
            context.log.record(&format!("cannot update device store: {error}"));
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::InternalError,
                "host service cannot update its device store",
            )
        }
    }
}

async fn local_pair_status(State(context): State<ServiceContext>, headers: HeaderMap) -> Response {
    pair_status(context, None, headers).await
}

async fn external_pair_status(State(context): State<ServiceContext>, ConnectInfo(peer): ConnectInfo<PeerInfo>, headers: HeaderMap) -> Response {
    pair_status(context, Some(peer), headers).await
}

/// 裝置查詢自己權杖的核准狀態:待核准、被拒絕、作廢的權杖都能查(#205)。撤銷的、不認得的回 401。
async fn pair_status(context: ServiceContext, peer: Option<PeerInfo>, headers: HeaderMap) -> Response {
    let context = for_peer(context, peer.as_ref());
    let now = SystemTime::now();
    let limiter = unverified_limiter(&context, peer.as_ref());
    match with_unverified_token(&context, limiter, &headers, move |devices, device_token| {
        devices.approval_status(device_token, now)
    })
    .await
    {
        Ok(device) => {
            // 權杖驗過了才把過期的標成作廢(通知核准裝置、記稽核);沒有過期的不寫檔。
            context.approvals.sweep(now).await;
            Json(crate::device_approval::pair_approval(&device)).into_response()
        }
        Err(response) => *response,
    }
}

/// 未驗證入口的限流:TLS 對外監聽依來源 IP 分桶;本機連線看不到真正的來源,維持全域一個。
fn unverified_limiter(context: &ServiceContext, peer: Option<&PeerInfo>) -> Arc<AttemptLimiter> {
    match peer {
        Some(peer) => peer.limiters.pair_status.for_source(peer.source_ip),
        None => context.pair_status_limiter.clone(),
    }
}

/// 未驗證入口(配對狀態、揭露亂數)以裝置權杖查一次裝置檔:先過限流,被拒絕的記稽核並回現成的回應。
async fn with_unverified_token<T: Send + 'static>(
    context: &ServiceContext,
    limiter: Arc<AttemptLimiter>,
    headers: &HeaderMap,
    lookup: impl FnOnce(&DeviceStore, &str) -> Result<T, TokenRejection> + Send + 'static,
) -> Result<T, Box<Response>> {
    let Some(device_token) = bearer_token(headers) else {
        context.audit_rejection(ErrorCode::DeviceTokenInvalid, None);
        return Err(Box::new(token_error_response(ErrorCode::DeviceTokenInvalid)));
    };
    let devices = context.devices.clone();
    // 未驗證入口:查權杖交給限流器(比照 paseo)。查不到的權杖算失敗(退避);查得到的(含已撤銷、待核准)與讀檔失敗不算失敗。
    let mut found = None;
    let admitted = limiter
        .run(async {
            let result = blocking(move || lookup(&devices, &device_token)).await;
            let accepted = !matches!(result, Err(TokenRejection::Invalid));
            found = Some(result);
            accepted
        })
        .await;
    let Some(found) = found.filter(|_| admitted.is_ok()) else {
        return Err(Box::new(throttled_response()));
    };
    found.map_err(|rejection| {
        Box::new(match rejection {
            TokenRejection::Invalid | TokenRejection::PendingApproval(_) => {
                context.audit_rejection(ErrorCode::DeviceTokenInvalid, None);
                token_error_response(ErrorCode::DeviceTokenInvalid)
            }
            TokenRejection::Revoked(device) => {
                context.audit_rejection(ErrorCode::DeviceTokenRevoked, Some(device.device_id));
                token_error_response(ErrorCode::DeviceTokenRevoked)
            }
            TokenRejection::Storage(error) => {
                context.log.record(&format!("cannot read device store: {error}"));
                token_error_response(ErrorCode::InternalError)
            }
        })
    })
}

async fn local_pair_reveal(State(context): State<ServiceContext>, headers: HeaderMap, body: Bytes) -> Response {
    to_the_end(pair_reveal(context, None, headers, body)).await
}

async fn external_pair_reveal(State(context): State<ServiceContext>, ConnectInfo(peer): ConnectInfo<PeerInfo>, headers: HeaderMap, body: Bytes) -> Response {
    to_the_end(pair_reveal(context, Some(peer), headers, body)).await
}

/// 待核准的裝置揭露承諾過的亂數(ADR-0043):相符才進入待核准、通知核准的人;不符、格式錯或逾時就作廢。
async fn pair_reveal(context: ServiceContext, peer: Option<PeerInfo>, headers: HeaderMap, body: Bytes) -> Response {
    let context = for_peer(context, peer.as_ref());
    let device_nonce = serde_json::from_slice::<PairReveal>(&body)
        .ok()
        .and_then(|reveal| Nonce::from_hex(&reveal.device_nonce));
    let now = SystemTime::now();
    let limiter = match bearer_token(&headers) {
        Some(device_token) if context.devices.is_pairing_over_https(&device_token) => context.pair_reveal_limiter.clone(),
        _ => unverified_limiter(&context, peer.as_ref()),
    };
    let revealed = with_unverified_token(&context, limiter, &headers, move |devices, device_token| {
        let published = crate::https::published_bindings(devices.directory());
        devices.reveal_over_https(device_token, device_nonce.as_ref(), &published, now)
    })
    .await;
    match revealed {
        Ok(HttpsReveal::Accepted(device)) => {
            context.approvals.revealed(&device).await;
            Json(crate::device_approval::pair_approval(&device)).into_response()
        }
        Ok(HttpsReveal::Ended(device)) => Json(crate::device_approval::pair_approval(&device)).into_response(),
        Ok(HttpsReveal::NotCommitted) => error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidMessage,
            "this pairing was started without a commitment",
        ),
        Ok(HttpsReveal::Refused { device, reason, announced }) => {
            context.approvals.refused_reveal(device, reason, announced, now);
            error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidMessage,
                "the revealed number does not fit this pairing; pair again with the address `purrdr pair` shows",
            )
        }
        Err(response) => *response,
    }
}

async fn local_revoke_self(State(context): State<ServiceContext>, headers: HeaderMap) -> Response {
    to_the_end(revoke_self(context, None, headers)).await
}

async fn external_revoke_self(State(context): State<ServiceContext>, ConnectInfo(peer): ConnectInfo<PeerInfo>, headers: HeaderMap) -> Response {
    to_the_end(revoke_self(context, Some(peer), headers)).await
}

/// app 刪除主機時撤銷自己的權杖(唯讀裝置也可以);還在待核准的裝置離開時也以它作廢自己那一筆(ADR-0043)。
async fn revoke_self(context: ServiceContext, peer: Option<PeerInfo>, headers: HeaderMap) -> Response {
    let context = for_peer(context, peer.as_ref());
    let device_token = bearer_token(&headers);
    if let Some(device_token) = device_token.clone() {
        match context.approvals.cancel_own_pending(device_token, SystemTime::now()).await {
            Ok(true) => return StatusCode::NO_CONTENT.into_response(),
            Ok(false) => {}
            Err(error) => {
                context.log.record(&format!("cannot update device store: {error}"));
                return token_error_response(ErrorCode::InternalError);
            }
        }
    }
    let device = match context.authenticate(device_token.as_deref()).await {
        Ok(device) => device,
        Err(code) => return token_error_response(code),
    };
    match connection::revoke_own_token(
        &context.devices,
        &context.revocations,
        &context.login_shells,
        &context.audit,
        &context.log,
        &device.device_id,
        || {},
    )
    .await
    {
        Ok(()) => {
            // 撤銷的裝置不再算啟用中的裝置;它是最後一支就還原(#378)。
            context.agent_setup.reconcile_in_background(&context.devices);
            // 撤銷的 app 金鑰立刻從房間清單移除(ADR-0032)。
            context.relay.publish_app_keys().await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(RevokeFailure::UnknownDevice) => token_error_response(ErrorCode::DeviceTokenInvalid),
        Err(RevokeFailure::Storage(_)) => token_error_response(ErrorCode::InternalError),
    }
}

fn token_error_response(code: ErrorCode) -> Response {
    match code {
        ErrorCode::DeviceTokenRevoked => error_response(StatusCode::UNAUTHORIZED, code, "device token was revoked"),
        ErrorCode::DeviceTokenInvalid => error_response(StatusCode::UNAUTHORIZED, code, "missing or unknown device token"),
        ErrorCode::DevicePendingApproval => error_response(StatusCode::UNAUTHORIZED, code, "device token is waiting for approval"),
        _ => error_response(StatusCode::INTERNAL_SERVER_ERROR, code, "host service cannot read its device store"),
    }
}

pub(crate) fn error_response(status: StatusCode, code: ErrorCode, message: &str) -> Response {
    (status, Json(connection::error(None, code, message))).into_response()
}

/// 裝置名稱會顯示在主機的終端機：去掉控制字元(避免跳脫序列)並限制長度。
pub(crate) fn sanitized_device_name(name: &str) -> String {
    cleaned_device_name(name).unwrap_or_else(|| "unnamed device".to_owned())
}

pub(crate) fn cleaned_device_name(name: &str) -> Option<String> {
    let cleaned: String = name.chars().filter(|character| !character.is_control()).take(MAX_DEVICE_NAME_LENGTH).collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// app 有提 permessage-deflate 才壓縮，沒提的照常連線。
fn websocket_options() -> yawc::Options {
    yawc::Options::default()
        .with_balanced_compression()
        .with_limits(direct::FRAME_LIMIT, direct::MESSAGE_LIMIT)
}

/// 本機監聽的 WebSocket:標頭帶對橋接權杖算 SSH,否則是 HTTPS。
async fn websocket(State(context): State<ServiceContext>, headers: HeaderMap, upgrade: yawc::IncomingUpgrade) -> Response {
    let presented = headers.get(crate::connection_transport::BRIDGE_HEADER).and_then(|value| value.to_str().ok());
    let transport = crate::connection_transport::ConnectionTransport::of_local_request(presented, context.bridge_token.as_deref());
    serve_websocket(context, &headers, upgrade, transport)
}

/// 對外 TLS 監聽的 WebSocket:橋接標頭不受理,一律記為 HTTPS(從外面進來的連線不可能是 SSH)。
async fn external_websocket(
    State(context): State<ServiceContext>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
    upgrade: yawc::IncomingUpgrade,
) -> Response {
    let context = for_peer(context, Some(&peer));
    serve_websocket(context, &headers, upgrade, crate::connection_transport::ConnectionTransport::Https)
}

/// 先完成升級再驗證權杖，被拒絕時才能以 close code 告訴 app 原因。
fn serve_websocket(
    context: ServiceContext,
    headers: &HeaderMap,
    upgrade: yawc::IncomingUpgrade,
    transport: crate::connection_transport::ConnectionTransport,
) -> Response {
    let device_token = bearer_token(headers);
    let Ok((response, upgraded)) = upgrade.upgrade(websocket_options()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::spawn(async move {
        if let Ok(socket) = upgraded.await {
            let signal = context.work_signal.clone();
            connection::serve(crate::transport::websocket(socket), context, device_token, transport).await;
            signal.mark(crate::work_signal::MarkKind::ConnectionClosed);
        }
    });
    response.map(Body::new)
}
