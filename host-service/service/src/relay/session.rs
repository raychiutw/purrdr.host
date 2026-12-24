//! 一條連上中繼服務的連線上的工作(raychiutw/purrdr.host#219):
//! 收中繼服務的「app 連上／離開」通知，每個 app 連線各自一條位元組通道(`ByteChannel`)，交給握手層(`Handshake`，獨立的 task，互不影響)
//! 升級成主機服務協定的通道，再跑同一套主機服務協定(`connection::serve`)。正式的握手層是 `handshake::handshake`(ADR-0027);這裡也留著不加密的直通 `passthrough`(只給測試)。同時最多 `MAXIMUM_APPS` 個，資料以連線 id 區分。
//! 協定 ping 每 `PING_INTERVAL` 一次，連續 `MISSED_PONGS_LIMIT` 次沒回應就判定斷線。
//!
//! 中繼服務的線格式(purrdr.server 的 `relay/src/room.ts`):主機收到的 app 資料前面接 16 bytes 連線 id，送出時同樣用前綴指定對象;
//! 通知是 JSON 文字訊息 `{"type":"app","state":"up"|"down","id":"<32 位小寫 hex>","scope"?:"device"|"pairing"}`、`{"type":"dropped","reason","id"?}`。
//! 主機送二進位資料;文字訊息只給中繼服務的控制訊息(`app_keys` 清單,ADR-0032)。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{sink, stream};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use super::frame::Frame;
use super::handshake::{ERROR_DEVICE_LIMIT, ERROR_OVERLOADED, error_reply};
use super::link::{BoxFuture, RelayLink, WireIn, WireOut};
use super::pairing_code::HandshakeHash;
use super::pairing_wire::{FailureReason, PairingRequest, PairingStatus};
use super::resume::ResumeRequest;
use super::sessions::SessionRegistry;
use super::usage::UsageMeter;
use crate::service_log::ServiceLog;
use crate::transport::{Channel, ChannelClosed, InboundFrame, OutboundFrame};

/// 同時最多服務幾個 app(與後台、中繼服務一致，ADR-0019)。
pub const MAXIMUM_APPS: usize = 3;
/// 協定 ping 的間隔與判定斷線的連續未回應次數(ADR-0018、ADR-0019)。
pub const PING_INTERVAL: Duration = Duration::from_secs(20);
pub const MISSED_PONGS_LIMIT: u32 = 2;
/// 一條 app 連線從出現到完成握手與認證的上限。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

const CONNECTION_ID_BYTES: usize = 16;
type ConnectionId = [u8; CONNECTION_ID_BYTES];
/// 每條 app 連線待處理的密文數量;滿了就當成這條連線跟不上，丟掉它並明文告訴 app(`relay_overloaded`)。
const INBOUND_QUEUE: usize = 64;
/// 握手層(`handshake`)的收送框佇列與每條 app 連線轉送給中繼服務的佇列共用的大小。
pub(crate) const FRAME_QUEUE: usize = 32;
const OUTBOUND_QUEUE: usize = 128;
/// 送一則東西給中繼服務的寫端最多等多久;寫端卡住(佇列滿)超過這段就當成這條連線已死,
/// 不能讓主迴圈卡在送出而餓死 ping／pong 與名額清理。
const RELAY_SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// app 連線結束後,等佇列裡最後的框送完的上限。
const FORWARD_FLUSH: Duration = Duration::from_secs(5);

/// 加密通道建好後交給誰處理(正式是 `connection::serve`;測試可換成別的)。第二個參數是 app 在加密通道裡送來的裝置權杖。
pub type Accept = Arc<dyn Fn(Channel, Option<String>) -> BoxFuture<'static, ()> + Send + Sync>;

/// 配對請求(種類 11,ADR-0030)交給誰處理:拿到請求、這次握手的 handshake hash(驗證碼綁定它,ADR-0043)與這條連線(只准送種類 12)。正式是主機服務的配對處理;沒有就用 `refuse_pairing`。
pub type PairAccept = Arc<dyn Fn(Result<PairingRequest, FailureReason>, HandshakeHash, FrameLink) -> BoxFuture<'static, ()> + Send + Sync>;

/// 沒有配對處理端時的預設:回 `failed`／`pairing_unavailable` 後結束這條連線。
pub fn refuse_pairing() -> PairAccept {
    Arc::new(|_, _, link| {
        Box::pin(finish_pairing(
            link,
            PairingStatus::Failed {
                reason: FailureReason::PairingUnavailable,
                retry_after_ms: None,
            },
        ))
    })
}

/// 送出最後一則配對狀態(種類 12)並關閉這條連線:等寫的 task 把它送完才結束,否則 app 收不到。
pub async fn finish_pairing(link: FrameLink, status: PairingStatus) {
    deliver_pairing(link, status).await;
}

/// 同 `finish_pairing`,回傳是否全部交給中繼連線了。
pub(crate) async fn deliver_pairing(mut link: FrameLink, status: PairingStatus) -> bool {
    let _ = link.outgoing.send(Frame::PairingStatus(status)).await;
    let _ = link
        .outgoing
        .send(Frame::Close {
            code: 1000,
            reason: String::new(),
        })
        .await;
    // 要等「寫」的 task 送完:讀的 task 可能先因 app 離開而結束,不能以先結束的那個為準。
    let writer = link.writer;
    let pumps = &mut link.pumps;
    let written = tokio::time::timeout(FORWARD_FLUSH, async {
        while let Some(finished) = pumps.join_next_with_id().await {
            let (id, pumped) = match finished {
                Ok(finished) => finished,
                Err(error) => (error.id(), Pumped::Broken),
            };
            if writer.is_none_or(|writer| writer == id) {
                return pumped == Pumped::Closed;
            }
        }
        false
    });
    written.await.unwrap_or(false)
}

/// 收或送的 task 怎麼結束的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pumped {
    /// 連同關閉的框都送出去了。
    Closed,
    Broken,
}

pub struct SessionSettings {
    pub handshake: Handshake,
    pub accept: Accept,
    pub pair: PairAccept,
    pub log: ServiceLog,
    /// 支援接回的 app 的邏輯連線(ADR-0029),由監督者持有、跨越多次中繼連線存活。
    pub registry: SessionRegistry,
    /// 目前連線中的 app 數(給 `relay.status`)。
    pub apps: Arc<AtomicUsize>,
    /// 經中繼收送的訊息數。
    pub usage: UsageMeter,
}

/// 這條連線怎麼結束的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// 連線斷了(帶中繼服務的 close code，沒有就是直接斷線)。
    Closed(Option<u16>),
    /// 連續沒回應協定 ping。
    PingTimeout,
}

#[derive(Deserialize)]
struct Notice {
    #[serde(rename = "type")]
    kind: String,
    state: Option<String>,
    reason: Option<String>,
    id: Option<String>,
    /// app 連上的通知帶的金鑰用途(ADR-0032):`pairing` 是配對用 app 金鑰;舊中繼服務沒帶就當 `device`。
    scope: Option<String>,
}

struct App {
    inbound: mpsc::Sender<Vec<u8>>,
    /// 同一個連線 id 先後可能各有一條處理 task;task 結束時用世代確認放掉的是自己那一條。
    generation: u64,
}

/// 沒有被服務的連線(超過上限或跟不上),以及要回給它的明文錯誤碼與是否已回過。
struct Refusal {
    code: &'static str,
    replied: bool,
}

/// `run` 結束(不論正常或被取消)就把連線中的 app 數歸零:移除配對時整個 `run` 會被直接丟掉,不會走到函式尾端。
struct AppCountReset(Arc<AtomicUsize>);

impl Drop for AppCountReset {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// 跑到連線結束為止。
pub async fn run(mut link: RelayLink, settings: &SessionSettings) -> SessionEnd {
    let _reset = AppCountReset(settings.apps.clone());
    let (to_relay, mut from_apps) = mpsc::channel::<(ConnectionId, Vec<u8>)>(OUTBOUND_QUEUE);
    let mut tasks: JoinSet<()> = JoinSet::new();
    // task id → (連線 id, 世代):task 崩潰(JoinError)時也找得回是哪條連線,把名額放掉。
    let mut owners: HashMap<tokio::task::Id, (ConnectionId, u64)> = HashMap::new();
    let mut apps: HashMap<ConnectionId, App> = HashMap::new();
    let mut refused: HashMap<ConnectionId, Refusal> = HashMap::new();
    let mut generation = 0u64;
    let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut awaiting_pong = false;
    let mut missed_pongs = 0u32;

    let end = loop {
        tokio::select! {
            event = link.incoming.recv() => {
                let Some(event) = event else { break SessionEnd::Closed(None) };
                match event {
                    WireIn::Close(code) => break SessionEnd::Closed(code),
                    WireIn::Pong => {
                        awaiting_pong = false;
                        missed_pongs = 0;
                    }
                    WireIn::Text(text) => handle_notice(&text, &mut apps, &mut refused, (&mut tasks, &mut owners), &mut generation, &to_relay, settings),
                    WireIn::Binary(bytes) => {
                        settings.usage.record_received();
                        handle_data(&bytes, &mut apps, &mut refused, &to_relay, settings);
                    }
                }
                settings.apps.store(apps.len(), Ordering::Relaxed);
            }
            // 主機這邊已經服務完的連線(握手失敗、逾時、裝置被撤銷):名額馬上放掉,不用等中繼服務送 down。
            Some(joined) = tasks.join_next_with_id() => {
                let task = match &joined {
                    Ok((task, ())) => *task,
                    Err(error) => error.id(),
                };
                if let Some((id, finished)) = owners.remove(&task)
                    && apps.get(&id).is_some_and(|app| app.generation == finished)
                {
                    apps.remove(&id);
                }
                settings.apps.store(apps.len(), Ordering::Relaxed);
            }
            Some((id, bytes)) = from_apps.recv() => {
                let mut framed = Vec::with_capacity(CONNECTION_ID_BYTES + bytes.len());
                framed.extend_from_slice(&id);
                framed.extend_from_slice(&bytes);
                if !send_to_relay(&link.outgoing, WireOut::Binary(framed), &settings.usage).await {
                    break SessionEnd::Closed(None);
                }
            }
            _ = ping.tick() => {
                if awaiting_pong {
                    missed_pongs += 1;
                    if missed_pongs >= MISSED_PONGS_LIMIT {
                        break SessionEnd::PingTimeout;
                    }
                }
                awaiting_pong = true;
                settings.usage.flush();
                if !send_to_relay(&link.outgoing, WireOut::Ping, &settings.usage).await {
                    break SessionEnd::Closed(None);
                }
            }
        }
    };
    let _ = link.outgoing.try_send(WireOut::Close);
    settings.usage.flush();
    // tasks 隨函式結束被 abort。
    end
}

/// 送給中繼服務的寫端;寫端關了或卡住超過 `RELAY_SEND_TIMEOUT` 都回 false(這條連線視為已死)。資料與文字訊息送出才計入用量,ping 與關閉不算。
async fn send_to_relay(outgoing: &mpsc::Sender<WireOut>, message: WireOut, usage: &UsageMeter) -> bool {
    let billed = matches!(message, WireOut::Binary(_) | WireOut::Text(_));
    let sent = matches!(tokio::time::timeout(RELAY_SEND_TIMEOUT, outgoing.send(message)).await, Ok(Ok(())));
    if sent && billed {
        usage.record_sent();
    }
    sent
}

fn parse_id(text: &str) -> Option<ConnectionId> {
    if text.len() != CONNECTION_ID_BYTES * 2 || !text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut id = [0u8; CONNECTION_ID_BYTES];
    for (index, slot) in id.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(id)
}

fn handle_notice(
    text: &str,
    apps: &mut HashMap<ConnectionId, App>,
    refused: &mut HashMap<ConnectionId, Refusal>,
    (tasks, owners): (&mut JoinSet<()>, &mut HashMap<tokio::task::Id, (ConnectionId, u64)>),
    generation: &mut u64,
    to_relay: &mpsc::Sender<(ConnectionId, Vec<u8>)>,
    settings: &SessionSettings,
) {
    let Ok(notice) = serde_json::from_str::<Notice>(text) else { return };
    let Some(id) = notice.id.as_deref().and_then(parse_id) else { return };
    match (notice.kind.as_str(), notice.state.as_deref(), notice.reason.as_deref()) {
        ("app", Some("up"), _) => {
            if apps.contains_key(&id) {
                return;
            }
            if apps.len() >= MAXIMUM_APPS {
                settings.log.record("relay app connection refused: device limit reached");
                refused.insert(
                    id,
                    Refusal {
                        code: ERROR_DEVICE_LIMIT,
                        replied: false,
                    },
                );
                return;
            }
            *generation += 1;
            let this = *generation;
            let (inbound, inbound_queue) = mpsc::channel(INBOUND_QUEUE);
            apps.insert(id, App { inbound, generation: this });
            let (to_relay, handshake, accept, pair, log, registry) = (
                to_relay.clone(),
                settings.handshake.clone(),
                settings.accept.clone(),
                settings.pair.clone(),
                settings.log.clone(),
                settings.registry.clone(),
            );
            let pairing_only = notice.scope.as_deref() == Some("pairing");
            let handle = tasks.spawn(async move {
                app_connection(id, inbound_queue, to_relay, (handshake, pairing_only), (accept, pair), log, registry).await;
            });
            owners.insert(handle.id(), (id, this));
        }
        ("app", Some("down"), _) | ("dropped", _, Some("app_offline")) => {
            apps.remove(&id);
            refused.remove(&id);
        }
        _ => {}
    }
}

fn handle_data(
    bytes: &[u8],
    apps: &mut HashMap<ConnectionId, App>,
    refused: &mut HashMap<ConnectionId, Refusal>,
    to_relay: &mpsc::Sender<(ConnectionId, Vec<u8>)>,
    settings: &SessionSettings,
) {
    let Some((id, payload)) = bytes.split_first_chunk::<CONNECTION_ID_BYTES>() else {
        return;
    };
    if let Some(app) = apps.get(id) {
        if app.inbound.try_send(payload.to_vec()).is_err() {
            // 這條連線的處理跟不上或已經結束:丟掉它，不影響其他連線;明文告訴 app,它才知道要關掉重連。
            apps.remove(id);
            settings.log.record("relay app connection dropped: cannot keep up");
            refused.insert(
                *id,
                Refusal {
                    code: ERROR_OVERLOADED,
                    replied: false,
                },
            );
        } else {
            return;
        }
    }
    // 沒有被服務的連線(超過上限、跟不上):每條回一次明文錯誤。用 try_send,送出佇列滿時不能卡住整條連線的主迴圈。
    if let Some(refusal) = refused.get_mut(id)
        && !refusal.replied
        && to_relay.try_send((*id, error_reply(refusal.code, "connection is not served"))).is_ok()
    {
        refusal.replied = true;
    }
}

/// 一條 app 連線上的位元組通道(已去掉連線 id 前綴):`incoming` 結束代表 app 離開。
pub struct ByteChannel {
    pub incoming: mpsc::Receiver<Vec<u8>>,
    pub outgoing: mpsc::Sender<Vec<u8>>,
    /// 這條連線用配對用 app 金鑰進房間:握手後只能送配對請求(種類 11),送裝置權杖等其他訊息回 `failed`／`invalid_message` 後結束(ADR-0032)。
    pub pairing_only: bool,
}

/// 握手完成後的一條 app 連線。
pub enum Established {
    /// 舊 app(沒有接回請求):加密通道與裝置權杖;斷線就結束,行為與接回功能之前相同。
    Plain { channel: Channel, token: Option<String> },
    /// 配對請求(種類 11,ADR-0030):請求(格式壞掉的帶失敗原因,由配對處理端寫稽核並回 failed)與受限的連線(只准送種類 12),交給配對處理端。
    Pairing {
        request: Result<PairingRequest, FailureReason>,
        handshake_hash: HandshakeHash,
        link: FrameLink,
    },
    /// 支援接回的 app(權杖之後送了種類 6,ADR-0029):加密通道的原始框,交給 session 層做序號、補送與接回。
    Resumable { token: String, request: ResumeRequest, link: FrameLink },
}

/// 一條已握手的 Noise 通道上的原始框(已解密／待加密)。丟掉它,收與送的 task 一併結束。
pub struct FrameLink {
    pub incoming: mpsc::Receiver<Frame>,
    pub outgoing: mpsc::Sender<Frame>,
    pub(crate) pumps: JoinSet<Pumped>,
    /// 寫的 task 的 id;`finish_pairing` 要等它送完。None 代表以最先結束的 task 為準(測試替身)。
    pub(crate) writer: Option<tokio::task::Id>,
}

/// 握手層:把一條位元組通道升級成主機服務協定的通道與 app 送來的裝置權杖;握手失敗回 None(這條連線結束，不影響其他連線)。
/// 之後換成 suite 協商加 Noise NK;`HANDSHAKE_TIMEOUT` 由呼叫端套用。
pub type Handshake = Arc<dyn Fn(ByteChannel) -> BoxFuture<'static, Option<Established>> + Send + Sync>;

/// 不加密的直通(測試替身，**不可用於正式版**):第一則訊息是裝置權杖(UTF-8)，之後每則訊息就是一則 JSON 文字訊息。
pub fn passthrough() -> Handshake {
    Arc::new(|mut bytes: ByteChannel| {
        Box::pin(async move {
            let token = String::from_utf8(bytes.incoming.recv().await?).ok()?;
            let ByteChannel { incoming, outgoing, .. } = bytes;
            let channel = Channel {
                incoming: Box::pin(stream::unfold(incoming, |mut incoming| async move {
                    let text = String::from_utf8(incoming.recv().await?).ok()?;
                    Some((InboundFrame::Text(text), incoming))
                })),
                outgoing: Box::pin(sink::unfold(outgoing, |outgoing, frame: OutboundFrame| async move {
                    match frame {
                        OutboundFrame::Text(text) => outgoing.send(text.into_bytes()).await.map_err(|_| ChannelClosed)?,
                        OutboundFrame::Ping => {}
                        OutboundFrame::Close { .. } => return Err(ChannelClosed),
                    }
                    Ok::<_, ChannelClosed>(outgoing)
                })),
            };
            Some(Established::Plain { channel, token: Some(token) })
        }) as BoxFuture<'static, _>
    })
}

/// 一條 app 連線的全部生命週期:握手、跑主機服務協定。
async fn app_connection(
    id: ConnectionId,
    inbound: mpsc::Receiver<Vec<u8>>,
    to_relay: mpsc::Sender<(ConnectionId, Vec<u8>)>,
    (handshake, pairing_only): (Handshake, bool),
    (accept, pair): (Accept, PairAccept),
    log: ServiceLog,
    registry: SessionRegistry,
) {
    // 握手層的輸出轉成帶連線 id 的資料交給中繼服務。
    let (outgoing, mut outgoing_queue) = mpsc::channel::<Vec<u8>>(FRAME_QUEUE);
    let forward = tokio::spawn(async move {
        while let Some(bytes) = outgoing_queue.recv().await {
            if to_relay.send((id, bytes)).await.is_err() {
                break;
            }
        }
    });
    let established = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        handshake(ByteChannel {
            incoming: inbound,
            outgoing,
            pairing_only,
        }),
    )
    .await;
    let Ok(Some(established)) = established else {
        log.record("relay app handshake did not complete");
        // 握手層已把 `outgoing` 丟掉:等佇列裡最後的錯誤回覆送完再結束，直接 abort 會讓 app 收不到失敗原因。
        let _ = tokio::time::timeout(FORWARD_FLUSH, forward).await;
        return;
    };
    log.record("relay app connected");
    match established {
        Established::Plain { channel, token } => accept(channel, token).await,
        Established::Pairing { request, handshake_hash, link } => pair(request, handshake_hash, link).await,
        Established::Resumable { token, request, link } => {
            // 這條連線的生命週期就是通道連著的期間:通道斷了(或被新連線取代)就結束,名額隨之放掉;邏輯連線(`serve`)留在登記表等接回。
            let detached = registry.attach(token, request, link, accept).await;
            let _ = detached.await;
        }
    }
    log.record("relay app disconnected");
    // 處理端結束時佇列裡可能還有最後的框(最終配對狀態、close、錯誤回覆):丟掉送出端讓轉送 task 送完再結束,逾時才 abort。
    // `accept`／`pair` 已經把通道丟掉,這裡的 `outgoing` 副本只在握手層的物件裡,隨它一起被丟掉。
    let mut forward = forward;
    if tokio::time::timeout(FORWARD_FLUSH, &mut forward).await.is_err() {
        forward.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// 讀的 task 先結束(app 已離開)時,`finish_pairing` 仍要等寫的 task 把最終狀態與 close 送完。
    #[tokio::test]
    async fn finish_pairing_waits_for_the_writer_even_if_the_reader_ended_first() {
        let (outgoing, mut queue) = mpsc::channel::<Frame>(8);
        let (_to_host, incoming) = mpsc::channel::<Frame>(8);
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let mut pumps = JoinSet::new();
        let sink = delivered.clone();
        let writer = pumps
            .spawn(async move {
                while let Some(frame) = queue.recv().await {
                    // 模擬加密與送出要花一點時間。
                    for _ in 0..5 {
                        tokio::task::yield_now().await;
                    }
                    let closing = matches!(frame, Frame::Close { .. });
                    sink.lock().unwrap().push(frame);
                    if closing {
                        return Pumped::Closed;
                    }
                }
                Pumped::Broken
            })
            .id();
        // 讀的 task 馬上結束。
        pumps.spawn(async { Pumped::Broken });
        let link = FrameLink {
            incoming,
            outgoing,
            pumps,
            writer: Some(writer),
        };
        let status = PairingStatus::Failed {
            reason: FailureReason::PairingUnavailable,
            retry_after_ms: None,
        };
        assert!(deliver_pairing(link, status).await);
        let frames = delivered.lock().unwrap();
        assert_eq!(frames.len(), 2, "狀態與 close 都要送出: {frames:?}");
        assert!(matches!(frames[1], Frame::Close { .. }));
    }
}
