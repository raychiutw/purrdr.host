use std::path::Path;
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::install_support::push_backend::FakePushBackend;
use crate::support::fake_orca::FakeOrca;
use crate::support::{TestHostService, start_service_paired_with_orca, unique_socket};

const MUTED_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const PHONE_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";

struct Setup {
    orca: FakeOrca,
    backend: FakePushBackend,
    _home: TempDir,
    service: TestHostService,
}

fn pair(home: &Path, device: &str, endpoint: &str, key: &str, options: &str) {
    let directory = home.join(".purrdr").join(format!("push-{device}"));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("pairing"), format!("purrdr-push 1\nendpoint={endpoint}\nkey={key}\n{options}")).unwrap();
}

impl Setup {
    async fn start(reminder_after: Duration, prepare: impl FnOnce(&FakeOrca)) -> Setup {
        let orca = FakeOrca::start().await;
        orca.open_chat("chat-a", "session-a");
        prepare(&orca);
        let backend = FakePushBackend::start();
        let home = tempfile::tempdir().unwrap();
        pair(home.path(), "a-muted", &backend.endpoint(), MUTED_KEY, "muted=session-a\nmuted=root-t\n");
        pair(home.path(), "b-phone", &backend.endpoint(), PHONE_KEY, "preview=1\n");
        let observer = ObserverOptions {
            reminder_after,
            screen_check_interval: Duration::from_millis(20),
            ..ObserverOptions::default()
        };
        let service = start_service_paired_with_orca(unique_socket(), &orca, Some(home.path().to_owned()), Some(observer)).await;
        let setup = Setup {
            orca,
            backend,
            _home: home,
            service,
        };
        setup.reaches("可以使用", |list| list["agents"][0]["conversation"].is_string()).await;
        setup
    }

    async fn reaches(&self, what: &str, condition: impl Fn(&Value) -> bool) {
        let mut client = crate::support::TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
                "accepts_agent_sources": true, "accepts_herdr_state": true}))
            .await;
        for _ in 0..1000 {
            if condition(&client.request(json!({"type": "agents.list", "request_id": "list"})).await) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("沒有變成{what}");
    }

    async fn becomes(&self, summary: Value, status: &str) {
        self.orca.change_summary("session-a", summary);
        self.reaches(status, |list| list["agents"][0]["status"] == status).await;
    }

    async fn pushes(&self, count: usize) -> Vec<Value> {
        for _ in 0..1000 {
            if self.backend.received().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let received = self.backend.received();
        assert_eq!(received.len(), count, "{received:?}");
        received
            .into_iter()
            .map(|(_, mut body)| {
                assert_eq!(body["key"], PHONE_KEY, "靜音了這段對話的裝置收不到");
                body.as_object_mut().unwrap().retain(|field, _| field != "key" && field != "workSeconds");
                body
            })
            .collect()
    }
}

const LONG: Duration = Duration::from_secs(3600);

#[tokio::test]
async fn waiting_and_finishing_are_pushed_once_with_the_existing_shape_and_mutes() {
    let setup = Setup::start(LONG, |orca| orca.say("session-a", "assistant", "**都好了**")).await;

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    let blocked = json!({"workspace": "seed-list", "status": "blocked", "pane": "orca:chat-a", "tab": "claude", "preview": "都好了"});
    assert_eq!(setup.pushes(1).await, std::slice::from_ref(&blocked));

    setup.becomes(json!({"status": "a_status_from_the_future"}), "unknown").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    let done = json!({"workspace": "seed-list", "status": "done", "pane": "orca:chat-a", "tab": "claude", "preview": "都好了"});
    assert_eq!(setup.pushes(2).await, [blocked, done]);
}

#[tokio::test]
async fn what_was_already_so_when_orca_connected_is_not_pushed_but_what_changed_while_away_is() {
    let mut setup = Setup::start(LONG, |orca| {
        orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}))
    })
    .await;
    setup.reaches("完成", |list| list["agents"][0]["status"] == "done").await;

    setup.orca.stop().await;
    setup.reaches("中斷", |list| list["agent_sources"][0]["state"] == "not_running").await;
    setup.orca.change_summary("session-a", json!({"status": "attention"}));
    setup.orca.listen().await;
    setup.reaches("需要你", |list| list["agents"][0]["status"] == "blocked").await;

    assert_eq!(setup.pushes(1).await[0]["status"], "blocked");
}

#[tokio::test]
async fn a_chat_that_keeps_waiting_is_reminded_once() {
    let setup = Setup::start(Duration::from_millis(100), |_| {}).await;

    setup.becomes(json!({"status": "attention"}), "blocked").await;

    let statuses: Vec<Value> = setup.pushes(2).await.into_iter().map(|body| body["status"].clone()).collect();
    assert_eq!(statuses, ["blocked", "reminder"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    setup.pushes(2).await;
}

#[tokio::test]
async fn a_terminal_agent_is_pushed_without_a_preview_and_honours_the_same_mutes() {
    let terminal = |list: &Value, status: &str| {
        let mut agents = list["agents"].as_array().unwrap().iter();
        agents.any(|agent| agent["pane_id"] == "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da" && agent["status"] == status)
    };
    let setup = Setup::start(LONG, |orca| {
        orca.open_terminal("5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc", "root-t")
    })
    .await;
    setup.reaches("工作中", |list| terminal(list, "working")).await;

    setup.orca.change_row("root-t", json!({"state": "waiting"}));
    setup.reaches("需要你", |list| terminal(list, "blocked")).await;

    assert_eq!(
        setup.pushes(1).await,
        [json!({"workspace": "seed-list", "status": "blocked", "pane": "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da", "tab": "codex"})]
    );
}

#[tokio::test]
async fn a_readable_terminal_agent_is_pushed_with_its_last_reply_when_the_device_wants_previews() {
    let pane_key = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
    let is = |list: &Value, status: &str| {
        let mut agents = list["agents"].as_array().unwrap().iter();
        agents.any(|agent| agent["pane_id"] == "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da" && agent["status"] == status)
    };
    let setup = Setup::start(LONG, |orca| {
        orca.open_terminal(pane_key, "root-t");
        orca.name_conversation(pane_key);
    })
    .await;
    setup.reaches("工作中", |list| is(list, "working")).await;
    setup.orca.say_in_terminal("root-t", "user", "請修好測試");
    setup.orca.say_in_terminal("root-t", "assistant", "測試修好了");

    setup.orca.change_row("root-t", json!({"state": "done"}));
    setup.reaches("完成", |list| is(list, "done")).await;

    assert_eq!(setup.pushes(1).await[0]["preview"], "測試修好了");
}
