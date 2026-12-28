//! 這台主機每個 ADE 的狀態與版本(raychiutw/purrdr.host#509)。

use std::time::Duration;

use serde_json::json;

use crate::agent_sessions::ConnectionSessions;
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::herdr_setup;
use crate::protocol::{Ade, AdeState, HerdrReadiness};

/// 卡住的 herdr 不能讓整個查詢等到 app 逾時。
const HERDR_DEADLINE: Duration = Duration::from_secs(8);

pub(crate) async fn read(herdr: &HerdrClient, cli: &HerdrCli, sessions: &ConnectionSessions) -> Vec<Ade> {
    let (herdr, others) = tokio::join!(tokio::time::timeout(HERDR_DEADLINE, read_herdr(herdr, cli)), sessions.ades());
    let (state, version) = herdr.unwrap_or((AdeState::Unknown, None));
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
