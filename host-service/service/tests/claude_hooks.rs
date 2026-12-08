//! Claude hook 的安裝與還原(raychiutw/purrdr.host#128、purrdr.ios#ADR-0020):
//! - `claude_hooks.install`／`remove`／`status`(協定)只增刪自己的項目，能完整還原;
//! - 設定被鎖(組織管理設定、`disableAllHooks`、唯讀)就不裝並說明。
//!
//! 外部行為只看協定的回應與暫存家目錄裡的檔案(絕不碰真正的 `~/.claude`)。

use crate::support;

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const SETTINGS: &str = ".claude/settings.json";
const MANAGED_SETTINGS: &str = "managed/managed-settings.json";
/// 安裝進 Claude 設定的每個 hook 指令都含這段。
const OWN_MARKER: &str = "purrdr-host-service claude-hook";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    /// 家目錄已有 `~/.claude/`(裝了 Claude Code)。
    async fn start() -> Harness {
        Harness::start_after(|write| write(".claude/.keep", "")).await
    }

    async fn start_after(prepare: impl FnOnce(&dyn Fn(&str, &str))) -> Harness {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().to_owned();
        let write = |relative: &str, contents: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        prepare(&write);
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            claude_managed_settings: Some(home.path().join(MANAGED_SETTINGS)),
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

    async fn install(&self) -> Value {
        self.send(json!({"type": "claude_hooks.install", "request_id": "i1"})).await
    }

    async fn remove(&self) -> Value {
        self.send(json!({"type": "claude_hooks.remove", "request_id": "x1"})).await
    }

    async fn status(&self) -> Value {
        self.send(json!({"type": "claude_hooks.status", "request_id": "s1"})).await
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
        serde_json::from_str(&self.read(SETTINGS).expect("settings.json 存在")).unwrap()
    }
}

/// 目前版本 hook 接的全部事件(`missing_events` 在完全沒裝時就是這份)。
const ALL_EVENTS: [&str; 4] = ["PreToolUse", "PostToolUse", "Stop", "PermissionRequest"];

/// 目前版本的 hook 版本(事件集合或指令內容改變時加一)。
const HOOK_VERSION: u64 = 1;

/// 全裝或全沒裝的狀態;`missing_events` 裝好是空陣列，完全沒裝是全部事件;裝好時回 `hook_version`。
fn state(kind: &str, request_id: &str, hooks_active: bool, claude_found: bool) -> Value {
    let missing: &[&str] = if hooks_active { &[] } else { &ALL_EVENTS };
    let mut state = json!({"type": kind, "request_id": request_id, "hooks_active": hooks_active, "claude_found": claude_found, "missing_events": missing});
    if hooks_active {
        state["hook_version"] = json!(HOOK_VERSION);
    }
    state
}

/// 舊版主機服務裝的設定:只有 PreToolUse／PostToolUse／Stop(沒有 PermissionRequest)。
fn legacy_settings() -> String {
    let own = || json!({"hooks": [{"type": "command", "command": "[ -x ~/.purrdr/host-service/bin/purrdr-host-service ] && ~/.purrdr/host-service/bin/purrdr-host-service claude-hook; exit 0", "timeout": 10}]});
    json!({"hooks": {"PreToolUse": [own()], "PostToolUse": [own()], "Stop": [own()]}}).to_string()
}

/// 使用者自己的 hook 群組。
fn user_group(command: &str) -> Value {
    json!({"matcher": "Bash", "hooks": [{"type": "command", "command": command}]})
}

/// 設定裡屬於 Purrdr 的 hook 指令:事件名稱對應(每個事件一個)。
fn own_commands(settings: &Value) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for (event, groups) in settings["hooks"].as_object().into_iter().flatten() {
        for group in groups.as_array().unwrap() {
            for hook in group["hooks"].as_array().unwrap() {
                if hook["command"].as_str().is_some_and(|command| command.contains(OWN_MARKER)) {
                    found.push((event.clone(), hook.clone()));
                }
            }
        }
    }
    found
}

#[tokio::test]
async fn install_adds_only_its_own_entries_and_keeps_everything_else() {
    let user_settings = json!({"model": "opus", "hooks": {"PreToolUse": [user_group("echo mine")], "Notification": [user_group("notify")]}});
    let harness = Harness::start().await;
    harness.write(SETTINGS, &serde_json::to_string_pretty(&user_settings).unwrap());

    let reply = harness.install().await;

    assert_eq!(reply, state("claude_hooks.install.result", "i1", true, true), "{reply}");
    let settings = harness.settings();
    assert_eq!(settings["model"], "opus");
    assert_eq!(settings["hooks"]["Notification"], user_settings["hooks"]["Notification"]);
    assert_eq!(
        settings["hooks"]["PreToolUse"][0], user_settings["hooks"]["PreToolUse"][0],
        "使用者的群組原封不動、排在前面"
    );
    let own = own_commands(&settings);
    let events: Vec<&str> = own.iter().map(|(event, _)| event.as_str()).collect();
    assert_eq!(
        events,
        ["PermissionRequest", "PostToolUse", "PreToolUse", "Stop"],
        "每個事件各一筆，在使用者的項目之外"
    );
    for (event, hook) in own {
        assert_eq!(hook["type"], "command", "{event}");
        assert!(
            hook["timeout"].as_u64().is_some_and(|timeout| timeout > 0),
            "{event} 要明寫 timeout(不寫是 600 秒)"
        );
        if event == "PermissionRequest" {
            assert_eq!(
                hook["timeout"], 86_400,
                "權限請求要能等 24 小時(Claude 的 timeout 照設定值，2,700 秒實測仍有效)"
            );
        } else {
            assert!(hook["timeout"].as_u64().unwrap() <= 60, "{event} 只是通知，不能拖住 Claude");
        }
    }
}

#[tokio::test]
async fn installing_twice_does_not_duplicate_entries() {
    let harness = Harness::start().await;

    harness.write(SETTINGS, "{\"theme\":\"dark\"}");
    harness.install().await;
    let once = harness.read(SETTINGS).unwrap();
    let reply = harness.install().await;

    assert_eq!(reply["hooks_active"], true);
    assert_eq!(harness.read(SETTINGS).unwrap(), once);
    assert_eq!(own_commands(&harness.settings()).len(), 4);
    harness.remove().await;
    assert_eq!(harness.read(SETTINGS).as_deref(), Some("{\"theme\":\"dark\"}"), "裝兩次也還原得回最初的內容");
}

#[tokio::test]
async fn hooks_in_an_unexpected_shape_are_left_alone() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, "{\"hooks\": [1, 2]}");

    let reply = harness.install().await;

    assert_eq!(reply["code"], "host_write_failed", "{reply}");
    assert_eq!(harness.read(SETTINGS).as_deref(), Some("{\"hooks\": [1, 2]}"));
}

#[tokio::test]
async fn install_creates_settings_when_missing_and_remove_deletes_it_again() {
    let harness = Harness::start().await;

    harness.install().await;
    assert_eq!(own_commands(&harness.settings()).len(), 4);
    let removed = harness.remove().await;

    assert_eq!(removed, state("claude_hooks.remove.result", "x1", false, true), "{removed}");
    assert!(harness.read(SETTINGS).is_none(), "原本沒有設定檔，還原後也沒有");
    assert!(harness.path(".claude").is_dir());
    assert!(!harness.path(".purrdr/claude-hooks").exists());
}

#[tokio::test]
async fn remove_restores_the_original_bytes_when_the_file_is_untouched() {
    // 刻意不是這支程式會寫出的格式(縮排、鍵順序、結尾沒有換行)。
    let original = "{\n\t\"z\": 1,   \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"echo mine\"}]}]},\n\"a\": [3,2]}";
    let harness = Harness::start().await;
    harness.write(SETTINGS, original);

    harness.install().await;
    assert_ne!(harness.read(SETTINGS).unwrap(), original);
    let removed = harness.remove().await;

    assert_eq!(removed["hooks_active"], false, "{removed}");
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(original));
    assert!(!harness.path(".purrdr/claude-hooks").exists());
}

#[tokio::test]
async fn remove_after_the_user_edited_settings_only_takes_out_its_own_entries() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, &json!({"hooks": {"Stop": [user_group("echo mine")]}}).to_string());
    harness.install().await;
    let mut edited = harness.settings();
    edited["theme"] = json!("dark");
    edited["hooks"]["SessionStart"] = json!([user_group("welcome")]);
    harness.write(SETTINGS, &edited.to_string());

    let removed = harness.remove().await;

    assert_eq!(removed["hooks_active"], false, "{removed}");
    assert_eq!(
        harness.settings(),
        json!({"theme": "dark", "hooks": {"Stop": [user_group("echo mine")], "SessionStart": [user_group("welcome")]}})
    );
}

#[tokio::test]
async fn remove_without_an_install_journal_changes_nothing() {
    let user_settings = json!({"hooks": {"Stop": [user_group("echo mine")]}}).to_string();
    let harness = Harness::start().await;
    harness.write(SETTINGS, &user_settings);

    let removed = harness.remove().await;

    assert_eq!(removed, state("claude_hooks.remove.result", "x1", false, true));
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(user_settings.as_str()));
}

#[tokio::test]
async fn status_follows_the_settings_even_when_the_user_removed_the_entries() {
    let harness = Harness::start().await;
    assert_eq!(harness.status().await, state("claude_hooks.status.result", "s1", false, true));

    harness.install().await;
    assert_eq!(harness.status().await, state("claude_hooks.status.result", "s1", true, true));
    harness.write(SETTINGS, "{}");

    assert_eq!(harness.status().await, state("claude_hooks.status.result", "s1", false, true));
}

#[tokio::test]
async fn managed_settings_that_allow_only_managed_hooks_block_the_install_with_a_reason() {
    let harness = Harness::start().await;
    harness.write(MANAGED_SETTINGS, &json!({"allowManagedHooksOnly": true}).to_string());
    harness.write(SETTINGS, "{\"model\": \"opus\"}");

    let reply = harness.install().await;
    let status = harness.status().await;

    assert_eq!(reply["type"], "claude_hooks.install.result", "{reply}");
    assert_eq!(reply["hooks_active"], false);
    assert!(
        reply["locked_reason"].as_str().is_some_and(|reason| reason.contains("allowManagedHooksOnly")),
        "{reply}"
    );
    assert_eq!(status["locked_reason"], reply["locked_reason"]);
    assert_eq!(harness.read(SETTINGS).as_deref(), Some("{\"model\": \"opus\"}"));
    assert!(!harness.path(".purrdr/claude-hooks").exists());
}

#[tokio::test]
async fn disabled_hooks_in_managed_or_user_settings_block_the_install() {
    let by_policy = Harness::start().await;
    by_policy.write(MANAGED_SETTINGS, &json!({"disableAllHooks": true}).to_string());
    let by_user = Harness::start().await;
    by_user.write(SETTINGS, &json!({"disableAllHooks": true}).to_string());

    let policy_reply = by_policy.install().await;
    let user_reply = by_user.install().await;

    for reply in [&policy_reply, &user_reply] {
        assert_eq!(reply["hooks_active"], false, "{reply}");
        assert!(
            reply["locked_reason"].as_str().is_some_and(|reason| reason.contains("disableAllHooks")),
            "{reply}"
        );
    }
    assert!(by_policy.read(SETTINGS).is_none());
    assert_eq!(by_user.read(SETTINGS).unwrap(), json!({"disableAllHooks": true}).to_string());
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_only_settings_file_blocks_the_install_with_a_reason() {
    use std::os::unix::fs::PermissionsExt;

    let harness = Harness::start().await;
    harness.write(SETTINGS, "{}");
    let mut permissions = std::fs::metadata(harness.path(SETTINGS)).unwrap().permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(harness.path(SETTINGS), permissions).unwrap();

    let reply = harness.install().await;

    assert_eq!(reply["hooks_active"], false, "{reply}");
    assert!(reply["locked_reason"].as_str().is_some_and(|reason| reason.contains("read-only")), "{reply}");
    assert_eq!(harness.read(SETTINGS).as_deref(), Some("{}"));
}

#[tokio::test]
async fn install_refuses_broken_or_missing_claude_settings_without_touching_files() {
    let missing = Harness::start_after(|_| {}).await;
    let broken = Harness::start().await;
    broken.write(SETTINGS, "{not json");

    let missing_reply = missing.install().await;
    let broken_reply = broken.install().await;

    assert_eq!(missing_reply["code"], "claude_not_found", "{missing_reply}");
    assert_eq!(broken_reply["code"], "claude_settings_not_json", "{broken_reply}");
    assert!(!missing.path(".claude").exists());
    assert_eq!(broken.read(SETTINGS).as_deref(), Some("{not json"));
    assert!(!broken.path(".purrdr/claude-hooks").exists());
}

#[tokio::test]
async fn read_only_device_cannot_install_or_remove_but_can_read() {
    let harness = Harness::start().await;

    let install = harness.send_read_only(json!({"type": "claude_hooks.install", "request_id": "i2"})).await;
    let remove = harness.send_read_only(json!({"type": "claude_hooks.remove", "request_id": "x2"})).await;
    let status = harness.send_read_only(json!({"type": "claude_hooks.status", "request_id": "s2"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status, state("claude_hooks.status.result", "s2", false, true));
    assert!(harness.read(SETTINGS).is_none());
}

#[tokio::test]
async fn status_reports_permission_request_missing_for_a_legacy_hook_config() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, &legacy_settings());

    let status = harness.status().await;

    assert_eq!(status["hooks_active"], false, "{status}");
    assert_eq!(status["missing_events"], json!(["PermissionRequest"]), "{status}");
}

#[tokio::test]
async fn status_reports_no_missing_events_when_the_hook_is_current() {
    let harness = Harness::start().await;
    harness.install().await;

    let status = harness.status().await;

    assert_eq!(status["hooks_active"], true, "{status}");
    assert_eq!(status["missing_events"], json!([]), "{status}");
}

#[tokio::test]
async fn reinstalling_over_a_legacy_hook_config_completes_the_events() {
    let harness = Harness::start().await;
    harness.install().await;
    // 舊版主機服務裝的:有安裝紀錄、設定裡沒有 PermissionRequest。
    let mut settings = harness.settings();
    settings["hooks"].as_object_mut().unwrap().remove("PermissionRequest");
    harness.write(SETTINGS, &settings.to_string());
    assert_eq!(harness.status().await["missing_events"], json!(["PermissionRequest"]));

    let installed = harness.install().await;

    assert_eq!(installed["hooks_active"], true, "{installed}");
    assert_eq!(installed["missing_events"], json!([]), "{installed}");
}

/// 舊版主機服務留下的狀態:`original` 是使用者最初的內容，設定檔是它加上三個事件的 Purrdr 項目，安裝紀錄的 digest 對得上。
fn write_legacy_install(harness: &Harness, original: &str) {
    harness.write(SETTINGS, original);
    let mut settings: Value = serde_json::from_str(original).unwrap();
    let legacy: Value = serde_json::from_str(&legacy_settings()).unwrap();
    let hooks = settings.as_object_mut().unwrap().entry("hooks").or_insert_with(|| json!({}));
    hooks.as_object_mut().unwrap().extend(legacy["hooks"].as_object().unwrap().clone());
    let installed = serde_json::to_string_pretty(&settings).unwrap();
    harness.write(SETTINGS, &installed);
    let digest: String = Sha256::digest(installed.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    let journal =
        json!({"version": 1, "entries": [{"path": SETTINGS, "installedDigest": digest, "original": STANDARD.encode(original)}], "createdDirectories": []});
    harness.write(".purrdr/claude-hooks/journal.json", &journal.to_string());
}

#[tokio::test]
async fn remove_after_reinstalling_over_a_legacy_install_restores_what_the_user_had_before_purrdr() {
    let original = "{\n  \"model\": \"opus\"\n}\n";
    let harness = Harness::start().await;
    write_legacy_install(&harness, original);
    assert_eq!(harness.status().await["missing_events"], json!(["PermissionRequest"]));

    let installed = harness.install().await;
    assert_eq!(installed["missing_events"], json!([]), "{installed}");
    let removed = harness.remove().await;

    assert_eq!(removed["hooks_active"], false, "{removed}");
    assert_eq!(
        harness.read(SETTINGS).as_deref(),
        Some(original),
        "還原成裝 Purrdr 之前的內容，不是舊版 Purrdr 的設定"
    );
    assert!(own_commands(&harness.settings()).is_empty());
}

#[tokio::test]
async fn install_refuses_legacy_entries_without_a_journal_and_works_after_remove() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, &legacy_settings());

    let refused = harness.install().await;
    assert_eq!(refused["type"], "error", "{refused}");
    assert_eq!(refused["code"], "host_write_failed", "{refused}");
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(legacy_settings().as_str()), "沒有安裝紀錄時不動設定檔");

    harness.remove().await;
    let installed = harness.install().await;
    assert_eq!(installed["hooks_active"], true, "{installed}");
}

#[tokio::test]
async fn remove_after_reinstall_keeps_edits_the_user_made_between_the_first_install_and_the_reinstall() {
    let original = "{\n  \"model\": \"opus\"\n}\n";
    let harness = Harness::start().await;
    write_legacy_install(&harness, original);
    // 使用者在第一次安裝之後自己改了設定(加一個鍵與一組自己的 hook)。
    let mut edited: Value = serde_json::from_str(&harness.read(SETTINGS).unwrap()).unwrap();
    edited["theme"] = json!("dark");
    edited["hooks"]["Stop"].as_array_mut().unwrap().push(user_group("echo mine"));
    harness.write(SETTINGS, &serde_json::to_string_pretty(&edited).unwrap());

    let installed = harness.install().await;
    assert_eq!(installed["missing_events"], json!([]), "{installed}");
    harness.remove().await;

    let settings = harness.settings();
    assert_eq!(settings["model"], "opus", "{settings}");
    assert_eq!(settings["theme"], "dark", "還原不能蓋掉使用者之後的修改: {settings}");
    assert_eq!(settings["hooks"]["Stop"], json!([user_group("echo mine")]), "{settings}");
    assert!(own_commands(&settings).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_reinstall_keeps_the_previous_journal() {
    use std::os::unix::fs::PermissionsExt;

    let original = "{\n  \"model\": \"opus\"\n}\n";
    let harness = Harness::start().await;
    write_legacy_install(&harness, original);
    let journal_before = harness.read(".purrdr/claude-hooks/journal.json").unwrap();
    // 設定檔所在資料夾唯讀:寫設定一定失敗。
    let directory = harness.path(".claude");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();

    let reply = harness.install().await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(
        harness.read(".purrdr/claude-hooks/journal.json").as_deref(),
        Some(journal_before.as_str()),
        "設定寫入失敗時,唯一有效的安裝紀錄不能不見"
    );
    harness.remove().await;
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(original), "之後還能照紀錄還原");
}

#[tokio::test]
async fn status_reports_the_installed_hook_version_only_when_this_service_installed_it() {
    let harness = Harness::start().await;
    assert!(harness.status().await.get("hook_version").is_none(), "沒安裝:不回版本");

    let installed = harness.install().await;
    assert_eq!(installed["hook_version"], HOOK_VERSION, "{installed}");
    let status = harness.status().await;
    assert_eq!(status["hook_version"], HOOK_VERSION, "{status}");

    harness.remove().await;
    assert!(harness.status().await.get("hook_version").is_none(), "移除後不回版本");
}

#[tokio::test]
async fn status_reports_the_version_the_install_record_says_not_the_current_one() {
    // 紀錄記的是舊版本(例如更新主機服務之後 hook 內容換了,但還沒重新安裝):status 照紀錄回,app 才看得出過時。
    let harness = Harness::start().await;
    harness.install().await;
    let journal_path = ".purrdr/claude-hooks/journal.json";
    let mut journal: Value = serde_json::from_str(&harness.read(journal_path).unwrap()).unwrap();
    journal["hookVersion"] = json!(0);
    harness.write(journal_path, &journal.to_string());

    let status = harness.status().await;

    assert_eq!(status["hook_version"], 0, "{status}");
    assert_ne!(status["hook_version"], HOOK_VERSION);
}

#[tokio::test]
async fn status_omits_the_hook_version_for_an_install_record_from_before_it_existed() {
    let harness = Harness::start().await;
    write_legacy_install(&harness, "{\n  \"model\": \"opus\"\n}\n");

    let status = harness.status().await;

    assert!(status.get("hook_version").is_none(), "舊紀錄沒有版本:視為未知,不是最新: {status}");
    assert_eq!(status["missing_events"], json!(["PermissionRequest"]));
    // 補齊事件的重新安裝之後,紀錄記下目前版本。
    let installed = harness.install().await;
    assert_eq!(installed["hook_version"], HOOK_VERSION, "{installed}");
}

#[tokio::test]
async fn install_backfills_the_hook_version_when_the_events_are_complete_but_the_record_has_none() {
    let harness = Harness::start().await;
    harness.install().await;
    let journal_path = ".purrdr/claude-hooks/journal.json";
    let mut journal: Value = serde_json::from_str(&harness.read(journal_path).unwrap()).unwrap();
    journal.as_object_mut().unwrap().remove("hookVersion");
    harness.write(journal_path, &journal.to_string());
    let settings_before = harness.read(SETTINGS);
    assert!(harness.status().await.get("hook_version").is_none(), "前提:紀錄沒有版本");

    let installed = harness.install().await;

    assert_eq!(installed["hook_version"], HOOK_VERSION, "{installed}");
    assert_eq!(harness.read(SETTINGS), settings_before, "settings.json 不變");
    let mut after: Value = serde_json::from_str(&harness.read(journal_path).unwrap()).unwrap();
    assert_eq!(after["hookVersion"], HOOK_VERSION);
    after.as_object_mut().unwrap().remove("hookVersion");
    assert_eq!(after, journal, "紀錄其餘欄位(含 original)不動");
}
