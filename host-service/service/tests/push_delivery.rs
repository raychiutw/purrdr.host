//! 推播送出的共同行為(raychiutw/purrdr.host#139):每則帶到期時間、舊後台不認得時照常送達、410 只刪被撤銷的那組。
//! 以假後台(本機 HTTP)與暫存家目錄驗證;用量通知與更新事件走同一條送出路徑。

use crate::install_support;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use install_support::push_backend::FakePushBackend;
use purrdr_host_service::protocol::PlanUsagePeriodKind;
use purrdr_host_service::update::{UpdateEvent, Version};
use purrdr_host_service::update_push::{HttpPushTransport, UpdateEventPush};
use purrdr_host_service::usage_push::{Reading, UsageAgent, UsageNotifier};
use serde_json::{Value, json};
use tempfile::TempDir;

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn pair(home: &Path, device: &str, endpoint: &str, key: &str) {
    let directory = home.join(".purrdr").join(format!("push-{device}"));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("pairing"), format!("purrdr-push 1\nendpoint={endpoint}\nkey={key}\n")).unwrap();
}

fn usage_reading() -> Vec<Reading> {
    vec![Reading {
        agent: UsageAgent::Claude,
        group: None,
        kind: PlanUsagePeriodKind::FiveHour,
        used_percentage: 81.0,
        resets_at: Some(1_000),
    }]
}

fn now_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn expires_at(body: &Value) -> u64 {
    body["expiresAt"].as_u64().unwrap_or_else(|| panic!("沒有 expiresAt:{body}"))
}

fn send_usage(home: &Path) {
    UsageNotifier::new().notify(home, &mut HttpPushTransport::default(), &usage_reading());
}

fn send_update_event(home: &Path) {
    let mut transport = HttpPushTransport::default();
    UpdateEventPush::new(home, &mut transport).send(&UpdateEvent::Updated("0.5.1".parse::<Version>().unwrap()));
}

#[test]
fn usage_push_carries_an_expiry_within_the_backend_queue_limit() {
    let home = TempDir::new().unwrap();
    let backend = FakePushBackend::start();
    pair(home.path(), "phone", &backend.endpoint(), KEY);
    let before = now_seconds();

    send_usage(home.path());

    let bodies = backend.bodies_with_expiry();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let expiry = expires_at(&bodies[0]);
    assert!(
        expiry > before && expiry <= now_seconds() + 3600,
        "到期要在現在之後、佇列上限 1 小時內:{expiry}"
    );
}

#[test]
fn update_event_carries_an_expiry_within_the_backend_queue_limit() {
    let home = TempDir::new().unwrap();
    let backend = FakePushBackend::start();
    pair(home.path(), "phone", &backend.endpoint(), KEY);
    let before = now_seconds();

    send_update_event(home.path());

    let bodies = backend.bodies_with_expiry();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let expiry = expires_at(&bodies[0]);
    assert!(expiry > before && expiry <= now_seconds() + 3600, "{expiry}");
}

#[test]
fn a_legacy_backend_that_rejects_expires_at_still_receives_the_push_without_it() {
    let home = TempDir::new().unwrap();
    let backend = FakePushBackend::start();
    backend.reject_expires_at();
    pair(home.path(), "phone", &backend.endpoint(), KEY);

    send_usage(home.path());

    assert_eq!(
        backend.bodies_with_expiry(),
        vec![json!({"key": KEY, "status": "usage", "agent": "claude", "threshold": 80, "resetsAt": 1000})]
    );
    let rejected = backend.rejected_bodies();
    assert_eq!(rejected.len(), 1, "先帶 expiresAt 試一次");
    let mut rejected_without_expiry = rejected[0].clone();
    rejected_without_expiry.as_object_mut().unwrap().remove("expiresAt");
    assert_eq!(rejected_without_expiry, backend.bodies()[0], "重送與原本只差 expiresAt，去重身分相同");
    assert!(home.path().join(".purrdr/push-phone/pairing").is_file(), "400 不是撤銷，不刪配對");
}

#[test]
fn once_a_backend_rejected_expires_at_later_pushes_do_not_try_it_again() {
    let home = TempDir::new().unwrap();
    let backend = FakePushBackend::start();
    backend.reject_expires_at();
    pair(home.path(), "phone", &backend.endpoint(), KEY);

    send_usage(home.path());
    send_update_event(home.path());

    assert_eq!(backend.bodies().len(), 2);
    assert_eq!(backend.rejected_bodies().len(), 1, "第二則直接不帶 expiresAt");
}

#[test]
fn a_resent_push_has_the_same_dedup_identity() {
    let home = TempDir::new().unwrap();
    let backend = FakePushBackend::start();
    pair(home.path(), "phone", &backend.endpoint(), KEY);
    backend.respond_to_key(KEY, 503);

    send_usage(home.path());
    backend.respond_to_key(KEY, 200);
    send_usage(home.path());

    let bodies = backend.bodies();
    assert_eq!(bodies.len(), 2, "第一次失敗後重送");
    assert_eq!(bodies[0], bodies[1], "去重身分(除到期時間外的本文)相同");
}

#[test]
fn a_revoked_pairing_is_removed_for_every_kind_of_push_and_others_are_kept() {
    for send in [send_usage as fn(&Path), send_update_event] {
        let home = TempDir::new().unwrap();
        let backend = FakePushBackend::start();
        pair(home.path(), "phone", &backend.endpoint(), KEY);
        pair(home.path(), "tablet", &backend.endpoint(), OTHER_KEY);
        backend.respond_to_key(KEY, 410);

        send(home.path());

        assert!(!home.path().join(".purrdr/push-phone").exists());
        assert!(home.path().join(".purrdr/push-tablet/pairing").is_file());
    }
}
