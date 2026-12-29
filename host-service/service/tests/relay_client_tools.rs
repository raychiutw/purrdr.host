//! 以 client 讀取主機上每個工具的狀態與版本。對面是行程內真的主機服務,herdr 與 Orca 是假的。

use crate::support;

use std::path::Path;
use std::time::Duration;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::orca::OrcaOptions;
use purrdr_relay_client::{Connection, Tool, ToolState};
use support::fake_orca::FakeOrca;
use support::relay_host::{RelayHost, Way, within};
use tempfile::TempDir;

use crate::orca_installation::{create, on_a_host, orca_command};
use crate::relay_client_new_chat::{herdr_with, snapshot};

fn install_orca(computer: &TempDir) {
    create(&computer.path().join(ORCA));
}

const ORCA: &str = "Applications/Orca.app/Contents/Resources/bin/orca";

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

async fn tools_until(connection: &Connection, expected: impl Fn(&[Tool]) -> bool) -> Vec<Tool> {
    within(async {
        loop {
            let tools = connection.tools().await.unwrap();
            if expected(&tools) {
                return tools;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

fn states(tools: &[Tool]) -> Vec<(&str, ToolState)> {
    tools.iter().map(|tool| (tool.id.as_str(), tool.state)).collect()
}

async fn the_tools_of_the_host_are_listed_again_each_time(way: Way) {
    let computer = tempfile::tempdir().unwrap();
    let orca = FakeOrca::start().await;
    let host = host_on(&computer, |config| config).await;
    let connection = host.connect_read_only(way).await;
    let herdr = ("herdr", ToolState::Available);

    let only_herdr = within(connection.tools()).await.unwrap();
    assert_eq!(states(&only_herdr), [herdr, ("orca", ToolState::NotInstalled)]);
    assert_eq!((only_herdr[0].name.as_str(), only_herdr[0].version.as_deref()), ("herdr", Some("0.9.5")));
    assert_eq!((only_herdr[1].name.as_str(), only_herdr[1].version.as_deref()), ("Orca", None));

    install_orca(&computer);
    let unpaired = within(connection.tools()).await.unwrap();
    assert_eq!(states(&unpaired), [herdr, ("orca", ToolState::NotPaired)]);

    orca_command(&host.service, "connect", &orca.link());
    let both = tools_until(&connection, |tools| tools[1].state == ToolState::Available).await;
    assert_eq!((both[0].state, both[1].version.as_deref()), (ToolState::Available, Some("1.4.319")));
}

crate::each_way! {
    the_tools_of_the_host_are_listed_again_each_time
}

#[cfg(unix)]
mod without_herdr {
    use purrdr_host_service::herdr_cli::HerdrCli;

    use super::*;

    async fn tools_are_listed_without_herdr(way: Way) {
        for (program, herdr) in [("/usr/bin/true", ToolState::NotRunning), ("/nonexistent/herdr", ToolState::NotInstalled)] {
            let computer = tempfile::tempdir().unwrap();
            let orca = FakeOrca::start().await;
            let host = host_on(&computer, move |config| HostServiceConfig {
                herdr_cli: HerdrCli::at_path(program.into(), Vec::new()),
                ..config
            })
            .await;
            let connection = host.connect(way).await;
            host.herdr.stop_listening();

            let neither = within(connection.tools()).await.unwrap();
            assert_eq!(states(&neither), [("herdr", herdr), ("orca", ToolState::NotInstalled)]);

            install_orca(&computer);
            orca_command(&host.service, "connect", &orca.link());
            let only_orca = tools_until(&connection, |tools| tools[1].state == ToolState::Available).await;
            assert_eq!(only_orca[0].state, herdr);
        }
    }

    crate::each_way! {
        tools_are_listed_without_herdr
    }
}
