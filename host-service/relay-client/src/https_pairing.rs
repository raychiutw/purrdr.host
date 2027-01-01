//! 直接以 HTTPS 配對(ADR-0043):確認連得到主機服務 → 送配對碼與承諾 → 揭露 → 等核准。
//! 送出配對碼之後失敗就結束,不自動重新配對;沒有配對成功的權杖一律請主機作廢。

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_protocol::{DeviceApprovalStatus, ErrorCode, ErrorMessage, PairApproval, PairResponse};
use purrdr_relay_wire::device_link::LinkAddress;
use purrdr_relay_wire::https_pairing::{AddressBinding, canonical_address};
use purrdr_relay_wire::pairing_code::Nonce;
use serde_json::json;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use crate::connector::{Connector, Place};
use crate::credentials::{Credentials, is_token};
use crate::error::Error;
use crate::https::{HttpsAnswer, HttpsFailure, HttpsRequest, is_host_down};
use crate::pairing::{APPROVAL_TIMEOUT, Caller, Stage};
use crate::resume::HOST_SILENCE;

const PAIR_PATH: &str = "/v1/pair";
const REVEAL_PATH: &str = "/v1/pair/reveal";
const STATUS_PATH: &str = "/v1/pair/status";
const REVOKE_PATH: &str = "/v1/revoke";

/// 一個請求從連線到收完回應的上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// 從收到主機的亂數起算:主機 30 秒沒收到揭露就作廢。
const REVEAL_TIMEOUT: Duration = Duration::from_secs(30);
const REVEAL_RETRY: Duration = Duration::from_secs(1);
/// 隔多久問一次主機核准了沒。
pub(crate) const STATUS_INTERVAL: Duration = Duration::from_secs(2);
/// 主機說太多請求卻沒說要等多久。
const BUSY_RETRY: Duration = Duration::from_secs(5);
const DISCARD_TIMEOUT: Duration = Duration::from_secs(4);
const DISCARD_RETRY: Duration = Duration::from_secs(1);

/// 使用者輸入的位址寫成 `https://主機[:埠]`;不是網域或 IP 回 `None`。
pub(crate) fn typed_address(text: &str) -> Option<String> {
    let text = text.trim();
    let address = if text.contains("://") { text.to_owned() } else { format!("https://{text}") };
    canonical_address(&address)?;
    Some(address)
}

/// 要直接連的主機。
pub(crate) enum Target {
    /// 連結上的位址,依序試。
    Link { addresses: Vec<LinkAddress>, has_relay: bool },
    /// 自己輸入的位址。
    Typed(String),
}

/// 直接配對怎麼結束。
pub(crate) enum Direct {
    Approved(Credentials),
    /// 位址都不通而呼叫端同意改用中繼。
    UseRelay,
    /// 取消了,主機上沒有留下這台裝置。
    Withdrawn,
}

/// 一次直接配對。
pub(crate) struct Attempt<'a> {
    pub(crate) connector: Arc<dyn Connector>,
    pub(crate) pairing_code: String,
    pub(crate) device_name: String,
    pub(crate) approval_interval: Duration,
    pub(crate) caller: &'a mut Caller,
    /// 主機發了、還沒核准的權杖。
    pub(crate) issued: Option<Issued>,
}

impl Attempt<'_> {
    /// 取消時等主機作廢才結束;主機沒有作廢就是失敗。
    pub(crate) async fn run(mut self, target: Target, cancelled: &mut oneshot::Receiver<()>) -> Result<Direct, Error> {
        let ended = tokio::select! {
            ended = self.pair_with(target) => Some(ended),
            Ok(()) = cancelled => None,
        };
        if let Some(ended) = ended {
            return Ok(ended?.map_or(Direct::UseRelay, Direct::Approved));
        }
        let is_withdrawn = match &mut self.issued {
            Some(issued) => issued.give_back().await,
            None => true,
        };
        if is_withdrawn { Ok(Direct::Withdrawn) } else { Err(Error::ConnectionFailed) }
    }

    async fn pair_with(&mut self, target: Target) -> Result<Option<Credentials>, Error> {
        match target {
            Target::Link { addresses, has_relay } => self.by_link(addresses, has_relay).await,
            Target::Typed(address) => self.at_address(address).await.map(Some),
        }
    }

    /// 確認連得到主機服務才使用配對碼。
    async fn by_link(&mut self, addresses: Vec<LinkAddress>, has_relay: bool) -> Result<Option<Credentials>, Error> {
        let mut reason = Error::HostUnreachable;
        for server in addresses {
            match self.reach(&server).await {
                Ok(()) => {
                    return self.pair(server).await.map(Some).map_err(|error| match error {
                        Error::PairingCodeRefused => Error::LinkExpired,
                        error => error,
                    });
                }
                Err(trouble) if reason == Error::HostUnreachable => reason = trouble.into(),
                Err(_) => {}
            }
        }
        if !has_relay {
            return Err(reason);
        }
        self.caller.ask(Stage::RelayOffered { reason }).await?;
        Ok(None)
    }

    /// 系統不信任憑證時,先確認那裡真的是主機服務,再請呼叫端核對指紋;同意之後只認那把公鑰。
    async fn at_address(&mut self, address: String) -> Result<Credentials, Error> {
        let mut server = LinkAddress {
            address,
            tls_fingerprint: None,
        };
        match self.reach(&server).await {
            Err(Trouble::Https(HttpsFailure::Untrusted(presented))) => {
                server.tls_fingerprint = Some(presented);
                self.reach(&server).await?;
                let fingerprint = URL_SAFE_NO_PAD.encode(presented);
                self.caller.ask(Stage::ConfirmFingerprint { fingerprint }).await?;
            }
            reached => reached?,
        }
        self.pair(server).await
    }

    /// 那個位址上是不是主機服務。不帶任何憑證或配對碼,也不會留在主機的稽核紀錄:配對的路徑只收 POST,主機服務回 405。
    async fn reach(&self, server: &LinkAddress) -> Result<(), Trouble> {
        let request = HttpsRequest {
            method: "GET",
            path: PAIR_PATH,
            device_token: None,
            body: None,
        };
        match ask(&*self.connector, server, request).await?.status {
            405 => Ok(()),
            status if is_host_down(status) => Err(Trouble::HostDown),
            _ => Err(Trouble::Https(HttpsFailure::Unreachable)),
        }
    }

    async fn pair(&mut self, server: LinkAddress) -> Result<Credentials, Error> {
        let Begun {
            issued,
            device_nonce,
            verification_code,
        } = self.begin(server.clone()).await?;
        let device_token = issued.device_token.clone();
        self.issued = Some(issued);
        let decided = self.decided(&server, &device_token, &device_nonce, verification_code).await;
        if let Some(issued) = &mut self.issued {
            issued.settled = decided.as_ref().err().is_none_or(Error::settles_pairing);
        }
        decided.map(|()| Credentials::direct(Place::Https(server), device_token))
    }

    async fn decided(&self, server: &LinkAddress, device_token: &str, device_nonce: &Nonce, verification_code: String) -> Result<(), Error> {
        let revealing = reveal(&*self.connector, server, device_token, device_nonce);
        timeout(REVEAL_TIMEOUT, revealing).await.map_err(|_| Error::ConnectionFailed)??;
        self.caller.tell(Stage::WaitingForApproval { verification_code }).await?;
        let waiting = approval(&*self.connector, server, device_token, self.approval_interval);
        timeout(APPROVAL_TIMEOUT, waiting).await.map_err(|_| Error::ConnectionFailed)?
    }

    /// 送出配對碼與承諾。在背景做完:中途放掉時,主機已經發的權杖才能作廢。
    async fn begin(&self, server: LinkAddress) -> Result<Begun, Error> {
        let (answer, answered) = oneshot::channel();
        let (connector, pairing_code, device_name) = (self.connector.clone(), self.pairing_code.clone(), self.device_name.clone());
        tokio::spawn(async move {
            let _ = answer.send(redeem(connector, server, &pairing_code, &device_name).await);
        });
        answered.await.unwrap_or(Err(Error::ConnectionFailed))
    }
}

struct Begun {
    issued: Issued,
    device_nonce: Nonce,
    verification_code: String,
}

async fn redeem(connector: Arc<dyn Connector>, server: LinkAddress, pairing_code: &str, device_name: &str) -> Result<Begun, Error> {
    let binding = AddressBinding::new(&server.address, server.tls_fingerprint.as_ref()).ok_or(Error::InvalidAddress)?;
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| Error::ConnectionFailed)?;
    let device_nonce = Nonce::from_bytes(nonce);
    let request = json!({
        "pairing_code": pairing_code,
        "device_name": device_name,
        "device_approval": true,
        "commitment": binding.commitment(&device_nonce),
    });
    let answer = match ask(&*connector, &server, post(PAIR_PATH, None, Some(request))).await {
        // 配對碼可能已經用掉了,不能說成連不到。
        Err(HttpsFailure::Unreachable) => return Err(Error::ConnectionFailed),
        answer => answer?,
    };
    if answer.status != 200 {
        return Err(refusal(&answer));
    }
    let paired: PairResponse = serde_json::from_str(&answer.body).map_err(|_| Error::HostUnreachable)?;
    if !is_token(&paired.device_token) {
        return Err(Error::ConnectionFailed);
    }
    let issued = Issued {
        connector,
        server,
        device_token: paired.device_token,
        settled: false,
        runtime: Handle::current(),
    };
    let host_nonce = paired.approval.filter(|approval| approval.status == DeviceApprovalStatus::Pending);
    let host_nonce = host_nonce
        .and_then(|approval| Nonce::from_hex(&approval.host_nonce?))
        .ok_or(Error::HostUpdateRequired)?;
    Ok(Begun {
        issued,
        verification_code: binding.verification_code(&device_nonce, &host_nonce),
        device_nonce,
    })
}

/// 揭露亂數,直到主機接受;連不上或主機忙就重送同一個。
async fn reveal(connector: &dyn Connector, server: &LinkAddress, device_token: &str, device_nonce: &Nonce) -> Result<(), Error> {
    loop {
        let revealed = post(REVEAL_PATH, Some(device_token), Some(json!({"device_nonce": device_nonce.to_hex()})));
        let wait = match ask(connector, server, revealed).await {
            Ok(answer) if answer.status == 200 => {
                return match decision(&answer)? {
                    Decision::Pending => Ok(()),
                    Decision::Approved => Err(Error::ConnectionFailed),
                };
            }
            Ok(answer) if answer.status == 429 => answer.retry_after.unwrap_or(BUSY_RETRY),
            Ok(answer) if answer.status >= 500 => REVEAL_RETRY,
            Ok(answer) if answer.status == 400 => return Err(Error::AddressNotPublished),
            Ok(answer) => return Err(refusal(&answer)),
            Err(HttpsFailure::Unreachable) => REVEAL_RETRY,
            Err(failure) => return Err(failure.into()),
        };
        sleep(wait).await;
    }
}

/// 等主機核准;主機一段時間沒有回答就當成不在了。
async fn approval(connector: &dyn Connector, server: &LinkAddress, device_token: &str, interval: Duration) -> Result<(), Error> {
    let mut heard_at = Instant::now();
    let mut wait = interval;
    loop {
        sleep(wait).await;
        wait = interval;
        let request = HttpsRequest {
            method: "GET",
            path: STATUS_PATH,
            device_token: Some(device_token.to_owned()),
            body: None,
        };
        let trouble = match ask(connector, server, request).await {
            Ok(answer) if answer.status == 200 => match decision(&answer)? {
                Decision::Approved => return Ok(()),
                Decision::Pending => None,
            },
            Ok(answer) if answer.status == 429 => {
                wait = answer.retry_after.unwrap_or(BUSY_RETRY);
                None
            }
            Ok(answer) if answer.status >= 500 => Some(refusal(&answer)),
            Ok(answer) => return Err(refusal(&answer)),
            Err(HttpsFailure::Unreachable) => Some(Error::HostUnreachable),
            Err(failure) => return Err(failure.into()),
        };
        match trouble {
            None => heard_at = Instant::now(),
            Some(trouble) if heard_at.elapsed() >= HOST_SILENCE => return Err(trouble),
            Some(_) => {}
        }
    }
}

enum Decision {
    Pending,
    Approved,
}

fn decision(answer: &HttpsAnswer) -> Result<Decision, Error> {
    let approval: PairApproval = serde_json::from_str(&answer.body).map_err(|_| Error::ConnectionFailed)?;
    match approval.status {
        DeviceApprovalStatus::Pending => Ok(Decision::Pending),
        DeviceApprovalStatus::Approved => Ok(Decision::Approved),
        DeviceApprovalStatus::Denied => Err(Error::Denied),
        DeviceApprovalStatus::Expired => Err(Error::LinkExpired),
        DeviceApprovalStatus::Unrecognized => Err(Error::ConnectionFailed),
    }
}

/// 主機服務(或它前面的反向代理)沒有答應的原因。
fn refusal(answer: &HttpsAnswer) -> Error {
    if answer.status == 429 {
        return Error::HostBusy;
    }
    if is_host_down(answer.status) {
        return Error::HostNotRunning;
    }
    match serde_json::from_str::<ErrorMessage>(&answer.body) {
        Ok(error) if matches!(error.code, ErrorCode::PairingCodeInvalid | ErrorCode::PairingCodeExpired) => Error::PairingCodeRefused,
        Ok(error) => Error::of_host(&error),
        Err(_) => Error::HostUnreachable,
    }
}

enum Trouble {
    Https(HttpsFailure),
    HostDown,
}

impl From<HttpsFailure> for Trouble {
    fn from(failure: HttpsFailure) -> Self {
        Trouble::Https(failure)
    }
}

impl From<Trouble> for Error {
    fn from(trouble: Trouble) -> Self {
        match trouble {
            Trouble::Https(failure) => failure.into(),
            Trouble::HostDown => Error::HostNotRunning,
        }
    }
}

fn post(path: &'static str, device_token: Option<&str>, body: Option<serde_json::Value>) -> HttpsRequest {
    HttpsRequest {
        method: "POST",
        path,
        device_token: device_token.map(str::to_owned),
        body: body.map(|body| body.to_string()),
    }
}

async fn ask(connector: &dyn Connector, server: &LinkAddress, request: HttpsRequest) -> Result<HttpsAnswer, HttpsFailure> {
    let asking = connector.https(server.clone(), request);
    timeout(REQUEST_TIMEOUT, asking).await.unwrap_or(Err(HttpsFailure::Unreachable))
}

/// 主機發了、但還不能用的權杖;沒有結果就放掉時請主機作廢。
pub(crate) struct Issued {
    connector: Arc<dyn Connector>,
    server: LinkAddress,
    device_token: String,
    /// 已經有結果(核准、拒絕或過期),不必作廢。
    settled: bool,
    runtime: Handle,
}

impl Issued {
    /// 主機作廢了沒有。
    async fn give_back(&mut self) -> bool {
        let discarded = discard(self.connector.clone(), self.server.clone(), self.device_token.clone()).await;
        self.settled = true;
        discarded
    }
}

impl Drop for Issued {
    fn drop(&mut self) {
        if !self.settled {
            self.runtime
                .spawn(discard(self.connector.clone(), self.server.clone(), self.device_token.clone()));
        }
    }
}

/// 請主機作廢這個權杖,剛好已經核准的也會撤銷;主機忙或連不上再試一次。回主機上是否確定沒有它了。
async fn discard(connector: Arc<dyn Connector>, server: LinkAddress, device_token: String) -> bool {
    for again in [true, false] {
        let asking = connector.https(server.clone(), post(REVOKE_PATH, Some(&device_token), None));
        match timeout(DISCARD_TIMEOUT, asking).await {
            Ok(Ok(answer)) if answer.status < 500 => return matches!(answer.status, 200..300 | 401),
            Ok(Err(HttpsFailure::Changed | HttpsFailure::Untrusted(_))) => return false,
            _ if again => sleep(DISCARD_RETRY).await,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use purrdr_relay_wire::device_link::device_link;
    use purrdr_relay_wire::pairing_code::Commitment;
    use serde_json::Value;

    use super::*;
    use crate::connector::{BoxFuture, Dial, DialError, Wire};
    use crate::deadline::Deadline;
    use crate::pairing::{Cancelled, Pairing};
    use crate::traffic::TrafficCounter;
    use crate::{Client, ConnectionMethod};

    const CODE: &str = "K7QM-2XPA";
    const TOKEN: &str = "device-token-value";
    const HOST_NONCE: &str = "2121212121212121212121212121212121212121212121212121212121212121";
    const KEY: [u8; 32] = [0xab; 32];
    const HOME: &str = "https://studio.local:47821";
    const AWAY: &str = "https://studio.example.ts.net";
    const RELAY_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const UNREACHABLE: Reply = Some(Err(HttpsFailure::Unreachable));

    /// `None` 是一直不回答。
    type Reply = Option<Result<HttpsAnswer, HttpsFailure>>;
    type Script = Box<dyn FnMut(&LinkAddress, &HttpsRequest) -> Reply + Send>;

    struct Host {
        script: Mutex<Script>,
        asked: Mutex<Vec<(LinkAddress, HttpsRequest)>>,
        relay_dials: Mutex<usize>,
        opened: Mutex<Vec<Place>>,
    }

    impl Connector for Host {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            *self.relay_dials.lock().unwrap() += 1;
            Box::pin(async { Err(DialError::Network) })
        }

        fn https(&self, server: LinkAddress, request: HttpsRequest) -> BoxFuture<'_, Result<HttpsAnswer, HttpsFailure>> {
            let reply = (self.script.lock().unwrap())(&server, &request);
            self.asked.lock().unwrap().push((server, request));
            Box::pin(async move {
                match reply {
                    Some(reply) => reply,
                    None => std::future::pending().await,
                }
            })
        }

        fn open(&self, place: Place, _: String, _: Deadline, _: TrafficCounter) -> BoxFuture<'_, Result<Wire<String>, Error>> {
            self.opened.lock().unwrap().push(place);
            Box::pin(async { Err(Error::DeviceRevoked) })
        }
    }

    impl Host {
        /// 依序收到的請求;重複的狀態查詢只算一次。
        fn paths(&self) -> Vec<String> {
            let mut paths: Vec<String> = self
                .asked
                .lock()
                .unwrap()
                .iter()
                .map(|(_, asked)| format!("{} {}", asked.method, asked.path))
                .collect();
            paths.dedup();
            paths
        }

        fn body_of(&self, path: &str) -> Value {
            let asked = self.asked.lock().unwrap();
            let request = &asked.iter().find(|(_, asked)| asked.path == path && asked.body.is_some()).unwrap().1;
            serde_json::from_str(request.body.as_ref().unwrap()).unwrap()
        }

        fn times(&self, path: &str) -> usize {
            self.asked.lock().unwrap().iter().filter(|(_, asked)| asked.path == path).count()
        }
    }

    fn answer(status: u16, body: Value) -> Reply {
        Some(Ok(HttpsAnswer {
            status,
            body: body.to_string(),
            retry_after: None,
        }))
    }

    fn issued(approval: Value) -> Reply {
        answer(200, json!({"device_id": "d", "device_token": TOKEN, "read_only": false, "approval": approval}))
    }

    fn refused(status: u16, code: &str) -> Reply {
        answer(status, json!({"type": "error", "code": code, "message": "secret-detail"}))
    }

    /// 一切正常、馬上核准的主機。
    fn usual(request: &HttpsRequest) -> Reply {
        match (request.method, request.path) {
            ("GET", "/v1/pair") => answer(405, Value::Null),
            ("POST", "/v1/pair") => issued(json!({"status": "pending", "host_nonce": HOST_NONCE})),
            ("POST", "/v1/pair/reveal") => answer(200, json!({"status": "pending"})),
            ("GET", "/v1/pair/status") => answer(200, json!({"status": "approved"})),
            ("POST", "/v1/revoke") => answer(204, Value::Null),
            other => panic!("沒預期的請求:{other:?}"),
        }
    }

    fn host(script: impl FnMut(&LinkAddress, &HttpsRequest) -> Reply + Send + 'static) -> (Arc<Host>, Client) {
        let host = Arc::new(Host {
            script: Mutex::new(Box::new(script)),
            asked: Mutex::default(),
            relay_dials: Mutex::default(),
            opened: Mutex::default(),
        });
        (host.clone(), Client::with_connector(host))
    }

    /// 只換掉一個路徑的回答。
    fn host_where(path: &'static str, mut reply: impl FnMut() -> Reply + Send + 'static) -> (Arc<Host>, Client) {
        host(move |_, request| {
            if request.path == path && request.path != "/v1/pair" || request.method == "POST" && request.path == path {
                reply()
            } else {
                usual(request)
            }
        })
    }

    fn at(address: &str, tls_fingerprint: Option<[u8; 32]>) -> LinkAddress {
        LinkAddress {
            address: address.to_owned(),
            tls_fingerprint,
        }
    }

    fn link(addresses: &[LinkAddress], with_relay: bool) -> String {
        let room = "63".repeat(32);
        device_link(
            "purrdr",
            addresses,
            CODE,
            with_relay.then_some((room.as_str(), room.as_str(), "https://relay.example", RELAY_KEY)),
        )
    }

    fn home() -> String {
        link(&[at(HOME, Some(KEY))], false)
    }

    /// 到 `Connecting` 以外的下一個階段。
    async fn next(pairing: &mut Pairing) -> Result<Stage, Error> {
        loop {
            match timeout(Duration::from_secs(3600), pairing.next())
                .await
                .expect("一直沒有下一個階段")
                .expect("先有結果才結束")
            {
                Ok(Stage::Connecting) => {}
                other => return other,
            }
        }
    }

    async fn failure(pairing: &mut Pairing) -> Error {
        loop {
            match next(pairing).await {
                Ok(Stage::WaitingForApproval { .. }) => {}
                Ok(other) => panic!("沒預期的階段:{other:?}"),
                Err(error) => return error,
            }
        }
    }

    async fn settle() {
        sleep(Duration::from_secs(60)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_pairs_after_showing_the_code_both_sides_compute() {
        let (host, client) = host(|_, request| usual(request));
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        let Ok(Stage::WaitingForApproval { verification_code }) = next(&mut pairing).await else {
            panic!("應該等核准");
        };
        let Ok(Stage::Approved(credentials)) = next(&mut pairing).await else {
            panic!("應該核准");
        };
        assert!(pairing.next().await.is_none());

        assert_eq!((credentials.method(), credentials.device_token()), (ConnectionMethod::Https, TOKEN));
        assert_eq!(host.paths(), ["GET /v1/pair", "POST /v1/pair", "POST /v1/pair/reveal", "GET /v1/pair/status"]);
        assert!(
            host.asked.lock().unwrap().iter().all(|(server, _)| *server == at(HOME, Some(KEY))),
            "每個請求都釘選"
        );
        let asked = host.body_of("/v1/pair");
        assert_eq!(
            (&asked["pairing_code"], &asked["device_name"], &asked["device_approval"]),
            (&json!(CODE), &json!("Laptop"), &json!(true))
        );
        let binding = AddressBinding::new(HOME, Some(&KEY)).unwrap();
        let device_nonce = Nonce::from_hex(host.body_of("/v1/pair/reveal")["device_nonce"].as_str().unwrap()).unwrap();
        let commitment: Commitment = serde_json::from_value(asked["commitment"].clone()).unwrap();
        assert!(commitment.equals(&binding.commitment(&device_nonce)));
        assert_eq!(
            verification_code,
            binding.verification_code(&device_nonce, &Nonce::from_hex(HOST_NONCE).unwrap())
        );
        settle().await;
        assert_eq!((host.times("/v1/revoke"), host.opened.lock().unwrap().len()), (0, 0), "收下的憑證不會被撤銷");
    }

    #[tokio::test(start_paused = true)]
    async fn the_host_is_asked_for_the_approval_every_two_seconds_unless_a_test_asks_for_less() {
        for (interval, expected) in [(None, Duration::from_secs(6)), (Some(Duration::from_millis(50)), Duration::from_millis(150))] {
            let mut left = 2;
            let (host, client) = host_where("/v1/pair/status", move || {
                let status = if left == 0 { "approved" } else { "pending" };
                left = i32::max(left - 1, 0);
                answer(200, json!({"status": status}))
            });
            let client = match interval {
                Some(interval) => client.checking_approval_every(interval),
                None => client,
            };
            let mut pairing = client.pair(&home(), "Laptop").unwrap();
            assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
            let waiting_since = Instant::now();
            assert!(matches!(next(&mut pairing).await, Ok(Stage::Approved(_))));

            assert_eq!(host.times("/v1/pair/status"), 3);
            let waited = waiting_since.elapsed();
            assert!(
                waited >= expected && waited < expected + Duration::from_millis(20),
                "{interval:?}:等了 {waited:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn addresses_are_tried_in_order_and_the_code_goes_only_to_the_one_that_answers() {
        let nowhere = "https://192.168.1.20:47821";
        let (host, client) = host(move |server, request| match server.address.as_str() {
            HOME => None,
            address if address == nowhere => answer(200, json!("a web page")),
            _ => usual(request),
        });
        let addresses = [at(HOME, Some(KEY)), at(nowhere, None), at(AWAY, None), at("https://last.example", None)];
        let mut pairing = client.pair(&link(&addresses, true), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));

        let asked = host.asked.lock().unwrap();
        let tried: Vec<&str> = asked.iter().map(|(server, _)| server.address.as_str()).take(4).collect();
        assert_eq!(tried, [HOME, nowhere, AWAY, AWAY]);
        for (server, request) in asked.iter() {
            assert!(server.address == AWAY || request.body.is_none(), "{} 不該收到配對碼", server.address);
        }
        assert_eq!(*host.relay_dials.lock().unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn when_no_address_answers_the_relay_is_offered_but_not_used_until_agreed() {
        let both = [at(HOME, Some(KEY)), at(AWAY, None)];
        let (host_side, client) = host(|_, _| UNREACHABLE);
        let mut pairing = client.pair(&link(&both, true), "Laptop").unwrap();
        pairing.proceed();
        assert!(matches!(
            next(&mut pairing).await,
            Ok(Stage::RelayOffered {
                reason: Error::HostUnreachable
            })
        ));
        settle().await;
        assert_eq!(*host_side.relay_dials.lock().unwrap(), 0, "還沒同意就不連中繼");
        assert_eq!(host_side.paths(), ["GET /v1/pair"], "配對碼沒有送出");
        pairing.proceed();
        assert!(matches!(pairing.next().await, Some(Ok(Stage::Connecting))));
        assert_eq!(failure(&mut pairing).await, Error::RelayUnreachable);
        assert_eq!(*host_side.relay_dials.lock().unwrap(), 1);

        let (host_side, client) = host(|_, _| UNREACHABLE);
        let mut declined = client.pair(&link(&both, true), "Laptop").unwrap();
        assert!(matches!(next(&mut declined).await, Ok(Stage::RelayOffered { .. })));
        assert!(matches!(declined.cancel().await, Cancelled::Withdrawn));
        assert_eq!(*host_side.relay_dials.lock().unwrap(), 0);

        let mut without_relay = client.pair(&link(&both, false), "Laptop").unwrap();
        assert_eq!(failure(&mut without_relay).await, Error::HostUnreachable);
    }

    #[tokio::test(start_paused = true)]
    async fn the_reason_no_address_worked_is_the_one_the_user_can_act_on() {
        let cases = [
            (Some(Err(HttpsFailure::Changed)), Error::CertificateChanged),
            (Some(Err(HttpsFailure::Untrusted(KEY))), Error::CertificateUntrusted),
            (answer(502, Value::Null), Error::HostNotRunning),
            (answer(302, Value::Null), Error::HostUnreachable),
        ];
        for (reply, expected) in cases {
            let (host, client) = host(move |server, _| if server.address == HOME { reply.clone() } else { UNREACHABLE });
            let mut pairing = client.pair(&link(&[at(HOME, Some(KEY)), at(AWAY, None)], false), "Laptop").unwrap();
            assert_eq!(failure(&mut pairing).await, expected);
            assert_eq!(host.paths(), ["GET /v1/pair"], "配對碼沒有送出");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_typed_address_with_its_own_certificate_shows_the_fingerprint_before_the_code_is_sent() {
        let (host, client) = host(|server, request| match server.tls_fingerprint {
            None => Some(Err(HttpsFailure::Untrusted(KEY))),
            Some(_) => usual(request),
        });
        let mut pairing = client.pair_at(" studio.local:47821 ", " k7qm-2xpa ", "Laptop").unwrap();
        let Ok(Stage::ConfirmFingerprint { fingerprint }) = next(&mut pairing).await else {
            panic!("應該先確認指紋");
        };
        assert_eq!(fingerprint, "q6urq6urq6urq6urq6urq6urq6urq6urq6urq6urq6s");
        settle().await;
        assert_eq!(host.paths(), ["GET /v1/pair"], "同意之前不送配對碼");

        pairing.proceed();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        let Ok(Stage::Approved(credentials)) = next(&mut pairing).await else {
            panic!("應該核准");
        };
        assert_eq!(host.body_of("/v1/pair")["pairing_code"], "k7qm-2xpa");
        assert!(matches!(&credentials.access, crate::credentials::Access::Direct(place) if *place == Place::Https(at(HOME, Some(KEY)))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_typed_address_the_system_trusts_needs_no_confirmation() {
        let (_host, client) = host(|_, request| usual(request));
        let mut pairing = client.pair_at("studio.example.ts.net", CODE, "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn a_typed_address_that_is_not_a_host_is_not_offered_for_trust() {
        let (_host, client) = host(|server, _| match server.tls_fingerprint {
            None => Some(Err(HttpsFailure::Untrusted(KEY))),
            Some(_) => answer(404, Value::Null),
        });
        let mut pairing = client.pair_at("192.168.1.1", CODE, "Laptop").unwrap();
        assert_eq!(failure(&mut pairing).await, Error::HostUnreachable);
    }

    #[tokio::test]
    async fn an_address_that_makes_no_sense_is_refused_at_once() {
        let (host, client) = host(|_, _| UNREACHABLE);
        for address in [
            "",
            "http://studio.local",
            "studio.local/pair",
            "studio local",
            "studio:port",
            "192.168.1",
            "me@studio.local",
        ] {
            assert_eq!(client.pair_at(address, CODE, "Laptop").err(), Some(Error::InvalidAddress), "{address}");
        }
        for address in ["studio", "192.168.1.20:47821", "HTTPS://Studio.local:47821/", "[2001:db8::1]:47821"] {
            assert!(client.pair_at(address, CODE, "Laptop").is_ok(), "{address}");
        }
        assert_eq!(host.times("/v1/revoke"), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn refusals_of_the_code_have_their_own_reasons_and_are_not_tried_again() {
        let cases = [
            (refused(401, "pairing_code_invalid"), Error::LinkExpired, Error::PairingCodeRefused),
            (refused(401, "pairing_code_expired"), Error::LinkExpired, Error::PairingCodeRefused),
            (refused(429, "internal_error"), Error::HostBusy, Error::HostBusy),
            (refused(500, "internal_error"), Error::HostBusy, Error::HostBusy),
            (
                refused(426, "protocol_version_unsupported"),
                Error::VersionUnsupported,
                Error::VersionUnsupported,
            ),
            (answer(502, Value::Null), Error::HostNotRunning, Error::HostNotRunning),
            (answer(200, json!("a web page")), Error::HostUnreachable, Error::HostUnreachable),
            (UNREACHABLE, Error::ConnectionFailed, Error::ConnectionFailed),
            (None, Error::ConnectionFailed, Error::ConnectionFailed),
            (Some(Err(HttpsFailure::Changed)), Error::CertificateChanged, Error::CertificateChanged),
        ];
        for (index, (reply, by_link, typed)) in cases.into_iter().enumerate() {
            let (host, client) = host_where("/v1/pair", move || reply.clone());
            let both = link(&[at(HOME, Some(KEY)), at(AWAY, None)], true);
            assert_eq!(failure(&mut client.pair(&both, "Laptop").unwrap()).await, by_link, "第 {index} 個");
            assert_eq!(host.paths(), ["GET /v1/pair", "POST /v1/pair"], "第 {index} 個:送出之後不換位址、不重送");
            assert_eq!(failure(&mut client.pair_at(AWAY, CODE, "Laptop").unwrap()).await, typed, "第 {index} 個");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_is_too_old_to_exchange_numbers_ends_the_pairing_and_the_token_is_given_back() {
        for approval in [
            json!({"status": "pending", "verification_code": "042815"}),
            json!({"status": "approved"}),
            json!({"status": "pending", "host_nonce": "21"}),
            Value::Null,
        ] {
            let (host, client) = host_where("/v1/pair", move || issued(approval.clone()));
            assert_eq!(failure(&mut client.pair(&home(), "Laptop").unwrap()).await, Error::HostUpdateRequired);
            settle().await;
            assert_eq!(host.paths(), ["GET /v1/pair", "POST /v1/pair", "POST /v1/revoke"]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_the_host_does_not_list_has_its_own_reason() {
        let (host, client) = host_where("/v1/pair/reveal", || refused(400, "invalid_message"));
        assert_eq!(failure(&mut client.pair_at(AWAY, CODE, "Laptop").unwrap()).await, Error::AddressNotPublished);
        assert_eq!(host.times("/v1/pair/reveal"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_reveal_is_sent_again_until_the_host_answers_but_not_past_its_deadline() {
        let mut replies = vec![refused(429, "internal_error"), refused(500, "internal_error"), UNREACHABLE];
        let (host, client) = host_where("/v1/pair/reveal", move || {
            replies.pop().unwrap_or_else(|| answer(200, json!({"status": "pending"})))
        });
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        let bodies: Vec<Option<String>> = host
            .asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, asked)| asked.path == "/v1/pair/reveal")
            .map(|(_, asked)| asked.body.clone())
            .collect();
        assert!(bodies.len() == 4 && bodies.iter().all(|body| *body == bodies[0]), "重送同一個亂數");

        for reply in [None, UNREACHABLE] {
            let (host, client) = host_where("/v1/pair/reveal", move || reply.clone());
            let started = Instant::now();
            assert_eq!(failure(&mut client.pair(&home(), "Laptop").unwrap()).await, Error::ConnectionFailed);
            assert!(started.elapsed() <= Duration::from_secs(30), "{:?}", started.elapsed());
            settle().await;
            assert_eq!(host.times("/v1/revoke"), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_host_decides_is_told() {
        let status = |status: &str| answer(200, json!({"status": status}));
        let cases = [
            (status("denied"), Error::Denied, 0),
            (status("expired"), Error::LinkExpired, 0),
            (refused(401, "device_token_revoked"), Error::DeviceRevoked, 0),
            (Some(Err(HttpsFailure::Changed)), Error::CertificateChanged, 1),
            (status("from_the_future"), Error::ConnectionFailed, 1),
        ];
        for (reply, expected, revoked) in cases {
            let (host, client) = host_where("/v1/pair/status", move || reply.clone());
            let mut pairing = client.pair(&home(), "Laptop").unwrap();
            assert_eq!(failure(&mut pairing).await, expected);
            settle().await;
            assert_eq!(host.times("/v1/revoke"), revoked, "{expected:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_survives_a_short_interruption_but_not_a_host_that_is_gone() {
        let mut replies = vec![
            answer(200, json!({"status": "approved"})),
            refused(429, "internal_error"),
            answer(502, Value::Null),
            UNREACHABLE,
        ];
        let (_host, client) = host_where("/v1/pair/status", move || replies.pop().unwrap());
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        assert!(matches!(next(&mut pairing).await, Ok(Stage::Approved(_))));

        let (_host, client) = host_where("/v1/pair/status", || UNREACHABLE);
        let started = Instant::now();
        assert_eq!(failure(&mut client.pair(&home(), "Laptop").unwrap()).await, Error::HostUnreachable);
        assert!(
            started.elapsed() >= HOST_SILENCE && started.elapsed() < HOST_SILENCE * 2,
            "{:?}",
            started.elapsed()
        );

        let (_host, client) = host_where("/v1/pair/status", || answer(200, json!({"status": "pending"})));
        let started = Instant::now();
        assert_eq!(failure(&mut client.pair(&home(), "Laptop").unwrap()).await, Error::ConnectionFailed);
        assert_eq!(started.elapsed().as_secs(), APPROVAL_TIMEOUT.as_secs(), "主機的期限是 10 分鐘");
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_or_letting_go_gives_the_token_back() {
        let waiting = || host_where("/v1/pair/status", || answer(200, json!({"status": "pending"})));
        let (host, client) = waiting();
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn));
        assert_eq!(host.times("/v1/revoke"), 1, "取消結束時已經作廢");
        let (server, request) = host.asked.lock().unwrap().last().cloned().unwrap();
        assert_eq!((server, request.device_token.as_deref()), (at(HOME, Some(KEY)), Some(TOKEN)));

        let (host, client) = waiting();
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        drop(pairing);
        settle().await;
        assert_eq!(host.times("/v1/revoke"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_token_that_is_on_its_way_when_the_pairing_is_let_go_is_given_back_too() {
        let (answers, answered) = oneshot::channel::<()>();
        struct Slow(Arc<Host>, Mutex<Option<oneshot::Receiver<()>>>);
        impl Connector for Slow {
            fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
                self.0.connect(dial)
            }

            fn https(&self, server: LinkAddress, request: HttpsRequest) -> BoxFuture<'_, Result<HttpsAnswer, HttpsFailure>> {
                let held = if request.path == "/v1/pair" && request.method == "POST" {
                    self.1.lock().unwrap().take()
                } else {
                    None
                };
                Box::pin(async move {
                    if let Some(held) = held {
                        let _ = held.await;
                    }
                    self.0.https(server, request).await
                })
            }
        }
        let (host, _) = host(|_, request| usual(request));
        let client = Client::with_connector(Arc::new(Slow(host.clone(), Mutex::new(Some(answered)))));
        let pairing = client.pair(&home(), "Laptop").unwrap();
        sleep(Duration::from_secs(1)).await;
        drop(pairing);
        answers.send(()).unwrap();
        settle().await;
        assert_eq!(host.paths(), ["GET /v1/pair", "POST /v1/pair", "POST /v1/revoke"]);
    }

    #[tokio::test(start_paused = true)]
    async fn giving_back_is_tried_once_more_when_the_host_is_busy_and_cancelling_does_not_hang() {
        let mut first = true;
        let (host, client) = host(move |_, request| match request.path {
            "/v1/pair/status" => answer(200, json!({"status": "pending"})),
            "/v1/revoke" if std::mem::take(&mut first) => refused(500, "internal_error"),
            _ => usual(request),
        });
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        assert!(matches!(pairing.cancel().await, Cancelled::Withdrawn));
        assert_eq!(host.times("/v1/revoke"), 2);

        let (_host, client) = super::tests::host(|_, request| match request.path {
            "/v1/pair/status" => answer(200, json!({"status": "pending"})),
            "/v1/revoke" => None,
            _ => usual(request),
        });
        let mut pairing = client.pair(&home(), "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
        let started = Instant::now();
        assert!(matches!(pairing.cancel().await, Cancelled::MayRemain), "主機一直沒有回答");
        assert!(started.elapsed() <= Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_host_that_took_the_token_back_leaves_nothing_behind() {
        for (status, gone) in [(204, true), (401, true), (404, false), (429, false)] {
            let (_host, client) = host(move |_, request| match request.path {
                "/v1/pair/status" => answer(200, json!({"status": "pending"})),
                "/v1/revoke" => answer(status, Value::Null),
                _ => usual(request),
            });
            let mut pairing = client.pair(&home(), "Laptop").unwrap();
            assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
            assert_eq!(matches!(pairing.cancel().await, Cancelled::Withdrawn), gone, "{status}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_nobody_took_is_removed_from_the_host() {
        let (host, client) = host(|_, request| usual(request));
        let pairing = client.pair(&home(), "Laptop").unwrap();
        settle().await;
        assert_eq!(host.opened.lock().unwrap().len(), 0);
        drop(pairing);
        settle().await;
        assert_eq!(*host.opened.lock().unwrap(), [Place::Https(at(HOME, Some(KEY)))], "連上去移除自己");
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_secret_is_in_debug_output_or_messages() {
        let (_host, client) = host(|server, request| match server.tls_fingerprint {
            None => Some(Err(HttpsFailure::Untrusted(KEY))),
            Some(_) => usual(request),
        });
        let mut pairing = client.pair_at(HOME, CODE, "Laptop").unwrap();
        let mut seen = format!("{pairing:?}");
        while let Some(stage) = pairing.next().await {
            seen += &format!("{stage:?}");
            pairing.proceed();
        }
        assert!(seen.contains("ConfirmFingerprint") && seen.contains("Approved"), "{seen}");
        for secret in [CODE, TOKEN, "studio.local"] {
            assert!(!seen.contains(secret), "{seen}");
        }
        let (_host, client) = host_where("/v1/pair", || refused(401, "pairing_code_invalid"));
        let error = failure(&mut client.pair_at(HOME, CODE, "Laptop").unwrap()).await;
        assert!(!format!("{error} {error:?}").contains("secret-detail"));
    }
}
