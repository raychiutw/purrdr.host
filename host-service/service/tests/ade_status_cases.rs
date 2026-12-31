//! `ade.status` 的共用案例(`protocol/ade-status-cases.json`):每種主機情況的狀態、能新增什麼與怎麼安裝。

use std::time::Duration;

use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::herdr_socket::{HerdrSocket, Platform};
use purrdr_host_service::orca::OrcaOptions;
use serde_json::{Value, json};

use crate::orca_installation::{create, on_a_host, orca_command};
use crate::support::fake_orca::FakeOrca;
use crate::support::{self, FakeHerdr, HANG_LIMIT, TestClient};

pub(crate) const CASES: &str = include_str!("../../../protocol/ade-status-cases.json");
pub(crate) const ORCA: &str = "Applications/Orca.app/Contents/Resources/bin/orca";

/// 案例檔裡每個情況在主機上的樣子。
pub(crate) struct Situation {
    pub has_herdr: bool,
    pub has_orca: bool,
    pub is_paired: bool,
    pub prepare: fn(&FakeOrca),
}

pub(crate) fn situation(name: &str) -> Situation {
    let (has_herdr, has_orca, is_paired): (bool, bool, bool) = match name {
        "only_herdr" => (true, false, false),
        "only_orca" => (false, true, true),
        "orca_not_paired" => (false, true, false),
        "neither" => (false, false, false),
        "both" | "bots_turned_off" | "orca_too_old" | "bots_unknown" | "plain_chats_turned_off" | "plain_chats_unsupported" => (true, true, true),
        other => panic!("這個情況沒有測試:{other}"),
    };
    let prepare: fn(&FakeOrca) = match name {
        "bots_turned_off" => |orca| orca.answers("bots.list", json!({ "bots": [], "botsEnabled": false })),
        "bots_unknown" => |orca| orca.refuse(Some("bots.list")),
        "orca_too_old" => |orca| {
            orca.set_status(|status| {
                let capabilities = status["capabilities"].as_array_mut().unwrap();
                capabilities.retain(|capability| !["bots.", "agent.launch."].iter().any(|prefix| capability.as_str().unwrap().starts_with(prefix)));
            });
        },
        "plain_chats_turned_off" => |orca| orca.set_status(|status| status["floatingWorkspaceEnabled"] = json!(false)),
        "plain_chats_unsupported" => |orca| orca.set_status(|status| _ = status.as_object_mut().unwrap().remove("floatingWorkspaceEnabled")),
        _ => |_| {},
    };
    Situation {
        has_herdr,
        has_orca,
        is_paired,
        prepare,
    }
}

async fn ades_in(situation: Situation, expected: &Value) -> Value {
    let orca = FakeOrca::start().await;
    (situation.prepare)(&orca);
    let computer = tempfile::tempdir().unwrap();
    if situation.has_orca {
        create(&computer.path().join(ORCA));
    }
    let herdr = FakeHerdr::start(vec![("ping", support::recorded("ping.ndjson"))]).await;
    let socket = match situation.has_herdr {
        true => herdr.socket.clone(),
        false => HerdrSocket::at_path(Platform::current(), "/nonexistent/herdr.sock"),
    };
    let options = OrcaOptions {
        poll: Duration::from_millis(20),
        installation: on_a_host("macos", computer.path()),
        ..OrcaOptions::default()
    };
    let no_herdr = HerdrCli::at_path("purrdr-test-no-such-herdr".into(), Vec::new());
    let service = support::start_service_with_orca_and_herdr_cli(socket, options, no_herdr).await;
    if situation.is_paired {
        orca_command(&service, "connect", &orca.link());
    }
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true});
    let welcome = client.request(hello).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("ade_creates")), "{welcome}");

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        let reply = client.request(json!({"type": "ade.status", "request_id": "ade"})).await;
        if reply["ades"] == *expected || tokio::time::Instant::now() >= deadline || !situation.is_paired {
            return reply["ades"].clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn each_situation_is_reported_as_in_the_shared_cases() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        assert_eq!(ades_in(situation(name), &case["ades"]).await, case["ades"], "{name}");
    }
}
