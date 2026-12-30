//! 以 client 查看與清除已配對裝置,並核准新裝置。對面是行程內真的主機服務,herdr 是假的。

use purrdr_relay_client::{DeviceTransport, Error, LastConnected, NewDevice, NewDeviceAnswer, NewDeviceChange, NewDeviceEnd, NewDevices, PairedDevice};
use serde_json::{Value, json};

use crate::relay_client_operations::herdr_with;
use crate::support::http_request;
use crate::support::relay_host::{RelayHost, Way, within};

fn named<'a>(devices: &'a [PairedDevice], name: &str) -> Option<&'a PairedDevice> {
    devices.iter().find(|device| device.name == name)
}

async fn a_device_keeps_its_id_when_renamed_and_can_be_removed_by_it(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let phone = host.service.pair_device("手機", false);
    let connection = host.connect(way).await;
    let id = named(&within(connection.paired_devices()).await.unwrap(), "手機").unwrap().id.clone();
    for secret in [&phone.device_token, &host.service.device_token] {
        assert!(!secret.contains(id.as_str()), "編號不是權杖的一部分");
    }

    host.service.store().rename(&phone.device.device_id, "改了名的手機").unwrap();
    let devices = within(connection.paired_devices()).await.unwrap();
    assert_eq!(named(&devices, "改了名的手機").unwrap().id, id);

    let this = devices.iter().find(|device| device.is_this_device).unwrap();
    assert_eq!(within(connection.remove_device_by_id(&this.id)).await, Err(Error::ThisDevice));
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.remove_device_by_id(&id)).await, Err(Error::ReadOnly));
    assert!(within(connection.paired_devices()).await.unwrap().iter().any(|device| device.id == id));

    assert_eq!(within(connection.remove_device_by_id(&id)).await, Ok(()));
    assert_eq!(within(connection.remove_device_by_id(&id)).await, Ok(()), "已經不在了");
    host.service.pair_device("改了名的手機", false);
    let devices = within(connection.paired_devices()).await.unwrap();
    assert_ne!(named(&devices, "改了名的手機").unwrap().id, id, "重新配對是新的一筆");
}

async fn paired_devices_are_listed_and_another_one_can_be_removed(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    host.service.pair_device("舊\u{202e}平板", true);
    let connection = host.connect(way).await;

    let devices = within(connection.paired_devices()).await.unwrap();
    let this: Vec<&PairedDevice> = devices.iter().filter(|device| device.is_this_device).collect();
    assert_eq!(this.len(), 1);
    let transport = match way {
        Way::Relay => DeviceTransport::Relay,
        Way::Https => DeviceTransport::Https,
        _ => DeviceTransport::Ssh,
    };
    assert_eq!(this[0].connected_by.as_deref(), Some([transport].as_slice()));
    assert!(matches!(this[0].last_connected, LastConnected::At(_)));
    let tablet = named(&devices, "舊平板").unwrap();
    assert_eq!(
        (tablet.is_read_only, &tablet.last_connected, tablet.connected_by.as_deref()),
        (true, &LastConnected::Never, Some([].as_slice()))
    );

    assert_eq!(within(connection.remove_device(this[0])).await, Err(Error::ThisDevice));
    assert_eq!(within(connection.remove_device(tablet)).await, Ok(()));
    assert_eq!(within(connection.remove_device(tablet)).await, Ok(()), "已經不在了");
    let left = within(connection.paired_devices()).await.unwrap();
    assert_eq!((left.len(), named(&left, "舊平板")), (devices.len() - 1, None));

    let watcher = host.connect_read_only(way).await;
    let seen = within(watcher.paired_devices()).await.unwrap();
    let another = seen.iter().find(|device| !device.is_this_device).unwrap();
    assert_eq!(within(watcher.remove_device(another)).await, Err(Error::ReadOnly));
}

/// 有新裝置要配對;回它畫面上的驗證碼。
async fn asks_to_join(host: &RelayHost, name: &str) -> String {
    let code = host.service.pairing_code(false);
    let body = json!({"pairing_code": code, "device_name": name, "device_approval": true});
    let (_, paired): (u16, Value) = http_request(&host.service, "POST", "/v1/pair", None, Some(body)).await;
    paired["approval"]["verification_code"].as_str().unwrap().to_owned()
}

fn wrong_code(code: &str) -> &'static str {
    if code == "000000" { "000001" } else { "000000" }
}

async fn next(devices: &mut NewDevices) -> NewDeviceChange {
    within(devices.next()).await.unwrap().unwrap()
}

async fn waiting(devices: &mut NewDevices) -> NewDevice {
    match next(devices).await {
        NewDeviceChange::Waiting(device) => device,
        change => panic!("應該有新裝置:{change:?}"),
    }
}

async fn a_new_device_is_let_in_only_with_the_code_it_shows(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    let mut devices = connection.new_devices();
    assert_eq!(next(&mut devices).await, NewDeviceChange::All(Vec::new()));

    let code = asks_to_join(&host, "新手機").await;
    let phone = waiting(&mut devices).await;
    assert_eq!((phone.name.as_str(), phone.is_read_only), ("新手機", false));
    assert!(phone.expires_at > phone.requested_at);
    let mut late = connection.new_devices();
    assert_eq!(next(&mut late).await, NewDeviceChange::All(vec![phone.clone()]), "晚一點才看也有");

    let wrong = wrong_code(&code);
    assert_eq!(within(connection.approve_new_device(&phone.id, wrong)).await, Ok(NewDeviceAnswer::WrongCode));
    assert!(named(&within(connection.paired_devices()).await.unwrap(), "新手機").is_none());
    assert_eq!(
        within(connection.approve_new_device(&phone.id, &format!(" {code} "))).await,
        Ok(NewDeviceAnswer::Done)
    );
    let approved = NewDeviceChange::Ended {
        id: phone.id.clone(),
        reason: NewDeviceEnd::Approved,
    };
    assert_eq!((next(&mut devices).await, next(&mut late).await), (approved.clone(), approved));
    assert!(named(&within(connection.paired_devices()).await.unwrap(), "新手機").is_some());
    assert_eq!(within(connection.deny_new_device(&phone.id)).await, Ok(NewDeviceAnswer::Ended));
}

async fn a_new_device_can_be_denied_and_too_many_wrong_codes_end_it(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    let mut devices = connection.new_devices();
    next(&mut devices).await;

    asks_to_join(&host, "不認識的手機").await;
    let stranger = waiting(&mut devices).await;
    assert_eq!(within(connection.deny_new_device(&stranger.id)).await, Ok(NewDeviceAnswer::Done));
    let denied = |device: &NewDevice| NewDeviceChange::Ended {
        id: device.id.clone(),
        reason: NewDeviceEnd::Denied,
    };
    assert_eq!(next(&mut devices).await, denied(&stranger));

    let code = asks_to_join(&host, "冒名的手機").await;
    let impostor = waiting(&mut devices).await;
    let wrong = wrong_code(&code);
    let mut answers = Vec::new();
    for _ in 0..5 {
        answers.push(within(connection.approve_new_device(&impostor.id, wrong)).await.unwrap());
    }
    let mut expected = vec![NewDeviceAnswer::WrongCode; 4];
    expected.push(NewDeviceAnswer::TooManyWrongCodes);
    assert_eq!(answers, expected);
    assert_eq!(next(&mut devices).await, denied(&impostor));
    assert_eq!(within(connection.approve_new_device(&impostor.id, &code)).await, Ok(NewDeviceAnswer::Ended));

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.new_devices().next()).await, Some(Err(Error::ReadOnly)));
    assert_eq!(within(watcher.deny_new_device(&impostor.id)).await, Err(Error::ReadOnly));
}

async fn a_new_device_that_came_while_disconnected_is_shown_after_reconnecting(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    let mut devices = connection.new_devices();
    next(&mut devices).await;
    let host = host.restart().await;
    asks_to_join(&host, "斷線時來的手機").await;

    let change = within(async {
        loop {
            match devices.next().await.unwrap() {
                Ok(NewDeviceChange::All(waiting)) if waiting.is_empty() => {}
                Ok(change) => return change,
                Err(_) => {}
            }
        }
    });
    let names = match change.await {
        NewDeviceChange::All(waiting) => waiting.into_iter().map(|device| device.name).collect(),
        NewDeviceChange::Waiting(device) => vec![device.name],
        change => panic!("{change:?}"),
    };
    assert_eq!(names, ["斷線時來的手機"]);
}

crate::each_way! {
    a_device_keeps_its_id_when_renamed_and_can_be_removed_by_it
    paired_devices_are_listed_and_another_one_can_be_removed
    a_new_device_is_let_in_only_with_the_code_it_shows
    a_new_device_can_be_denied_and_too_many_wrong_codes_end_it
    a_new_device_that_came_while_disconnected_is_shown_after_reconnecting
}
