//! Claude 方案用量的舊 status line 包裝(raychiutw/purrdr.host#62、#64、#141):
//! - 0.56.0 起不再安裝;已裝的(app 經 SSH 或舊主機服務，新舊安裝紀錄)在主機服務啟動時與 `claude_usage.install`／`remove` 還原;
//! - `usage.session_context`(每個 session)仍讀包裝留下的檔案。用量本身走 API,見 `claude_plan_usage.rs`。
//!
//! 以真正的 WebSocket client 從協定這一端驗證，外部行為只看回應與暫存家目錄裡的檔案(絕不碰真正的家目錄)。

use crate::support;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const WRAPPER_SH: &str = include_str!("../../../claude-usage/statusline.sh");
const WRAPPER_PS1: &str = include_str!("../../../claude-usage/statusline.ps1");

/// 這個平台的主機服務寫進 `statusLine.command` 的指令:Windows 是 PowerShell 版(家目錄的反斜線換成 `/`),其他是 `.sh` 版。
fn expected_wrapper_command(home: &std::path::Path) -> String {
    if cfg!(windows) {
        let home = home.to_string_lossy().replace('\\', "/");
        format!("powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File '{home}/.purrdr/claude-usage/statusline.ps1'")
    } else {
        "~/.purrdr/claude-usage/statusline.sh".to_owned()
    }
}

/// 這個平台安裝的包裝腳本檔名(相對家目錄)與內容。
const WRAPPER_FILE: &str = if cfg!(windows) {
    ".purrdr/claude-usage/statusline.ps1"
} else {
    ".purrdr/claude-usage/statusline.sh"
};
const WRAPPER_SCRIPT: &str = if cfg!(windows) { WRAPPER_PS1 } else { WRAPPER_SH };

// MARK: - 測試環境

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    /// 家目錄已有 `.claude/`(裝了 Claude Code)。
    async fn start() -> Harness {
        let harness = Harness::start_bare(None).await;
        std::fs::create_dir_all(harness.home.path().join(".claude")).unwrap();
        harness
    }

    /// 家目錄是空的;`claude_config_dir` 是 `CLAUDE_CONFIG_DIR`(相對家目錄)。
    async fn start_bare(claude_config_dir: Option<&str>) -> Harness {
        Harness::start_in(tempfile::tempdir().unwrap(), claude_config_dir).await
    }

    /// 主機服務啟動前，以 `prepare` 在家目錄放好檔案(拿到 `(相對路徑, 內容)` 的寫入函式與家目錄)。
    async fn start_after(prepare: impl FnOnce(&dyn Fn(&str, &str), &Path)) -> Harness {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().to_owned();
        let write = |relative: &str, contents: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        prepare(&write, home.path());
        Harness::start_in(home, None).await
    }

    async fn start_in(home: TempDir, claude_config_dir: Option<&str>) -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            claude_config_dir: claude_config_dir.map(|directory| home.path().join(directory)),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        client
    }

    async fn send(&self, message: Value) -> Value {
        self.client().await.request(message).await
    }

    async fn send_read_only(&self, message: Value) -> Value {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        client.request(message).await
    }

    async fn install(&self) -> Value {
        self.send(json!({"type": "claude_usage.install", "request_id": "i1"})).await
    }

    async fn remove(&self) -> Value {
        self.send(json!({"type": "claude_usage.remove", "request_id": "x1"})).await
    }

    async fn status(&self) -> Value {
        self.send(json!({"type": "claude_usage.status", "request_id": "s1"})).await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn read(&self, relative: &str) -> Option<String> {
        std::fs::read_to_string(self.path(relative)).ok()
    }

    fn settings(&self) -> Value {
        serde_json::from_str(&self.read(".claude/settings.json").expect("settings.json 存在")).unwrap()
    }

    fn exists(&self, relative: &str) -> bool {
        self.path(relative).exists()
    }

    fn wrapper_command(&self) -> String {
        expected_wrapper_command(self.home.path())
    }

    /// 模擬 0.55.x 以前裝好的包裝：目前的設定換上包裝，安裝紀錄記下安裝前後的內容。
    fn old_install(&self) {
        let original = self.read(".claude/settings.json");
        let mut settings: Value = original.as_deref().map_or_else(|| json!({}), |text| serde_json::from_str(text).unwrap());
        settings["statusLine"] = json!({"type": "command", "command": self.wrapper_command()});
        let installed = serde_json::to_string_pretty(&settings).unwrap();
        self.write(".claude/settings.json", &installed);
        self.write(".purrdr/claude-usage/journal.json", &app_journal(original.as_deref(), &installed));
        self.write(WRAPPER_FILE, WRAPPER_SCRIPT);
    }

    /// app(Foundation `JSONSerialization`,prettyPrinted + sortedKeys)寫的設定:鍵與值之間是 ` : `。
    fn app_installed_settings(&self, extra_before: &str) -> String {
        app_installed_settings_in(self.home.path(), extra_before)
    }
}

fn app_installed_settings_in(home: &Path, extra_before: &str) -> String {
    let command = expected_wrapper_command(home);
    format!("{{\n{extra_before}  \"statusLine\" : {{\n    \"command\" : \"{command}\",\n    \"type\" : \"command\"\n  }}\n}}\n")
}

fn state(kind: &str, request_id: &str, installed: bool, wrapper_active: bool, claude_found: bool) -> Value {
    json!({"type": kind, "request_id": request_id, "installed": installed, "wrapper_active": wrapper_active, "claude_found": claude_found})
}

fn encoded(text: &str) -> String {
    STANDARD.encode(text)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn rfc3339(seconds: u64) -> String {
    humantime::format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs(seconds)).to_string()
}

/// app(Swift `JSONEncoder`,sortedKeys)寫的安裝紀錄:`/` 會跳脫成 `\/`,所以路徑與 base64 裡的 `/` 都是 `\/`。
fn app_journal(original: Option<&str>, installed: &str) -> String {
    let mut entry = json!({"path": ".claude/settings.json", "installed": encoded(installed)});
    if let Some(original) = original {
        entry["original"] = json!(encoded(original));
    }
    json!({"version": 1, "entries": [entry]}).to_string().replace('/', "\\/")
}

/// 新格式安裝紀錄(purrdr.ios#790):沒有 `installed`,只有安裝後內容的 SHA-256(小寫 hex)`installedDigest`。
fn digest_journal(original: Option<&str>, installed: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(installed.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    let mut entry = json!({"path": ".claude/settings.json", "installedDigest": digest});
    if let Some(original) = original {
        entry["original"] = json!(encoded(original));
    }
    json!({"version": 1, "entries": [entry]}).to_string().replace('/', "\\/")
}

#[tokio::test]
async fn read_only_device_cannot_install_or_remove_but_can_read_status() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{}");

    let install = harness.send_read_only(json!({"type": "claude_usage.install", "request_id": "i2"})).await;
    let remove = harness.send_read_only(json!({"type": "claude_usage.remove", "request_id": "x2"})).await;
    let status = harness.send_read_only(json!({"type": "claude_usage.status", "request_id": "s2"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status, state("claude_usage.status.result", "s2", true, false, true), "{status}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{}"));
    assert!(!harness.exists(".purrdr"));
}

// MARK: - 啟動時還原舊包裝(raychiutw/purrdr.host#141)

const OLD_ORIGINAL: &str = "{\n  \"statusLine\": { \"type\": \"command\", \"command\": \"~/old/line.sh\" },\n  \"theme\": \"dark\"\n}\n";

#[tokio::test]
async fn startup_restores_an_old_wrapper_byte_identically() {
    let harness = Harness::start_after(|write, home| {
        let installed = app_installed_settings_in(home, "  \"theme\" : \"dark\",\n");
        write(".claude/settings.json", &installed);
        write(".purrdr/claude-usage/journal.json", &app_journal(Some(OLD_ORIGINAL), &installed));
        write(WRAPPER_FILE, WRAPPER_SCRIPT);
        write(".purrdr/claude-usage/original-command", "~/old/line.sh");
        write(".purrdr/claude-usage/usage.json", "{}");
    })
    .await;

    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(OLD_ORIGINAL));
    assert!(!harness.exists(".purrdr/claude-usage"), "包裝資料夾移除");
    assert_eq!(harness.status().await, state("claude_usage.status.result", "s1", true, false, true));
}

#[tokio::test]
async fn startup_restores_a_digest_only_journal() {
    let harness = Harness::start_after(|write, home| {
        let installed = app_installed_settings_in(home, "  \"theme\" : \"dark\",\n");
        write(".claude/settings.json", &installed);
        write(".purrdr/claude-usage/journal.json", &digest_journal(Some(OLD_ORIGINAL), &installed));
    })
    .await;

    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(OLD_ORIGINAL));
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn startup_only_undoes_the_status_line_and_keeps_the_users_later_edits() {
    let harness = Harness::start_after(|write, home| {
        let installed = app_installed_settings_in(home, "  \"theme\" : \"dark\",\n");
        write(
            ".claude/settings.json",
            &app_installed_settings_in(home, "  \"model\" : \"opus\",\n  \"theme\" : \"dark\",\n"),
        );
        write(".purrdr/claude-usage/journal.json", &app_journal(Some(OLD_ORIGINAL), &installed));
    })
    .await;

    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": "~/old/line.sh"}, "theme": "dark", "model": "opus"})
    );
}

#[tokio::test]
async fn startup_leaves_a_status_line_the_user_replaced() {
    let replaced = json!({"statusLine": {"type": "command", "command": "echo mine"}}).to_string();
    let harness = Harness::start_after(|write, home| {
        let installed = app_installed_settings_in(home, "");
        write(".claude/settings.json", &replaced);
        write(".purrdr/claude-usage/journal.json", &app_journal(Some(OLD_ORIGINAL), &installed));
    })
    .await;

    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(replaced.as_str()));
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn startup_with_an_unreadable_journal_changes_nothing() {
    let harness = Harness::start_after(|write, home| {
        write(".claude/settings.json", &app_installed_settings_in(home, ""));
        write(".purrdr/claude-usage/journal.json", "not json");
    })
    .await;

    assert_eq!(harness.read(".purrdr/claude-usage/journal.json").as_deref(), Some("not json"));
    assert_eq!(harness.read(".claude/settings.json"), Some(harness.app_installed_settings("")));
}

#[tokio::test]
async fn install_no_longer_writes_a_wrapper() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");

    let reply = harness.install().await;

    assert_eq!(reply, state("claude_usage.install.result", "i1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{\"theme\":\"dark\"}"));
    assert!(!harness.exists(".purrdr"));
}

#[tokio::test]
async fn install_restores_an_old_wrapper_installed_after_startup() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");
    harness.old_install();

    let reply = harness.install().await;

    assert_eq!(reply, state("claude_usage.install.result", "i1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{\"theme\":\"dark\"}"));
    assert!(!harness.exists(".purrdr/claude-usage"));
}

// MARK: - 狀態

#[tokio::test]
async fn status_without_claude_directory_reports_not_found() {
    let harness = Harness::start_bare(None).await;

    assert_eq!(harness.status().await, state("claude_usage.status.result", "s1", true, false, false));
}

#[tokio::test]
async fn unreadable_journal_is_reported_and_never_overwritten() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{}");
    harness.write(".purrdr/claude-usage/journal.json", "not json");

    let status = harness.status().await;
    let install = harness.install().await;
    let remove = harness.remove().await;

    for reply in [status, install, remove] {
        assert_eq!(reply["code"], "host_write_failed", "{reply}");
    }
    assert_eq!(harness.read(".purrdr/claude-usage/journal.json").as_deref(), Some("not json"));
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{}"));
}

// MARK: - 還原

#[tokio::test]
async fn remove_restores_byte_identical_settings_when_unchanged() {
    let harness = Harness::start().await;
    // 刻意不是 app／主機服務會產生的排版:四格縮排、CRLF、沒有結尾換行、非 ASCII。
    let original = "{\r\n    \"statusLine\": {\"type\": \"command\", \"command\": \"echo 貓\"},\r\n    \"theme\":   \"dark\"\r\n}";
    harness.write(".claude/settings.json", original);
    harness.old_install();
    assert_ne!(harness.read(".claude/settings.json").as_deref(), Some(original));

    let reply = harness.remove().await;

    assert_eq!(reply, state("claude_usage.remove.result", "x1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(original), "與安裝前完全相同");
    assert!(!harness.exists(".purrdr/claude-usage"), "包裝資料夾移除");
}

#[tokio::test]
async fn remove_after_user_edited_settings_only_undoes_the_status_line() {
    let harness = Harness::start().await;
    harness.write(
        ".claude/settings.json",
        &json!({"statusLine": {"type": "command", "command": "echo mine", "padding": 1}, "theme": "dark"}).to_string(),
    );
    harness.old_install();
    let mut settings = harness.settings();
    settings["model"] = json!("opus");
    harness.write(".claude/settings.json", &settings.to_string());

    let reply = harness.remove().await;

    assert_eq!(reply["type"], "claude_usage.remove.result", "{reply}");
    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": "echo mine", "padding": 1}, "theme": "dark", "model": "opus"}),
        "statusLine 換回原本的,使用者後來加的 model 保留"
    );
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_after_user_edit_drops_status_line_when_there_was_none_before() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");
    harness.old_install();
    let mut settings = harness.settings();
    settings["model"] = json!("opus");
    harness.write(".claude/settings.json", &settings.to_string());

    harness.remove().await;

    assert_eq!(harness.settings(), json!({"theme": "dark", "model": "opus"}));
}

#[tokio::test]
async fn remove_leaves_a_status_line_the_user_replaced_after_install() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"statusLine\":{\"type\":\"command\",\"command\":\"echo first\"}}");
    harness.old_install();
    let replaced = json!({"statusLine": {"type": "command", "command": "echo second"}, "theme": "light"}).to_string();
    harness.write(".claude/settings.json", &replaced);

    harness.remove().await;

    assert_eq!(
        harness.read(".claude/settings.json").as_deref(),
        Some(replaced.as_str()),
        "不動使用者自己換的 status line"
    );
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_respects_a_settings_file_the_user_deleted_after_install() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");
    harness.old_install();
    std::fs::remove_file(harness.path(".claude/settings.json")).unwrap();

    let reply = harness.remove().await;

    assert_eq!(reply["type"], "claude_usage.remove.result", "{reply}");
    assert!(!harness.exists(".claude/settings.json"), "使用者刪掉的不再建立");
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_with_edited_invalid_settings_is_refused_and_keeps_everything() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");
    harness.old_install();
    harness.write(".claude/settings.json", "{ broken");

    let reply = harness.remove().await;

    assert_eq!(reply["code"], "claude_settings_not_json", "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{ broken"));
    assert!(harness.exists(".purrdr/claude-usage/journal.json"), "沒還原成功就保留紀錄,之後還能還原");
}

#[tokio::test]
async fn remove_without_a_journal_does_nothing() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{\"theme\":\"dark\"}");
    harness.write(".purrdr/claude-usage/usage.json", "{}");

    let reply = harness.remove().await;

    assert_eq!(reply, state("claude_usage.remove.result", "x1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some("{\"theme\":\"dark\"}"));
    assert!(harness.exists(".purrdr/claude-usage/usage.json"));
}

// MARK: - 與 app 的安裝紀錄互通

#[tokio::test]
async fn remove_restores_an_install_made_by_the_app_over_ssh() {
    let harness = Harness::start().await;
    let original = "{\n  \"statusLine\": { \"type\": \"command\", \"command\": \"~/old/line.sh\" },\n  \"theme\": \"dark\"\n}\n";
    // app 裝出來的設定、紀錄、包裝與原本的指令。
    let installed = harness.app_installed_settings("  \"theme\" : \"dark\",\n");
    harness.write(".claude/settings.json", &installed);
    harness.write(".purrdr/claude-usage/journal.json", &app_journal(Some(original), &installed));
    harness.write(WRAPPER_FILE, "#!/bin/sh\n");
    harness.write(".purrdr/claude-usage/original-command", "~/old/line.sh");
    harness.write(".purrdr/claude-usage/usage.json", "{}");
    assert_eq!(harness.status().await, state("claude_usage.status.result", "s1", true, true, true));

    let reply = harness.remove().await;

    assert_eq!(reply, state("claude_usage.remove.result", "x1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(original), "byte 相同地換回");
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_merges_an_app_install_the_user_edited_afterwards() {
    let harness = Harness::start().await;
    let original = "{\"statusLine\":{\"type\":\"command\",\"command\":\"~/old/line.sh\"}}";
    let installed = harness.app_installed_settings("");
    harness.write(".claude/settings.json", &harness.app_installed_settings("  \"model\" : \"opus\",\n"));
    harness.write(".purrdr/claude-usage/journal.json", &app_journal(Some(original), &installed));

    harness.remove().await;

    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": "~/old/line.sh"}, "model": "opus"})
    );
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_deletes_settings_the_app_created_and_nothing_else() {
    let harness = Harness::start().await;
    let installed = harness.app_installed_settings("");
    harness.write(".claude/settings.json", &installed);
    harness.write(".purrdr/claude-usage/journal.json", &app_journal(None, &installed));

    harness.remove().await;

    assert!(!harness.exists(".claude/settings.json"));
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_ignores_unknown_journal_fields_and_removes_created_directories_when_empty() {
    let harness = Harness::start_bare(None).await;
    let installed = harness.app_installed_settings("");
    let journal = json!({
        "version": 1,
        "entries": [{"path": ".claude/settings.json", "installed": encoded(&installed)}],
        "createdDirectories": [".claude"],
        "somethingNew": true,
    })
    .to_string();
    harness.write(".claude/settings.json", &installed);
    harness.write(".purrdr/claude-usage/journal.json", &journal);

    harness.remove().await;

    assert!(!harness.exists(".claude"), "安裝時建立、現在是空的資料夾移除");
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_refuses_journal_paths_outside_the_settings_file() {
    let harness = Harness::start().await;
    harness.write("victim.txt", "keep me");
    // 家目錄底下但不是 settings.json、跳出家目錄、絕對路徑:都不能被一份被竄改的紀錄拿來刪檔或覆寫。
    for path in ["../victim.txt", "victim.txt", ".claude/../victim.txt", "/etc/hosts"] {
        let journal = json!({"version": 1, "entries": [{"path": path, "installed": encoded("keep me")}]}).to_string();
        harness.write(".purrdr/claude-usage/journal.json", &journal);

        let reply = harness.remove().await;

        assert_eq!(reply["code"], "host_write_failed", "{path}: {reply}");
        assert_eq!(harness.read("victim.txt").as_deref(), Some("keep me"), "{path}");
        assert!(harness.exists(".purrdr/claude-usage/journal.json"), "{path}");
    }
}

// MARK: - 每個 session 的 context

fn session_file(session_id: &str, captured_at: u64, context_window: Value) -> String {
    json!({"captured_at": captured_at, "session_id": session_id, "status_line_input": {"session_id": session_id, "context_window": context_window}}).to_string()
}

fn write_session(harness: &Harness, session_id: &str, captured_at: u64, context_window: Value) {
    harness.write(
        &format!(".purrdr/claude-usage/sessions/{session_id}.json"),
        &session_file(session_id, captured_at, context_window),
    );
}

#[tokio::test]
async fn session_context_returns_each_requested_session_in_request_order() {
    let harness = Harness::start().await;
    let first = now() - 100;
    let second = now() - 50;
    write_session(
        &harness,
        "5d1c9f0e-3b7a",
        first,
        json!({"used_percentage": 23.5, "context_window_size": 200_000}),
    );
    write_session(
        &harness,
        "other_session.v2",
        second,
        json!({"used_percentage": null, "context_window_size": 1_000_000}),
    );
    write_session(&harness, "not-asked", now(), json!({"used_percentage": 1}));

    let reply = harness
        .send(json!({"type": "usage.session_context", "request_id": "c1", "session_ids": ["other_session.v2", "missing", "5d1c9f0e-3b7a"]}))
        .await;

    assert_eq!(
        reply,
        json!({"type": "usage.session_context.result", "request_id": "c1", "sessions": [
            {"session_id": "other_session.v2", "captured_at": rfc3339(second), "context_window_size": 1_000_000},
            {"session_id": "5d1c9f0e-3b7a", "captured_at": rfc3339(first), "used_percentage": 23.5, "context_window_size": 200_000},
        ]}),
        "{reply}"
    );
}

#[tokio::test]
async fn session_context_requires_a_non_empty_list_of_at_most_50_ids() {
    let harness = Harness::start().await;
    write_session(&harness, "abc", now(), json!({"used_percentage": 1}));
    let fifty: Vec<String> = (0..50).map(|index| format!("s{index}")).collect();
    let fifty_one: Vec<String> = (0..51).map(|index| format!("s{index}")).collect();

    for (label, message) in [
        ("省略", json!({"type": "usage.session_context", "request_id": "c1"})),
        ("空陣列", json!({"type": "usage.session_context", "request_id": "c1", "session_ids": []})),
        ("51 個", json!({"type": "usage.session_context", "request_id": "c1", "session_ids": fifty_one})),
    ] {
        let reply = harness.send(message).await;
        assert_eq!(reply["type"], "error", "{label}: {reply}");
        assert_eq!(reply["code"], "invalid_message", "{label}: {reply}");
    }
    let reply = harness
        .send(json!({"type": "usage.session_context", "request_id": "c2", "session_ids": fifty}))
        .await;
    assert_eq!(reply["type"], "usage.session_context.result", "50 個合法:{reply}");
}

#[tokio::test]
async fn session_context_without_a_folder_is_empty() {
    let harness = Harness::start_bare(None).await;

    let some = harness
        .send(json!({"type": "usage.session_context", "request_id": "c2", "session_ids": ["abc"]}))
        .await;

    assert_eq!(some, json!({"type": "usage.session_context.result", "request_id": "c2", "sessions": []}));
}

#[tokio::test]
async fn session_context_clamps_the_percentage_and_ignores_odd_sizes() {
    let harness = Harness::start().await;
    write_session(&harness, "a", now(), json!({"used_percentage": 250, "context_window_size": -5}));
    write_session(&harness, "b", now(), json!({"used_percentage": "40", "context_window_size": "big"}));

    let reply = harness
        .send(json!({"type": "usage.session_context", "request_id": "c1", "session_ids": ["a", "b"]}))
        .await;

    assert_eq!(reply["sessions"][0]["used_percentage"], 100.0, "{reply}");
    assert!(reply["sessions"][0].get("context_window_size").is_none(), "{reply}");
    assert!(reply["sessions"][1].get("used_percentage").is_none(), "{reply}");
    assert!(reply["sessions"][1].get("context_window_size").is_none(), "{reply}");
}

#[tokio::test]
async fn session_context_rejects_invalid_session_ids_without_reading_anything() {
    let harness = Harness::start().await;
    write_session(&harness, "good", now(), json!({"used_percentage": 1}));
    harness.write("secret.json", &session_file("secret", now(), json!({"used_percentage": 99})));
    let too_long = "a".repeat(129);
    for bad in [
        "",
        ".",
        "..",
        "../secret",
        "a/b",
        "a\\b",
        "with space",
        "貓",
        "a\u{0}b",
        too_long.as_str(),
        "a.json/../../secret",
    ] {
        let reply = harness
            .send(json!({"type": "usage.session_context", "request_id": "c1", "session_ids": ["good", bad]}))
            .await;

        assert_eq!(reply["type"], "error", "{bad:?}: {reply}");
        assert_eq!(reply["code"], "invalid_message", "{bad:?}: {reply}");
        assert_eq!(reply["request_id"], "c1");
    }
    let longest_valid = "a".repeat(128);
    write_session(&harness, &longest_valid, now(), json!({"used_percentage": 2}));
    let reply = harness
        .send(json!({"type": "usage.session_context", "request_id": "c2", "session_ids": [longest_valid, "..a", "a.."]}))
        .await;
    assert_eq!(
        reply["type"], "usage.session_context.result",
        "128 字以內的 A-Za-z0-9._- 都合法(只有 . 與 .. 不行):{reply}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn session_context_never_follows_symlinks_out_of_the_folder() {
    let harness = Harness::start().await;
    harness.write("outside.json", &session_file("link", now(), json!({"used_percentage": 99})));
    std::fs::create_dir_all(harness.path(".purrdr/claude-usage/sessions")).unwrap();
    std::os::unix::fs::symlink(harness.path("outside.json"), harness.path(".purrdr/claude-usage/sessions/link.json")).unwrap();

    let named = harness
        .send(json!({"type": "usage.session_context", "request_id": "c1", "session_ids": ["link"]}))
        .await;

    assert_eq!(named["sessions"], json!([]), "{named}");
}

// MARK: - 只存雜湊的新格式安裝紀錄(purrdr.ios#789、#790)

#[tokio::test]
async fn remove_restores_a_digest_only_journal_when_settings_are_unchanged() {
    let harness = Harness::start().await;
    let original = "{\n  \"statusLine\": { \"type\": \"command\", \"command\": \"~/old/line.sh\" },\n  \"theme\": \"dark\"\n}\n";
    let installed = harness.app_installed_settings("  \"theme\" : \"dark\",\n");
    harness.write(".claude/settings.json", &installed);
    harness.write(".purrdr/claude-usage/journal.json", &digest_journal(Some(original), &installed));

    let reply = harness.remove().await;

    assert_eq!(reply, state("claude_usage.remove.result", "x1", true, false, true), "{reply}");
    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(original), "byte 相同地換回");
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_merges_a_digest_only_journal_the_user_edited_afterwards() {
    let harness = Harness::start().await;
    let original = "{\"statusLine\":{\"type\":\"command\",\"command\":\"~/old/line.sh\"}}";
    let installed = harness.app_installed_settings("");
    harness.write(".claude/settings.json", &harness.app_installed_settings("  \"model\" : \"opus\",\n"));
    harness.write(".purrdr/claude-usage/journal.json", &digest_journal(Some(original), &installed));

    harness.remove().await;

    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": "~/old/line.sh"}, "model": "opus"})
    );
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn remove_deletes_settings_created_by_a_digest_only_journal() {
    let harness = Harness::start().await;
    let installed = harness.app_installed_settings("");
    harness.write(".claude/settings.json", &installed);
    harness.write(".purrdr/claude-usage/journal.json", &digest_journal(None, &installed));

    harness.remove().await;

    assert!(!harness.exists(".claude/settings.json"));
    assert!(!harness.exists(".purrdr/claude-usage"));
}

#[tokio::test]
async fn content_wins_when_a_journal_has_both_installed_and_digest() {
    let harness = Harness::start().await;
    let original = "{\"theme\":\"dark\"}";
    let installed = harness.app_installed_settings("");
    harness.write(".claude/settings.json", &installed);
    // 雜湊是錯的,但有 installed 內容就以內容為準。
    let journal = json!({"version": 1, "entries": [{
        "path": ".claude/settings.json", "installed": encoded(&installed),
        "installedDigest": "0".repeat(64), "original": encoded(original),
    }]})
    .to_string();
    harness.write(".purrdr/claude-usage/journal.json", &journal);

    harness.remove().await;

    assert_eq!(harness.read(".claude/settings.json").as_deref(), Some(original));
}

#[tokio::test]
async fn a_journal_entry_with_neither_installed_nor_digest_is_unreadable_and_kept() {
    let harness = Harness::start().await;
    harness.write(".claude/settings.json", "{}");
    let journal = json!({"version": 1, "entries": [{"path": ".claude/settings.json"}]}).to_string();
    harness.write(".purrdr/claude-usage/journal.json", &journal);

    let reply = harness.remove().await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(harness.read(".purrdr/claude-usage/journal.json").as_deref(), Some(journal.as_str()));
}
