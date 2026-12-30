//! 已加入的裝置以 client 換一份經中繼連線的憑證。對面是行程內真的主機服務,中繼是假的。

use purrdr_relay_client::{ConnectionMethod, Credentials, DeviceTransport, Error};
use serde_json::Value;

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

fn app_key(credentials: &Credentials) -> String {
    let stored: Value = serde_json::from_str(&credentials.to_secret_string()).unwrap();
    stored["app_key"].as_str().unwrap().to_owned()
}

async fn a_joined_device_also_connects_through_the_relay_without_pairing_again(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    let devices = within(connection.paired_devices()).await.unwrap().len();
    let issued = within(connection.relay_credentials()).await;
    if way == Way::Relay {
        assert_eq!(issued.unwrap_err(), Error::NotThroughRelay);
        assert!(within(connection.paired_devices()).await.is_ok(), "正在用的金鑰沒有換掉");
        return;
    }

    let credentials = Credentials::from_secret_string(&issued.unwrap().to_secret_string()).unwrap();
    assert_eq!(credentials.method(), ConnectionMethod::Relay);
    host.wait_until_relay_knows(&app_key(&credentials), true).await;
    let through_relay = within(host.client_over_relay().connect(&credentials)).await.unwrap();

    assert_eq!(through_relay.host_id(), connection.host_id());
    let seen = within(through_relay.paired_devices()).await.unwrap();
    assert_eq!(seen.len(), devices, "還是同一台裝置");
    let this = seen.iter().find(|device| device.is_this_device).unwrap();
    let transports = this.connected_by.as_ref().unwrap();
    assert!(transports.contains(&DeviceTransport::Relay) && transports.len() == 2, "{transports:?}");
}

async fn each_time_the_previous_credentials_stop_working_and_nothing_tells_the_keys(way: Way) {
    if way == Way::Relay {
        return;
    }
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    let first = within(connection.relay_credentials()).await.unwrap();
    let second = within(connection.relay_credentials()).await.unwrap();

    assert_ne!(app_key(&first), app_key(&second));
    host.wait_until_relay_knows(&app_key(&second), true).await;
    let client = host.client_over_relay();
    assert_eq!(within(client.connect(&first)).await.unwrap_err(), Error::AccessRefused);
    let through_relay = within(client.connect(&second)).await.unwrap();
    assert!(within(connection.paired_devices()).await.is_ok(), "原本的連線方式不受影響");

    let written = format!(
        "{second:?}{through_relay:?}{connection:?}{}{}{}",
        host.log(),
        host.service.audit_log(),
        host.service.stored_files()
    );
    for secret in [app_key(&first), app_key(&second), second.device_token().to_owned()] {
        assert!(!written.contains(&secret));
    }
}

async fn a_read_only_device_and_a_host_without_a_relay_are_told_apart(way: Way) {
    if way == Way::Relay {
        return;
    }
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.relay_credentials()).await.unwrap_err(), Error::ReadOnly);
    let connection = host.connect(way).await;
    host.forget_relay();
    assert_eq!(within(connection.relay_credentials()).await.unwrap_err(), Error::RelayNotConfigured);
    assert!(!host.service.stored_files().contains("app_key_sha256"), "都沒有核發金鑰");
}

crate::each_way! {
    a_joined_device_also_connects_through_the_relay_without_pairing_again
    each_time_the_previous_credentials_stop_working_and_nothing_tells_the_keys
    a_read_only_device_and_a_host_without_a_relay_are_told_apart
}
