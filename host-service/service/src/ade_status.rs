//! 這台主機每個 ADE 的狀態與版本(raychiutw/purrdr.host#509)。

use serde_json::json;

use crate::agent_sessions::ConnectionSessions;
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::herdr_setup;
use crate::protocol::{Ade, AdeState, HerdrReadiness};

pub(crate) async fn read(herdr: &HerdrClient, cli: &HerdrCli, sessions: &ConnectionSessions) -> Vec<Ade> {
    let ((state, version), others) = tokio::join!(read_herdr(herdr, cli), sessions.ades());
    let herdr = Ade {
        id: "herdr".to_owned(),
        name: "herdr".to_owned(),
        state,
        version,
    };
    std::iter::once(herdr).chain(others).collect()
}

async fn read_herdr(herdr: &HerdrClient, cli: &HerdrCli) -> (AdeState, Option<String>) {
    let failure = match herdr.request("ping", json!({})).await {
        Ok(pong) => return (AdeState::Available, pong["version"].as_str().map(str::to_owned)),
        Err(failure) => failure,
    };
    match herdr_setup::readiness_after(herdr, cli, &failure).await {
        HerdrReadiness::Ready => (AdeState::Available, None),
        HerdrReadiness::NotRunning => (AdeState::NotRunning, herdr_setup::installed_version(cli).await),
        HerdrReadiness::NotInstalled => (AdeState::NotInstalled, None),
        HerdrReadiness::Unknown | HerdrReadiness::Unrecognized => (AdeState::Unknown, None),
    }
}
