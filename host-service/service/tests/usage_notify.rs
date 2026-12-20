//! 用量通知順帶發出(raychiutw/purrdr.host#145,ADR-0023):不為通知另外查詢，Antigravity 在主機服務讀用量檔時順帶發出。
//! Claude／Codex 的順帶發出在各自的用量測試(`claude_plan_usage`、`codex_usage`)。
//! 以假後台(本機 HTTP)、暫存家目錄與真的 WebSocket 驗證。

use crate::install_support;
use crate::support;

use std::path::Path;
use std::time::Duration;

use install_support::push_backend::{FakePushBackend, pair_home};
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{
    FakeHerdr, TestClient, TestHostService, UsageClis, recorded, start_service_with_observer, start_service_with_observer_and_usage,
    start_service_with_transcripts,
};
use tempfile::TempDir;

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FAR_FUTURE: &str = "2099-07-06T07:50:32Z";
const FAR_FUTURE_SECONDS: u64 = 4_087_007_432;
const FAR_FUTURE_NEXT_WEEK: &str = "2099-07-13T07:50:32Z";
const FAR_FUTURE_NEXT_WEEK_SECONDS: u64 = 4_087_612_232;

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    backend: FakePushBackend,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        let home = tempfile::tempdir().unwrap();
        let backend = FakePushBackend::start();
        pair_home(home.path(), "phone", &backend.endpoint(), KEY);
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness {
            _herdr: herdr,
            home,
            backend,
            service,
        }
    }

    /// agy 的 status line 包裝存下的用量檔(每個 bucket 是 (key, 已用比例, reset_time))。
    fn write_quota(&self, buckets: &[(&str, f64, Option<&str>)]) {
        write_quota(self.home.path(), buckets);
    }

    async fn read_usage(&self) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(json!({"type": "usage.antigravity", "request_id": "u1"})).await
    }
}

fn write_quota(home: &Path, buckets: &[(&str, f64, Option<&str>)]) {
    let mut quota = serde_json::Map::new();
    for (key, used, reset_time) in buckets {
        let mut bucket = json!({"remaining_fraction": 1.0 - used / 100.0});
        if let Some(reset_time) = reset_time {
            bucket["reset_time"] = json!(reset_time);
        }
        quota.insert((*key).to_owned(), bucket);
    }
    let directory = home.join(".purrdr/antigravity-usage");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("usage.json"),
        json!({"captured_at": 1_000_000, "status_line_input": {"quota": quota}}).to_string(),
    )
    .unwrap();
}

fn usage_body(group: &str, threshold: u64) -> Value {
    json!({"key": KEY, "status": "usage", "agent": "agy", "group": group, "threshold": threshold, "resetsAt": FAR_FUTURE_SECONDS})
}

#[tokio::test]
async fn reading_the_antigravity_file_sends_the_notification_with_agent_and_group() {
    let harness = Harness::start().await;
    harness.write_quota(&[("gemini-5h", 85.0, Some(FAR_FUTURE))]);

    harness.read_usage().await;

    assert_eq!(harness.backend.wait_for_bodies(1), vec![usage_body("gemini", 80)]);
}

#[test]
fn each_group_and_period_is_its_own_notification() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.write_quota(&[
            ("gemini-5h", 85.0, Some(FAR_FUTURE)),
            ("gemini-weekly", 85.0, Some(FAR_FUTURE_NEXT_WEEK)),
            ("3p-5h", 96.0, Some(FAR_FUTURE)),
        ]);

        harness.read_usage().await;

        harness.backend.wait_for_bodies(4);
        crate::support::blocking_work_settled().await;
        let mut sent: Vec<(String, u64, u64)> = harness
            .backend
            .bodies_settled()
            .iter()
            .map(|body| {
                (
                    body["group"].as_str().unwrap().to_owned(),
                    body["resetsAt"].as_u64().unwrap(),
                    body["threshold"].as_u64().unwrap(),
                )
            })
            .collect();
        sent.sort();
        assert_eq!(
            sent,
            vec![
                ("gemini".to_owned(), FAR_FUTURE_SECONDS, 80),
                ("gemini".to_owned(), FAR_FUTURE_NEXT_WEEK_SECONDS, 80),
                ("third_party".to_owned(), FAR_FUTURE_SECONDS, 80),
                ("third_party".to_owned(), FAR_FUTURE_SECONDS, 95),
            ]
        );
    })
}

#[test]
fn a_number_that_drops_and_climbs_again_is_not_sent_twice() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.write_quota(&[("gemini-5h", 85.0, Some(FAR_FUTURE))]);
        harness.read_usage().await;
        harness.backend.wait_for_bodies(1);

        harness.write_quota(&[("gemini-5h", 40.0, Some(FAR_FUTURE))]);
        harness.read_usage().await;
        harness.write_quota(&[("gemini-5h", 86.0, Some(FAR_FUTURE))]);
        harness.read_usage().await;

        crate::support::blocking_work_settled().await;
        assert_eq!(harness.backend.bodies_settled().len(), 1);
    })
}

#[test]
fn a_bucket_without_a_reset_time_sends_nothing() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.write_quota(&[("gemini-5h", 99.0, None)]);

        harness.read_usage().await;

        crate::support::blocking_work_settled().await;
        assert!(harness.backend.bodies_settled().is_empty());
    })
}

#[test]
fn groups_with_different_reset_times_do_not_make_each_other_resend() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.write_quota(&[("gemini-5h", 85.0, Some(FAR_FUTURE)), ("3p-5h", 85.0, Some(FAR_FUTURE_NEXT_WEEK))]);
        harness.read_usage().await;
        harness.backend.wait_for_bodies(2);

        harness.read_usage().await;

        crate::support::blocking_work_settled().await;
        assert_eq!(harness.backend.bodies_settled().len(), 2);
    })
}

#[test]
fn below_the_first_threshold_sends_nothing() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.write_quota(&[("gemini-5h", 79.0, Some(FAR_FUTURE))]);

        harness.read_usage().await;

        crate::support::blocking_work_settled().await;
        assert!(harness.backend.bodies_settled().is_empty());
    })
}

#[test]
fn an_old_backend_that_rejects_antigravity_is_not_asked_again() {
    crate::support::with_one_blocking_thread(false, async {
        let harness = Harness::start().await;
        harness.backend.reject_agent("agy");
        harness.write_quota(&[("gemini-5h", 85.0, Some(FAR_FUTURE))]);

        harness.read_usage().await;
        crate::support::blocking_work_settled().await;
        let rejected_after_first_read = harness.backend.rejected_bodies().len();
        harness.read_usage().await;
        crate::support::blocking_work_settled().await;

        assert!(rejected_after_first_read >= 1);
        assert_eq!(harness.backend.rejected_bodies().len(), rejected_after_first_read, "已知不認得，不再重送");
        assert!(harness.backend.bodies().is_empty());
    })
}

#[test]
fn the_service_no_longer_polls_usage_on_a_timer() {
    crate::support::with_one_blocking_thread(true, async {
        let home = tempfile::tempdir().unwrap();
        let backend = FakePushBackend::start();
        pair_home(home.path(), "phone", &backend.endpoint(), KEY);
        // 舊版會定期讀這個 Claude 用量檔並通知。
        let directory = home.path().join(".purrdr/claude-usage");
        std::fs::create_dir_all(&directory).unwrap();
        let resets = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3600;
        let input = json!({"rate_limits": {"five_hour": {"used_percentage": 91.0, "resets_at": resets}}});
        std::fs::write(directory.join("usage.json"), json!({"captured_at": 1, "status_line_input": input}).to_string()).unwrap();
        write_quota(home.path(), &[("gemini-5h", 99.0, Some(FAR_FUTURE))]);
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let _service = start_service_with_observer(herdr.socket.clone(), None, Some(home.path().to_owned()), ObserverOptions::default()).await;

        // 暫停的時鐘:1.5 秒是虛擬時間,若還有計時器就一定會在這段時間內觸發。
        tokio::time::sleep(Duration::from_millis(1500)).await;
        crate::support::blocking_work_settled().await;

        assert!(backend.bodies().is_empty(), "沒有人查用量就不該有用量通知:{:?}", backend.bodies());
    })
}

async fn observing_antigravity_round(home: &Path) -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let options = ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        ..ObserverOptions::default()
    };
    let service = start_service_with_observer_and_usage(herdr.socket.clone(), home.to_owned(), options, UsageClis::none()).await;
    herdr
        .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
        .await;
    (herdr, service)
}

fn finish_round(herdr: &FakeHerdr, agent: &str, pane_id: &str) {
    for status in ["working", "idle"] {
        herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": agent, "agent_status": status, "pane_id": pane_id, "workspace_id": "w1"}}),
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_antigravity_round_reads_the_file_and_notifies_without_any_app() {
    let home = tempfile::tempdir().unwrap();
    let backend = FakePushBackend::start();
    pair_home(home.path(), "phone", &backend.endpoint(), KEY);
    write_quota(home.path(), &[("gemini-5h", 85.0, Some(FAR_FUTURE))]);
    let (herdr, _service) = observing_antigravity_round(home.path()).await;

    finish_round(&herdr, "agy", "w1:pA");

    assert_eq!(backend.wait_for_bodies(1), vec![usage_body("gemini", 80)]);
}

#[test]
fn a_round_of_another_agent_does_not_read_the_antigravity_file() {
    crate::support::with_one_blocking_thread(false, async {
        let home = tempfile::tempdir().unwrap();
        let backend = FakePushBackend::start();
        pair_home(home.path(), "phone", &backend.endpoint(), KEY);
        write_quota(home.path(), &[("gemini-5h", 85.0, Some(FAR_FUTURE))]);
        let (herdr, _service) = observing_antigravity_round(home.path()).await;

        finish_round(&herdr, "pi", "w1:pA");

        crate::support::blocking_work_settled().await;
        assert!(backend.bodies_settled().is_empty());
    })
}
