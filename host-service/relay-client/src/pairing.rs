//! 配對進行到哪裡、要不要繼續,以及純中繼配對的流程:連中繼 → 握手 → 送配對請求 → 讀配對狀態直到結束。直接以 HTTPS 配對在 `https_pairing.rs`。
//! 中繼的配對連線不接回:在結果之前斷線就要用新的連結重來。

use std::sync::Arc;
use std::time::Duration;

use purrdr_relay_wire::device_link::DeviceInvitation;
use purrdr_relay_wire::frame::Frame;
use purrdr_relay_wire::pairing_code::{Commitment, Nonce, verification_code};
use purrdr_relay_wire::pairing_wire::{FailureReason, PairingRequest, PairingReveal, PairingStatus, RelayInvitation};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval_at, sleep_until, timeout};

use crate::Unclaimed;
use crate::connector::{Connector, Dial};
use crate::credentials::{Access, Credentials, RelayAccess, is_token};
use crate::error::Error;
use crate::handshake::key_from_hex;
use crate::https_pairing::{Attempt, Direct, Target};
use crate::resume::{HOST_SILENCE, goodbye};
use crate::secure_wire::SecureWire;
use crate::traffic::TrafficCounter;

/// 從開始連線到主機第一次回報狀態的上限。
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// 等核准的上限。主機的核准期限是 10 分鐘,過期由主機回報。
pub(crate) const APPROVAL_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// 取消之後,等道別交出去、再等主機可能已經送出的核准,各多久。
const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
/// 等結果時問主機還在不在的間隔。
const PING_INTERVAL: Duration = Duration::from_secs(15);
const STAGES: usize = 8;

/// 配對進行到哪裡。`Debug` 不印驗證碼與憑證。
#[non_exhaustive]
pub enum Stage {
    Connecting,
    /// 自己輸入的位址有回應,但系統不信任它的憑證。`fingerprint` 和主機上 `purrdr https status` 顯示的相同,才呼叫 [`Pairing::proceed`];
    /// 之後只認這把公鑰。在那之前不送出配對碼。
    ConfirmFingerprint {
        fingerprint: String,
    },
    /// 連結上的 HTTPS 位址都連不上,配對碼還沒使用。要改經同一張連結的中繼就呼叫 [`Pairing::proceed`]。
    RelayOffered {
        reason: Error,
    },
    /// 主機端要輸入這組驗證碼才會核准;由這一端自己算出(ADR-0043)。
    WaitingForApproval {
        verification_code: String,
    },
    /// 核准了;最後一個階段。
    Approved(Credentials),
}

impl std::fmt::Debug for Stage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Stage::Connecting => "Connecting",
            Stage::ConfirmFingerprint { .. } => "ConfirmFingerprint { .. }",
            Stage::RelayOffered { .. } => "RelayOffered { .. }",
            Stage::WaitingForApproval { .. } => "WaitingForApproval { .. }",
            Stage::Approved(_) => "Approved(..)",
        })
    }
}

/// 取消之後,主機上還有沒有這台裝置。
#[derive(Debug)]
pub enum Cancelled {
    /// 主機上沒有留下這台裝置。
    Withdrawn,
    /// 取消與核准同時發生,主機已經核准;呼叫端要撤銷這份憑證。
    Approved(Credentials),
    /// 沒能確認主機收回了,也沒有拿到憑證可以撤銷:主機上可能還留著這台裝置。
    MayRemain,
}

/// 要配對的主機:連結,或自己輸入的位址與配對碼。
pub(crate) enum Invitation {
    Link(DeviceInvitation),
    Typed { address: String, pairing_code: String },
}

enum Step {
    At(Stage),
    Approved(Unclaimed),
}

/// 進行中的配對對呼叫端的這一側:告訴它到哪裡了、等它同意。
pub(crate) struct Caller {
    steps: mpsc::Sender<Result<Step, Error>>,
    agreed: mpsc::Receiver<()>,
}

impl Caller {
    pub(crate) async fn tell(&self, stage: Stage) -> Result<(), Error> {
        self.steps.send(Ok(Step::At(stage))).await.map_err(|_| Error::ConnectionFailed)
    }

    /// 停在 `stage`,直到呼叫端同意繼續。
    pub(crate) async fn ask(&mut self, stage: Stage) -> Result<(), Error> {
        self.tell(stage).await?;
        self.agreed.recv().await.ok_or(Error::ConnectionFailed)?;
        self.tell(Stage::Connecting).await
    }
}

/// 進行中的配對。放掉它就取消:在背景告訴主機並關閉連線,主機作廢這筆待核准;已經發給它的權杖會撤銷。
pub struct Pairing {
    steps: mpsc::Receiver<Result<Step, Error>>,
    cancelling: Option<oneshot::Sender<()>>,
    agreeing: mpsc::Sender<()>,
    asked: bool,
    /// 主機端看得到這筆配對,可以核准了。
    approvable: bool,
    /// 主機核准了,或在可以核准之後失敗而不知道核准了沒有。
    in_doubt: bool,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.tell_to_stop();
    }
}

impl Pairing {
    pub(crate) fn start(connector: Arc<dyn Connector>, invitation: Invitation, device_name: String, approval_interval: Duration) -> Self {
        let (sender, steps) = mpsc::channel(STAGES);
        let (cancelling, mut cancelled) = oneshot::channel();
        let (agreeing, agreed) = mpsc::channel(1);
        let mut caller = Caller { steps: sender, agreed };
        tokio::spawn(async move {
            if caller.tell(Stage::Connecting).await.is_err() {
                return;
            }
            let result = run(connector.clone(), invitation, device_name, approval_interval, &mut caller, &mut cancelled).await;
            let Some(result) = result.transpose() else {
                return;
            };
            let result = result.map(|credentials| Step::Approved(Unclaimed::new(connector, credentials)));
            let _ = caller.steps.send(result).await;
        });
        Pairing {
            steps,
            cancelling: Some(cancelling),
            agreeing,
            asked: false,
            approvable: false,
            in_doubt: false,
        }
    }

    /// 下一個階段;`Approved` 或錯誤之後回 `None`。
    pub async fn next(&mut self) -> Option<Result<Stage, Error>> {
        let step = self.heard().await?;
        Some(match step {
            Ok(Step::At(stage)) => {
                self.asked = matches!(stage, Stage::ConfirmFingerprint { .. } | Stage::RelayOffered { .. });
                Ok(stage)
            }
            Ok(Step::Approved(unclaimed)) => unclaimed.claim().map(Stage::Approved).ok_or(Error::ConnectionFailed),
            Err(error) => Err(error),
        })
    }

    /// 同意 [`Pairing::next`] 剛回報的 [`Stage::ConfirmFingerprint`] 或 [`Stage::RelayOffered`];其他時候沒有作用。
    pub fn proceed(&mut self) {
        if std::mem::take(&mut self.asked) {
            let _ = self.agreeing.try_send(());
        }
    }

    /// 取消配對並告訴主機;連線已經斷了也會在有限時間內結束。[`Pairing::next`] 已經交出的憑證仍由呼叫端撤銷,這時回 [`Cancelled::MayRemain`]。
    pub async fn cancel(mut self) -> Cancelled {
        self.tell_to_stop();
        while let Some(step) = self.heard().await {
            if let Ok(Step::Approved(unclaimed)) = step
                && let Some(credentials) = unclaimed.claim()
            {
                return Cancelled::Approved(credentials);
            }
        }
        if self.in_doubt { Cancelled::MayRemain } else { Cancelled::Withdrawn }
    }

    fn tell_to_stop(&mut self) {
        if let Some(cancelling) = self.cancelling.take() {
            let _ = cancelling.send(());
        }
    }

    async fn heard(&mut self) -> Option<Result<Step, Error>> {
        let step = self.steps.recv().await?;
        match &step {
            Ok(Step::At(Stage::WaitingForApproval { .. })) => self.approvable = true,
            Ok(Step::At(_)) => {}
            Ok(Step::Approved(_)) => self.in_doubt = true,
            Err(error) => self.in_doubt = self.approvable && !error.settles_pairing(),
        }
        Some(step)
    }
}

/// 取消了而主機上沒有留下這台裝置時是 `None`。
async fn run(
    connector: Arc<dyn Connector>,
    invitation: Invitation,
    device_name: String,
    approval_interval: Duration,
    caller: &mut Caller,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Option<Credentials>, Error> {
    let (target, pairing_code, relay) = match invitation {
        Invitation::Typed { address, pairing_code } => (Some(Target::Typed(address)), pairing_code, None),
        Invitation::Link(DeviceInvitation {
            pairing_code,
            addresses,
            relay,
        }) => {
            let has_relay = relay.is_some();
            let direct = (!addresses.is_empty()).then_some(Target::Link { addresses, has_relay });
            (direct, pairing_code, relay)
        }
    };
    if let Some(target) = target {
        let attempt = Attempt {
            connector: connector.clone(),
            pairing_code,
            device_name: device_name.clone(),
            approval_interval,
            caller,
            issued: None,
        };
        match attempt.run(target, cancelled).await? {
            Direct::Approved(credentials) => return Ok(Some(credentials)),
            Direct::Withdrawn => return Ok(None),
            Direct::UseRelay => {}
        }
    }
    let relay = relay.ok_or(Error::InvalidLink)?;
    over_relay(connector, relay, device_name, caller, cancelled).await.map_err(|error| match error {
        Error::AccessRefused | Error::DeviceRevoked => Error::LinkRefused,
        error => error,
    })
}

async fn over_relay(
    connector: Arc<dyn Connector>,
    invitation: RelayInvitation,
    device_name: String,
    caller: &Caller,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Option<Credentials>, Error> {
    let (mut host, verification_code) = tokio::select! {
        begun = timeout(START_TIMEOUT, begin(connector, &invitation, device_name)) => begun.map_err(|_| Error::ConnectionFailed)??,
        Ok(()) = &mut *cancelled => return Ok(None),
    };
    caller.tell(Stage::WaitingForApproval { verification_code }).await?;
    let decided = tokio::select! {
        decided = timeout(APPROVAL_TIMEOUT, decision(&mut host)) => decided.map_err(|_| Error::ConnectionFailed)?.map(Some),
        Ok(()) = &mut *cancelled => {
            let decided = take_leave(&mut host).await;
            host.leave().await;
            decided
        }
    };
    let Some((device_token, app_key)) = decided? else {
        return Ok(None);
    };
    let relay = RelayAccess {
        relay_url: invitation.relay_url,
        room: invitation.relay_key_hash,
        host_fingerprint: invitation.host_fingerprint,
        app_key,
    };
    Ok(Some(Credentials {
        access: Access::Relay(relay),
        device_token,
    }))
}

/// 道別,並收下主機可能已經送出的核准。主機依序處理也依序送:它還有回應而沒有核准,就是收回了,回 `None`;
/// 完全沒有回應或連線斷了是失敗,核准可能在路上遺失。
async fn take_leave(host: &mut SecureWire) -> Result<Option<(String, String)>, Error> {
    let telling = async { host.try_send(&Frame::Ping).await && host.try_send(&goodbye()).await };
    let told = timeout(CANCEL_TIMEOUT, telling).await.unwrap_or(false);
    let last_word = async {
        loop {
            match host.receive().await? {
                Some(Frame::PairingStatus(status)) => return approval(status).map(Some),
                Some(Frame::Close { .. }) => return Ok(None),
                _ => {}
            }
        }
    };
    match timeout(CANCEL_TIMEOUT, last_word).await {
        Ok(last_word) => last_word,
        Err(_) if told && host.has_answered() => Ok(None),
        Err(_) => Err(Error::ConnectionFailed),
    }
}

/// 交換亂數之後的結果;核准時回裝置權杖與長期 app 金鑰。
async fn decision(host: &mut SecureWire) -> Result<(String, String), Error> {
    approval(next_status(host).await?)
}

fn approval(status: PairingStatus) -> Result<(String, String), Error> {
    match status {
        PairingStatus::ApprovedWithToken {
            device_token,
            app_key: Some(app_key),
        } if is_token(&device_token) && key_from_hex(&app_key).is_some() => Ok((device_token, app_key)),
        status => Err(refusal(&status)),
    }
}

/// 沒有核准的狀態。待核准只能出現一次:主機的亂數只用第一個。
fn refusal(status: &PairingStatus) -> Error {
    match status {
        PairingStatus::Denied => Error::Denied,
        PairingStatus::Expired => Error::LinkExpired,
        PairingStatus::Approved | PairingStatus::ApprovedWithToken { app_key: None, .. } => Error::HostTooOld,
        PairingStatus::Pending { .. } | PairingStatus::AwaitingReveal { .. } | PairingStatus::ApprovedWithToken { .. } => Error::ConnectionFailed,
        PairingStatus::Failed { reason, .. } => match reason {
            FailureReason::InvalidPairingCode => Error::LinkExpired,
            FailureReason::RateLimited | FailureReason::PairingUnavailable => Error::HostBusy,
            FailureReason::NoApprovedDevice | FailureReason::NoApproverAvailable => Error::NoApprover,
            FailureReason::UnsupportedVersion => Error::VersionUnsupported,
            FailureReason::InvalidMessage => Error::ConnectionFailed,
        },
    }
}

/// 連線、握手、送配對請求並交換亂數;回自己算出的驗證碼(ADR-0043),主機給的碼一律不用。
async fn begin(connector: Arc<dyn Connector>, invitation: &RelayInvitation, device_name: String) -> Result<(SecureWire, String), Error> {
    let target = Dial {
        relay_url: invitation.relay_url.clone(),
        room: invitation.relay_key_hash.clone(),
        app_key: invitation.pairing_app_key.clone(),
        traffic: TrafficCounter::default(),
    };
    let mut host = SecureWire::connect(&*connector, target, &invitation.host_fingerprint).await?;
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| Error::ConnectionFailed)?;
    let device_nonce = Nonce::from_bytes(nonce);
    let commitment = Commitment::new(host.handshake_hash(), &device_nonce);
    host.send(&Frame::PairingRequest(PairingRequest {
        pairing_code: invitation.pairing_code.clone(),
        device_name,
        device_approval: true,
        commitment: Some(commitment),
    }))
    .await?;
    let host_nonce = match next_status(&mut host).await? {
        PairingStatus::AwaitingReveal { host_nonce, .. } => host_nonce,
        PairingStatus::Pending { .. } | PairingStatus::Approved | PairingStatus::ApprovedWithToken { .. } => {
            return Err(Error::HostUpdateRequired);
        }
        status => return Err(refusal(&status)),
    };
    let verification_code = verification_code(host.handshake_hash(), &device_nonce, &host_nonce);
    host.send(&Frame::PairingReveal(PairingReveal { device_nonce })).await?;
    Ok((host, verification_code))
}

/// 主機的下一個配對狀態。送不出去時仍收完主機已經送來的,核准可能就在裡面。
async fn next_status(host: &mut SecureWire) -> Result<PairingStatus, Error> {
    let mut heard_at = Instant::now();
    let mut ping = interval_at(heard_at + PING_INTERVAL, PING_INTERVAL);
    loop {
        let frame = tokio::select! {
            frame = host.receive() => frame?,
            _ = ping.tick() => {
                host.try_send(&Frame::Ping).await;
                continue;
            }
            () = sleep_until(heard_at + HOST_SILENCE) => return Err(Error::ConnectionFailed),
        };
        heard_at = Instant::now();
        match frame {
            Some(Frame::PairingStatus(status)) => return Ok(status),
            Some(Frame::Ping) => {
                host.try_send(&Frame::Pong).await;
            }
            Some(Frame::Pong) => {}
            _ => return Err(Error::ConnectionFailed),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use ml_kem::ml_kem_768::EncapsulationKey;
    use purrdr_relay_wire::frame::{FrameDecoder, encode};
    use purrdr_relay_wire::negotiation::{SUITE_MLKEM768_NKPSK0, prologue, protocol_name};
    use purrdr_relay_wire::pairing_wire::{host_fingerprint, pair_link};
    use snow::{Builder, TransportState};
    use tokio::time::sleep;

    use super::*;
    use crate::Client;
    use crate::connector::{BoxFuture, DialError, Incoming, Wire};

    const APP_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const NEW_APP_KEY: &str = "b0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const ROOM: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
    const TOKEN: &str = "device-token-value";
    const HOST_NONCE: [u8; 32] = [0x21; 32];
    pub(crate) const UP: &str = r#"{"type":"peer","state":"up"}"#;

    /// 中繼與主機這一側:測試自己決定送什麼、何時送。
    pub(crate) struct Far {
        pub(crate) to_client: mpsc::Sender<Incoming>,
        pub(crate) from_client: mpsc::Receiver<Vec<u8>>,
    }

    struct Scripted(std::sync::Mutex<Option<Result<Wire, DialError>>>);

    impl Connector for Scripted {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            let next = self.0.lock().unwrap().take();
            Box::pin(async move {
                match next {
                    Some(result) => result,
                    None => std::future::pending().await,
                }
            })
        }
    }

    pub(crate) fn client(result: Option<Result<Wire, DialError>>) -> Client {
        Client::with_connector(Arc::new(Scripted(std::sync::Mutex::new(result))))
    }

    pub(crate) fn wire() -> (Wire, Far) {
        let (to_client, incoming) = mpsc::channel(64);
        let (outgoing, from_client) = mpsc::channel(64);
        (Wire { incoming, outgoing }, Far { to_client, from_client })
    }

    pub(crate) struct HostKeys {
        private: Vec<u8>,
        pub(crate) public: [u8; 32],
    }

    pub(crate) fn host_keys() -> HostKeys {
        let params = protocol_name(SUITE_MLKEM768_NKPSK0).unwrap().parse().unwrap();
        let pair = Builder::new(params).generate_keypair().unwrap();
        HostKeys {
            private: pair.private,
            public: pair.public.try_into().unwrap(),
        }
    }

    fn link(fingerprint: &str) -> String {
        pair_link("purrdr", "", "K7QM-2XPA", Some((ROOM, fingerprint, "https://relay.example", APP_KEY)))
    }

    pub(crate) struct HostChannel {
        pub(crate) far: Far,
        handshake_hash: [u8; 32],
        commitment: Option<Commitment>,
        transport: TransportState,
        decoder: FrameDecoder,
    }

    impl Far {
        pub(crate) async fn text(&self, text: &str) {
            self.to_client.send(Incoming::Text(text.to_owned())).await.unwrap();
        }

        pub(crate) async fn accept(mut self, keys: &HostKeys) -> HostChannel {
            self.text(UP).await;
            let hello: serde_json::Value = serde_json::from_slice(&self.from_client.recv().await.unwrap()).unwrap();
            let offered: Vec<String> = serde_json::from_value(hello["suites"].clone()).unwrap();
            let kem_public = STANDARD.decode(hello["kem_public_key"].as_str().unwrap()).unwrap();
            let key = EncapsulationKey::new(&kem_public.as_slice().try_into().unwrap()).unwrap();
            let (ciphertext, shared) = key.encapsulate_deterministic(&[7; 32].into());
            let public: String = keys.public.iter().map(|byte| format!("{byte:02x}")).collect();
            let reply = serde_json::json!({
                "v": 1, "suite": SUITE_MLKEM768_NKPSK0, "kem_ciphertext": STANDARD.encode(ciphertext), "host_public_key": public
            });
            self.to_client.send(Incoming::Binary(reply.to_string().into_bytes())).await.unwrap();
            let psk: [u8; 32] = shared.as_slice().try_into().unwrap();
            let bound = prologue(1, &offered, SUITE_MLKEM768_NKPSK0, &kem_public, &ciphertext);
            let mut handshake = Builder::new(protocol_name(SUITE_MLKEM768_NKPSK0).unwrap().parse().unwrap())
                .local_private_key(&keys.private)
                .unwrap()
                .psk(0, &psk)
                .unwrap()
                .prologue(&bound)
                .unwrap()
                .build_responder()
                .unwrap();
            let mut buffer = [0; 256];
            handshake.read_message(&self.from_client.recv().await.unwrap(), &mut buffer).unwrap();
            let length = handshake.write_message(&[], &mut buffer).unwrap();
            self.to_client.send(Incoming::Binary(buffer[..length].to_vec())).await.unwrap();
            HostChannel {
                far: self,
                handshake_hash: handshake.get_handshake_hash().try_into().unwrap(),
                commitment: None,
                transport: handshake.into_transport_mode().unwrap(),
                decoder: FrameDecoder::default(),
            }
        }
    }

    impl HostChannel {
        pub(crate) async fn send(&mut self, frame: Frame) {
            for plaintext in encode(&frame) {
                let mut ciphertext = vec![0; plaintext.len() + 16];
                self.transport.write_message(&plaintext, &mut ciphertext).unwrap();
                self.far.to_client.send(Incoming::Binary(ciphertext)).await.unwrap();
            }
        }

        pub(crate) async fn receive(&mut self) -> Frame {
            loop {
                let ciphertext = self.far.from_client.recv().await.unwrap();
                if let Some(frame) = self.decrypt_piece(&ciphertext) {
                    return frame;
                }
            }
        }

        fn decrypt(&mut self, ciphertext: &[u8]) -> Frame {
            self.decrypt_piece(ciphertext).unwrap()
        }

        /// 大的訊息分成好幾段,收齊之前是空的。
        fn decrypt_piece(&mut self, ciphertext: &[u8]) -> Option<Frame> {
            let mut plaintext = vec![0; ciphertext.len()];
            let length = self.transport.read_message(ciphertext, &mut plaintext).unwrap();
            self.decoder.decode(&plaintext[..length]).unwrap()
        }

        /// 取消的一方先問主機還在不在,再道別。
        async fn farewell(&mut self) {
            assert!(self.receive().await == Frame::Ping);
            assert!(matches!(self.receive().await, Frame::Close { code: 1000, .. }));
        }

        async fn send_host_nonce(&mut self) {
            self.send(Frame::PairingStatus(PairingStatus::AwaitingReveal {
                host_nonce: Nonce::from_bytes(HOST_NONCE),
                expires_at: "2026-12-07T10:10:00Z".to_owned(),
                approval_id: None,
            }))
            .await;
        }

        /// 交換亂數,回主機這一側算出的驗證碼。
        async fn pending(&mut self) -> String {
            self.send_host_nonce().await;
            let Frame::PairingReveal(PairingReveal { device_nonce }) = self.receive().await else {
                panic!("應該揭露");
            };
            assert!(self.commitment.as_ref().unwrap().matches(&self.handshake_hash, &device_nonce));
            verification_code(&self.handshake_hash, &device_nonce, &Nonce::from_bytes(HOST_NONCE))
        }
    }

    /// 握手完成、主機已收到配對請求的配對。
    async fn requested() -> (Pairing, HostChannel) {
        let keys = host_keys();
        let (near, far) = wire();
        let pairing = client(Some(Ok(near))).pair(&link(&host_fingerprint(&keys.public)), "Laptop").unwrap();
        (pairing, accept_request(far, &keys).await)
    }

    async fn accept_request(far: Far, keys: &HostKeys) -> HostChannel {
        let mut host = far.accept(keys).await;
        let Frame::PairingRequest(request) = host.receive().await else {
            panic!("第一則是配對請求");
        };
        assert_eq!((request.pairing_code.as_str(), request.device_name.as_str()), ("K7QM-2XPA", "Laptop"));
        host.commitment = request.commitment;
        host
    }

    /// 結束的錯誤;之後不再有階段。
    async fn failure(pairing: &mut Pairing) -> Error {
        loop {
            match pairing.next().await.expect("先有結果才結束") {
                Ok(Stage::Approved(_)) => panic!("不該核准"),
                Ok(_) => {}
                Err(error) => {
                    assert!(pairing.next().await.is_none());
                    return error;
                }
            }
        }
    }

    fn approved(device_token: &str, app_key: Option<&str>) -> Frame {
        Frame::PairingStatus(PairingStatus::ApprovedWithToken {
            device_token: device_token.to_owned(),
            app_key: app_key.map(str::to_owned),
        })
    }

    #[tokio::test]
    async fn stages_are_reported_in_order_and_pings_are_answered_while_waiting() {
        let (mut pairing, mut host) = requested().await;
        assert!(matches!(pairing.next().await, Some(Ok(Stage::Connecting))));
        let code = host.pending().await;
        assert!(matches!(pairing.next().await, Some(Ok(Stage::WaitingForApproval { verification_code })) if verification_code == code));
        host.send(Frame::Ping).await;
        assert!(host.receive().await == Frame::Pong);
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        let Some(Ok(Stage::Approved(credentials))) = pairing.next().await else {
            panic!("應該核准");
        };
        assert_eq!(credentials.device_token(), TOKEN);
        assert_eq!(credentials.dial().app_key, NEW_APP_KEY, "之後用長期金鑰,不是連結裡的配對用金鑰");
        assert_eq!(credentials.dial().room, ROOM);
        assert!(pairing.next().await.is_none());
        assert!(host.far.from_client.recv().await.is_none(), "結束後關閉連線");
    }

    #[tokio::test]
    async fn a_host_that_is_not_the_one_in_the_link_gets_only_the_plaintext_hello() {
        let keys = host_keys();
        let (near, mut far) = wire();
        let mut pairing = client(Some(Ok(near))).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
        far.text(UP).await;
        let hello: serde_json::Value = serde_json::from_slice(&far.from_client.recv().await.unwrap()).unwrap();
        assert_eq!(hello["v"], 1);
        let public: String = keys.public.iter().map(|byte| format!("{byte:02x}")).collect();
        let reply = serde_json::json!({
            "v": 1, "suite": SUITE_MLKEM768_NKPSK0, "kem_ciphertext": STANDARD.encode([0; 1088]), "host_public_key": public
        });
        far.to_client.send(Incoming::Binary(reply.to_string().into_bytes())).await.unwrap();
        assert_eq!(failure(&mut pairing).await, Error::HostMismatch);
        assert!(far.from_client.recv().await.is_none(), "協商之後什麼都沒送");
    }

    #[tokio::test]
    async fn statuses_from_the_host_become_their_own_errors() {
        let failed = |reason| Frame::PairingStatus(PairingStatus::Failed { reason, retry_after_ms: None });
        let cases = [
            (Frame::PairingStatus(PairingStatus::Denied), Error::Denied),
            (Frame::PairingStatus(PairingStatus::Expired), Error::LinkExpired),
            (failed(FailureReason::InvalidPairingCode), Error::LinkExpired),
            (failed(FailureReason::RateLimited), Error::HostBusy),
            (failed(FailureReason::PairingUnavailable), Error::HostBusy),
            (failed(FailureReason::NoApprovedDevice), Error::NoApprover),
            (failed(FailureReason::NoApproverAvailable), Error::NoApprover),
            (failed(FailureReason::UnsupportedVersion), Error::VersionUnsupported),
            (failed(FailureReason::InvalidMessage), Error::ConnectionFailed),
            (Frame::PairingStatus(PairingStatus::Approved), Error::HostTooOld),
            (approved(TOKEN, None), Error::HostTooOld),
            (approved(TOKEN, Some("not-a-key")), Error::ConnectionFailed),
            (approved("two\nlines", Some(NEW_APP_KEY)), Error::ConnectionFailed),
            (Frame::Text("{}".to_owned()), Error::ConnectionFailed),
            (
                Frame::Close {
                    code: 1000,
                    reason: String::new(),
                },
                Error::ConnectionFailed,
            ),
        ];
        for (index, (frame, expected)) in cases.into_iter().enumerate() {
            for exchanged in [false, true] {
                let (mut pairing, mut host) = requested().await;
                if exchanged {
                    host.pending().await;
                }
                host.send(frame.clone()).await;
                let approved = matches!(frame, Frame::PairingStatus(PairingStatus::Approved | PairingStatus::ApprovedWithToken { .. }));
                let expected = if approved && !exchanged { Error::HostUpdateRequired } else { expected };
                assert_eq!(failure(&mut pairing).await, expected, "第 {index} 個,交換亂數之後:{exchanged}");
            }
        }
    }

    #[tokio::test]
    async fn a_host_that_sends_a_code_instead_of_a_nonce_ends_with_an_update_error_and_nothing_is_revealed() {
        let (mut pairing, mut host) = requested().await;
        host.send(Frame::PairingStatus(PairingStatus::Pending {
            verification_code: "042815".to_owned(),
            expires_at: "2026-12-07T10:10:00Z".to_owned(),
            approval_id: None,
        }))
        .await;
        assert!(matches!(pairing.next().await, Some(Ok(Stage::Connecting))));
        assert!(matches!(pairing.next().await, Some(Err(Error::HostUpdateRequired))));
        assert!(pairing.next().await.is_none());
        assert!(host.far.from_client.recv().await.is_none());
    }

    /// 每次撥號都接到一台交換完亂數就斷線的主機。
    struct CountingDials {
        keys: Arc<HostKeys>,
        count: std::sync::atomic::AtomicUsize,
    }

    impl Connector for CountingDials {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (near, far) = wire();
            let keys = self.keys.clone();
            tokio::spawn(async move {
                let mut host = far.accept(&keys).await;
                host.receive().await;
                host.send_host_nonce().await;
                host.receive().await;
            });
            Box::pin(async move { Ok(near) })
        }
    }

    #[tokio::test]
    async fn a_pairing_that_fails_after_the_commitment_never_dials_again_by_itself() {
        let dials = Arc::new(CountingDials {
            keys: Arc::new(host_keys()),
            count: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut pairing = Client::with_connector(dials.clone())
            .pair(&link(&host_fingerprint(&dials.keys.public)), "Laptop")
            .unwrap();
        while let Some(stage) = pairing.next().await {
            assert!(!matches!(stage, Ok(Stage::Approved(_))));
        }
        assert_eq!(dials.count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_host_cannot_draw_the_code_again_or_approve_before_the_exchange() {
        let (mut pairing, mut host) = requested().await;
        host.pending().await;
        host.send_host_nonce().await;
        assert_eq!(failure(&mut pairing).await, Error::ConnectionFailed);

        let (mut pairing, mut host) = requested().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        assert_eq!(failure(&mut pairing).await, Error::HostUpdateRequired);
    }

    #[tokio::test]
    async fn refusals_of_the_relay_have_their_own_reasons() {
        let cases = [
            (DialError::Rejected(401), Error::LinkRefused),
            (DialError::Rejected(409), Error::DeviceLimit),
            (DialError::Rejected(429), Error::RelayBusy),
            (DialError::Rejected(502), Error::RelayBusy),
            (DialError::Network, Error::RelayUnreachable),
        ];
        for (refusal, expected) in cases {
            let mut pairing = client(Some(Err(refusal))).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
            assert_eq!(failure(&mut pairing).await, expected);
        }
    }

    #[tokio::test]
    async fn a_host_that_is_offline_or_drops_off_ends_the_pairing() {
        for notice in [r#"{"type":"peer","state":"down"}"#, r#"{"type":"dropped","reason":"host_offline"}"#] {
            let (near, far) = wire();
            let mut pairing = client(Some(Ok(near))).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
            far.text(notice).await;
            assert_eq!(failure(&mut pairing).await, Error::HostOffline);
        }
        let down = r#"{"type":"peer","state":"down"}"#;
        for (notice, expected) in [(UP, Error::ConnectionFailed), (down, Error::HostOffline)] {
            let (mut pairing, mut host) = requested().await;
            host.pending().await;
            host.far.text(notice).await;
            assert_eq!(failure(&mut pairing).await, expected, "加密通道已失效");
        }
        let (mut pairing, host) = requested().await;
        host.far.to_client.send(Incoming::Closed(Some(4001))).await.unwrap();
        assert_eq!(failure(&mut pairing).await, Error::LinkRefused, "配對用的金鑰被收回");
    }

    #[tokio::test]
    async fn a_host_that_turns_the_connection_away_says_why() {
        let cases = [
            ("relay_unsupported_version", Error::VersionUnsupported),
            ("relay_unsupported_suite", Error::VersionUnsupported),
            ("relay_device_limit", Error::DeviceLimit),
            ("relay_overloaded", Error::HostBusy),
            ("relay_handshake_failed", Error::ConnectionFailed),
        ];
        for (code, expected) in cases {
            let (near, far) = wire();
            let mut pairing = client(Some(Ok(near))).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
            far.text(UP).await;
            let refusal = serde_json::json!({"v": 1, "error": {"code": code, "message": "x"}});
            far.to_client.send(Incoming::Binary(refusal.to_string().into_bytes())).await.unwrap();
            assert_eq!(failure(&mut pairing).await, expected, "{code}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_relay_or_host_that_never_answers_ends_after_the_start_timeout() {
        let started = Instant::now();
        let mut stuck_dial = client(None).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
        assert_eq!(failure(&mut stuck_dial).await, Error::RelayUnreachable);
        assert_eq!(started.elapsed().as_secs(), 10);

        let started = Instant::now();
        let (near, far) = wire();
        let mut silent_host = client(Some(Ok(near))).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
        far.text(UP).await;
        assert_eq!(failure(&mut silent_host).await, Error::ConnectionFailed);
        assert_eq!(started.elapsed().as_secs(), 30);
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_approval_outlasts_the_hosts_deadline_but_not_forever() {
        let (mut pairing, mut host) = requested().await;
        host.pending().await;
        let started = Instant::now();
        let host = tokio::spawn(answer_pings(host));
        assert_eq!(failure(&mut pairing).await, Error::ConnectionFailed);
        assert_eq!(started.elapsed().as_secs(), 660);
        assert!(host.await.unwrap(), "只有 ping 才算");
    }

    /// 主機還在但沒有結果,直到對方離開;回傳是否收過 ping。
    async fn answer_pings(mut host: HostChannel) -> bool {
        let mut pinged = false;
        while let Some(ciphertext) = host.far.from_client.recv().await {
            assert!(host.decrypt(&ciphertext) == Frame::Ping, "等核准時只能送 ping");
            pinged = true;
            if host.far.to_client.is_closed() {
                break;
            }
            host.send(Frame::Pong).await;
        }
        pinged
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_goes_silent_while_waiting_for_approval_ends_the_pairing() {
        let (mut pairing, mut host) = requested().await;
        host.pending().await;
        sleep(Duration::from_secs(40)).await;
        host.send(Frame::Pong).await;
        let heard = Instant::now();
        assert_eq!(failure(&mut pairing).await, Error::ConnectionFailed);
        assert_eq!(heard.elapsed().as_secs(), 45);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_goes_silent_before_the_exchange_is_asked_whether_it_is_there_and_then_given_up_on() {
        let (mut pairing, mut host) = requested().await;
        let started = Instant::now();
        assert!(host.receive().await == Frame::Ping);
        assert_eq!(started.elapsed().as_secs(), 15);
        assert_eq!(failure(&mut pairing).await, Error::ConnectionFailed);
        assert_eq!(started.elapsed().as_secs(), 30);
    }

    #[tokio::test]
    async fn cancelling_before_the_exchange_leaves_without_revealing() {
        let (pairing, mut host) = requested().await;
        assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn));
        assert!(host.far.from_client.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_pairing_tells_the_host_and_closes_the_connection() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        drop(pairing);
        host.farewell().await;
        assert!(host.far.from_client.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_tells_the_host_and_hands_back_an_approval_that_was_already_on_its_way() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        let cancelling = tokio::spawn(pairing.cancel());
        host.farewell().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        assert_eq!(token_of(cancelling.await.unwrap()), TOKEN);

        let (pairing, mut host) = requested().await;
        host.pending().await;
        let started = Instant::now();
        let cancelling = tokio::spawn(pairing.cancel());
        host.farewell().await;
        host.send(Frame::Pong).await;
        assert!(matches!(cancelling.await.unwrap(), Cancelled::Withdrawn));
        assert!(started.elapsed().as_secs() <= 5);
    }

    fn token_of(cancelled: Cancelled) -> String {
        match cancelled {
            Cancelled::Approved(credentials) => credentials.device_token().to_owned(),
            other => panic!("已經核准:{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancellation_the_host_never_answers_says_the_device_may_remain() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        let started = Instant::now();
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "主機沒有回應");
        assert!(started.elapsed().as_secs() <= 5);
        drop(host);

        let (pairing, mut host) = requested().await;
        host.pending().await;
        deafen(&mut host);
        let started = Instant::now();
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "道別送不出去");
        assert!(started.elapsed().as_secs() <= 5);
        drop(host);

        let (pairing, mut host) = requested().await;
        host.pending().await;
        drop(host);
        sleep(Duration::from_secs(1)).await;
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "取消之前就斷線了");

        let (mut pairing, mut host) = requested().await;
        host.pending().await;
        drop(host);
        assert_eq!(failure(&mut pairing).await, Error::ConnectionFailed);
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "呼叫端已經看到失敗");

        let (pairing, mut host) = requested().await;
        host.pending().await;
        host.far.to_client.send(Incoming::Closed(Some(4001))).await.unwrap();
        drop(host);
        sleep(Duration::from_secs(1)).await;
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "中繼不說金鑰為什麼被收回");
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_to_an_earlier_ping_does_not_say_the_host_heard_the_cancellation() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        assert!(host.receive().await == Frame::Ping);
        let cancelling = tokio::spawn(pairing.cancel());
        host.farewell().await;
        host.send(Frame::Pong).await;
        assert!(matches!(cancelling.await.unwrap(), Cancelled::MayRemain));
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_already_handed_over_may_remain_on_the_host() {
        let (mut pairing, mut host) = requested().await;
        host.pending().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        while !matches!(pairing.next().await, Some(Ok(Stage::Approved(_)))) {}
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pairing_the_host_settled_leaves_nothing_behind_when_cancelled() {
        for settled in [PairingStatus::Denied, PairingStatus::Expired] {
            let (pairing, mut host) = requested().await;
            host.pending().await;
            host.send(Frame::PairingStatus(settled)).await;
            drop(host);
            sleep(Duration::from_secs(1)).await;
            assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn));
        }
        let (pairing, host) = requested().await;
        drop(host);
        sleep(Duration::from_secs(1)).await;
        assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn), "還不能核准就斷線了");

        let (pairing, mut host) = requested().await;
        host.pending().await;
        let cancelling = tokio::spawn(pairing.cancel());
        host.farewell().await;
        host.send(goodbye()).await;
        drop(host);
        assert!(matches!(cancelling.await.unwrap(), Cancelled::Withdrawn), "主機也道別了");
    }

    /// 送往主機的方向斷了;主機送來的還收得到。
    fn deafen(host: &mut HostChannel) {
        host.far.from_client = mpsc::channel(1).1;
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_is_handed_back_even_when_the_host_can_no_longer_be_told() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        deafen(&mut host);
        let cancelling = tokio::spawn(pairing.cancel());
        sleep(Duration::from_secs(1)).await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        assert_eq!(token_of(cancelling.await.unwrap()), TOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_that_arrived_before_the_connection_closed_is_handed_back() {
        for _ in 0..50 {
            let (pairing, mut host) = requested().await;
            host.pending().await;
            deafen(&mut host);
            host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
            host.far.to_client.send(Incoming::Closed(Some(1000))).await.unwrap();
            drop(host);
            assert_eq!(token_of(pairing.cancel().await), TOKEN);
        }
    }

    /// 第一次撥號接到配對的主機,之後的撥號記下用的金鑰並拒絕。
    struct Redialed {
        first: std::sync::Mutex<Option<Wire>>,
        keys: mpsc::UnboundedSender<String>,
    }

    impl Connector for Redialed {
        fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            let first = self.first.lock().unwrap().take();
            if first.is_none() {
                self.keys.send(dial.app_key).unwrap();
            }
            Box::pin(async move { first.ok_or(DialError::Rejected(401)) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn letting_go_of_the_pairing_revokes_an_approval_that_had_arrived() {
        let keys = host_keys();
        let (near, far) = wire();
        let (dialed, mut dials) = mpsc::unbounded_channel();
        let redialed = Redialed {
            first: std::sync::Mutex::new(Some(near)),
            keys: dialed,
        };
        let client = Client::with_connector(Arc::new(redialed));
        let pairing = client.pair(&link(&host_fingerprint(&keys.public)), "Laptop").unwrap();
        let mut host = accept_request(far, &keys).await;
        host.pending().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        drop(host);
        drop(pairing);
        drop(client);
        assert_eq!(dials.recv().await.as_deref(), Some(NEW_APP_KEY), "以核准的憑證連回去移除自己");
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_before_the_host_answers_ends_at_once() {
        let started = Instant::now();
        let pairing = client(None).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
        assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn));
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_damaged_link_is_refused_without_dialing() {
        let refused = client(None).pair("purrdr://pair?address=&code=K7QM-2XPA", "Laptop");
        assert_eq!(refused.err(), Some(Error::InvalidLink));
    }

    #[tokio::test]
    async fn debug_output_and_error_messages_carry_no_secrets() {
        let (mut pairing, mut host) = requested().await;
        let code = host.pending().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        let mut seen = format!("{pairing:?}");
        while let Some(stage) = pairing.next().await {
            seen += &format!("{stage:?} {stage:#?}");
            if let Ok(Stage::Approved(credentials)) = stage {
                seen += &format!("{credentials:?} {credentials:#?} {:?}", credentials.dial());
            }
        }
        let (pairing, mut host) = requested().await;
        host.pending().await;
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        let cancelled = pairing.cancel().await;
        seen += &format!("{cancelled:?} {cancelled:#?}");
        assert!(matches!(cancelled, Cancelled::Approved(_)));
        assert!(seen.contains("Approved"));
        for secret in [TOKEN, NEW_APP_KEY, APP_KEY, ROOM, "K7QM", &code, "relay.example"] {
            assert!(!seen.contains(secret), "{secret} 出現在:{seen}");
        }
    }
}
