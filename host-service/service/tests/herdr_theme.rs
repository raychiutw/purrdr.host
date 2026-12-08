//! herdr 主題與主題參考檔(raychiutw/purrdr.host#155、ADR-0019):
//! - `herdr_theme.read` 只讀 herdr 的 config.toml 的 `[theme]`，帶版本指紋，不改設定;
//! - `theme_reference.status`／`install`／`remove` 管理 `~/.purrdr/theme/README.md`，能完整還原。
//!
//! 外部行為只看協定的回應與暫存家目錄裡的檔案(絕不碰真正的 herdr 設定)。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CONFIG: &str = "herdr/config.toml";
const THEME_TOML: &str = "[keys]\nprefix = \"ctrl+b\"\n\n[theme]\nname = \"tokyo-night\"\nauto_switch = true\n\n[theme.custom]\naccent = \"#7aa2f7\"\n\n[theme.custom.dark]\npanel_bg = \"#1a1b26\"\n";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    /// herdr 的設定放在 `<家目錄>/herdr/config.toml`(測試以 `herdr_config_file` 指定)。
    async fn start(config: Option<&str>) -> Harness {
        let home = tempfile::tempdir().unwrap();
        if let Some(config) = config {
            let path = home.path().join(CONFIG);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, config).unwrap();
        }
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            herdr_config_file: Some(home.path().join(CONFIG)),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    async fn send_read_only(&self, message: Value) -> Value {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    async fn read_theme(&self, known_version: Option<&str>) -> Value {
        let mut message = json!({"type": "herdr_theme.read", "request_id": "t1"});
        if let Some(version) = known_version {
            message["known_version"] = json!(version);
        }
        self.send(message).await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn write_config(&self, contents: &str) {
        std::fs::write(self.path(CONFIG), contents).unwrap();
    }
}

fn reference(kind: &str, request_id: &str, installed: bool) -> Value {
    json!({"type": kind, "request_id": request_id, "installed": installed})
}

#[tokio::test]
async fn reads_only_the_theme_tables_with_a_version_fingerprint() {
    let harness = Harness::start(Some(THEME_TOML)).await;

    let reply = harness.read_theme(None).await;

    assert_eq!(reply["type"], "herdr_theme.read.result", "{reply}");
    assert_eq!(reply["state"], "theme");
    assert_eq!(reply["unchanged"], false);
    assert_eq!(reply["version"].as_str().unwrap().len(), 64);
    let toml: toml::Table = reply["toml"].as_str().unwrap().parse().unwrap();
    assert_eq!(toml["theme"]["name"].as_str(), Some("tokyo-night"));
    assert_eq!(toml["theme"]["auto_switch"].as_bool(), Some(true));
    assert_eq!(toml["theme"]["custom"]["accent"].as_str(), Some("#7aa2f7"));
    assert_eq!(toml["theme"]["custom"]["dark"]["panel_bg"].as_str(), Some("#1a1b26"));
    assert!(toml.get("keys").is_none(), "只回 [theme]，不帶其他設定");
}

#[tokio::test]
async fn the_reply_toml_uses_table_headers_and_quoted_strings_the_app_parser_understands() {
    let harness = Harness::start(Some(THEME_TOML)).await;

    let reply = harness.read_theme(None).await;

    let lines: Vec<&str> = reply["toml"].as_str().unwrap().lines().collect();
    assert!(lines.contains(&"[theme]"), "{lines:?}");
    assert!(lines.contains(&"[theme.custom]"), "{lines:?}");
    assert!(lines.contains(&"[theme.custom.dark]"), "{lines:?}");
    assert!(lines.contains(&"name = \"tokyo-night\""), "{lines:?}");
    assert!(lines.contains(&"auto_switch = true"), "{lines:?}");
}

#[tokio::test]
async fn an_unchanged_version_skips_the_contents() {
    let harness = Harness::start(Some(THEME_TOML)).await;
    let first = harness.read_theme(None).await;
    let version = first["version"].as_str().unwrap().to_owned();

    let again = harness.read_theme(Some(&version)).await;

    assert_eq!(again["unchanged"], true, "{again}");
    assert_eq!(again["version"], version);
    assert!(again.get("toml").is_none());
}

#[tokio::test]
async fn a_changed_config_gets_a_new_version_and_the_new_contents() {
    let harness = Harness::start(Some(THEME_TOML)).await;
    let first = harness.read_theme(None).await;
    let old_version = first["version"].as_str().unwrap().to_owned();
    harness.write_config("[theme]\nname = \"nord\"\n");

    let again = harness.read_theme(Some(&old_version)).await;

    assert_eq!(again["unchanged"], false, "{again}");
    assert_ne!(again["version"], old_version);
    assert!(again["toml"].as_str().unwrap().contains("nord"));
}

#[tokio::test]
async fn a_missing_config_is_reported_as_missing_without_a_version() {
    let harness = Harness::start(None).await;

    let reply = harness.read_theme(None).await;

    assert_eq!(reply["type"], "herdr_theme.read.result", "{reply}");
    assert_eq!(reply["state"], "missing");
    assert_eq!(reply["unchanged"], false);
    assert!(reply.get("version").is_none());
    assert!(reply.get("toml").is_none());
}

#[tokio::test]
async fn a_config_without_a_theme_table_is_reported_as_no_theme() {
    let harness = Harness::start(Some("[keys]\nprefix = \"ctrl+b\"\n")).await;

    let reply = harness.read_theme(None).await;

    assert_eq!(reply["state"], "no_theme", "{reply}");
    assert_eq!(reply["version"].as_str().unwrap().len(), 64);
    assert!(reply.get("toml").is_none());
}

#[tokio::test]
async fn a_broken_config_is_reported_as_invalid_and_the_connection_keeps_working() {
    let harness = Harness::start(Some("[theme\nname = ")).await;
    let mut client = TestClient::connect(&harness.service).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let reply = client.request(json!({"type": "herdr_theme.read", "request_id": "t1"})).await;
    let after = client.request(json!({"type": "claude_hooks.status", "request_id": "p1"})).await;

    assert_eq!(reply["type"], "herdr_theme.read.result", "{reply}");
    assert_eq!(reply["state"], "invalid");
    assert_eq!(reply["version"].as_str().unwrap().len(), 64);
    assert!(reply.get("toml").is_none());
    assert_eq!(after["request_id"], "p1");
    assert_ne!(after["type"], "error", "{after}");
}

#[tokio::test]
async fn reading_never_changes_the_herdr_config() {
    let harness = Harness::start(Some(THEME_TOML)).await;

    harness.read_theme(None).await;

    assert_eq!(std::fs::read_to_string(harness.path(CONFIG)).unwrap(), THEME_TOML);
    assert!(!harness.path(".purrdr").exists());
}

#[tokio::test]
async fn the_config_path_follows_the_same_rules_as_the_herdr_shortcut_install() {
    let explicit = SocketEnvironment {
        home: Some("/home/demo".into()),
        herdr_config_path: Some("/custom/herdr.toml".into()),
        xdg_config_home: Some("/xdg".into()),
        ..SocketEnvironment::default()
    };
    let xdg = SocketEnvironment {
        home: Some("/home/demo".into()),
        xdg_config_home: Some("/xdg".into()),
        ..SocketEnvironment::default()
    };
    let default = SocketEnvironment {
        home: Some("/home/demo".into()),
        ..SocketEnvironment::default()
    };
    let windows = SocketEnvironment {
        user_profile: Some(r"C:\Users\demo".into()),
        app_data: Some(r"D:\Roaming".into()),
        ..SocketEnvironment::default()
    };

    let resolve = |platform, environment: &SocketEnvironment| TranscriptEnvironment::resolve(platform, environment).herdr_config_file;

    assert_eq!(resolve(Platform::Unix, &explicit), Some(PathBuf::from("/custom/herdr.toml")));
    assert_eq!(resolve(Platform::Unix, &xdg), Some(PathBuf::from("/xdg").join("herdr").join("config.toml")));
    assert_eq!(
        resolve(Platform::Unix, &default),
        Some(PathBuf::from("/home/demo").join(".config").join("herdr").join("config.toml"))
    );
    assert_eq!(
        resolve(Platform::Windows, &windows),
        Some(PathBuf::from(r"D:\Roaming").join("herdr").join("config.toml"))
    );
}

#[tokio::test]
async fn install_writes_the_reference_file_and_an_install_journal() {
    let harness = Harness::start(None).await;

    let installed = harness.send(json!({"type": "theme_reference.install", "request_id": "i1"})).await;
    let status = harness.send(json!({"type": "theme_reference.status", "request_id": "s1"})).await;

    assert_eq!(installed, reference("theme_reference.install.result", "i1", true));
    assert_eq!(status, reference("theme_reference.status.result", "s1", true));
    let readme = std::fs::read_to_string(harness.path(".purrdr/theme/README.md")).unwrap();
    assert!(readme.starts_with("# Purrdr host theme\n"), "{readme}");
    assert!(readme.contains("[theme.custom]") && readme.contains("4.5:1"));
    let journal: Value = serde_json::from_str(&std::fs::read_to_string(harness.path(".purrdr/theme/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["version"], 1);
}

#[tokio::test]
async fn installing_twice_is_harmless() {
    let harness = Harness::start(None).await;
    harness.send(json!({"type": "theme_reference.install", "request_id": "i1"})).await;
    let first = std::fs::read(harness.path(".purrdr/theme/README.md")).unwrap();

    let second = harness.send(json!({"type": "theme_reference.install", "request_id": "i2"})).await;

    assert_eq!(second, reference("theme_reference.install.result", "i2", true));
    assert_eq!(std::fs::read(harness.path(".purrdr/theme/README.md")).unwrap(), first);
}

#[tokio::test]
async fn install_does_not_touch_the_herdr_config() {
    let harness = Harness::start(Some(THEME_TOML)).await;

    harness.send(json!({"type": "theme_reference.install", "request_id": "i1"})).await;

    assert_eq!(std::fs::read_to_string(harness.path(CONFIG)).unwrap(), THEME_TOML);
}

#[tokio::test]
async fn remove_deletes_the_whole_folder_and_leaves_the_host_as_before() {
    let harness = Harness::start(None).await;
    harness.send(json!({"type": "theme_reference.install", "request_id": "i1"})).await;

    let removed = harness.send(json!({"type": "theme_reference.remove", "request_id": "x1"})).await;

    assert_eq!(removed, reference("theme_reference.remove.result", "x1", false));
    assert!(!harness.path(".purrdr/theme").exists());
}

#[tokio::test]
async fn remove_without_an_install_changes_nothing() {
    let harness = Harness::start(None).await;

    let removed = harness.send(json!({"type": "theme_reference.remove", "request_id": "x1"})).await;

    assert_eq!(removed, reference("theme_reference.remove.result", "x1", false));
    assert!(!harness.path(".purrdr").exists());
}

#[tokio::test]
async fn status_is_false_when_the_user_deleted_the_reference_file() {
    let harness = Harness::start(None).await;
    harness.send(json!({"type": "theme_reference.install", "request_id": "i1"})).await;
    std::fs::remove_file(harness.path(".purrdr/theme/README.md")).unwrap();

    let status = harness.send(json!({"type": "theme_reference.status", "request_id": "s1"})).await;

    assert_eq!(status, reference("theme_reference.status.result", "s1", false));
}

#[tokio::test]
async fn read_only_device_cannot_install_or_remove_but_can_read() {
    let harness = Harness::start(Some(THEME_TOML)).await;

    let install = harness.send_read_only(json!({"type": "theme_reference.install", "request_id": "i2"})).await;
    let remove = harness.send_read_only(json!({"type": "theme_reference.remove", "request_id": "x2"})).await;
    let status = harness.send_read_only(json!({"type": "theme_reference.status", "request_id": "s2"})).await;
    let theme = harness.send_read_only(json!({"type": "herdr_theme.read", "request_id": "t2"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status, reference("theme_reference.status.result", "s2", false));
    assert_eq!(theme["state"], "theme", "{theme}");
    assert!(!harness.path(".purrdr").exists());
}

#[tokio::test]
async fn a_broken_install_journal_is_reported_instead_of_guessing() {
    let harness = Harness::start(None).await;
    std::fs::create_dir_all(harness.path(".purrdr/theme")).unwrap();
    std::fs::write(harness.path(".purrdr/theme/journal.json"), "{not json").unwrap();

    let status = harness.send(json!({"type": "theme_reference.status", "request_id": "s1"})).await;

    assert_eq!(status["code"], "host_write_failed", "{status}");
}

#[tokio::test]
async fn welcome_announces_the_herdr_theme_feature() {
    let harness = Harness::start(None).await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("herdr_theme")), "{welcome}");
}
