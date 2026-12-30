//! 會斷會接的連線(ADR-0029):一個 session 的序號與重送緩衝跨越多條中繼連線;接得回就補送,接不回就在新連線上重新開始。

use std::collections::VecDeque;
use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use purrdr_protocol::{ClientMessage, ErrorCode, ErrorMessage, Hello, PROTOCOL_VERSION, ServerMessage, Welcome};
use purrdr_relay_wire::close::{SELF_REVOKED_CLOSE_CODE, SELF_REVOKED_CLOSE_REASON, UNAUTHORIZED_CLOSE_CODE};
use purrdr_relay_wire::frame::Frame;
use purrdr_relay_wire::resume::{
    ACK_INTERVAL, Arrival, DEFAULT_REPLAY_RETENTION, ReceiveState, ReplaySettings, ResumeReply, ResumeRequest, SendBuffer, SessionId,
};
use tokio::time::{Instant, sleep_until};

use crate::connector::{Connector, DialError, Incoming, Wire};
use crate::credentials::{Access, Credentials, RelayAccess};
use crate::deadline::Deadline;
use crate::direct::DirectWire;
use crate::error::Error;
use crate::secure_wire::SecureWire;
use crate::traffic::TrafficCounter;

/// hello 的 `app_version`:說明看得懂到哪一版的錯誤碼。沒帶時主機把新的換成舊的,就分不出送出結果不明與請求已經結束。
const UNDERSTOOD_ERRORS: &str = "0.56.0";
/// 主機每 15 秒 ping 一次;這麼久沒收到它的任何東西就當成斷線。中繼服務的 pong 不算。
pub(crate) const HOST_SILENCE: Duration = Duration::from_secs(45);
const QUICK_RETRY: Duration = Duration::from_millis(500);
const QUICK_RETRY_LIMIT: Duration = Duration::from_secs(4);
const REPLACED_RETRY: Duration = Duration::from_secs(5);
const RETRY_LIMIT: Duration = Duration::from_secs(60);
/// 連線維持這麼久才斷,就從頭開始算重試的間隔。
const SETTLED: Duration = Duration::from_secs(10);
const SETTLED_AFTER_REPLACED: Duration = Duration::from_secs(60);
pub(crate) const HELLO_ID: u64 = 0;

/// 連線為什麼沒了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loss {
    /// 可以再連;連上之前,原因就是這個。
    Dropped(Error),
    /// 同一把金鑰在別處連上;不要馬上再連。
    Replaced,
    /// 再連也沒用。
    Refused(Error),
}

impl Loss {
    pub(crate) const DROPPED: Loss = Loss::Dropped(Error::ConnectionFailed);

    pub(crate) fn relay_closed(code: Option<u16>) -> Self {
        match code {
            Some(4000) => Loss::Replaced,
            Some(4001) => Loss::Refused(Error::DeviceRevoked),
            _ => Loss::DROPPED,
        }
    }

    /// 送不出去時,看中繼服務有沒有說為什麼。
    pub(crate) fn of_broken(wire: &mut Wire) -> Self {
        while let Ok(incoming) = wire.incoming.try_recv() {
            if let Incoming::Closed(code) = incoming {
                return Loss::relay_closed(code);
            }
        }
        Loss::DROPPED
    }

    pub(crate) fn direct_closed(code: Option<u16>) -> Self {
        code.map_or(Loss::DROPPED, |code| Loss::host_closed(code, ""))
    }

    fn host_closed(code: u16, reason: &str) -> Self {
        match (code, reason) {
            (UNAUTHORIZED_CLOSE_CODE, _) | (SELF_REVOKED_CLOSE_CODE, SELF_REVOKED_CLOSE_REASON) => Loss::Refused(Error::DeviceRevoked),
            _ => Loss::DROPPED,
        }
    }

    pub(crate) fn not_admitted(error: DialError) -> Self {
        match error {
            DialError::Rejected(401) => Loss::Refused(Error::AccessRefused),
            DialError::Rejected(409) => Loss::Dropped(Error::DeviceLimit),
            DialError::Rejected(_) => Loss::Dropped(Error::RelayBusy),
            DialError::Network => Loss::Dropped(Error::RelayUnreachable),
        }
    }

    fn not_greeted(answer: &ErrorMessage) -> Self {
        match Error::of_host(answer) {
            error @ (Error::DeviceRevoked | Error::VersionUnsupported) => Loss::Refused(error),
            error if answer.code == ErrorCode::DevicePendingApproval => Loss::Refused(error),
            error => Loss::Dropped(error),
        }
    }
}

impl From<Error> for Loss {
    fn from(error: Error) -> Self {
        match error {
            Error::ConnectionFailed
            | Error::HostOffline
            | Error::HostNotInstalled
            | Error::HostNotRunning
            | Error::HostUnreachable
            | Error::CertificateUntrusted
            | Error::RelayUnreachable
            | Error::SshUnreachable
            | Error::TailscaleOffline
            | Error::RelayBusy
            | Error::DeviceLimit
            | Error::HostBusy => Loss::Dropped(error),
            error => Loss::Refused(error),
        }
    }
}

impl From<Loss> for Error {
    fn from(loss: Loss) -> Self {
        match loss {
            Loss::Refused(error) | Loss::Dropped(error) => error,
            Loss::Replaced => Error::ConnectionFailed,
        }
    }
}

/// 下一次重連要等多久。離開越久等越久;被取代的另外算。
#[derive(Default)]
pub(crate) struct Backoff {
    attempts: u32,
    away_since: Option<Instant>,
    replaced: u32,
}

impl Backoff {
    pub(crate) fn connection_lasted(&mut self, lived: Duration) {
        if lived >= SETTLED {
            self.attempts = 0;
            self.away_since = None;
        }
        if lived >= SETTLED_AFTER_REPLACED {
            self.replaced = 0;
        }
    }

    pub(crate) fn delay(&mut self, replaced: bool) -> Duration {
        if replaced {
            let delay = doubled(REPLACED_RETRY, self.replaced);
            self.replaced += 1;
            return delay.min(RETRY_LIMIT);
        }
        let away = self.away_since.get_or_insert_with(Instant::now).elapsed();
        let quick = match self.attempts {
            0 => Duration::ZERO,
            attempts => doubled(QUICK_RETRY, attempts - 1).min(QUICK_RETRY_LIMIT),
        };
        self.attempts = self.attempts.saturating_add(1);
        let slow = if away < DEFAULT_REPLAY_RETENTION { Duration::ZERO } else { away / 4 };
        quick.max(slow.min(RETRY_LIMIT))
    }
}

fn doubled(base: Duration, times: u32) -> Duration {
    base * (1 << times.min(8))
}

/// 接得回的 session:它的身分、兩個方向的序號與可以補送的訊息;連線斷了還在。
pub(crate) struct ResumableSession {
    id: SessionId,
    sent: SendBuffer,
    received: ReceiveState,
}

impl ResumableSession {
    fn new() -> Result<Self, Loss> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| Loss::DROPPED)?;
        Ok(ResumableSession {
            id: SessionId::from_bytes(id),
            sent: SendBuffer::new(ReplaySettings::default()),
            received: ReceiveState::new(Instant::now()),
        })
    }

    fn request(&self) -> ResumeRequest {
        ResumeRequest {
            session_id: self.id,
            last_received_seq: self.received.last_received(),
        }
    }

    /// 主機收到 `through` 為止時要補送的框;補不齊回 `None`。
    fn missing_after(&mut self, through: u64) -> Option<VecDeque<Frame>> {
        self.sent.expire(Instant::now());
        let missing = self.sent.replay_after(through)?;
        let frames = missing.into_iter().map(|(seq, text)| Frame::Sequenced { seq, text: text.to_owned() }).collect();
        self.sent.acknowledge(through);
        Some(frames)
    }
}

/// 怎麼連到這台主機。
#[derive(Clone)]
pub(crate) struct Route {
    pub(crate) connector: Arc<dyn Connector>,
    pub(crate) credentials: Credentials,
    pub(crate) accepts: Accepts,
    /// 每次連上的都記在同一個。
    pub(crate) traffic: TrafficCounter,
}

/// 連線時告訴主機這個使用端看得懂什麼。
#[derive(Clone, Copy, Default)]
pub(crate) struct Accepts {
    /// herdr 以外來源的聊天。
    pub(crate) other_sources: bool,
    /// Agent 訊息與安靜回覆。
    pub(crate) agent_messages: bool,
}

impl Route {
    /// 連上主機並接回 `kept`;接不回(或沒有要接的)就開新的 session 並打過招呼。失敗時 `kept` 留著還接得回的 session。
    /// 直接連線沒有接回,總是新的 session。
    /// 途中要等使用者登入時移動 `deadline`;期限由呼叫端看。
    pub(crate) async fn link(&self, kept: &mut Option<ResumableSession>, deadline: &Deadline) -> Result<Link, Loss> {
        match &self.credentials.access {
            Access::Relay(relay) => self.link_through_relay(relay, kept).await,
            Access::Direct(place) => {
                let wire = self
                    .connector
                    .open(place.clone(), self.credentials.device_token.clone(), deadline.clone(), self.traffic.clone())
                    .await?;
                let mut link = Link::new(Line::Direct(DirectWire(wire)), false);
                link.greet(self.accepts).await?;
                Ok(link)
            }
        }
    }

    /// 每次連線都重新握手並核對主機指紋。
    async fn link_through_relay(&self, relay: &RelayAccess, kept: &mut Option<ResumableSession>) -> Result<Link, Loss> {
        let asked = match kept {
            Some(session) => session.request(),
            None => ResumableSession::new()?.request(),
        };
        let mut host = SecureWire::connect(&*self.connector, relay.target(self.traffic.clone()), &relay.host_fingerprint).await?;
        host.send(&Frame::Auth(self.credentials.device_token.clone())).await?;
        host.send(&Frame::Resume(asked)).await?;
        let reply = resume_reply(&mut host).await?;

        if !reply.resumed {
            *kept = None;
            let session = ResumableSession {
                id: asked.session_id,
                ..ResumableSession::new()?
            };
            let mut link = Link::new(Line::resumable(host, session, VecDeque::new()), false);
            link.greet(self.accepts).await?;
            return Ok(link);
        }
        let missing = kept.as_mut().and_then(|session| session.missing_after(reply.last_received_seq));
        match (kept.take(), missing) {
            (Some(mut session), Some(missing)) => {
                session.received.acknowledged(Instant::now());
                Ok(Link::new(Line::resumable(host, session, missing), true))
            }
            _ => {
                host.send(&goodbye()).await?;
                Err(Loss::DROPPED)
            }
        }
    }
}

async fn resume_reply(host: &mut SecureWire) -> Result<ResumeReply, Loss> {
    loop {
        match host.receive().await? {
            Some(Frame::ResumeReply(content)) => return ResumeReply::parse(&content).map_err(|_| Loss::Refused(Error::VersionUnsupported)),
            Some(Frame::Ping) => host.send(&Frame::Pong).await?,
            Some(Frame::Close { code, reason }) => return Err(Loss::host_closed(code, &reason)),
            None | Some(Frame::Pong) => {}
            Some(_) => return Err(Loss::DROPPED),
        }
    }
}

pub(crate) fn goodbye() -> Frame {
    Frame::Close {
        code: 1000,
        reason: String::new(),
    }
}

pub(crate) enum Event {
    /// 接得回的連線送來框;文字訊息還沒收完時是 `None`。
    Framed(Option<Frame>),
    AckDue,
    /// 直接連線送來訊息;心跳是 `None`。
    Direct(Option<String>),
}

impl Event {
    pub(crate) fn is_from_host(&self) -> bool {
        !matches!(self, Event::AckDue)
    }
}

/// 接得回的一條連線,與它承載的 session。
struct ResumableLine {
    host: SecureWire,
    session: ResumableSession,
    missing: VecDeque<Frame>,
    ack_at: Option<Instant>,
}

impl ResumableLine {
    async fn send(&mut self, text: String) -> Result<(), Loss> {
        let now = Instant::now();
        self.session.sent.expire(now);
        let (seq, _) = self.session.sent.push(text.clone(), now);
        self.host.send(&Frame::Sequenced { seq, text }).await
    }

    async fn wait(&mut self) -> Result<Event, Loss> {
        let ack_at = self.ack_at;
        let ack_due = async {
            match ack_at {
                Some(at) => sleep_until(at).await,
                None => pending().await,
            }
        };
        tokio::select! {
            biased;
            () = ack_due => Ok(Event::AckDue),
            frame = self.host.receive() => frame.map(Event::Framed),
        }
    }

    async fn acknowledge(&mut self) -> Result<(), Loss> {
        self.host.send(&Frame::Ack(self.session.received.last_received())).await?;
        self.session.received.acknowledged(Instant::now());
        self.ack_at = None;
        Ok(())
    }

    async fn arrived(&mut self, frame: Option<Frame>) -> Result<Option<String>, Loss> {
        match frame {
            None | Some(Frame::Pong) => {}
            Some(Frame::Ping) => self.host.send(&Frame::Pong).await?,
            Some(Frame::Ack(through)) => self.session.sent.acknowledge(through),
            Some(Frame::Sequenced { seq, text }) => match self.session.received.arrive(seq) {
                Arrival::Deliver => {
                    let now = Instant::now();
                    let due = if self.session.received.ack_due(now) { now } else { now + ACK_INTERVAL };
                    self.ack_at = Some(self.ack_at.map_or(due, |at| at.min(due)));
                    return Ok(Some(text));
                }
                Arrival::Duplicate => {}
                Arrival::Gap => return Err(Loss::DROPPED),
            },
            Some(Frame::Close { code, reason }) => return Err(Loss::host_closed(code, &reason)),
            Some(_) => return Err(Loss::DROPPED),
        }
        Ok(None)
    }
}

enum Line {
    Resumable(Box<ResumableLine>),
    Direct(DirectWire),
}

impl Line {
    fn resumable(host: SecureWire, session: ResumableSession, missing: VecDeque<Frame>) -> Self {
        Line::Resumable(Box::new(ResumableLine {
            host,
            session,
            missing,
            ack_at: None,
        }))
    }

    async fn wait(&mut self) -> Result<Event, Loss> {
        match self {
            Line::Resumable(line) => line.wait().await,
            Line::Direct(wire) => wire.receive().await.map(Event::Direct),
        }
    }
}

/// 目前連著、打過招呼的那條連線;上層不必知道它是哪一種。
pub(crate) struct Link {
    line: Line,
    /// 接回了原本的 session;否則主機不記得之前送過的請求。
    pub(crate) resumed: bool,
    /// 新的 session 才有。
    pub(crate) welcome: Option<Welcome>,
    heard_at: Instant,
}

impl Link {
    fn new(line: Line, resumed: bool) -> Self {
        Link {
            line,
            resumed,
            welcome: None,
            heard_at: Instant::now(),
        }
    }

    async fn greet(&mut self, accepts: Accepts) -> Result<(), Loss> {
        let hello = ClientMessage::Hello(Hello {
            request_id: HELLO_ID.to_string(),
            protocol_version: PROTOCOL_VERSION,
            app_version: Some(UNDERSTOOD_ERRORS.to_owned()),
            challenge: None,
            accepts_herdr_state: Some(true),
            accepts_agent_sources: accepts.other_sources.then_some(true),
            accepts_agent_source_controls: accepts.other_sources.then_some(true),
            accepts_agent_messages: accepts.agent_messages.then_some(true),
            device_name: None,
        });
        self.send(serde_json::to_string(&hello).map_err(|_| Loss::DROPPED)?).await?;
        loop {
            let event = self.wait().await?;
            let Some(text) = self.handle(event).await? else { continue };
            match serde_json::from_str(&text) {
                Ok(ServerMessage::Welcome(welcome)) => {
                    self.welcome = Some(welcome);
                    return Ok(());
                }
                Ok(ServerMessage::ErrorMessage(error)) => {
                    let loss = Loss::not_greeted(&error);
                    self.close().await;
                    return Err(loss);
                }
                _ => {}
            }
        }
    }

    /// 補送斷線期間主機漏掉的。
    pub(crate) async fn catch_up(&mut self) -> Result<(), Loss> {
        if let Line::Resumable(line) = &mut self.line {
            while let Some(frame) = line.missing.pop_front() {
                line.host.send(&frame).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn send(&mut self, text: String) -> Result<(), Loss> {
        match &mut self.line {
            Line::Resumable(line) => line.send(text).await,
            Line::Direct(wire) => wire.send(text).await,
        }
    }

    /// 等下一件要處理的事;可以被取消。
    pub(crate) async fn wait(&mut self) -> Result<Event, Loss> {
        let silent_at = self.heard_at + HOST_SILENCE;
        tokio::select! {
            biased;
            event = self.line.wait() => event,
            () = sleep_until(silent_at) => Err(Loss::DROPPED),
        }
    }

    /// 處理一件事;主機送來新的文字訊息時回傳。會加密送出,不可取消。
    pub(crate) async fn handle(&mut self, event: Event) -> Result<Option<String>, Loss> {
        if event.is_from_host() {
            self.heard_at = Instant::now();
        }
        match (&mut self.line, event) {
            (_, Event::Direct(text)) => Ok(text),
            (Line::Resumable(line), Event::Framed(frame)) => line.arrived(frame).await,
            (Line::Resumable(line), Event::AckDue) => line.acknowledge().await.map(|()| None),
            (Line::Direct(_), Event::Framed(_) | Event::AckDue) => Ok(None),
        }
    }

    /// 不再回來:告訴主機不必留著這個 session。直接連線放掉就是了。
    pub(crate) async fn close(&mut self) {
        if let Line::Resumable(line) = &mut self.line {
            let _ = line.host.send(&goodbye()).await;
        }
    }

    /// 同 `close`,並等它真的送出去。
    pub(crate) async fn leave(mut self) {
        self.close().await;
        match self.line {
            Line::Resumable(line) => line.host.leave().await,
            Line::Direct(wire) => wire.leave().await,
        }
    }

    /// 斷線後可以接回的 session;直接連線沒有。
    pub(crate) fn into_session(self) -> Option<ResumableSession> {
        match self.line {
            Line::Resumable(line) => Some(line.session),
            Line::Direct(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use purrdr_relay_wire::frame::{FrameDecoder, encode};
    use serde_json::{Value, json};

    use super::*;

    fn vectors() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-resume/vectors.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn list(value: &Value) -> &Vec<Value> {
        value.as_array().unwrap()
    }

    fn unhex(value: &Value) -> Vec<u8> {
        let text = value.as_str().unwrap();
        (0..text.len() / 2)
            .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
            .collect()
    }

    fn session(settings: ReplaySettings) -> ResumableSession {
        ResumableSession {
            sent: SendBuffer::new(settings),
            ..ResumableSession::new().unwrap()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_resume_request_has_the_bytes_of_the_vectors() {
        let vectors = vectors();
        let mut session = ResumableSession {
            id: SessionId::parse(vectors["session_id"].as_str().unwrap()).unwrap(),
            ..ResumableSession::new().unwrap()
        };
        for seq in 1..=7 {
            session.received.arrive(seq);
        }
        let expected = list(&vectors["frames"]).iter().find(|case| case["name"] == "resume_request").unwrap();
        assert_eq!(encode(&Frame::Resume(session.request())), [unhex(&expected["plaintext"])]);
    }

    #[test]
    fn the_frames_of_the_vectors_are_understood() {
        let vectors = vectors();
        let mut replies = Vec::new();
        for case in list(&vectors["frames"]) {
            let plaintext = unhex(&case["plaintext"]);
            let frame = FrameDecoder::default().decode(&plaintext).unwrap().unwrap();
            assert_eq!(encode(&frame), [plaintext], "{}", case["name"]);
            match (case["name"].as_str().unwrap(), frame) {
                ("resume_request", Frame::Resume(_)) => {}
                ("resume_reply_resumed" | "resume_reply_new_session", Frame::ResumeReply(content)) => {
                    let reply = ResumeReply::parse(&content).unwrap();
                    replies.push((reply.resumed, reply.last_received_seq));
                }
                ("sequenced_text", Frame::Sequenced { seq: 258, text }) => assert_eq!(text, "hello"),
                ("sequenced_empty_text", Frame::Sequenced { seq: 1, text }) => assert_eq!(text, ""),
                ("ack", Frame::Ack(300)) => {}
                (name, frame) => panic!("{name}:{frame:?}"),
            }
        }
        assert_eq!(replies, [(true, 7), (false, 0)]);
    }

    #[test]
    fn malformed_frames_are_rejected_as_the_vectors_say() {
        for case in list(&vectors()["framing"]["malformed"]) {
            let mut decoder = FrameDecoder::default();
            let results: Vec<&str> = list(&case["plaintexts"])
                .iter()
                .map(|plaintext| match decoder.decode(&unhex(plaintext)) {
                    Ok(None) => "waiting_for_more_parts",
                    Ok(Some(Frame::ResumeUnsupported)) => "resume_unsupported_version",
                    Ok(Some(_)) => "accepted",
                    Err(_) => "rejected",
                })
                .collect();
            assert_eq!(json!(results), case["results"], "{}", case["name"]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn replays_follow_the_vectors() {
        for case in list(&vectors()["send_buffer"]) {
            let limit = |name: &str| case["settings"][name].as_u64().unwrap();
            let settings = ReplaySettings {
                bytes: limit("bytes").try_into().unwrap(),
                frames: limit("frames").try_into().unwrap(),
                retention: Duration::from_secs(limit("retention_seconds")),
            };
            for (through, expected) in list(&case["peer_last_received"]).iter().zip(list(&case["expect"])) {
                let started = Instant::now();
                let mut session = session(settings);
                for push in list(&case["pushes"]) {
                    sleep_until(started + Duration::from_secs(push["at_seconds"].as_u64().unwrap())).await;
                    session.sent.push(push["text"].as_str().unwrap().to_owned(), Instant::now());
                }
                if let Some(acknowledged) = case["ack_through"].as_u64() {
                    session.sent.acknowledge(acknowledged);
                }
                sleep_until(started + Duration::from_secs(case["now_seconds"].as_u64().unwrap())).await;
                let missing = session.missing_after(through.as_u64().unwrap()).map(|frames| {
                    let replayed = frames.into_iter().map(|frame| match frame {
                        Frame::Sequenced { seq, text } => json!([seq, text]),
                        other => panic!("{other:?}"),
                    });
                    replayed.collect::<Vec<Value>>()
                });
                assert_eq!(json!(missing), *expected, "{} {through}", case["name"]);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn arrivals_and_acks_follow_the_vectors() {
        let vectors = vectors();
        for case in list(&vectors["receive"]) {
            let mut session = ResumableSession::new().unwrap();
            let results: Vec<&str> = list(&case["arrivals"])
                .iter()
                .map(|seq| match session.received.arrive(seq.as_u64().unwrap()) {
                    Arrival::Deliver => "deliver",
                    Arrival::Duplicate => "duplicate",
                    Arrival::Gap => "gap",
                })
                .collect();
            assert_eq!(json!(results), case["expect"], "{}", case["name"]);
            assert_eq!(json!(session.request().last_received_seq), case["last_received_after"]);
        }
        for case in list(&vectors["ack_policy"]) {
            let started = Instant::now();
            let mut received = ResumableSession::new().unwrap().received;
            let at = |step: &Value, name: &str| step[name].as_u64().map(|ms| started + Duration::from_millis(ms));
            for step in list(&case["steps"]) {
                if let Some(seq) = step["arrive"].as_u64() {
                    received.arrive(seq);
                } else if let Some(at) = at(step, "acked_at_ms") {
                    received.acknowledged(at);
                } else {
                    assert_eq!(json!(received.ack_due(at(step, "check_at_ms").unwrap())), step["ack_due"], "{step}");
                }
            }
        }
    }
}
