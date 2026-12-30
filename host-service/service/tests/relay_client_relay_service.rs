//! 以 client 讀取主機使用中繼的情形,並產生主機看得懂的設定碼。部署到 Cloudflare 的測試在 `relay-client/src/relay_service/tests.rs`。

use purrdr_host_service::relay::setup_code;
use purrdr_relay_client::{HostRelayState, RelaySetupCode};

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

async fn what_a_host_sent_through_the_relay_today_can_be_read(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "idle")]).await).await;
    let connection = host.connect_read_only(way).await;

    let relay = within(connection.relay()).await.unwrap();

    assert_eq!((relay.state, relay.is_out_of_quota), (HostRelayState::Connected, false));
    let usage = relay.usage.unwrap();
    assert_eq!(usage.date.len(), "2026-12-30".len());
    if matches!(way, Way::Relay) {
        assert_eq!(relay.connected_devices, 1);
        assert!(usage.received > 0 && usage.sent > 0, "{usage:?}");
    } else {
        assert_eq!((relay.connected_devices, usage.received), (0, 0));
    }
    assert_eq!(usage.messages(), usage.received + usage.sent);
}

crate::each_way! {
    what_a_host_sent_through_the_relay_today_can_be_read
}

#[test]
fn hosts_understand_the_setup_code() {
    let address = "https://purrdr-relay.purrdr-demo1234.workers.dev";
    let code = RelaySetupCode::new(address).unwrap();
    assert_eq!(setup_code::parse(&code.to_secret_string()).unwrap().relay_url, address);
}
