use std::path::Path;
use std::time::{Duration, SystemTime};

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::orca::{ConnectFailure, OrcaControl, OrcaFeatures, OrcaOptions, OrcaState, Pairing, supervisor};
use purrdr_host_service::service_log::ServiceLog;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support;
use crate::support::HANG_LIMIT;
use crate::support::fake_orca::{Behavior, FakeOrca, SUGGESTIONS, TOKEN, another_public_key, pairing_link};

const ALL_FEATURES: OrcaFeatures = OrcaFeatures {
    chats: true,
    sends: true,
    stops: true,
    answers: true,
    terminal_screen: true,
    groups: true,
    launches: true,
    creates_bots: true,
    suggests: true,
    attaches: true,
    group_attaches: true,
    items: true,
    dedupes_item_replies: true,
};

fn quick() -> OrcaOptions {
    OrcaOptions {
        backoff_start: Duration::from_millis(40),
        backoff_max: Duration::from_millis(160),
        poll: Duration::from_millis(20),
        ..OrcaOptions::default()
    }
}

struct Host {
    control: OrcaControl,
    task: tokio::task::JoinHandle<()>,
    directory: TempDir,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Host {
    fn start(options: OrcaOptions) -> Host {
        let directory = tempfile::tempdir().unwrap();
        let (control, task) = supervisor::spawn(directory.path(), options, ServiceLog::under(directory.path()));
        Host { control, task, directory }
    }

    fn connected_to(link: &str) -> Host {
        Self::connected_with(link, quick())
    }

    fn connected_with(link: &str, options: OrcaOptions) -> Host {
        let host = Host::start(options);
        host.command("connect", link).unwrap();
        host
    }

    fn command(&self, action: &str, input: &str) -> Result<String, String> {
        orca_command(self.directory.path(), action, input)
    }

    async fn reaches(&self, expected: OrcaState) {
        let waited = tokio::time::timeout(HANG_LIMIT, async {
            while self.control.state() != expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        assert!(waited.await.is_ok(), "狀態停在 {:?},沒有變成 {expected:?}", self.control.state());
    }

    async fn leaves(&self, state: OrcaState) {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while self.control.state() == state {
            assert!(tokio::time::Instant::now() < deadline, "狀態一直是 {state:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn status_says(&self, expected: &str) {
        let mut last = String::new();
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            last = self.command("status", "").unwrap();
            if last.contains(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("狀態應該說「{expected}」:{last}");
    }
}

fn orca_command(state_directory: &Path, action: &str, input: &str) -> Result<String, String> {
    let arguments = ["orca", action, "--state-dir", &state_directory.to_string_lossy()].map(str::to_owned);
    let environment = SocketEnvironment::default();
    management::run_with_input(&arguments, Platform::current(), &environment, SystemTime::now(), &mut input.as_bytes())
}

async fn wait_for_dials(orca: &FakeOrca, count: usize) {
    tokio::time::timeout(HANG_LIMIT, async {
        while orca.dials().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等連線逾時");
}

#[tokio::test]
async fn without_a_pairing_no_connection_is_made() {
    let orca = FakeOrca::start().await;
    let host = Host::start(quick());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(host.control.state(), OrcaState::NotConfigured);
    assert_eq!(orca.dials().len(), 0);
    assert!(host.command("status", "").unwrap().contains("Orca is not set up"));
}

#[tokio::test]
async fn a_pairing_link_connects_and_the_status_says_so() {
    let orca = FakeOrca::start().await;
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    host.status_says("Connected to Orca.\n").await;
    assert_eq!(orca.received()[1]["method"], "status.get");
}

#[tokio::test]
async fn the_running_host_service_connects() {
    let orca = FakeOrca::start().await;
    let herdr = support::FakeHerdr::start(Vec::new()).await;
    let service = support::start_service_with_orca(herdr.socket.clone(), quick()).await;
    assert_eq!(service.service.orca_state(), OrcaState::NotConfigured);
    orca_command(&service.state_path, "connect", &orca.link()).unwrap();
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if service.service.orca_state() == OrcaState::Connected(ALL_FEATURES) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("沒有連上:{:?}", service.service.orca_state());
}

#[tokio::test]
async fn a_missing_capability_takes_away_only_that_feature() {
    let orca = FakeOrca::start().await;
    orca.set_status(|status| {
        let capabilities = status["capabilities"].as_array_mut().unwrap();
        capabilities.retain(|capability| capability != "agent-session.current-requests.v1");
    });
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Connected(OrcaFeatures {
        answers: false,
        ..ALL_FEATURES
    }))
    .await;
    host.status_says("does not support: answering questions and approvals").await;
}

#[tokio::test]
async fn an_older_orca_without_suggested_prompts_says_so() {
    let orca = FakeOrca::start().await;
    orca.forget(SUGGESTIONS);
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Connected(OrcaFeatures {
        suggests: false,
        ..ALL_FEATURES
    }))
    .await;
    host.status_says("does not support: suggested prompts").await;
}

#[tokio::test]
async fn an_unsupported_protocol_range_is_reported_as_incompatible() {
    for (minimum, current) in [(json!(4), json!(5)), (json!(1), json!(2)), (Value::Null, Value::Null)] {
        let orca = FakeOrca::start().await;
        orca.set_status(|status| {
            status["minCompatibleRuntimeClientVersion"] = minimum;
            status["runtimeProtocolVersion"] = current;
        });
        let host = Host::connected_to(&orca.link());
        host.reaches(OrcaState::Failed(ConnectFailure::Incompatible)).await;
        host.status_says("not compatible").await;
    }
}

#[tokio::test]
async fn an_orca_without_this_encryption_is_reported_as_incompatible() {
    let orca = FakeOrca::start().await;
    orca.behave(Behavior::RefusesHandshake);
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Failed(ConnectFailure::Incompatible)).await;
}

#[tokio::test]
async fn a_pairing_that_orca_says_is_not_mobile_is_not_used() {
    let orca = FakeOrca::start().await;
    orca.set_status(|status| status["deviceScope"] = "runtime".into());
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Failed(ConnectFailure::NotMobile)).await;
    host.status_says("not a mobile pairing").await;
}

#[tokio::test]
async fn revoking_in_orca_cuts_the_connection_and_is_not_retried_in_a_burst() {
    let orca = FakeOrca::start().await;
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    orca.revoke();
    host.reaches(OrcaState::Failed(ConnectFailure::PairingRejected)).await;
    host.status_says("no longer valid").await;
    let dials = orca.dials().len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(orca.dials().len(), dials);
}

#[tokio::test]
async fn an_orca_with_another_key_never_receives_the_token() {
    let orca = FakeOrca::start().await;
    let pairing = Pairing::from_link(&orca.link()).unwrap();
    let link = pairing_link(&json!({ "endpoint": format!("ws://{}", pairing.address), "publicKeyB64": another_public_key() }));
    let host = Host::connected_to(&link);
    host.reaches(OrcaState::Failed(ConnectFailure::PairingRejected)).await;
    assert_eq!(orca.received(), Vec::<Value>::new());
}

#[tokio::test]
async fn it_connects_when_orca_starts_and_again_after_a_restart() {
    let mut orca = FakeOrca::start().await;
    orca.stop().await;
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Failed(ConnectFailure::NotRunning)).await;
    host.status_says("Orca is not running").await;
    orca.listen().await;
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    orca.stop().await;
    host.reaches(OrcaState::Failed(ConnectFailure::NotRunning)).await;
    orca.listen().await;
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
}

#[tokio::test]
async fn retries_back_off_up_to_the_limit() {
    let orca = FakeOrca::start().await;
    orca.behave(Behavior::HangsUp);
    let _host = Host::connected_to(&orca.link());
    wait_for_dials(&orca, 6).await;
    let dials = orca.dials();
    let gaps: Vec<Duration> = dials.windows(2).map(|pair| pair[1] - pair[0]).collect();
    for (gap, least) in gaps.iter().zip([40, 80, 160, 160, 160]) {
        assert!(*gap + Duration::from_millis(10) >= Duration::from_millis(least), "{gaps:?}");
    }
}

#[tokio::test]
async fn a_lasting_connection_starts_the_backoff_over() {
    async fn revoked_after_backing_off(stable_after: Duration) -> (FakeOrca, Host) {
        let orca = FakeOrca::start().await;
        orca.behave(Behavior::HangsUp);
        let options = OrcaOptions {
            backoff_max: Duration::from_secs(60),
            stable_after,
            ..quick()
        };
        let host = Host::connected_with(&orca.link(), options);
        wait_for_dials(&orca, 6).await;
        orca.behave(Behavior::Normal);
        host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        orca.revoke();
        host.leaves(OrcaState::Connected(ALL_FEATURES)).await;
        (orca, host)
    }
    let rejected = OrcaState::Failed(ConnectFailure::PairingRejected);
    let ((_lasting_orca, lasting), (_brief_orca, brief)) = tokio::join!(
        revoked_after_backing_off(Duration::from_millis(200)),
        revoked_after_backing_off(Duration::from_secs(3600))
    );

    lasting.reaches(rejected).await;

    assert_ne!(brief.control.state(), rejected, "撤銷後要很快知道,不能等累積的退避");
}

#[tokio::test]
async fn an_orca_that_stops_answering_counts_as_disconnected() {
    let orca = FakeOrca::start().await;
    orca.behave(Behavior::GoesSilent);
    let options = OrcaOptions {
        ping_interval: Duration::from_millis(50),
        silence_timeout: Duration::from_millis(300),
        ..quick()
    };
    let host = Host::connected_with(&orca.link(), options);
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    host.reaches(OrcaState::Failed(ConnectFailure::NotRunning)).await;
}

#[tokio::test]
async fn an_idle_connection_stays_up() {
    let orca = FakeOrca::start().await;
    let options = OrcaOptions {
        ping_interval: Duration::from_millis(50),
        silence_timeout: Duration::from_millis(1000),
        ..quick()
    };
    let host = Host::connected_with(&orca.link(), options);
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(host.control.state(), OrcaState::Connected(ALL_FEATURES));
    assert_eq!(orca.dials().len(), 1);
}

#[tokio::test]
async fn disconnecting_closes_the_connection_and_says_how_to_revoke() {
    let orca = FakeOrca::start().await;
    let host = Host::connected_to(&orca.link());
    host.reaches(OrcaState::Connected(ALL_FEATURES)).await;
    let message = host.command("disconnect", "").unwrap();
    assert!(message.contains("orca pair revoke device-1"), "{message}");
    host.reaches(OrcaState::NotConfigured).await;
    let dials = orca.dials().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(orca.dials().len(), dials);
    let left: Vec<String> = std::fs::read_dir(host.directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["logs"]);
    assert!(host.command("disconnect", "").unwrap().contains("not set up"));
}

#[tokio::test]
async fn the_status_does_not_claim_a_connection_when_the_service_is_gone() {
    let orca = FakeOrca::start().await;
    let host = Host::connected_to(&orca.link());
    host.status_says("Connected to Orca.").await;
    host.task.abort();
    host.status_says("has not reported a connection").await;
}

#[tokio::test]
async fn credentials_stay_in_the_pairing_file() {
    let orca = FakeOrca::start().await;
    let host = Host::connected_to(&orca.link());
    host.status_says("Connected to Orca.").await;
    orca.revoke();
    host.status_says("no longer valid").await;
    let code = orca.link().split_once('=').unwrap().1.to_owned();
    let root = host.directory.path();
    let mut checked = Vec::new();
    for file in ["orca-status.json", "logs/host-service.log", "logs/audit.log"] {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(!text.contains(TOKEN) && !text.contains(&code), "{file}");
        checked.push(text);
    }
    assert!(
        checked[1].contains("orca connected") && checked[1].contains("orca_pairing_rejected"),
        "{}",
        checked[1]
    );
    assert!(checked[2].contains(r#""event":"orca_pairing","action":"connected""#), "{}", checked[2]);
    assert!(!host.command("status", "").unwrap().contains(TOKEN));
    let stored = purrdr_host_service::orca::PairingStore::new(root).load().unwrap().unwrap();
    assert!(!format!("{stored:?}").contains(TOKEN));
}
