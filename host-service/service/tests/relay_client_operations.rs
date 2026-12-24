//! 中繼 client 連上之後的操作:只用 client 的公開介面,對面是行程內真的主機服務加假中繼,herdr 是假的。

use crate::support;

use purrdr_relay_client::Capability;
use support::relay_host::{RelayHost, within};
use support::{FakeHerdr, recorded};

async fn recorded_herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await
}

#[tokio::test]
async fn a_connection_tells_what_the_host_supports_and_whether_the_device_is_read_only() {
    let host = RelayHost::start(recorded_herdr().await).await;

    let full = host.connect().await;
    let read_only = host.connect_read_only().await;

    assert!(!full.is_read_only());
    assert!(read_only.is_read_only());
    for capability in [
        Capability::Conversations,
        Capability::Stop,
        Capability::Approvals,
        Capability::DenyReason,
        Capability::Questions,
        Capability::ScreenRequests,
        Capability::TerminalReplay,
    ] {
        assert!(full.supports(capability), "{capability:?}");
    }
    within(full.close()).await;
}
