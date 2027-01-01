//! Agent 偵測與模型目錄(raychiutw/purrdr.host#167;行為對照 app 的 `HostAgentSettings.configurationFolder`、`ModelCatalogCommand`)。

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        Harness::start_with(None).await
    }

    /// `claude_config_dir`:`CLAUDE_CONFIG_DIR`(相對家目錄)。
    async fn start_with(claude_config_dir: Option<&str>) -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let home = tempfile::tempdir().unwrap();
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            claude_config_dir: claude_config_dir.map(|directory| home.path().join(directory)),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn send(&self, message: Value, read_only: bool) -> Value {
        let mut client = if read_only {
            let device = self.service.pair_device("借出的 iPad", true);
            TestClient::connect_with_token(&self.service, Some(&device.device_token)).await
        } else {
            TestClient::connect(&self.service).await
        };
        client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        client.request(message).await
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.home.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn write_seconds_ago(&self, relative: &str, contents: &str, seconds: u64) {
        self.write(relative, contents);
        support::set_written_seconds_ago(&self.home.path().join(relative), seconds);
    }

    async fn installed(&self, read_only: bool) -> Value {
        self.send(json!({"type": "agents.installed", "request_id": "i1"}), read_only).await
    }

    async fn catalog(&self, read_only: bool) -> Value {
        self.send(json!({"type": "model_catalog.read", "request_id": "m1"}), read_only).await
    }
}

fn installed_of(reply: &Value, agent: &str) -> bool {
    reply["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == agent)
        .unwrap_or_else(|| panic!("沒有 {agent}:{reply}"))["installed"]
        .as_bool()
        .unwrap()
}

// MARK: - Agent 偵測

#[tokio::test]
async fn none_installed_lists_every_agent_as_not_installed() {
    let harness = Harness::start().await;

    let reply = harness.installed(false).await;

    assert_eq!(reply["type"], "agents.installed.result", "{reply}");
    let names: Vec<&str> = reply["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["claude", "codex", "grok", "agy", "pi", "omp"], "沒裝也要逐一列出(回應本身就證明連得上)");
    for name in names {
        assert!(!installed_of(&reply, name), "{name}");
    }
}

#[tokio::test]
async fn configuration_folders_in_the_home_directory_mean_installed() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{}");
    harness.write(".gemini/antigravity-cli/settings.json", "{}");
    harness.write(".pi/x", "");
    harness.write(".gemini/other", "");

    let reply = harness.installed(false).await;

    assert!(installed_of(&reply, "claude"));
    assert!(installed_of(&reply, "agy"));
    assert!(installed_of(&reply, "pi"));
    assert!(!installed_of(&reply, "codex"));
    assert!(!installed_of(&reply, "grok"));
    assert!(!installed_of(&reply, "omp"));
}

#[tokio::test]
async fn read_only_devices_can_detect_agents() {
    let harness = Harness::start().await;
    harness.write(".codex/config.toml", "");

    let reply = harness.installed(true).await;

    assert!(installed_of(&reply, "codex"), "{reply}");
}

// MARK: - 模型目錄

#[tokio::test]
async fn model_catalog_returns_the_embedded_catalog_and_no_cache_when_there_is_none() {
    let harness = Harness::start().await;

    let reply = harness.catalog(false).await;

    assert_eq!(reply["type"], "model_catalog.read.result", "{reply}");
    let embedded: Value = serde_json::from_str(reply["catalog"].as_str().unwrap()).unwrap();
    assert!(embedded["models"].as_array().is_some_and(|models| !models.is_empty()), "{reply}");
    assert!(reply.get("claude_cache").is_none(), "沒有快取回空:{reply}");
}

#[tokio::test]
async fn model_catalog_returns_the_newest_claude_cache() {
    let harness = Harness::start().await;
    harness.write_seconds_ago(".claude/cache/model-catalog/aaa-cc.json", r#"{"old":true}"#, 120);
    harness.write_seconds_ago(".claude/cache/model-catalog/bbb-cc.json", r#"{"new":true}"#, 60);
    harness.write(".claude/cache/model-catalog/ccc.json", r#"{"not-cc":true}"#);

    let reply = harness.catalog(true).await;

    assert_eq!(reply["claude_cache"], r#"{"new":true}"#, "只看 *-cc.json,取最新的(唯讀裝置也可用):{reply}");
}

#[tokio::test]
async fn model_catalog_cache_follows_claude_config_dir() {
    let harness = Harness::start_with(Some("custom-claude")).await;
    harness.write("custom-claude/cache/model-catalog/x-cc.json", r#"{"custom":true}"#);
    harness.write(".claude/cache/model-catalog/y-cc.json", r#"{"default":true}"#);

    let reply = harness.catalog(false).await;

    assert_eq!(reply["claude_cache"], r#"{"custom":true}"#, "{reply}");
}

#[tokio::test]
async fn model_catalog_cache_over_the_size_limit_is_truncated_like_the_app_command() {
    let harness = Harness::start().await;
    harness.write(".claude/cache/model-catalog/big-cc.json", &"x".repeat(600_000));

    let reply = harness.catalog(false).await;

    assert_eq!(reply["claude_cache"].as_str().unwrap().len(), 524_288, "與 app 的 head -c 524288 一致");
}
