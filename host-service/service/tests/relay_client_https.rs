//! client 直接以 HTTPS 配對與連線:真的 TLS 接到行程內的主機服務;連線之後的操作在 `each_way!` 的測試。

use crate::support;

use std::time::Duration;

use purrdr_host_service::device_store::DeviceStore;
use purrdr_host_service::https;
use purrdr_relay_client::{Cancelled, ConnectionMethod, Credentials, Error, Pairing, Stage};
use purrdr_relay_wire::device_link::{LinkAddress, device_link};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

async fn host() -> RelayHost {
    RelayHost::start(
        FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await,
    )
    .await
}

/// 還留在主機上的 Laptop;待核准的也算。
fn names(store: &DeviceStore) -> Vec<String> {
    let devices = store.devices().unwrap();
    let here = devices
        .into_iter()
        .filter(|device| device.revoked_at.is_none() && device.name.starts_with("Laptop"));
    here.map(|device| device.name).collect()
}

async fn next(pairing: &mut Pairing) -> Result<Stage, Error> {
    loop {
        match within(pairing.next()).await.expect("先有結果才結束") {
            Ok(Stage::Connecting) => {}
            other => return other,
        }
    }
}

fn fingerprint(host: &RelayHost) -> String {
    https::tls_fingerprint(&host.service.state_path).unwrap().unwrap()
}

/// 帶主機公布的指紋、位址換成 `addresses` 的連結。
fn link_with(host: &RelayHost, addresses: &[&str]) -> String {
    let fingerprint = fingerprint(host);
    let addresses: Vec<LinkAddress> = addresses.iter().map(|address| LinkAddress::new(address, Some(&fingerprint)).unwrap()).collect();
    device_link("purrdr", &addresses, &host.service.pairing_code(false), None)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_with_a_fingerprint_joins_and_the_stored_credentials_connect_until_the_device_is_removed() {
    let host = host().await;
    let client = host.client_over_https();
    let link = host.link(&host.https_address(), &[]).await;
    let joined = host.approved(client.pair(&link, "Laptop").unwrap()).await;
    assert_eq!(joined.method(), ConnectionMethod::Https);
    assert_eq!(names(&host.service.store()), ["Laptop"]);

    let stored = Credentials::from_secret_string(&joined.to_secret_string()).unwrap();
    let connection = within(client.connect(&stored)).await.unwrap();
    assert!(!within(connection.chats()).await.unwrap().is_empty());
    assert_eq!(connection.host_id(), host.connect(Way::ThisComputer).await.host_id());
    within(connection.revoke()).await.unwrap();

    assert_eq!(within(client.connect(&joined)).await.err(), Some(Error::DeviceRevoked));
    within(client.revoke(&joined)).await.unwrap();
    assert!(!host.log().contains("device-token"), "{}", host.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_does_not_answer_is_passed_over_without_using_the_code() {
    let host = host().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let link = link_with(&host, &[&format!("https://{closed}"), &host.https_address()]);

    let joined = host.approved(host.client_over_https().pair(&link, "Laptop").unwrap()).await;

    within(host.client_over_https().connect(&joined)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_address_shows_the_fingerprint_the_host_shows_before_the_code_is_used() {
    let host = host().await;
    let typed = host.https_address().replace("https://", "");
    let mut pairing = host.client_over_https().pair_at(&typed, &host.service.pairing_code(false), "Laptop").unwrap();
    let Ok(Stage::ConfirmFingerprint { fingerprint: shown }) = next(&mut pairing).await else {
        panic!("應該先確認指紋");
    };
    assert_eq!(shown, fingerprint(&host));
    assert_eq!(names(&host.service.store()), Vec::<String>::new(), "還沒用配對碼");

    pairing.proceed();
    let joined = host.approved(pairing).await;

    within(host.client_over_https().connect(&joined)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_address_the_host_does_not_list_or_a_wrong_code_have_their_own_reasons() {
    let host = host().await;
    let client = host.client_over_https();
    let elsewhere = host.https_address().replace("127.0.0.1", "localhost");
    for (address, code, expected) in [
        (elsewhere, host.service.pairing_code(false), Error::AddressNotPublished),
        (host.https_address(), "AAAA-AAAA".to_owned(), Error::PairingCodeRefused),
    ] {
        let mut pairing = client.pair_at(&address, &code, "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::ConfirmFingerprint { .. })));
        pairing.proceed();
        assert_eq!(next(&mut pairing).await.err(), Some(expected));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_while_waiting_leaves_no_device_behind() {
    let host = host().await;
    let link = host.link(&host.https_address(), &[]).await;
    let mut pairing = host.client_over_https().pair(&link, "Laptop").unwrap();
    assert!(matches!(next(&mut pairing).await, Ok(Stage::WaitingForApproval { .. })));
    assert_eq!(names(&host.service.store()), ["Laptop"]);

    assert!(matches!(within(pairing.cancel()).await, Cancelled::Withdrawn));

    assert!(host.service.store().pending_approvals(std::time::SystemTime::now()).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_key_on_the_host_ends_the_connection_with_its_own_reason() {
    let host = host().await;
    let connection = host.connect(Way::Https).await;
    let link = link_with(&host, &[&host.https_address()]);
    let before = fingerprint(&host);

    https::rotate(&host.service.state_path).unwrap();
    assert_ne!(fingerprint(&host), before);
    host.follow_new_https_listener().await;

    let ended = within(async {
        loop {
            match connection.chats().await {
                Err(error) => break error,
                Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    });
    assert_eq!(ended.await, Error::CertificateChanged);
    let mut pairing = host.client_over_https().pair(&link, "Laptop").unwrap();
    assert_eq!(next(&mut pairing).await.err(), Some(Error::CertificateChanged));
}
