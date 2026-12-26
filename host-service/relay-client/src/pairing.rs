//! 純中繼配對的流程:連中繼 → 握手 → 送配對請求 → 讀配對狀態直到結束。
//! 這條連線不接回:在結果之前斷線就要用新的連結重來。

use std::sync::Arc;
use std::time::Duration;

use purrdr_relay_wire::frame::Frame;
use purrdr_relay_wire::pairing_code::{Commitment, Nonce, verification_code};
use purrdr_relay_wire::pairing_wire::{FailureReason, PairingRequest, PairingReveal, PairingStatus, RelayInvitation, is_relay_url};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, interval_at, sleep_until, timeout};

use crate::connector::{Connector, Dial};
use crate::error::Error;
use crate::handshake::key_from_hex;
use crate::resume::{HOST_SILENCE, goodbye};
use crate::secure_wire::SecureWire;

/// 從開始連線到主機第一次回報狀態的上限。
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// 等核准的上限。主機的核准期限是 10 分鐘,過期由主機回報。
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// 取消之後,等主機可能已經送出的核准多久。
const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
/// 等結果時問主機還在不在的間隔。
const PING_INTERVAL: Duration = Duration::from_secs(15);
const STAGES: usize = 8;

/// 配對進行到哪裡。`Debug` 不印驗證碼與憑證。
#[non_exhaustive]
pub enum Stage {
    Connecting,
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
            Stage::WaitingForApproval { .. } => "WaitingForApproval { .. }",
            Stage::Approved(_) => "Approved(..)",
        })
    }
}

/// 核准之後連線要用的東西:主機在哪裡、是哪一台、長期 app 金鑰與裝置權杖。`Debug` 不印內容。
#[derive(Clone)]
pub struct Credentials {
    pub(crate) relay_url: String,
    pub(crate) room: String,
    pub(crate) host_fingerprint: String,
    pub(crate) app_key: String,
    pub(crate) device_token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Credentials").finish_non_exhaustive()
    }
}

impl Credentials {
    pub(crate) fn target(&self) -> Dial {
        Dial {
            relay_url: self.relay_url.clone(),
            room: self.room.clone(),
            app_key: self.app_key.clone(),
        }
    }
}

/// 憑證存起來的樣子;`version` 不認得就當成沒有。
#[derive(Serialize, Deserialize)]
struct StoredCredentials {
    version: u32,
    relay_url: String,
    room: String,
    host_fingerprint: String,
    app_key: String,
    device_token: String,
}

const STORED_VERSION: u32 = 1;

impl Credentials {
    /// 存進系統安全儲存區用的內容;含金鑰與權杖,不可存成明文檔案或寫進記錄。
    pub fn to_secret_string(&self) -> String {
        serde_json::json!(StoredCredentials {
            version: STORED_VERSION,
            relay_url: self.relay_url.clone(),
            room: self.room.clone(),
            host_fingerprint: self.host_fingerprint.clone(),
            app_key: self.app_key.clone(),
            device_token: self.device_token.clone(),
        })
        .to_string()
    }

    /// 兩份憑證是不是連到同一台主機,例如同一台主機又配對了一次。
    pub fn is_same_host(&self, other: &Credentials) -> bool {
        self.host_fingerprint == other.host_fingerprint
    }

    /// 讀回 [`Self::to_secret_string`] 的內容;格式不對就是沒有,要重新配對。
    pub fn from_secret_string(text: &str) -> Option<Self> {
        let stored: StoredCredentials = serde_json::from_str(text).ok()?;
        let readable = stored.version == STORED_VERSION
            && is_relay_url(&stored.relay_url)
            && [&stored.room, &stored.host_fingerprint, &stored.app_key]
                .iter()
                .all(|key| key_from_hex(key).is_some())
            && is_token(&stored.device_token);
        readable.then_some(Credentials {
            relay_url: stored.relay_url,
            room: stored.room,
            host_fingerprint: stored.host_fingerprint,
            app_key: stored.app_key,
            device_token: stored.device_token,
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Credentials {
    pub fn dial(&self) -> Dial {
        self.target()
    }

    pub fn host_fingerprint(&self) -> &str {
        &self.host_fingerprint
    }

    pub fn device_token(&self) -> &str {
        &self.device_token
    }
}

/// 進行中的配對。放掉它就取消:關閉連線,主機作廢這筆待核准。
pub struct Pairing {
    stages: mpsc::Receiver<Result<Stage, Error>>,
    cancelling: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Pairing {
    pub(crate) fn start(connector: Arc<dyn Connector>, invitation: RelayInvitation, device_name: String) -> Self {
        let (sender, stages) = mpsc::channel(STAGES);
        let (cancelling, cancelled) = oneshot::channel();
        let task = tokio::spawn(async move {
            if sender.send(Ok(Stage::Connecting)).await.is_err() {
                return;
            }
            let result = run(connector, invitation, device_name, &sender, cancelled).await;
            let result = result.map_err(|error| match error {
                Error::AccessRefused | Error::DeviceRevoked => Error::LinkRefused,
                error => error,
            });
            let _ = sender.send(result.map(Stage::Approved)).await;
        });
        Pairing {
            stages,
            cancelling: Some(cancelling),
            task,
        }
    }

    /// 下一個階段;`Approved` 或錯誤之後回 `None`。
    pub async fn next(&mut self) -> Option<Result<Stage, Error>> {
        self.stages.recv().await
    }

    /// 取消配對並告訴主機。取消與核准同時發生時主機可能已經核准:這時回傳憑證,呼叫端要撤銷它。
    pub async fn cancel(mut self) -> Option<Credentials> {
        let _ = self.cancelling.take()?.send(());
        while let Some(stage) = self.stages.recv().await {
            if let Ok(Stage::Approved(credentials)) = stage {
                return Some(credentials);
            }
        }
        None
    }
}

async fn run(
    connector: Arc<dyn Connector>,
    invitation: RelayInvitation,
    device_name: String,
    stages: &mpsc::Sender<Result<Stage, Error>>,
    mut cancelled: oneshot::Receiver<()>,
) -> Result<Credentials, Error> {
    let (mut host, verification_code) = tokio::select! {
        begun = timeout(START_TIMEOUT, begin(connector, &invitation, device_name)) => begun.map_err(|_| Error::ConnectionFailed)??,
        Ok(()) = &mut cancelled => return Err(Error::ConnectionFailed),
    };
    let stage = Stage::WaitingForApproval { verification_code };
    stages.send(Ok(stage)).await.map_err(|_| Error::ConnectionFailed)?;
    let decided = tokio::select! {
        decided = timeout(APPROVAL_TIMEOUT, decision(&mut host)) => decided,
        Ok(()) = &mut cancelled => {
            host.send(&goodbye()).await?;
            let decided = timeout(CANCEL_TIMEOUT, decision(&mut host)).await;
            host.leave().await;
            decided
        }
    };
    let (device_token, app_key) = decided.map_err(|_| Error::ConnectionFailed)??;
    Ok(Credentials {
        relay_url: invitation.relay_url,
        room: invitation.relay_key_hash,
        host_fingerprint: invitation.host_fingerprint,
        app_key,
        device_token,
    })
}

/// 交換亂數之後的結果;核准時回裝置權杖與長期 app 金鑰。
async fn decision(host: &mut SecureWire) -> Result<(String, String), Error> {
    match next_status(host).await? {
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

fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// 連線、握手、送配對請求並交換亂數;回自己算出的驗證碼(ADR-0043),主機給的碼一律不用。
async fn begin(connector: Arc<dyn Connector>, invitation: &RelayInvitation, device_name: String) -> Result<(SecureWire, String), Error> {
    let target = Dial {
        relay_url: invitation.relay_url.clone(),
        room: invitation.relay_key_hash.clone(),
        app_key: invitation.pairing_app_key.clone(),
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

/// 主機的下一個配對狀態。
async fn next_status(host: &mut SecureWire) -> Result<PairingStatus, Error> {
    let mut heard_at = Instant::now();
    let mut ping = interval_at(heard_at + PING_INTERVAL, PING_INTERVAL);
    loop {
        let frame = tokio::select! {
            frame = host.receive() => frame?,
            _ = ping.tick() => {
                host.send(&Frame::Ping).await?;
                continue;
            }
            () = sleep_until(heard_at + HOST_SILENCE) => return Err(Error::ConnectionFailed),
        };
        heard_at = Instant::now();
        match frame {
            Some(Frame::PairingStatus(status)) => return Ok(status),
            Some(Frame::Ping) => host.send(&Frame::Pong).await?,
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
            let ciphertext = self.far.from_client.recv().await.unwrap();
            self.decrypt(&ciphertext)
        }

        fn decrypt(&mut self, ciphertext: &[u8]) -> Frame {
            let mut plaintext = vec![0; ciphertext.len()];
            let length = self.transport.read_message(ciphertext, &mut plaintext).unwrap();
            self.decoder.decode(&plaintext[..length]).unwrap().unwrap()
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
        let mut host = far.accept(&keys).await;
        let Frame::PairingRequest(request) = host.receive().await else {
            panic!("第一則是配對請求");
        };
        assert_eq!((request.pairing_code.as_str(), request.device_name.as_str()), ("K7QM-2XPA", "Laptop"));
        host.commitment = request.commitment;
        (pairing, host)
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
        assert!(pairing.cancel().await.is_none());
        assert!(host.far.from_client.recv().await.is_none());
    }

    #[tokio::test]
    async fn dropping_the_pairing_closes_the_connection() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        drop(pairing);
        assert!(host.far.from_client.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_tells_the_host_and_hands_back_an_approval_that_was_already_on_its_way() {
        let (pairing, mut host) = requested().await;
        host.pending().await;
        let cancelling = tokio::spawn(pairing.cancel());
        assert!(matches!(host.receive().await, Frame::Close { code: 1000, .. }));
        host.send(approved(TOKEN, Some(NEW_APP_KEY))).await;
        assert_eq!(cancelling.await.unwrap().expect("已經核准").device_token(), TOKEN);

        let (pairing, mut host) = requested().await;
        host.pending().await;
        let started = Instant::now();
        let cancelling = tokio::spawn(pairing.cancel());
        assert!(matches!(host.receive().await, Frame::Close { code: 1000, .. }));
        assert!(cancelling.await.unwrap().is_none());
        assert!(started.elapsed().as_secs() <= 5);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_before_the_host_answers_ends_at_once() {
        let started = Instant::now();
        let pairing = client(None).pair(&link(&"ab".repeat(32)), "Laptop").unwrap();
        assert!(pairing.cancel().await.is_none());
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
        assert!(seen.contains("Approved"));
        for secret in [TOKEN, NEW_APP_KEY, APP_KEY, ROOM, "K7QM", &code, "relay.example"] {
            assert!(!seen.contains(secret), "{secret} 出現在:{seen}");
        }
    }

    fn credentials() -> Credentials {
        Credentials {
            relay_url: "https://relay.example".to_owned(),
            room: ROOM.to_owned(),
            host_fingerprint: ROOM.to_owned(),
            app_key: APP_KEY.to_owned(),
            device_token: TOKEN.to_owned(),
        }
    }

    #[test]
    fn credentials_survive_being_stored() {
        let restored = Credentials::from_secret_string(&credentials().to_secret_string()).unwrap();
        assert_eq!(restored.relay_url, "https://relay.example");
        assert_eq!(restored.room, ROOM);
        assert_eq!(restored.host_fingerprint, ROOM);
        assert_eq!(restored.app_key, APP_KEY);
        assert_eq!(restored.device_token, TOKEN);
        assert_eq!(format!("{restored:?}"), "Credentials { .. }");
    }

    #[test]
    fn credentials_of_another_pairing_with_the_same_host_are_recognized() {
        let mut again = credentials();
        again.app_key = NEW_APP_KEY.to_owned();
        again.device_token = "another-token".to_owned();
        again.relay_url = "https://moved.example".to_owned();
        assert!(credentials().is_same_host(&again));

        let mut another = credentials();
        another.host_fingerprint = APP_KEY.to_owned();
        assert!(!credentials().is_same_host(&another));
    }

    #[test]
    fn unreadable_stored_credentials_are_refused() {
        let stored = credentials().to_secret_string();
        for (from, to) in [
            ("\"version\":1", "\"version\":2"),
            ("https://", "http://"),
            (ROOM, "630d"),
            (APP_KEY, "zz"),
            (TOKEN, ""),
            ("\"device_token\"", "\"token\""),
        ] {
            let broken = stored.replace(from, to);
            assert_ne!(broken, stored, "{from}");
            assert!(Credentials::from_secret_string(&broken).is_none(), "{from}");
        }
        assert!(Credentials::from_secret_string("").is_none());
    }
}
