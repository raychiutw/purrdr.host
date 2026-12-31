//! 以 client 讀取主機上每個 ADE 的狀態、版本與能新增什麼。對面是行程內真的主機服務,herdr 與 Orca 是假的。

use crate::support;

use std::path::Path;
use std::time::Duration;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::Unavailable;
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::herdr_socket::{HerdrSocket, Platform};
use purrdr_host_service::orca::OrcaOptions;
use purrdr_relay_client::{Ade, AdeCreation, AdeSetup, AdeState, CannotCreateReason, Connection, CreatableKind};
use serde_json::Value;
use support::fake_orca::FakeOrca;
use support::memory_source::MemorySource;
use support::relay_host::{RelayHost, Way, within};
use tempfile::TempDir;

use crate::ade_status_cases::{CASES, ORCA, Situation, situation};
use crate::orca_installation::{create, on_a_host, orca_command};
use crate::relay_client_new_chat::{herdr_with, snapshot};

fn install_orca(computer: &TempDir) {
    create(&computer.path().join(ORCA));
}

async fn host_on(computer: &TempDir, configure: impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static) -> RelayHost {
    let root = computer.path().to_owned();
    let options = move || OrcaOptions {
        poll: Duration::from_millis(20),
        installation: on_a_host("macos", Path::new(&root)),
        ..OrcaOptions::default()
    };
    RelayHost::start_with(herdr_with(snapshot(&[])).await, move |config| {
        configure(HostServiceConfig { orca: options(), ..config })
    })
    .await
}

async fn ades_until(connection: &Connection, expected: impl Fn(&[Ade]) -> bool) -> Vec<Ade> {
    within(async {
        loop {
            let ades = connection.ades().await.unwrap();
            if expected(&ades) {
                return ades;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

fn states(ades: &[Ade]) -> Vec<(&str, AdeState)> {
    ades.iter().map(|ade| (ade.id.as_str(), ade.state)).collect()
}

async fn the_ades_of_the_host_are_listed_again_each_time(way: Way) {
    let computer = tempfile::tempdir().unwrap();
    let orca = FakeOrca::start().await;
    let host = host_on(&computer, |config| config).await;
    let connection = host.connect_read_only(way).await;
    let herdr = ("herdr", AdeState::Available);

    let only_herdr = within(connection.ades()).await.unwrap();
    assert_eq!(states(&only_herdr), [herdr, ("orca", AdeState::NotInstalled)]);
    assert_eq!((only_herdr[0].name.as_str(), only_herdr[0].version.as_deref()), ("herdr", Some("0.9.5")));
    assert_eq!((only_herdr[1].name.as_str(), only_herdr[1].version.as_deref()), ("Orca", None));

    assert!(only_herdr.iter().all(|ade| ade.pairing_commands.is_none()));

    install_orca(&computer);
    let unpaired = within(connection.ades()).await.unwrap();
    assert_eq!(states(&unpaired), [herdr, ("orca", AdeState::NotPaired)]);
    assert_eq!(
        commands(&unpaired),
        [None, Some(("orca pair --mobile --address 127.0.0.1", "purrdr orca connect"))]
    );

    orca_command(&host.service, "connect", &orca.link());
    let both = ades_until(&connection, |ades| ades[1].state == AdeState::Available).await;
    assert_eq!((both[0].state, both[1].version.as_deref()), (AdeState::Available, Some("1.4.319")));
    assert_eq!(commands(&both), [None, None]);
}

fn commands(ades: &[Ade]) -> Vec<Option<(&str, &str)>> {
    let shown = ades.iter().map(|ade| ade.pairing_commands.as_ref());
    shown
        .map(|commands| commands.map(|commands| (commands.create_link.as_str(), commands.connect.as_str())))
        .collect()
}

async fn a_tool_of_any_name_brings_its_own_pairing_commands(way: Way) {
    let nestor = MemorySource::new("nestor", "Nestor", vec![]);
    nestor.is_paired_with("nest link --local", "purrdr nestor connect");
    let quill = MemorySource::new("quill", "Quill", vec![]);
    let sources = [nestor.clone(), quill.clone()];
    let configure = move |config| HostServiceConfig {
        agent_sources: sources.iter().map(|source| source.clone() as _).collect(),
        ..config
    };
    let host = RelayHost::start_with(herdr_with(snapshot(&[])).await, configure).await;
    let connection = host.connect_read_only(way).await;
    for (why, state, expected) in [
        (
            Unavailable::ReconnectRequired,
            AdeState::ReconnectRequired,
            Some(("nest link --local", "purrdr nestor connect")),
        ),
        (Unavailable::NotRunning, AdeState::NotRunning, None),
        (Unavailable::UnsupportedVersion, AdeState::UnsupportedVersion, None),
    ] {
        nestor.unavailable(why);
        quill.unavailable(why);
        let ades = ades_until(&connection, |ades| ades.iter().filter(|ade| ade.state == state).count() == 2).await;
        let named = |name: &str| commands(&ades)[ades.iter().position(|ade| ade.id.as_str() == name).unwrap()];
        assert_eq!((named("nestor"), named("quill")), (expected, None), "{state:?}");
    }
}

fn expected_kind(kind: &Value) -> CreatableKind {
    match kind.as_str().unwrap() {
        "chat" => CreatableKind::Chat,
        "project" => CreatableKind::Project,
        "bot" => CreatableKind::Bot,
        "bot_group" => CreatableKind::BotGroup,
        other => panic!("{other}"),
    }
}

fn expected_refusal(refusal: &Value) -> (CreatableKind, CannotCreateReason) {
    let reason = match refusal["reason"].as_str().unwrap() {
        "turned_off" => CannotCreateReason::TurnedOff,
        "outdated" => CannotCreateReason::Outdated,
        "unknown" => CannotCreateReason::Unknown,
        other => panic!("{other}"),
    };
    (expected_kind(&refusal["kind"]), reason)
}

fn expected_setup(setup: &Value) -> AdeSetup {
    match setup.as_str().unwrap() {
        "not_needed" => AdeSetup::NotNeeded,
        "by_purrdr" => AdeSetup::ByPurrdr,
        "manual" => AdeSetup::Manual,
        other => panic!("{other}"),
    }
}

type Shown = (String, Vec<CreatableKind>, Vec<(CreatableKind, CannotCreateReason)>, AdeSetup);

fn expected_in(case: &Value) -> Vec<Shown> {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let ades = list(&case["ades"]);
    let shown = ades.iter().map(|ade| {
        (
            ade["id"].as_str().unwrap().to_owned(),
            list(&ade["creates"]).iter().map(expected_kind).collect(),
            list(&ade["cannot_create"]).iter().map(expected_refusal).collect(),
            expected_setup(&ade["setup"]),
        )
    });
    shown.collect()
}

fn shown(ades: &[AdeCreation]) -> Vec<Shown> {
    let shown = ades.iter().map(|each| {
        let refused = each.cannot_create.iter().map(|refused| (refused.kind, refused.reason));
        (each.ade.id.as_str().to_owned(), each.creates.clone(), refused.collect(), each.setup)
    });
    shown.collect()
}

async fn creations_until(connection: &Connection, expected: &[Shown]) {
    let mut last = Vec::new();
    let reading = async {
        loop {
            last = shown(&connection.creations().await.unwrap());
            if last == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let _ = tokio::time::timeout(support::HANG_LIMIT, reading).await;
    assert_eq!(last, expected);
}

async fn what_can_be_created_follows_the_shared_cases(way: Way) {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let Situation {
            has_herdr,
            has_orca,
            is_paired,
            prepare,
        } = situation(case["name"].as_str().unwrap());
        let computer = tempfile::tempdir().unwrap();
        if has_orca {
            install_orca(&computer);
        }
        let orca = FakeOrca::start().await;
        prepare(&orca);
        let host = host_on(&computer, move |config| match has_herdr {
            true => config,
            false => HostServiceConfig {
                herdr_socket: HerdrSocket::at_path(Platform::current(), "/nonexistent/herdr.sock"),
                herdr_cli: HerdrCli::at_path("purrdr-test-no-such-herdr".into(), Vec::new()),
                ..config
            },
        })
        .await;
        if is_paired {
            orca_command(&host.service, "connect", &orca.link());
        }
        let connection = host.connect_read_only(way).await;
        creations_until(&connection, &expected_in(case)).await;
    }
}

async fn what_can_be_created_changes_with_the_tools(way: Way) {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let named = |name: &str| expected_in(cases["cases"].as_array().unwrap().iter().find(|case| case["name"] == name).unwrap());
    let computer = tempfile::tempdir().unwrap();
    let orca = FakeOrca::start().await;
    let host = host_on(&computer, |config| config).await;
    let connection = host.connect(way).await;
    creations_until(&connection, &named("only_herdr")).await;

    orca_command(&host.service, "connect", &orca.link());
    creations_until(&connection, &named("both")).await;

    (situation("bots_turned_off").prepare)(&orca);
    creations_until(&connection, &named("bots_turned_off")).await;
}

crate::each_way! {
    a_tool_of_any_name_brings_its_own_pairing_commands
    the_ades_of_the_host_are_listed_again_each_time
    what_can_be_created_follows_the_shared_cases
    what_can_be_created_changes_with_the_tools
}

#[cfg(unix)]
mod without_herdr {
    use super::*;

    async fn ades_are_listed_without_herdr(way: Way) {
        for (program, herdr) in [("/usr/bin/true", AdeState::NotRunning), ("/nonexistent/herdr", AdeState::NotInstalled)] {
            let computer = tempfile::tempdir().unwrap();
            let orca = FakeOrca::start().await;
            let host = host_on(&computer, move |config| HostServiceConfig {
                herdr_cli: HerdrCli::at_path(program.into(), Vec::new()),
                ..config
            })
            .await;
            let connection = host.connect(way).await;
            host.herdr.stop_listening();

            let neither = within(connection.ades()).await.unwrap();
            assert_eq!(states(&neither), [("herdr", herdr), ("orca", AdeState::NotInstalled)]);

            install_orca(&computer);
            orca_command(&host.service, "connect", &orca.link());
            let only_orca = ades_until(&connection, |ades| ades[1].state == AdeState::Available).await;
            assert_eq!(only_orca[0].state, herdr);
        }
    }

    crate::each_way! {
        ades_are_listed_without_herdr
    }
}
