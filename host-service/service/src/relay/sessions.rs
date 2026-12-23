//! 中繼通道的 session 登記表與每個邏輯連線的 task(raychiutw/purrdr.host#220、ADR-0029)。
//!
//! 支援接回的 app(握手後送了種類 6)每條邏輯連線有一個 `Session` task:它擁有重送緩衝與接收去重狀態,
//! 並把 `connection::serve` 的收送接到「目前連著的那條 Noise 通道」(`FrameLink`);通道斷了,`serve` 與它的訂閱照舊活著,
//! 輸出進重送緩衝,app 以同一個 session id 與裝置權杖重連就接回、補送漏掉的訊息。登記表由監督者持有,跨越多次中繼連線存活。
//! 緩衝只在記憶體;日誌不含訊息內容與 session id。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{sink, stream};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};

use super::frame::Frame;
use super::resume::{self, Arrival, KEEPALIVE_INTERVAL, MAXIMUM_DETACHED, ReceiveState, ReplaySettings, ResumeRequest, SendBuffer, SessionId};
use super::session::{Accept, FrameLink};
use crate::service_log::ServiceLog;
use crate::transport::{Channel, ChannelClosed, InboundFrame, OutboundFrame};

/// 交給 `serve` 的通道的佇列大小(收／送)。
const SERVE_INBOUND_QUEUE: usize = 64;
const SERVE_OUTBOUND_QUEUE: usize = 32;
/// 送一個框給目前的通道最多等多久;逾時當成這條通道斷了(對方不讀)。
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// 定時工作(ack、過期、等待期間的保活)的間隔。
const TICK: Duration = Duration::from_millis(250);
/// session 結束時,送出 close 後等寫的 task 把它送完的上限。
const CLOSE_FLUSH: Duration = Duration::from_secs(1);

/// 登記表的鍵:裝置權杖的雜湊加 session id。裝置不同就是不同的 session,不會接進別人的。
type Key = ([u8; 32], SessionId);

struct AttachRequest {
    last_received: u64,
    link: FrameLink,
    signal: oneshot::Sender<()>,
    reply: oneshot::Sender<Result<(), Rejected>>,
}

/// 接不回:把通道還給呼叫端,讓它當成新 session 重開。
struct Rejected {
    link: FrameLink,
    signal: oneshot::Sender<()>,
}

enum Command {
    Attach(Box<AttachRequest>),
    /// 等待接回的 session 太多或配對換了:結束。
    Expire,
}

#[derive(Default)]
struct EntryState {
    /// 沒有通道連著的起點;None 代表目前連著。
    detached_since: Option<Instant>,
}

struct Entry {
    generation: u64,
    commands: mpsc::Sender<Command>,
    state: Arc<Mutex<EntryState>>,
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<Key, Entry>,
    next_generation: u64,
}

/// session 登記表。
#[derive(Clone)]
pub struct SessionRegistry {
    inner: Arc<Mutex<Inner>>,
    settings: ReplaySettings,
    log: ServiceLog,
}

impl std::fmt::Debug for SessionRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SessionRegistry").finish_non_exhaustive()
    }
}

/// 目前連著的通道;`_signal` 被丟掉時,`attach` 回傳的接收端就完成(app_connection 靠它知道這條連線結束、放掉名額)。
struct Attachment {
    link: FrameLink,
    _signal: oneshot::Sender<()>,
}

impl SessionRegistry {
    pub fn new(settings: ReplaySettings, log: ServiceLog) -> Self {
        SessionRegistry {
            inner: Arc::default(),
            settings,
            log,
        }
    }

    /// 配對被移除或換掉:所有 session 結束(`serve` 隨之結束)。
    pub fn clear(&self) {
        self.inner.lock().expect("未中毒").sessions.clear();
    }

    /// 把一條剛握手完的連線接到 session 上:找得到同一個 session 就接回並補送,否則開新的。
    /// 回傳的接收端在這條通道結束(斷線、被新連線取代、session 結束)時完成。
    pub async fn attach(&self, token: String, request: ResumeRequest, link: FrameLink, accept: Accept) -> oneshot::Receiver<()> {
        let key: Key = (Sha256::digest(token.as_bytes()).into(), request.session_id);
        let (mut signal, detached) = oneshot::channel();
        let mut link = link;
        let (existing, token_mismatch) = {
            let inner = self.inner.lock().expect("未中毒");
            (
                inner.sessions.get(&key).map(|entry| entry.commands.clone()),
                inner
                    .sessions
                    .keys()
                    .any(|(digest, session)| *session == request.session_id && *digest != key.0),
            )
        };
        // 退回重新同步的原因碼(ADR-0029,只進 log,不含權杖與 session id):
        // unknown_session 主機沒有這個 session(重啟過、過期、被擠掉);token_mismatch 同一個 session id 屬於別的裝置權杖;
        // buffer_gap 重送緩衝已經不含 app 缺的部分;session_ended 接回的當下 session 剛好結束。
        let mut reason = if token_mismatch { "token_mismatch" } else { "unknown_session" };
        let mut known = false;
        if let Some(commands) = existing {
            known = true;
            let (reply, answer) = oneshot::channel();
            let command = Command::Attach(Box::new(AttachRequest {
                last_received: request.last_received_seq,
                link,
                signal,
                reply,
            }));
            match commands.send(command).await {
                Ok(()) => match answer.await {
                    Ok(Ok(())) => return detached,
                    Ok(Err(rejected)) => {
                        reason = "buffer_gap";
                        link = rejected.link;
                        signal = rejected.signal;
                    }
                    // 回答之前 session 就結束了,通道跟著被丟掉:這條連線結束,app 重連會拿到新的 session。
                    Err(_) => return detached,
                },
                Err(mpsc::error::SendError(Command::Attach(back))) => {
                    reason = "session_ended";
                    link = back.link;
                    signal = back.signal;
                }
                Err(mpsc::error::SendError(Command::Expire)) => unreachable!("送出的是 Attach"),
            }
        }
        // 主機不認得、而且 app 也沒有收過東西(last_received 是 0)就只是全新的 session,不算重新同步。
        if known || request.last_received_seq > 0 {
            self.log.record(&format!("relay app resync required: reason={reason}"));
        }
        self.start(key, token, link, signal, accept);
        detached
    }

    fn start(&self, key: Key, token: String, link: FrameLink, signal: oneshot::Sender<()>, accept: Accept) {
        let (to_serve, serve_in) = mpsc::channel::<InboundFrame>(SERVE_INBOUND_QUEUE);
        let (serve_out, from_serve) = mpsc::channel::<OutboundFrame>(SERVE_OUTBOUND_QUEUE);
        let channel = Channel {
            incoming: Box::pin(stream::unfold(
                serve_in,
                |mut queue| async move { queue.recv().await.map(|frame| (frame, queue)) },
            )),
            outgoing: Box::pin(sink::unfold(serve_out, |queue, frame: OutboundFrame| async move {
                queue.send(frame).await.map_err(|_| ChannelClosed)?;
                Ok::<_, ChannelClosed>(queue)
            })),
        };
        let (commands_sender, commands) = mpsc::channel(4);
        let state = Arc::new(Mutex::new(EntryState::default()));
        let generation = {
            let mut inner = self.inner.lock().expect("未中毒");
            inner.next_generation += 1;
            let generation = inner.next_generation;
            let entry = Entry {
                generation,
                commands: commands_sender,
                state: state.clone(),
            };
            // 同時開出兩個同鍵的新 session(幾乎不會發生):舊的結束。
            if let Some(old) = inner.sessions.insert(key, entry) {
                let _ = old.commands.try_send(Command::Expire);
            }
            generation
        };
        let now = Instant::now();
        let session = Session {
            buffer: SendBuffer::new(self.settings),
            receive: ReceiveState::new(now),
            link: Some(Attachment { link, _signal: signal }),
            detached_at: None,
            last_keepalive: now,
            overflow_logged: false,
            to_serve,
            from_serve,
            commands,
            registry: self.inner.clone(),
            key,
            generation,
            state,
            retention: self.settings.retention,
            log: self.log.clone(),
        };
        tokio::spawn(accept(channel, Some(token)));
        tokio::spawn(session.run());
    }
}

struct Session {
    buffer: SendBuffer,
    receive: ReceiveState,
    link: Option<Attachment>,
    detached_at: Option<Instant>,
    last_keepalive: Instant,
    /// 這一輪已經記過「緩衝丟棄舊資料」(避免洗版)。
    overflow_logged: bool,
    to_serve: mpsc::Sender<InboundFrame>,
    from_serve: mpsc::Receiver<OutboundFrame>,
    commands: mpsc::Receiver<Command>,
    registry: Arc<Mutex<Inner>>,
    key: Key,
    generation: u64,
    state: Arc<Mutex<EntryState>>,
    retention: Duration,
    log: ServiceLog,
}

async fn next_link_frame(link: &mut Option<Attachment>) -> Option<Frame> {
    match link {
        Some(attachment) => attachment.link.incoming.recv().await,
        None => std::future::pending().await,
    }
}

impl Session {
    async fn run(mut self) {
        // 新 session:告訴 app 這不是接回(`resumed:false`),序號從 1 起。
        if !self.send(Frame::ResumeReply(resume::reply_json(false, 0))).await {
            self.detach();
        }
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let keep_going = tokio::select! {
                command = self.commands.recv() => match command {
                    None | Some(Command::Expire) => false,
                    Some(Command::Attach(request)) => self.handle_attach(*request).await,
                },
                output = self.from_serve.recv() => match output {
                    None => false,
                    Some(frame) => self.handle_serve_output(frame).await,
                },
                frame = next_link_frame(&mut self.link) => self.handle_link_frame(frame),
                _ = ticker.tick() => self.on_tick().await,
            };
            if !keep_going {
                break;
            }
        }
        self.finish().await;
    }

    /// 送一個框給目前的通道;沒有通道、通道關了或逾時回 false。
    async fn send(&self, frame: Frame) -> bool {
        let Some(attachment) = &self.link else { return false };
        matches!(tokio::time::timeout(SEND_TIMEOUT, attachment.link.outgoing.send(frame)).await, Ok(Ok(())))
    }

    fn detach(&mut self) {
        if self.link.take().is_none() {
            return;
        }
        let now = Instant::now();
        self.detached_at = Some(now);
        self.last_keepalive = now;
        self.state.lock().expect("未中毒").detached_since = Some(now);
        self.log.record("relay app detached: waiting for resume");
        self.enforce_detached_limit();
    }

    /// 等待接回的 session 最多 `MAXIMUM_DETACHED` 個:超過的從最舊的開始結束。
    fn enforce_detached_limit(&self) {
        let inner = self.registry.lock().expect("未中毒");
        let mut waiting: Vec<(Instant, &Entry)> = inner
            .sessions
            .values()
            .filter_map(|entry| entry.state.lock().expect("未中毒").detached_since.map(|since| (since, entry)))
            .collect();
        if waiting.len() <= MAXIMUM_DETACHED {
            return;
        }
        waiting.sort_by_key(|(since, _)| *since);
        let excess = waiting.len() - MAXIMUM_DETACHED;
        for (_, entry) in waiting.into_iter().take(excess) {
            let _ = entry.commands.try_send(Command::Expire);
        }
    }

    async fn handle_attach(&mut self, request: AttachRequest) -> bool {
        let now = Instant::now();
        self.buffer.expire(now);
        let replay: Option<Vec<(u64, String)>> = self
            .buffer
            .replay_after(request.last_received)
            .map(|frames| frames.into_iter().map(|(seq, text)| (seq, text.to_owned())).collect());
        let Some(frames) = replay else {
            // 補不回來:把通道還給呼叫端,讓它開新 session;這個 session(與 `serve`)結束。
            let _ = request.reply.send(Err(Rejected {
                link: request.link,
                signal: request.signal,
            }));
            return false;
        };
        self.buffer.acknowledge(request.last_received);
        // 新通道取代舊的(舊的可能是還沒被發現斷掉的半開連線);舊的 signal 一丟掉,舊連線的 app_connection 就結束。
        self.link = Some(Attachment {
            link: request.link,
            _signal: request.signal,
        });
        self.detached_at = None;
        self.state.lock().expect("未中毒").detached_since = None;
        self.overflow_logged = false;
        self.receive.acknowledged(now);
        let _ = request.reply.send(Ok(()));
        if !self.send(Frame::ResumeReply(resume::reply_json(true, self.receive.last_received()))).await {
            self.detach();
            return true;
        }
        let replayed = frames.len();
        for (seq, text) in frames {
            if !self.send(Frame::Sequenced { seq, text }).await {
                self.detach();
                return true;
            }
        }
        self.log.record(&format!("relay app resumed: replayed {replayed} messages"));
        true
    }

    async fn handle_serve_output(&mut self, output: OutboundFrame) -> bool {
        match output {
            OutboundFrame::Text(text) => {
                let live = self.link.is_some().then(|| text.clone());
                let (seq, dropped) = self.buffer.push(text, Instant::now());
                if dropped > 0 {
                    self.note_overflow();
                }
                if let Some(text) = live
                    && !self.send(Frame::Sequenced { seq, text }).await
                {
                    self.detach();
                }
            }
            OutboundFrame::Ping => {
                if self.link.is_some() && !self.send(Frame::Ping).await {
                    self.detach();
                }
            }
            OutboundFrame::Close { code, reason } => {
                if self.link.is_some() && !self.send(Frame::Close { code, reason }).await {
                    self.detach();
                }
            }
        }
        true
    }

    fn note_overflow(&mut self) {
        if !std::mem::replace(&mut self.overflow_logged, true) {
            self.log.record("relay replay buffer dropped old messages");
        }
    }

    /// 回 false 表示 session 該結束。
    fn handle_link_frame(&mut self, frame: Option<Frame>) -> bool {
        match frame {
            None => self.detach(),
            Some(Frame::Sequenced { seq, text }) => {
                // 重複的框(序號已收過)會被丟掉,不需要佇列名額;缺口則一律斷開等接回。這兩種先處理,不能因為佇列滿而誤判成「主機忙」。
                match self.receive.classify(seq) {
                    Arrival::Duplicate => return true,
                    Arrival::Gap => {
                        self.log.record("relay app sequence gap");
                        self.detach();
                        return true;
                    }
                    Arrival::Deliver => {}
                }
                // 確定要交給 `serve` 才先確定佇列有位子,再記成「收到」:佇列滿時這則視為沒收到,
                // 接回時 `last_received_seq` 不含它,app 會重送,不會漏。
                let permit = match self.to_serve.clone().try_reserve_owned() {
                    Ok(permit) => permit,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        self.log.record("relay app detached: host is busy");
                        self.detach();
                        return true;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        self.log.record("relay session ended: serve finished");
                        return false;
                    }
                };
                let _ = self.receive.arrive(seq);
                let _ = permit.send(InboundFrame::Text(text));
            }
            Some(Frame::Ack(through)) => self.buffer.acknowledge(through),
            Some(Frame::Ping | Frame::Pong) => {
                let _ = self.to_serve.try_send(InboundFrame::Control);
            }
            Some(Frame::Close { .. }) => {
                // app 自己要結束:交給 `serve` 收尾,session 也結束。
                let _ = self.to_serve.try_send(InboundFrame::Close);
                return false;
            }
            // 協商之後只該有有序號的框:其他一律是格式錯誤,這條通道結束(session 留著等接回)。
            Some(
                Frame::Text(_)
                | Frame::Auth(_)
                | Frame::Resume(_)
                | Frame::ResumeUnsupported
                | Frame::ResumeReply(_)
                | Frame::PairingRequest(_)
                | Frame::PairingRequestInvalid(_)
                | Frame::PairingStatus(_)
                | Frame::PairingReveal(_),
            ) => {
                self.log.record("relay app sent an unexpected frame");
                self.detach();
            }
        }
        true
    }

    async fn on_tick(&mut self) -> bool {
        let now = Instant::now();
        if self.buffer.expire(now) > 0 {
            self.note_overflow();
        }
        match self.detached_at {
            Some(since) => {
                if now.saturating_duration_since(since) >= self.retention {
                    self.log.record("relay session expired");
                    return false;
                }
                // 等待期間沒有任何收到的框,`serve` 會以為 app 不見了:定時餵它。
                if now.saturating_duration_since(self.last_keepalive) >= KEEPALIVE_INTERVAL {
                    self.last_keepalive = now;
                    let _ = self.to_serve.try_send(InboundFrame::Control);
                }
            }
            None => {
                if self.receive.ack_due(now) {
                    if self.send(Frame::Ack(self.receive.last_received())).await {
                        self.receive.acknowledged(now);
                    } else {
                        self.detach();
                    }
                }
            }
        }
        true
    }

    /// session 結束:通道還連著就送一個 close(app 才知道要重新連),並把自己從登記表拿掉。
    async fn finish(mut self) {
        // 不再收新的指令;佇列裡還沒處理的接回請求把通道還給呼叫端(讓它開新 session),不能默默丟掉。
        self.commands.close();
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Attach(request) = command {
                let _ = request.reply.send(Err(Rejected {
                    link: request.link,
                    signal: request.signal,
                }));
            }
        }
        if let Some(mut attachment) = self.link {
            let _ = attachment.link.outgoing.try_send(Frame::Close {
                code: 1000,
                reason: String::new(),
            });
            let pumps = &mut attachment.link.pumps;
            let _ = tokio::time::timeout(CLOSE_FLUSH, async {
                // 寫的 task 送完 close 就結束。
                let _ = pumps.join_next().await;
            })
            .await;
        }
        let mut inner = self.registry.lock().expect("未中毒");
        if inner.sessions.get(&self.key).is_some_and(|entry| entry.generation == self.generation) {
            inner.sessions.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::task::JoinSet;

    use super::super::session::Pumped;
    use super::*;

    /// 測試用的通道:回傳通道本身,以及對端的收送兩頭(要留著,通道才不會被當成斷線)。
    fn link(hang_on_close: bool) -> (FrameLink, mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
        let (to_host, incoming) = mpsc::channel(8);
        let (outgoing, from_host) = mpsc::channel(8);
        let mut pumps = JoinSet::new();
        if hang_on_close {
            // 寫的 task 一直不結束:session 收尾時會卡在等它送完 close。
            pumps.spawn(std::future::pending::<Pumped>());
        }
        (
            FrameLink {
                incoming,
                outgoing,
                pumps,
                writer: None,
            },
            to_host,
            from_host,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn an_attach_that_arrives_while_the_session_is_finishing_is_handed_back_and_starts_a_new_session() {
        let directory = tempfile::tempdir().unwrap();
        let registry = SessionRegistry::new(ReplaySettings::default(), ServiceLog::under(directory.path()));
        let started = Arc::new(AtomicUsize::new(0));
        let accept: Accept = {
            let started = started.clone();
            Arc::new(move |channel: Channel, _token: Option<String>| {
                let first = started.fetch_add(1, Ordering::SeqCst) == 0;
                Box::pin(async move {
                    if first {
                        // 第一個 serve 馬上結束,session 隨之進入收尾。
                        drop(channel);
                    } else {
                        let _keep = channel;
                        std::future::pending::<()>().await;
                    }
                })
            })
        };
        let request = ResumeRequest {
            session_id: SessionId::from_bytes([7; 16]),
            last_received_seq: 0,
        };
        let (first_link, _first_in, _first_out) = link(true);
        let _first_signal = registry.attach("token".to_owned(), request, first_link, accept.clone()).await;
        // 讓 session 走到收尾(等寫的 task 送完 close,最多 `CLOSE_FLUSH`)。
        tokio::time::sleep(Duration::from_millis(10)).await;

        // 收尾期間又來一條同 session 的連線:不能被默默丟掉,要還給呼叫端開新 session。
        let (second_link, _second_in, _second_out) = link(false);
        let mut second_signal = registry.attach("token".to_owned(), request, second_link, accept).await;
        tokio::time::sleep(Duration::from_millis(10)).await;

        assert_eq!(started.load(Ordering::SeqCst), 2, "第二條連線開了新 session");
        assert!(
            matches!(second_signal.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "第二條連線還連著,沒有被丟掉"
        );
    }
}
