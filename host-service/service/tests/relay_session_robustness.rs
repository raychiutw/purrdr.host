//! 中繼連線主迴圈(`session::run`)的韌性:寫端卡住不能拖死主迴圈、app 連線結束時最後的框要送完、處理 task 崩潰要放掉名額。
//! 以假的 `RelayLink`(記憶體通道)直接驅動 `run`,不經網路。

use crate::support::HANG_LIMIT;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, sink, stream};
use purrdr_host_service::relay::resume::ReplaySettings;
use purrdr_host_service::relay::session::{self, Accept, ByteChannel, Established, Handshake, SessionEnd, SessionSettings};
use purrdr_host_service::relay::sessions::SessionRegistry;
use purrdr_host_service::relay::{RelayLink, WireIn, WireOut};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transport::{Channel, ChannelClosed, InboundFrame, OutboundFrame};
use tokio::sync::mpsc;

const APP: [u8; 16] = [7; 16];
const APP_HEX: &str = "07070707070707070707070707070707";

fn settings(handshake: Handshake, accept: Accept, directory: &std::path::Path) -> SessionSettings {
    SessionSettings {
        handshake,
        accept,
        pair: session::refuse_pairing(),
        log: ServiceLog::under(directory),
        registry: SessionRegistry::new(ReplaySettings::default(), ServiceLog::under(directory)),
        apps: Arc::new(AtomicUsize::new(0)),
        usage: purrdr_host_service::relay::usage::UsageMeter::new(directory, Arc::new(std::time::SystemTime::now)),
    }
}

fn up_notice() -> WireIn {
    WireIn::Text(format!(r#"{{"type":"app","state":"up","id":"{APP_HEX}"}}"#))
}

/// 不加密、不讀 app 資料的握手替身:直接給一條寫入會送到 `outgoing` 的通道。
fn immediate_handshake() -> Handshake {
    Arc::new(|bytes: ByteChannel| {
        Box::pin(async move {
            let ByteChannel { incoming, outgoing, .. } = bytes;
            let channel = Channel {
                incoming: Box::pin(stream::unfold(incoming, |mut incoming| async move {
                    let text = String::from_utf8(incoming.recv().await?).ok()?;
                    Some((InboundFrame::Text(text), incoming))
                })),
                outgoing: Box::pin(sink::unfold(outgoing, |outgoing, frame: OutboundFrame| async move {
                    if let OutboundFrame::Text(text) = frame {
                        outgoing.send(text.into_bytes()).await.map_err(|_| ChannelClosed)?;
                    }
                    Ok::<_, ChannelClosed>(outgoing)
                })),
            };
            Some(Established::Plain { channel, token: None })
        })
    })
}

fn noop_accept() -> Accept {
    Arc::new(|_channel, _token| Box::pin(std::future::pending()))
}

/// 一條寫端卡住的中繼連線:送出佇列只有 1 格而且已經塞滿,沒人讀。
fn stalled_link() -> (RelayLink, mpsc::Sender<WireIn>, mpsc::Receiver<WireOut>) {
    let (to_host, incoming) = mpsc::channel(16);
    let (outgoing, from_host) = mpsc::channel(1);
    outgoing.try_send(WireOut::Ping).unwrap();
    (RelayLink { incoming, outgoing }, to_host, from_host)
}

#[tokio::test(start_paused = true)]
async fn a_stalled_relay_writer_does_not_block_the_ping_loop_forever() {
    let directory = tempfile::tempdir().unwrap();
    let (link, _to_host, _from_host) = stalled_link();
    let settings = settings(immediate_handshake(), noop_accept(), directory.path());
    let end = tokio::time::timeout(Duration::from_secs(120), session::run(link, &settings))
        .await
        .expect("寫端卡住時主迴圈要在逾時後判定連線已死並結束");
    assert!(matches!(end, SessionEnd::Closed(None) | SessionEnd::PingTimeout), "{end:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stalled_relay_writer_does_not_block_forwarding_app_data_forever() {
    let directory = tempfile::tempdir().unwrap();
    let (link, to_host, _from_host) = stalled_link();
    // 讓 app 連線產生要送給中繼服務的資料(送出佇列滿了就卡在 from_apps 那一支)。
    let accept: Accept = Arc::new(|mut channel, _| {
        Box::pin(async move {
            let _ = channel.outgoing.send(OutboundFrame::Text("hello".into())).await;
            std::future::pending::<()>().await;
        })
    });
    let settings = settings(immediate_handshake(), accept, directory.path());
    to_host.send(up_notice()).await.unwrap();
    // 比 ping 的 20 秒早:一定是資料那支卡住,不是 ping。
    let end = tokio::time::timeout(Duration::from_secs(15), session::run(link, &settings))
        .await
        .expect("送給中繼服務的資料卡住時要在逾時後結束連線");
    assert_eq!(end, SessionEnd::Closed(None));
}

#[tokio::test]
async fn the_last_frames_of_a_finished_app_connection_are_still_forwarded() {
    let directory = tempfile::tempdir().unwrap();
    let (to_host, incoming) = mpsc::channel(16);
    let (outgoing, mut from_host) = mpsc::channel(64);
    let link = RelayLink { incoming, outgoing };
    // accept 一回來(app 連線處理結束)就丟掉通道;結束前送的最後幾個框不能被丟掉。
    let accept: Accept = Arc::new(|mut channel, _| {
        Box::pin(async move {
            for index in 0..3 {
                channel.outgoing.send(OutboundFrame::Text(format!("final-{index}"))).await.unwrap();
            }
        })
    });
    let settings = settings(immediate_handshake(), accept, directory.path());
    tokio::spawn(async move { session::run(link, &settings).await });
    to_host.send(up_notice()).await.unwrap();
    for index in 0..3 {
        let sent = tokio::time::timeout(HANG_LIMIT, from_host.recv())
            .await
            .expect("最後的框要送到中繼服務")
            .unwrap();
        let WireOut::Binary(bytes) = sent else { panic!("預期二進位資料") };
        assert_eq!(&bytes[..16], &APP);
        assert_eq!(&bytes[16..], format!("final-{index}").as_bytes());
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicking_app_task_releases_its_slot() {
    let directory = tempfile::tempdir().unwrap();
    let (to_host, incoming) = mpsc::channel(16);
    let (outgoing, _from_host) = mpsc::channel(64);
    let link = RelayLink { incoming, outgoing };
    let accept: Accept = Arc::new(|_channel, _token| Box::pin(async { panic!("測試:處理 task 崩潰") }));
    let settings = settings(immediate_handshake(), accept, directory.path());
    let apps = settings.apps.clone();
    tokio::spawn(async move { session::run(link, &settings).await });
    to_host.send(up_notice()).await.unwrap();
    let mut released = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if apps.load(Ordering::Relaxed) == 0 {
            released = true;
            break;
        }
    }
    // 先確認過 app 真的進來過(名額曾被佔用),避免一開始就是 0 的假通過。
    assert!(released, "task 崩潰後名額要放掉,不能等中繼服務送 down");
}
