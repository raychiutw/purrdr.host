//! Antigravity 手機核准 hook 的安裝與還原(raychiutw/purrdr.host#207):
//! - `antigravity_hooks.install`／`remove`／`status`(協定)只在 `~/.gemini/config/hooks.json` 增刪自己那一個具名 hook，
//!   使用者與 herdr 的 hook 一概不動，能完整還原;
//! - 指令是主機服務執行檔的 `antigravity-hook` 子命令，`timeout` 與 Claude 的權限請求 hook 一致(24 小時)。
//!
//! 外部行為只看協定的回應與暫存家目錄裡的檔案(絕不碰真正的 `~/.gemini`)。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const HOOKS: &str = ".gemini/config/hooks.json";
/// 安裝的 hook 指令含這段。
/// Windows 是 `purrdr-host-service.exe antigravity-hook`,所以拆成兩段比對。
const OWN_MARKER: (&str, &str) = ("purrdr-host-service", " antigravity-hook");
/// 安裝的具名 hook。
const OWN_NAME: &str = "purrdr-phone-approval";
/// herdr 的 Agent 整合裝的 hook(實測內容)。
const HERDR_HOOK: &str = r#"{
  "herdr": {
    "PreInvocation": [
      {
        "command": "bash '/Users/demo/.gemini/config/hooks/herdr-agent-state.sh' session",
        "timeout": 10,
        "type": "command"
      }
    ]
  }
}
"#;

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    /// 家目錄已有 `~/.gemini/config/`(agy 執行過)。
    async fn start() -> Harness {
        Harness::start_after(|write| write(".gemini/config/.keep", "")).await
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
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        client.request(message).await
    }

    async fn install(&self) -> Value {
        self.send(json!({"type": "antigravity_hooks.install", "request_id": "i1"})).await
    }

    async fn remove(&self) -> Value {
        self.send(json!({"type": "antigravity_hooks.remove", "request_id": "x1"})).await
    }

    async fn status(&self) -> Value {
        self.send(json!({"type": "antigravity_hooks.status", "request_id": "s1"})).await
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

    fn hooks(&self) -> Value {
        serde_json::from_str(&self.read(HOOKS).expect("hooks.json 存在")).unwrap()
    }
}

fn state(kind: &str, request_id: &str, hooks_active: bool, antigravity_found: bool) -> Value {
    json!({"type": kind, "request_id": request_id, "hooks_active": hooks_active, "antigravity_found": antigravity_found})
}

#[tokio::test(flavor = "multi_thread")]
async fn install_adds_one_named_pre_tool_use_hook_and_keeps_the_others() {
    let harness = Harness::start().await;
    harness.write(HOOKS, HERDR_HOOK);

    let reply = harness.install().await;

    assert_eq!(reply, state("antigravity_hooks.install.result", "i1", true, true), "{reply}");
    let hooks = harness.hooks();
    let herdr: Value = serde_json::from_str(HERDR_HOOK).unwrap();
    assert_eq!(hooks["herdr"], herdr["herdr"], "herdr 的 hook 原樣保留");
    let own = hooks[OWN_NAME].as_object().expect("自己的具名 hook");
    assert_eq!(own.keys().collect::<Vec<_>>(), vec!["PreToolUse"], "只接 PreToolUse");
    let groups = own["PreToolUse"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["matcher"], "run_command", "只問指令，不問讀檔");
    let handler = &groups[0]["hooks"][0];
    assert_eq!(handler["type"], "command");
    let command = handler["command"].as_str().unwrap();
    assert!(command.contains(OWN_MARKER.0) && command.contains(OWN_MARKER.1), "{handler}");
    assert_eq!(handler["timeout"], 86_400, "與 Claude 的權限請求 hook 一樣等 24 小時");
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_twice_changes_nothing_and_remove_still_restores_the_original() {
    let harness = Harness::start().await;
    harness.write(HOOKS, HERDR_HOOK);
    harness.install().await;
    let once = harness.read(HOOKS).unwrap();

    let reply = harness.install().await;

    assert_eq!(reply["hooks_active"], true, "{reply}");
    assert_eq!(harness.read(HOOKS).unwrap(), once);
    harness.remove().await;
    assert_eq!(harness.read(HOOKS).as_deref(), Some(HERDR_HOOK), "裝兩次也還原得回最初的 bytes");
}

#[tokio::test(flavor = "multi_thread")]
async fn install_creates_hooks_json_when_missing_and_remove_deletes_it_again() {
    let harness = Harness::start().await;

    harness.install().await;
    assert!(harness.hooks()[OWN_NAME].is_object());

    let removed = harness.remove().await;
    assert_eq!(removed, state("antigravity_hooks.remove.result", "x1", false, true), "{removed}");
    assert!(harness.read(HOOKS).is_none(), "原本沒有 hooks.json，還原後也沒有");
    assert!(harness.path(".gemini/config").is_dir());
    assert!(!harness.path(".purrdr/antigravity-hooks").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_after_the_user_edited_hooks_only_takes_out_its_own_hook() {
    let harness = Harness::start().await;
    harness.write(HOOKS, HERDR_HOOK);
    harness.install().await;
    let mut edited = harness.hooks();
    edited["lint"] = json!({"PostToolUse": [{"matcher": "*", "hooks": [{"command": "./lint.sh"}]}]});
    harness.write(HOOKS, &edited.to_string());

    let removed = harness.remove().await;

    assert_eq!(removed["hooks_active"], false, "{removed}");
    let hooks = harness.hooks();
    assert!(hooks.get(OWN_NAME).is_none(), "{hooks}");
    assert_eq!(hooks["lint"], edited["lint"]);
    assert_eq!(hooks["herdr"], edited["herdr"]);
}

/// 安裝 → 使用者新增自己的 hook X 並停用 Purrdr 的 hook → 重裝 → 移除:X 不能不見(#207)。
/// 重裝沿用安裝前的內容當「最初的樣子」,移除時檔案與安裝內容相符就整檔寫回,X 會跟著被蓋掉。
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_the_user_added_between_install_and_reinstall_survives_remove() {
    let harness = Harness::start().await;
    harness.write(HOOKS, HERDR_HOOK);
    harness.install().await;
    let mut edited = harness.hooks();
    edited["lint"] = json!({"PostToolUse": [{"matcher": "*", "hooks": [{"command": "./lint.sh"}]}]});
    edited[OWN_NAME]["enabled"] = json!(false);
    harness.write(HOOKS, &edited.to_string());

    let reinstalled = harness.install().await;
    assert_eq!(reinstalled["hooks_active"], true, "{reinstalled}");
    harness.remove().await;

    let hooks = harness.hooks();
    assert!(hooks.get(OWN_NAME).is_none(), "{hooks}");
    assert_eq!(hooks["lint"], edited["lint"], "使用者新增的 hook 要留著");
    let herdr: Value = serde_json::from_str(HERDR_HOOK).unwrap();
    assert_eq!(hooks["herdr"], herdr["herdr"]);
}

/// 原本沒有 hooks.json,安裝後使用者新增 hook 並停用 Purrdr 的,重裝再移除:不能把檔案整個刪掉。
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_added_after_installing_into_a_missing_hooks_json_survives_reinstall_and_remove() {
    let harness = Harness::start().await;
    harness.install().await;
    let mut edited = harness.hooks();
    edited["lint"] = json!({"PostToolUse": [{"matcher": "*", "hooks": [{"command": "./lint.sh"}]}]});
    edited[OWN_NAME]["enabled"] = json!(false);
    harness.write(HOOKS, &edited.to_string());

    harness.install().await;
    harness.remove().await;

    let hooks = harness.hooks();
    assert!(hooks.get(OWN_NAME).is_none(), "{hooks}");
    assert_eq!(hooks["lint"], edited["lint"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_without_an_install_journal_changes_nothing() {
    let harness = Harness::start().await;
    harness.write(HOOKS, HERDR_HOOK);

    let removed = harness.remove().await;

    assert_eq!(removed, state("antigravity_hooks.remove.result", "x1", false, true));
    assert_eq!(harness.read(HOOKS).as_deref(), Some(HERDR_HOOK));
}

#[tokio::test(flavor = "multi_thread")]
async fn status_follows_hooks_json_even_when_the_user_disabled_or_removed_the_hook() {
    let harness = Harness::start().await;
    assert_eq!(harness.status().await, state("antigravity_hooks.status.result", "s1", false, true));

    harness.install().await;
    assert_eq!(harness.status().await, state("antigravity_hooks.status.result", "s1", true, true));

    let mut disabled = harness.hooks();
    disabled[OWN_NAME]["enabled"] = json!(false);
    harness.write(HOOKS, &disabled.to_string());
    assert_eq!(harness.status().await["hooks_active"], false, "agy 的 enabled: false 停用整個具名 hook");

    harness.write(HOOKS, HERDR_HOOK);
    assert_eq!(harness.status().await, state("antigravity_hooks.status.result", "s1", false, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_with_the_same_name_that_is_not_purrdrs_is_left_alone() {
    let harness = Harness::start().await;
    let user = json!({OWN_NAME: {"PreToolUse": [{"matcher": "*", "hooks": [{"command": "./mine.sh"}]}]}}).to_string();
    harness.write(HOOKS, &user);

    let reply = harness.install().await;

    assert_eq!(reply["code"], "host_write_failed", "{reply}");
    assert_eq!(harness.read(HOOKS).as_deref(), Some(user.as_str()));
    assert!(!harness.path(".purrdr/antigravity-hooks").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_hooks_file_blocks_the_install_with_a_reason() {
    let harness = Harness::start().await;
    harness.write(HOOKS, "{}");
    let mut permissions = std::fs::metadata(harness.path(HOOKS)).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(harness.path(HOOKS), permissions).unwrap();

    let reply = harness.install().await;

    assert_eq!(reply["hooks_active"], false, "{reply}");
    assert!(reply["locked_reason"].as_str().is_some_and(|reason| reason.contains("read-only")), "{reply}");
    assert_eq!(harness.read(HOOKS).as_deref(), Some("{}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn install_refuses_broken_or_missing_antigravity_config_without_touching_files() {
    let missing = Harness::start_after(|_| {}).await;
    let broken = Harness::start().await;
    broken.write(HOOKS, "{not json");

    let missing_reply = missing.install().await;
    let broken_reply = broken.install().await;

    assert_eq!(missing_reply["code"], "antigravity_not_found", "{missing_reply}");
    assert_eq!(broken_reply["code"], "antigravity_settings_not_json", "{broken_reply}");
    assert!(!missing.path(".gemini").exists());
    assert_eq!(broken.read(HOOKS).as_deref(), Some("{not json"));
    assert_eq!(missing.status().await, state("antigravity_hooks.status.result", "s1", false, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_cannot_install_or_remove() {
    let harness = Harness::start().await;
    let device = harness.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&harness.service, Some(&device.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;

    let install = client.request(json!({"type": "antigravity_hooks.install", "request_id": "i1"})).await;
    let remove = client.request(json!({"type": "antigravity_hooks.remove", "request_id": "x1"})).await;
    let status = client.request(json!({"type": "antigravity_hooks.status", "request_id": "s1"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status["type"], "antigravity_hooks.status.result", "唯讀裝置也能查狀態:{status}");
    assert!(harness.read(HOOKS).is_none());
}
