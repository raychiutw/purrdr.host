//! 直接連線的收送量,對面是行程內真的主機服務。經中繼的在 client 自己的測試裡,那裡有真的 WebSocket。

use std::time::Duration;

use purrdr_relay_client::RelayQuota;

use crate::relay_client_file_management::Disk;
use crate::support::relay_host::{Way, within};

const SIZE: usize = 1_200_000;
/// 內容以 base64 放在訊息裡。
const CARRIED: u64 = SIZE as u64 / 3 * 4;
const SMALL: u64 = 100_000;

async fn traffic_counts_transfers_and_keeps_adding_up_after_a_drop(way: Way) {
    let here = Disk::with(&[]);
    let there = Disk::with(&["to/kept.txt"]);
    std::fs::write(here.home.join("photo.png"), vec![7; SIZE]).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let meter = connection.traffic_meter();
    let (photo, to) = (here.home.join("photo.png"), there.path("to"));

    let before = connection.traffic();
    let uploaded = within(connection.upload_to(&to, &photo, RelayQuota::Ask, None, |_| ())).await.unwrap();
    within(async {
        while connection.traffic().sent < before.sent + CARRIED {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let after_upload = connection.traffic();
    let (received, sent) = (after_upload.received - before.received, after_upload.sent - before.sent);
    assert!((CARRIED..CARRIED + SMALL).contains(&sent) && received < SMALL, "收到 {received} 送出 {sent}");

    host.drop_client().await;
    within(connection.download_to(&here.outside, &uploaded.path, RelayQuota::Ask, |_| ()))
        .await
        .unwrap();
    let after_download = connection.traffic();
    let (received, sent) = (after_download.received - after_upload.received, after_download.sent - after_upload.sent);
    assert!(
        (CARRIED..CARRIED + SMALL).contains(&received) && 0 < sent && sent < SMALL,
        "收到 {received} 送出 {sent}"
    );

    within(connection.close()).await;
    let last = meter.read();
    assert!(last.received >= after_download.received && last.sent >= after_download.sent);
}

crate::each_way!(@ on_this_computer ThisComputer traffic_counts_transfers_and_keeps_adding_up_after_a_drop);
crate::each_way!(@ over_https Https traffic_counts_transfers_and_keeps_adding_up_after_a_drop);
#[cfg(unix)]
crate::each_way!(@ over_ssh Ssh traffic_counts_transfers_and_keeps_adding_up_after_a_drop);
