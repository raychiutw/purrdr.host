//! 啟用 Agent(raychiutw/purrdr.host#378、ADR-0033):`agent_activation.status`／`enable`／`disable`／`register`。
//! 以真正的 WebSocket client 從協定這一端驗證;實際安裝與還原換成記錄呼叫的替身,
//! 外部行為只看回覆、替身收到的呼叫與(Claude hook 那組)暫存家目錄裡的檔案。交錯順序由測試明確指定。

use crate::support;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use purrdr_host_service::agent_kind::AgentKind;
use purrdr_host_service::agent_setup::{AgentSetupExecutor, BoxFuture, ItemReport, SystemAgentSetup, items_for};
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::protocol::AgentActivationItemState;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_agent_setup, start_service_with_agent_setup_and_transcripts};

// MARK: - 記錄呼叫的替身

#[derive(Debug, Default)]
struct Recorder {
    calls: Mutex<Vec<String>>,
    installed: Mutex<HashSet<(String, &'static str)>>,
    /// 安裝時失敗的項目。
    failing: Mutex<HashSet<(String, &'static str)>>,
    /// 被使用者的設定鎖住的項目:狀態回 `locked`,只有明確重試(`retry_locked`)才解開。
    locked: Mutex<HashSet<(String, &'static str)>>,
    /// 還原失敗的 Agent。
    failing_restore: Mutex<HashSet<String>>,
    /// 設了就讓還原停在這裡,直到測試 `notify_one()`(模擬 herdr 卡住)。
    restore_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

impl Recorder {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl AgentSetupExecutor for Recorder {
    fn states(&self, agents: &[AgentKind]) -> BoxFuture<'_, Vec<(AgentKind, Vec<ItemReport>)>> {
        let agents = agents.to_vec();
        Box::pin(async move {
            let installed = self.installed.lock().unwrap();
            agents
                .into_iter()
                .map(|agent| {
                    let reports = items_for(agent)
                        .iter()
                        .map(|item| {
                            let key = (agent.herdr_name().to_owned(), item.name());
                            let state = if self.locked.lock().unwrap().contains(&key) {
                                AgentActivationItemState::Locked
                            } else if installed.contains(&key) {
                                AgentActivationItemState::Installed
                            } else {
                                AgentActivationItemState::NotInstalled
                            };
                            ItemReport::new(*item, state)
                        })
                        .collect();
                    (agent, reports)
                })
                .collect()
        })
    }

    fn install(&self, agent: AgentKind, retry_locked: bool) -> BoxFuture<'_, Vec<ItemReport>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("install {}", agent.herdr_name()));
            items_for(agent)
                .iter()
                .map(|item| {
                    let key = (agent.herdr_name().to_owned(), item.name());
                    if self.locked.lock().unwrap().contains(&key) {
                        if !retry_locked {
                            return ItemReport::new(*item, AgentActivationItemState::Locked);
                        }
                        self.locked.lock().unwrap().remove(&key);
                    }
                    if self.failing.lock().unwrap().contains(&key) {
                        return ItemReport::failed(*item, "agent_integration_failed", "herdr failed".to_owned());
                    }
                    self.installed.lock().unwrap().insert(key);
                    ItemReport::new(*item, AgentActivationItemState::Installed)
                })
                .collect()
        })
    }

    fn restore(&self, agent: AgentKind) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("restore {}", agent.herdr_name()));
            let gate = self.restore_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if self.failing_restore.lock().unwrap().contains(agent.herdr_name()) {
                return Err("restore failed".to_owned());
            }
            self.installed.lock().unwrap().retain(|(name, _)| name != agent.herdr_name());
            Ok(())
        })
    }
}

struct Harness {
    _herdr: FakeHerdr,
    service: TestHostService,
    recorder: Arc<Recorder>,
}

impl Harness {
    async fn start() -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let recorder = Arc::new(Recorder::default());
        let service = start_service_with_agent_setup(herdr.socket.clone(), recorder.clone()).await;
        Harness {
            _herdr: herdr,
            service,
            recorder,
        }
    }

    /// 這台主機上再配對一支裝置(可寫入),回 (權杖, 裝置 id)。
    fn second_device(&self, name: &str) -> (String, String) {
        let issued = self.service.pair_device(name, false);
        (issued.device_token, issued.device.device_id)
    }

    async fn client(&self, token: &str) -> TestClient {
        let mut client = TestClient::connect_with_token(&self.service, Some(token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
            .await;
        client
    }
}

async fn enable(client: &mut TestClient, agent: &str) -> Value {
    client
        .request(json!({"type": "agent_activation.enable", "request_id": "e1", "agent": agent}))
        .await
}

async fn disable(client: &mut TestClient, agent: &str) -> Value {
    client
        .request(json!({"type": "agent_activation.disable", "request_id": "d1", "agent": agent}))
        .await
}

async fn status(client: &mut TestClient) -> Value {
    client.request(json!({"type": "agent_activation.status", "request_id": "s1"})).await
}

fn agent<'a>(reply: &'a Value, name: &str) -> &'a Value {
    reply["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == name)
        .unwrap_or_else(|| panic!("沒有 {name}:{reply}"))
}

// MARK: - 兩支裝置交錯

#[tokio::test]
async fn two_devices_interleaving_install_once_and_restore_once() {
    let harness = Harness::start().await;
    let (token_b, _) = harness.second_device("iPad");
    let mut a = harness.client(&harness.service.device_token).await;
    let mut b = harness.client(&token_b).await;

    let first = enable(&mut a, "claude").await;
    assert_eq!(harness.recorder.calls(), ["install claude"]);
    assert_eq!(agent(&first, "claude")["enabled"], true);
    assert_eq!(agent(&first, "claude")["device_count"], 1);

    let second = enable(&mut b, "claude").await;
    assert_eq!(harness.recorder.calls(), ["install claude"], "第二支只記,不重裝");
    assert_eq!(agent(&second, "claude")["device_count"], 2);

    let after_a = disable(&mut a, "claude").await;
    assert_eq!(harness.recorder.calls(), ["install claude"], "還有別支在用,不還原");
    assert_eq!(agent(&after_a, "claude")["enabled"], false);
    assert_eq!(agent(&after_a, "claude")["device_count"], 1);

    let after_b = disable(&mut b, "claude").await;
    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude"]);
    assert_eq!(agent(&after_b, "claude")["device_count"], 0);
}

#[tokio::test]
async fn repeating_enable_and_disable_does_not_reinstall_or_double_count() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;

    enable(&mut a, "claude").await;
    let again = enable(&mut a, "claude").await;
    assert_eq!(agent(&again, "claude")["device_count"], 1);
    disable(&mut a, "claude").await;
    disable(&mut a, "claude").await;

    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude"]);
}

#[tokio::test]
async fn an_offline_device_still_counts_as_in_use() {
    let harness = Harness::start().await;
    let (token_b, _) = harness.second_device("iPad");
    {
        let mut b = harness.client(&token_b).await;
        enable(&mut b, "claude").await;
    } // b 斷線
    let mut a = harness.client(&harness.service.device_token).await;
    enable(&mut a, "claude").await;

    disable(&mut a, "claude").await;

    assert_eq!(harness.recorder.calls(), ["install claude"], "b 沒連線但仍啟用,不還原");
}

// MARK: - 撤銷

#[tokio::test]
async fn revoking_the_last_enabled_device_restores_and_revoking_another_does_not() {
    let harness = Harness::start().await;
    let (token_b, id_b) = harness.second_device("iPad");
    let mut a = harness.client(&harness.service.device_token).await;
    let mut b = harness.client(&token_b).await;
    enable(&mut a, "claude").await;
    enable(&mut b, "claude").await;

    // b 撤銷自己:a 還在用,不還原。
    let reply = b.request(json!({"type": "device.revoke_self", "request_id": "r1"})).await;
    assert_eq!(reply["type"], "device.revoke_self.result");
    assert_eq!(harness.recorder.calls(), ["install claude"]);
    assert_eq!(id_b, reply["device_id"]);

    // 另一支裝置的撤銷:a 是最後一支,撤銷後還原。
    let (token_c, _) = harness.second_device("Mac");
    let mut c = harness.client(&token_c).await;
    let a_id = harness
        .service
        .store()
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.name == "測試裝置")
        .unwrap()
        .device_id;
    let reply = c.request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": a_id})).await;
    assert_eq!(reply["type"], "devices.revoke.result");
    // 對帳在背景做;任何請求開頭都會對帳,所以讀一次狀態後結果是確定的。
    status(&mut c).await;
    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude"]);
}

#[tokio::test]
async fn revoking_over_http_also_drops_the_device() {
    let harness = Harness::start().await;
    let (token_b, _) = harness.second_device("iPad");
    let mut a = harness.client(&harness.service.device_token).await;
    let mut b = harness.client(&token_b).await;
    enable(&mut a, "claude").await;
    enable(&mut b, "claude").await;

    // POST /v1/revoke:b 撤銷自己,a 還在用。
    let (code, _) = support::http_request(&harness.service, "POST", "/v1/revoke", Some(&token_b), None).await;
    assert_eq!(code, 204);
    assert_eq!(agent(&status(&mut a).await, "claude")["device_count"], 1);
    assert_eq!(harness.recorder.calls(), ["install claude"]);

    // a 也經 HTTP 撤銷:它是最後一支,還原。
    let mut c = harness.client(&harness.second_device("Mac").0).await;
    let (code, _) = support::http_request(&harness.service, "POST", "/v1/revoke", Some(&harness.service.device_token), None).await;
    assert_eq!(code, 204);
    status(&mut c).await;
    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude"]);
}

#[tokio::test]
async fn the_revoke_reply_does_not_wait_for_a_stuck_restore() {
    let harness = Harness::start().await;
    let (token_b, id_b) = harness.second_device("iPad");
    let mut a = harness.client(&harness.service.device_token).await;
    let mut b = harness.client(&token_b).await;
    enable(&mut b, "claude").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *harness.recorder.restore_gate.lock().unwrap() = Some(gate.clone());

    // b 是唯一啟用的裝置;a 撤銷 b 會觸發還原,還原卡在 gate。撤銷結果仍然先回來(卡住會逾時失敗,不是掛住)。
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        a.request(json!({"type": "devices.revoke", "request_id": "r", "device_id": id_b})),
    )
    .await
    .expect("撤銷回覆不該被還原擋住");
    assert_eq!(reply["type"], "devices.revoke.result");

    // 放行後,還原只做一次。
    gate.notify_one();
    status(&mut a).await;
    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude"]);
}

#[tokio::test]
async fn a_device_revoked_on_the_host_is_dropped_on_the_next_request() {
    let harness = Harness::start().await;
    let (token_b, id_b) = harness.second_device("iPad");
    let mut a = harness.client(&harness.service.device_token).await;
    let mut b = harness.client(&token_b).await;
    enable(&mut a, "claude").await;
    enable(&mut b, "claude").await;

    // 主機上的 `purrdr revoke` 是另一個程序,直接改裝置檔。
    harness.service.store().revoke(&id_b, SystemTime::now()).unwrap();
    let reply = status(&mut a).await;

    assert_eq!(agent(&reply, "claude")["device_count"], 1);
    assert_eq!(harness.recorder.calls(), ["install claude"]);
}

// MARK: - 失敗與重試

#[tokio::test]
async fn a_failed_item_keeps_the_record_and_enabling_again_retries_only_what_is_missing() {
    let harness = Harness::start().await;
    harness.recorder.failing.lock().unwrap().insert(("claude".to_owned(), "claude_hook"));
    let mut a = harness.client(&harness.service.device_token).await;

    let first = enable(&mut a, "claude").await;
    let items = agent(&first, "claude")["items"].as_array().unwrap().clone();
    assert_eq!(items.iter().find(|item| item["item"] == "agent_integration").unwrap()["state"], "installed");
    let failed = items.iter().find(|item| item["item"] == "claude_hook").unwrap();
    assert_eq!(
        (failed["state"].as_str(), failed["reason"].as_str()),
        (Some("failed"), Some("agent_integration_failed"))
    );
    // 紀錄保留:啟用中。
    assert_eq!(agent(&first, "claude")["enabled"], true);
    assert_eq!(agent(&status(&mut a).await, "claude")["enabled"], true);

    harness.recorder.failing.lock().unwrap().clear();
    let retry = enable(&mut a, "claude").await;

    assert_eq!(harness.recorder.calls(), ["install claude", "install claude"]);
    assert_eq!(agent(&retry, "claude")["device_count"], 1);
    assert!(
        agent(&retry, "claude")["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "installed")
    );
}

#[tokio::test]
async fn a_locked_item_is_retried_when_the_user_explicitly_enables_again_but_not_by_a_registration() {
    let harness = Harness::start().await;
    harness.recorder.locked.lock().unwrap().insert(("claude".to_owned(), "claude_hook"));
    let mut a = harness.client(&harness.service.device_token).await;

    // 升級登記(自動、不是使用者這次的操作):第一次裝、被鎖住的項目不寫。
    let registered = a
        .request(json!({"type": "agent_activation.register", "request_id": "r", "agents": ["claude"]}))
        .await;
    assert_eq!(item(&registered, "claude", "claude_hook")["state"], "locked");
    // 再登記一次(自動):鎖住的不算要補的,不重試。
    a.request(json!({"type": "agent_activation.register", "request_id": "r2", "agents": ["claude"]}))
        .await;
    assert_eq!(harness.recorder.calls(), ["install claude"]);

    // 使用者解除鎖定後明確再按啟用:Locked 也重新嘗試。
    let enabled = enable(&mut a, "claude").await;

    assert_eq!(harness.recorder.calls(), ["install claude", "install claude"]);
    assert_eq!(item(&enabled, "claude", "claude_hook")["state"], "installed");
}

#[tokio::test]
async fn a_failed_restore_is_tried_again_on_the_next_request() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;
    enable(&mut a, "claude").await;
    harness.recorder.failing_restore.lock().unwrap().insert("claude".to_owned());
    disable(&mut a, "claude").await;
    harness.recorder.failing_restore.lock().unwrap().clear();

    status(&mut a).await;

    assert_eq!(harness.recorder.calls(), ["install claude", "restore claude", "restore claude"]);
}

#[tokio::test]
async fn enabling_reports_that_a_restart_is_needed_only_when_something_was_just_installed() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;

    let first = enable(&mut a, "claude").await;
    let again = enable(&mut a, "claude").await;

    assert_eq!(agent(&first, "claude")["restart_required"], true);
    assert_eq!(agent(&again, "claude")["restart_required"], false);
}

// MARK: - 權限、旗標、升級登記

#[tokio::test]
async fn a_read_only_device_cannot_enable_or_disable_but_can_read_the_status() {
    let harness = Harness::start().await;
    let device = harness.service.pair_device("借出的 iPad", true);
    let mut client = harness.client(&device.device_token).await;

    for message in [
        json!({"type": "agent_activation.enable", "request_id": "1", "agent": "claude"}),
        json!({"type": "agent_activation.disable", "request_id": "2", "agent": "claude"}),
        json!({"type": "agent_activation.register", "request_id": "3", "agents": ["claude"]}),
    ] {
        assert_eq!(client.request(message).await["code"], "read_only_device");
    }
    assert_eq!(status(&mut client).await["type"], "agent_activation.status.result");
    assert!(harness.recorder.calls().is_empty());
}

#[tokio::test]
async fn welcome_advertises_agent_activation() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
        .await;

    assert!(welcome["features"].as_array().unwrap().iter().any(|feature| feature == "agent_activation"));
}

#[tokio::test]
async fn an_unknown_agent_is_rejected_and_nothing_happens() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;

    assert_eq!(enable(&mut a, "gemini").await["code"], "invalid_message");
    let register = a
        .request(json!({"type": "agent_activation.register", "request_id": "r", "agents": ["claude", "gemini"]}))
        .await;
    assert_eq!(register["code"], "invalid_message");

    assert!(harness.recorder.calls().is_empty());
    assert_eq!(agent(&status(&mut a).await, "claude")["enabled"], false);
}

#[tokio::test]
async fn registering_on_upgrade_is_the_same_as_enabling_each_agent() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;

    let reply = a
        .request(json!({"type": "agent_activation.register", "request_id": "r", "agents": ["claude", "codex"]}))
        .await;

    assert_eq!(reply["type"], "agent_activation.register.result");
    assert_eq!(harness.recorder.calls(), ["install claude", "install codex"]);
    assert_eq!(agent(&reply, "claude")["enabled"], true);
    assert_eq!(agent(&reply, "codex")["enabled"], true);
    assert_eq!(agent(&reply, "grok")["enabled"], false);
}

#[tokio::test]
async fn registering_a_list_gives_the_same_result_as_enabling_one_by_one_and_resending_changes_nothing() {
    let one_by_one = Harness::start().await;
    let mut a = one_by_one.client(&one_by_one.service.device_token).await;
    enable(&mut a, "claude").await;
    let expected = enable(&mut a, "codex").await;

    let registered = Harness::start().await;
    let mut b = registered.client(&registered.service.device_token).await;
    let register = json!({"type": "agent_activation.register", "request_id": "r", "agents": ["claude", "codex"]});
    let first = b.request(register.clone()).await;
    let resent = b.request(register).await;

    assert_eq!(registered.recorder.calls(), one_by_one.recorder.calls());
    assert_eq!(first["agents"], {
        let mut agents = expected["agents"].clone();
        for entry in agents.as_array_mut().unwrap() {
            // 一次登記兩種:restart_required 與逐一啟用時各自的回覆一樣都只在新裝好時為 true。
            entry["restart_required"] = first["agents"].as_array().unwrap().iter().find(|e| e["agent"] == entry["agent"]).unwrap()["restart_required"].clone();
        }
        agents
    });
    // 重送同一份:不重裝、不重記。
    assert_eq!(registered.recorder.calls(), ["install claude", "install codex"]);
    assert_eq!(agent(&resent, "claude")["device_count"], 1);
    assert_eq!(agent(&resent, "codex")["device_count"], 1);
    assert_eq!(agent(&resent, "claude")["restart_required"], false);
}

#[tokio::test]
async fn the_unknown_agent_message_lists_every_agent_the_host_knows() {
    let harness = Harness::start().await;
    let mut a = harness.client(&harness.service.device_token).await;

    let reply = enable(&mut a, "gemini").await;

    let message = reply["message"].as_str().unwrap();
    for kind in AgentKind::ALL {
        assert!(message.contains(kind.herdr_name()), "{message}");
    }
}

#[tokio::test]
async fn the_record_survives_a_service_restart() {
    let state_root = tempfile::tempdir().unwrap();
    let state = state_root.path().to_owned();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let first = support::start_service_in_state_directory_with_agent_setup(herdr.socket.clone(), state.clone(), Arc::new(Recorder::default())).await;
    let token = first.device_token.clone();
    let mut a = TestClient::connect_with_token(&first, Some(&token)).await;
    a.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
        .await;
    enable(&mut a, "claude").await;
    drop(a);
    drop(first);

    // 同一個狀態資料夾再起一個主機服務:啟用紀錄還在(裝置也還在)。
    let recorder = Arc::new(Recorder::default());
    let restarted = support::start_service_in_state_directory_with_agent_setup(herdr.socket.clone(), state, recorder.clone()).await;
    let mut client = TestClient::connect_with_token(&restarted, Some(&token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
        .await;

    let reply = status(&mut client).await;

    assert_eq!(agent(&reply, "claude")["enabled"], true);
    assert_eq!(agent(&reply, "claude")["device_count"], 1);
    assert!(recorder.calls().is_empty());
}

// MARK: - 已裝好的 hook 視為完成(真的安裝模組,暫存家目錄)

#[tokio::test]
async fn a_hook_installed_by_the_old_app_counts_as_done_and_is_not_rewritten() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".claude")).unwrap();
    let transcripts = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        claude_managed_settings: Some(home.path().join("managed/managed-settings.json")),
        ..TranscriptEnvironment::default()
    };
    // herdr 指到不存在的程式:整合那項會失敗並回原因,不會碰真的 herdr 與真的設定。
    let executor = Arc::new(SystemAgentSetup::new(
        HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new()),
        transcripts.clone(),
    ));
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service_with_agent_setup_and_transcripts(herdr.socket.clone(), transcripts, executor).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
        .await;
    // 舊版 app 開的 hook(走舊訊息)。
    client.request(json!({"type": "claude_hooks.install", "request_id": "old"})).await;
    let settings = std::fs::read(home.path().join(".claude/settings.json")).unwrap();
    let journal = std::fs::read(home.path().join(".purrdr/claude-hooks/journal.json")).unwrap();

    let reply = enable(&mut client, "claude").await;

    let items = agent(&reply, "claude")["items"].as_array().unwrap().clone();
    assert_eq!(items.iter().find(|item| item["item"] == "claude_hook").unwrap()["state"], "installed");
    let integration = items.iter().find(|item| item["item"] == "agent_integration").unwrap();
    assert_eq!(integration["state"], "failed");
    assert_eq!(integration["reason"], "agent_integration_herdr_not_found");
    assert_eq!(std::fs::read(home.path().join(".claude/settings.json")).unwrap(), settings, "已裝好的不重寫");
    assert_eq!(std::fs::read(home.path().join(".purrdr/claude-hooks/journal.json")).unwrap(), journal);

    // 最後一支停用:hook 還原。
    disable(&mut client, "claude").await;
    let restored = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap_or_default();
    assert!(!restored.contains("purrdr-host-service claude-hook"));
}

// MARK: - 各種 Agent 的安裝清單(#379)

#[test]
fn every_agent_has_its_own_install_list() {
    let expected: [(AgentKind, &[&str]); 6] = [
        (AgentKind::Claude, &["agent_integration", "claude_hook"]),
        (AgentKind::Codex, &["agent_integration", "codex_pane_title"]),
        (AgentKind::Antigravity, &["agent_integration", "antigravity_approval", "antigravity_usage"]),
        (AgentKind::Grok, &["agent_integration"]),
        (AgentKind::Pi, &["agent_integration"]),
        (AgentKind::Omp, &["agent_integration"]),
    ];
    // 表要涵蓋主機認得的每一種 Agent。
    assert_eq!(expected.len(), AgentKind::ALL.len());
    for (agent, names) in expected {
        let actual: Vec<&str> = items_for(agent).iter().map(|item| item.name()).collect();
        assert_eq!(actual, names, "{}", agent.herdr_name());
    }
}

/// 用真的安裝模組、暫存家目錄的主機服務(herdr 指到不存在的程式:整合那項會失敗並回原因,不碰真的 herdr)。
struct RealSetup {
    home: tempfile::TempDir,
    _herdr: FakeHerdr,
    _service: TestHostService,
    client: TestClient,
}

impl RealSetup {
    async fn start() -> RealSetup {
        let home = tempfile::tempdir().unwrap();
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            codex_home: Some(home.path().join(".codex")),
            claude_managed_settings: Some(home.path().join("managed/managed-settings.json")),
            ..TranscriptEnvironment::default()
        };
        let executor = Arc::new(SystemAgentSetup::new(
            HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new()),
            transcripts.clone(),
        ));
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = start_service_with_agent_setup_and_transcripts(herdr.socket.clone(), transcripts, executor).await;
        let mut client = TestClient::connect(&service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
            .await;
        RealSetup {
            home,
            _herdr: herdr,
            _service: service,
            client,
        }
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.home.path().join(relative)
    }
}

fn item<'a>(reply: &'a Value, agent_name: &str, name: &str) -> &'a Value {
    agent(reply, agent_name)["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["item"] == name)
        .unwrap_or_else(|| panic!("沒有 {name}:{reply}"))
}

#[tokio::test]
async fn enabling_codex_adds_the_title_setting_without_asking_and_disabling_takes_only_that_out() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".codex")).unwrap();
    std::fs::write(setup.path(".codex/config.toml"), "model = \"gpt-5\"\n").unwrap();

    let reply = enable(&mut setup.client, "codex").await;

    assert_eq!(item(&reply, "codex", "codex_pane_title")["state"], "installed");
    assert_eq!(reply["agents"].as_array().unwrap().len(), AgentKind::ALL.len());
    assert!(std::fs::read_to_string(setup.path(".codex/config.toml")).unwrap().contains("thread-id"));
    assert_eq!(agent(&reply, "codex")["restart_required"], true);

    disable(&mut setup.client, "codex").await;

    let restored = std::fs::read_to_string(setup.path(".codex/config.toml")).unwrap();
    assert!(!restored.contains("thread-id"), "{restored}");
    assert!(restored.contains("model = \"gpt-5\""));
}

#[tokio::test]
async fn a_title_setting_the_user_set_themselves_is_left_alone_on_disable() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".codex")).unwrap();
    let mine = "[tui]\nterminal_title = [\"project\", \"thread-id\"]\n";
    std::fs::write(setup.path(".codex/config.toml"), mine).unwrap();

    let reply = enable(&mut setup.client, "codex").await;
    assert_eq!(item(&reply, "codex", "codex_pane_title")["state"], "installed");
    disable(&mut setup.client, "codex").await;

    assert_eq!(std::fs::read_to_string(setup.path(".codex/config.toml")).unwrap(), mine);
}

#[tokio::test]
async fn a_locked_codex_config_is_reported_for_that_item_and_the_activation_stays() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".codex")).unwrap();
    let broken = "this is = = not toml";
    std::fs::write(setup.path(".codex/config.toml"), broken).unwrap();

    let reply = enable(&mut setup.client, "codex").await;

    let title = item(&reply, "codex", "codex_pane_title");
    assert_eq!(
        (title["state"].as_str(), title["reason"].as_str()),
        (Some("locked"), Some("codex_pane_title_config_unsafe"))
    );
    // 其他項照常處理(這裡整合因 herdr 不存在失敗,但沒有被這一項拖累)、啟用紀錄保留。
    assert_eq!(item(&reply, "codex", "agent_integration")["reason"], "agent_integration_herdr_not_found");
    assert_eq!(agent(&reply, "codex")["enabled"], true);
    assert_eq!(std::fs::read_to_string(setup.path(".codex/config.toml")).unwrap(), broken);
}

#[tokio::test]
async fn enabling_antigravity_installs_hook_and_usage_and_disabling_keeps_the_users_own_hooks() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/config")).unwrap();
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    let mine = json!({"my-hook": {"PreToolUse": [{"matcher": "x", "hooks": [{"type": "command", "command": "echo hi"}]}]}});
    std::fs::write(setup.path(".gemini/config/hooks.json"), mine.to_string()).unwrap();

    let reply = enable(&mut setup.client, "agy").await;

    assert_eq!(item(&reply, "agy", "antigravity_approval")["state"], "installed");
    assert_eq!(item(&reply, "agy", "antigravity_usage")["state"], "installed");
    let hooks: Value = serde_json::from_slice(&std::fs::read(setup.path(".gemini/config/hooks.json")).unwrap()).unwrap();
    assert!(hooks.get("purrdr-phone-approval").is_some() && hooks.get("my-hook").is_some());
    assert!(
        std::fs::read_to_string(setup.path(".gemini/antigravity-cli/settings.json"))
            .unwrap()
            .contains("statusLine")
    );

    disable(&mut setup.client, "agy").await;

    let hooks: Value = serde_json::from_slice(&std::fs::read(setup.path(".gemini/config/hooks.json")).unwrap()).unwrap();
    assert_eq!(hooks, mine);
    let settings = std::fs::read_to_string(setup.path(".gemini/antigravity-cli/settings.json")).unwrap_or_default();
    assert!(!settings.contains("statusLine"), "{settings}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_locked_antigravity_hook_does_not_stop_the_usage_item() {
    use std::os::unix::fs::PermissionsExt;
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/config")).unwrap();
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    let hooks_path = setup.path(".gemini/config/hooks.json");
    std::fs::write(&hooks_path, "{}").unwrap();
    std::fs::set_permissions(&hooks_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let reply = enable(&mut setup.client, "agy").await;

    let hook = item(&reply, "agy", "antigravity_approval");
    assert_eq!(
        (hook["state"].as_str(), hook["reason"].as_str()),
        (Some("locked"), Some("antigravity_approval_settings_locked"))
    );
    assert_eq!(item(&reply, "agy", "antigravity_usage")["state"], "installed");
    assert_eq!(std::fs::read_to_string(&hooks_path).unwrap(), "{}");
}

#[tokio::test]
async fn a_missing_antigravity_folder_is_a_failed_item_with_its_reason() {
    let mut setup = RealSetup::start().await;

    let reply = enable(&mut setup.client, "agy").await;

    assert_eq!(item(&reply, "agy", "antigravity_approval")["reason"], "antigravity_approval_not_found");
    assert_eq!(item(&reply, "agy", "antigravity_usage")["reason"], "antigravity_usage_not_found");
    assert_eq!(agent(&reply, "agy")["enabled"], true);
}

#[tokio::test]
async fn other_agents_install_only_the_integration() {
    let mut setup = RealSetup::start().await;

    let reply = enable(&mut setup.client, "grok").await;

    let items = agent(&reply, "grok")["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["item"], "agent_integration");
}

// MARK: - 主機服務啟動時補還原(#389 複審)

#[tokio::test]
async fn a_restore_that_failed_before_a_restart_is_finished_when_the_service_starts() {
    let state_root = tempfile::tempdir().unwrap();
    let state = state_root.path().to_owned();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let first = support::start_service_in_state_directory_with_agent_setup(herdr.socket.clone(), state.clone(), Arc::new(Recorder::default())).await;
    let token = first.device_token.clone();
    let mut a = TestClient::connect_with_token(&first, Some(&token)).await;
    a.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.61.0"}))
        .await;
    enable(&mut a, "claude").await;
    drop(a);
    // 最後一支裝置在沒人連線時被撤銷(主機上的 `purrdr revoke` 直接改裝置檔),背景還原沒做完就重啟了。
    let device_id = first
        .store()
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.name == "測試裝置")
        .unwrap()
        .device_id;
    first.store().revoke(&device_id, SystemTime::now()).unwrap();
    drop(first);

    let recorder = Arc::new(Recorder::default());
    let _restarted = support::start_service_in_state_directory_with_agent_setup(herdr.socket.clone(), state, recorder.clone()).await;

    // 還原在背景做、不擋啟動;沒有任何裝置連進來也會補上。
    for _ in 0..3000 {
        if !recorder.calls().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(recorder.calls(), ["restore claude"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_only_codex_config_is_locked_and_not_written() {
    use std::os::unix::fs::PermissionsExt;
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".codex")).unwrap();
    let config = setup.path(".codex/config.toml");
    std::fs::write(&config, "model = \"gpt-5\"\n").unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o444)).unwrap();

    let reply = enable(&mut setup.client, "codex").await;

    let title = item(&reply, "codex", "codex_pane_title");
    assert_eq!(
        (title["state"].as_str(), title["reason"].as_str()),
        (Some("locked"), Some("codex_pane_title_settings_locked"))
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "model = \"gpt-5\"\n");
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_only_antigravity_settings_file_locks_only_the_usage_item() {
    use std::os::unix::fs::PermissionsExt;
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/config")).unwrap();
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    let settings = setup.path(".gemini/antigravity-cli/settings.json");
    std::fs::write(&settings, "{}").unwrap();
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o444)).unwrap();

    let reply = enable(&mut setup.client, "agy").await;

    let usage = item(&reply, "agy", "antigravity_usage");
    assert_eq!(
        (usage["state"].as_str(), usage["reason"].as_str()),
        (Some("locked"), Some("antigravity_usage_settings_locked"))
    );
    assert_eq!(item(&reply, "agy", "antigravity_approval")["state"], "installed");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{}");
}

#[tokio::test]
async fn files_that_are_not_json_lock_the_item_that_would_have_written_them() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/config")).unwrap();
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    std::fs::write(setup.path(".gemini/config/hooks.json"), "not json").unwrap();
    std::fs::write(setup.path(".gemini/antigravity-cli/settings.json"), "[1,").unwrap();

    let reply = enable(&mut setup.client, "agy").await;

    let approval = item(&reply, "agy", "antigravity_approval");
    assert_eq!(
        (approval["state"].as_str(), approval["reason"].as_str()),
        (Some("locked"), Some("antigravity_approval_settings_not_json"))
    );
    let usage = item(&reply, "agy", "antigravity_usage");
    assert_eq!(
        (usage["state"].as_str(), usage["reason"].as_str()),
        (Some("locked"), Some("antigravity_usage_settings_not_json"))
    );
    assert_eq!(std::fs::read_to_string(setup.path(".gemini/config/hooks.json")).unwrap(), "not json");
}

// MARK: - Antigravity 用量包裝的還原只動 Purrdr 加的部分

#[tokio::test]
async fn disabling_antigravity_removes_only_the_status_line_purrdr_added() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/config")).unwrap();
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    let settings = setup.path(".gemini/antigravity-cli/settings.json");
    enable(&mut setup.client, "agy").await;
    // 使用者在安裝後把 status line 換成自己的(Purrdr 的包裝不在了)。
    let mine = json!({"statusLine": {"type": "command", "command": "echo mine", "enabled": true}, "theme": "dark"});
    std::fs::write(&settings, mine.to_string()).unwrap();

    disable(&mut setup.client, "agy").await;

    let after: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(after["statusLine"]["command"], "echo mine", "使用者自己的 statusLine 不能被刪");
    assert_eq!(after["theme"], "dark");
}

#[tokio::test]
async fn disabling_antigravity_without_an_install_journal_leaves_the_settings_alone() {
    let mut setup = RealSetup::start().await;
    std::fs::create_dir_all(setup.path(".gemini/antigravity-cli")).unwrap();
    let settings = setup.path(".gemini/antigravity-cli/settings.json");
    enable(&mut setup.client, "agy").await;
    let installed = std::fs::read_to_string(&settings).unwrap();
    // 安裝紀錄不見了:Purrdr 不知道哪些是自己加的,就什麼都不動。
    std::fs::remove_dir_all(setup.path(".purrdr/antigravity-usage")).unwrap();

    disable(&mut setup.client, "agy").await;

    assert_eq!(std::fs::read_to_string(&settings).unwrap(), installed);
}
