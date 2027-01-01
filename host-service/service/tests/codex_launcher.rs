//! Codex 啟動器(raychiutw/purrdr.host#147、ADR-0023):
//! `codex_launcher.status`／`install`／`remove` 管理 `~/.local/bin/codex`，安裝紀錄在 `~/.purrdr/codex-launcher/`。
//!
//! 外部行為只看協定的回應與暫存家目錄裡的檔案(絕不碰真正的 codex 或使用者設定)。

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use crate::support;
#[cfg(target_os = "macos")]
use crate::support::{HANG_LIMIT, quiet_window};

use std::path::PathBuf;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const LAUNCHER: &str = ".local/bin/codex";
const JOURNAL: &str = ".purrdr/codex-launcher/journal.json";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        let home = tempfile::tempdir().unwrap();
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

    async fn request(&self, action: &str) -> Value {
        self.send(json!({"type": format!("codex_launcher.{action}"), "request_id": "r1"})).await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn journal(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.path(JOURNAL)).unwrap()).unwrap()
    }
}

fn result(action: &str, installed: bool) -> Value {
    json!({"type": format!("codex_launcher.{action}.result"), "request_id": "r1", "installed": installed, "supported": true})
}

fn digest(contents: &str) -> String {
    Sha256::digest(contents.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// app 經 SSH 先前裝的啟動器(內容不同於現在的版本)與它的安裝紀錄。
const APP_LAUNCHER: &str = "#!/bin/sh\n# 舊版 app 裝的\nexec codex \"$@\"\n";

fn write_app_install(harness: &Harness, original_launcher_dirs: &[&str]) {
    harness.write(LAUNCHER, APP_LAUNCHER);
    let journal = json!({
        "version": 1,
        "entries": [{"path": LAUNCHER, "installedDigest": digest(APP_LAUNCHER)}],
        "createdDirectories": original_launcher_dirs,
    });
    harness.write(JOURNAL, &journal.to_string());
}

// MARK: - 安裝與狀態

#[cfg(unix)]
#[tokio::test]
async fn install_writes_an_executable_launcher_and_an_app_compatible_journal() {
    let harness = Harness::start().await;

    let installed = harness.request("install").await;
    let status = harness.request("status").await;

    assert_eq!(installed, result("install", true), "{installed}");
    assert_eq!(status, result("status", true), "{status}");
    let launcher = std::fs::read_to_string(harness.path(LAUNCHER)).unwrap();
    assert!(launcher.starts_with("#!/bin/sh\n") && launcher.contains("--no-daemon") && !launcher.contains("shell_environment_policy"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(harness.path(LAUNCHER)).unwrap().permissions().mode() & 0o111, 0o111);
    }
    let journal = harness.journal();
    assert_eq!(journal["version"], 1);
    assert_eq!(journal["entries"][0]["path"], LAUNCHER);
    assert_eq!(journal["entries"][0]["installedDigest"], digest(&launcher));
    assert!(journal["entries"][0].get("original").is_none(), "原本不存在就不記 original");
    assert_eq!(journal["createdDirectories"], json!([".local", ".local/bin"]));
}

#[cfg(unix)]
#[tokio::test]
async fn installing_twice_is_harmless() {
    let harness = Harness::start().await;
    harness.request("install").await;
    let first_launcher = std::fs::read(harness.path(LAUNCHER)).unwrap();
    let first_journal = harness.journal();

    let second = harness.request("install").await;

    assert_eq!(second, result("install", true));
    assert_eq!(std::fs::read(harness.path(LAUNCHER)).unwrap(), first_launcher);
    assert_eq!(harness.journal(), first_journal);
}

#[cfg(unix)]
#[tokio::test]
async fn status_is_false_before_any_install() {
    let harness = Harness::start().await;

    assert_eq!(harness.request("status").await, result("status", false));
    assert!(!harness.path(".purrdr").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn install_does_not_overwrite_a_codex_the_user_put_there() {
    let harness = Harness::start().await;
    harness.write(LAUNCHER, "#!/bin/sh\necho my own codex\n");

    let installed = harness.request("install").await;

    assert_eq!(installed["code"], "codex_launcher_exists", "{installed}");
    assert_eq!(std::fs::read_to_string(harness.path(LAUNCHER)).unwrap(), "#!/bin/sh\necho my own codex\n");
    assert!(!harness.path(".purrdr").exists());
    assert_eq!(harness.request("status").await, result("status", false));
}

#[cfg(unix)]
#[tokio::test]
async fn install_does_not_overwrite_a_codex_the_user_swapped_in_after_installing() {
    let harness = Harness::start().await;
    harness.request("install").await;
    harness.write(LAUNCHER, "#!/bin/sh\necho swapped\n");

    let installed = harness.request("install").await;
    let status = harness.request("status").await;

    assert_eq!(installed["code"], "codex_launcher_exists", "{installed}");
    assert_eq!(std::fs::read_to_string(harness.path(LAUNCHER)).unwrap(), "#!/bin/sh\necho swapped\n");
    assert_eq!(status, result("status", false));
}

#[cfg(unix)]
#[tokio::test]
async fn a_launcher_the_app_installed_earlier_counts_as_installed_and_is_taken_over() {
    let harness = Harness::start().await;
    write_app_install(&harness, &[".local", ".local/bin"]);

    let status = harness.request("status").await;
    let installed = harness.request("install").await;

    assert_eq!(status, result("status", true), "{status}");
    assert_eq!(installed, result("install", true), "{installed}");
    let launcher = std::fs::read_to_string(harness.path(LAUNCHER)).unwrap();
    assert_ne!(launcher, APP_LAUNCHER, "換成主機服務自己的版本");
    let journal = harness.journal();
    assert_eq!(journal["entries"][0]["installedDigest"], digest(&launcher));
    assert_eq!(journal["createdDirectories"], json!([".local", ".local/bin"]), "沿用 app 記下的資料夾");
    assert_eq!(harness.request("install").await, result("install", true));
}

/// 上一版主機服務裝的啟動器(注入 `-c shell_environment_policy.set.*`):有安裝紀錄、內容沒被改過，就換成新版。
#[cfg(unix)]
#[tokio::test]
async fn a_launcher_this_service_installed_before_the_no_daemon_fix_is_upgraded_in_place() {
    let harness = Harness::start().await;
    const OLD: &str = "#!/bin/sh\n# 舊版\nset -- -c \"shell_environment_policy.set.HERDR_PANE_ID=\\\"$HERDR_PANE_ID\\\"\" \"$@\"\nexec codex \"$@\"\n";
    harness.write(LAUNCHER, OLD);
    harness.write(
        JOURNAL,
        &json!({"version": 1, "entries": [{"path": LAUNCHER, "installedDigest": digest(OLD)}], "createdDirectories": [".local", ".local/bin"]}).to_string(),
    );

    let status = harness.request("status").await;
    let installed = harness.request("install").await;

    assert_eq!(status, result("status", true), "{status}");
    assert_eq!(installed, result("install", true), "{installed}");
    let launcher = std::fs::read_to_string(harness.path(LAUNCHER)).unwrap();
    assert!(!launcher.contains("shell_environment_policy") && launcher.contains("--no-daemon"));
    assert_eq!(harness.journal()["entries"][0]["installedDigest"], digest(&launcher));
}

/// Windows:profile 裡 Purrdr 舊版的標記區塊(有安裝紀錄、沒被改過)換成新版，區塊外的內容不動。
#[cfg(windows)]
#[tokio::test]
async fn windows_an_old_marked_block_is_replaced_and_user_content_stays() {
    let harness = Harness::start().await;
    harness.request("install").await;
    let profile = harness.path(PROFILE_7);
    let current = std::fs::read_to_string(&profile).unwrap();
    assert!(!current.contains("shell_environment_policy"));
    // 與上一版區塊相同結構的舊內容
    let old_block = "# >>> Purrdr Codex launcher >>>\n# old\n# <<< Purrdr Codex launcher <<<\n";
    let old = format!("# mine\n{old_block}# tail\n");
    std::fs::write(&profile, &old).unwrap();
    let mut journal = harness.journal();
    journal["entries"][0]["installedDigest"] = json!(digest(old_block));
    harness.write(JOURNAL, &journal.to_string());

    let installed = harness.request("install").await;

    assert_eq!(installed, result("install", true), "{installed}");
    let updated = std::fs::read_to_string(&profile).unwrap();
    assert!(updated.starts_with("# mine\n") && updated.ends_with("# tail\n") && updated.contains("--no-daemon") && !updated.contains("# old"));
}

/// app 實際寫的新格式:`createdDirectories` 為空時省略這個欄位。
#[cfg(unix)]
#[tokio::test]
async fn a_launcher_from_an_app_journal_without_created_directories_is_taken_over_and_restored() {
    let harness = Harness::start().await;
    harness.write(LAUNCHER, APP_LAUNCHER);
    let journal = json!({"version": 1, "entries": [{"path": LAUNCHER, "installedDigest": digest(APP_LAUNCHER)}]});
    harness.write(JOURNAL, &journal.to_string());

    let status = harness.request("status").await;
    let installed = harness.request("install").await;
    let removed = harness.request("remove").await;

    assert_eq!(status, result("status", true), "{status}");
    assert_eq!(installed, result("install", true), "{installed}");
    assert_eq!(removed, result("remove", false), "{removed}");
    assert!(!harness.path(LAUNCHER).exists());
    assert!(harness.path(".local/bin").is_dir(), "紀錄沒有建立的資料夾，就不移除");
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

/// 舊版 app 的格式:帶完整的 `installed`(base64)而沒有 `installedDigest`。
#[cfg(unix)]
#[tokio::test]
async fn a_launcher_from_a_legacy_app_journal_with_installed_contents_is_taken_over_and_restored() {
    use base64::Engine;
    let harness = Harness::start().await;
    harness.write(LAUNCHER, APP_LAUNCHER);
    let journal = json!({
        "version": 1,
        "entries": [{"path": LAUNCHER, "installed": base64::engine::general_purpose::STANDARD.encode(APP_LAUNCHER)}],
        "createdDirectories": [".local", ".local/bin"],
    });
    harness.write(JOURNAL, &journal.to_string());

    let status = harness.request("status").await;
    let installed = harness.request("install").await;

    assert_eq!(status, result("status", true), "{status}");
    assert_eq!(installed, result("install", true), "{installed}");
    let launcher = std::fs::read_to_string(harness.path(LAUNCHER)).unwrap();
    let journal = harness.journal();
    assert_eq!(journal["entries"][0]["installedDigest"], digest(&launcher));
    assert_eq!(journal["createdDirectories"], json!([".local", ".local/bin"]));
    assert_eq!(harness.request("remove").await, result("remove", false));
    assert!(!harness.path(".local").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_broken_install_journal_is_reported_instead_of_guessing() {
    let harness = Harness::start().await;
    harness.write(JOURNAL, "{not json");

    let status = harness.request("status").await;
    let installed = harness.request("install").await;

    assert_eq!(status["code"], "host_write_failed", "{status}");
    assert_eq!(installed["code"], "host_write_failed", "{installed}");
}

// MARK: - Windows:PowerShell profile

#[cfg(windows)]
const PROFILE_7: &str = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";
#[cfg(windows)]
const PROFILE_5: &str = "Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1";

#[cfg(windows)]
#[tokio::test]
async fn windows_install_adds_a_marked_block_to_both_powershell_profiles_and_remove_restores_the_host() {
    let harness = Harness::start().await;
    harness.write(PROFILE_7, "$env:MINE = '1'\r\n");
    harness.write(PROFILE_5, "$env:FIVE = '1'\r\n");

    let installed = harness.request("install").await;
    let status = harness.request("status").await;

    assert_eq!(installed, result("install", true), "{installed}");
    assert_eq!(status, result("status", true), "{status}");
    for profile in [PROFILE_7, PROFILE_5] {
        let text = std::fs::read_to_string(harness.path(profile)).unwrap();
        assert!(text.contains("# >>> Purrdr Codex launcher >>>") && text.contains("function codex"), "{text}");
    }
    assert!(std::fs::read_to_string(harness.path(PROFILE_7)).unwrap().starts_with("$env:MINE = '1'\r\n"));
    assert!(!harness.path(LAUNCHER).exists(), "Windows 不放 POSIX 啟動器");

    let removed = harness.request("remove").await;

    assert_eq!(removed, result("remove", false), "{removed}");
    assert_eq!(std::fs::read_to_string(harness.path(PROFILE_7)).unwrap(), "$env:MINE = '1'\r\n");
    assert_eq!(std::fs::read_to_string(harness.path(PROFILE_5)).unwrap(), "$env:FIVE = '1'\r\n");
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_install_twice_is_harmless_and_status_is_false_before_installing() {
    let harness = Harness::start().await;
    assert_eq!(harness.request("status").await, result("status", false));
    assert!(!harness.path(".purrdr/codex-launcher").exists());
    harness.request("install").await;
    let first = std::fs::read(harness.path(PROFILE_7)).unwrap();

    let second = harness.request("install").await;

    assert_eq!(second, result("install", true));
    assert_eq!(std::fs::read(harness.path(PROFILE_7)).unwrap(), first);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_status_turns_false_when_the_user_edits_the_block() {
    let harness = Harness::start().await;
    harness.request("install").await;
    let edited = std::fs::read_to_string(harness.path(PROFILE_7))
        .unwrap()
        .replace("Installed by Purrdr", "Edited");
    harness.write(PROFILE_7, &edited);

    let status = harness.request("status").await;
    let removed = harness.request("remove").await;

    assert_eq!(status, result("status", false), "{status}");
    assert_eq!(removed, result("remove", false), "{removed}");
    assert_eq!(std::fs::read_to_string(harness.path(PROFILE_7)).unwrap(), edited, "使用者改過的區塊保留");
}

// MARK: - 還原

#[cfg(unix)]
#[tokio::test]
async fn remove_restores_the_host_to_how_it_was() {
    let harness = Harness::start().await;
    harness.request("install").await;

    let removed = harness.request("remove").await;

    assert_eq!(removed, result("remove", false), "{removed}");
    assert!(!harness.path(".local").exists(), "安裝時建的資料夾空了就移除");
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn remove_keeps_directories_that_existed_before_or_got_other_files() {
    let harness = Harness::start().await;
    harness.write(".local/bin/other-tool", "tool");
    harness.request("install").await;
    assert_eq!(harness.journal()["createdDirectories"], json!([]), "資料夾原本就在，不是安裝建的");

    harness.request("remove").await;

    assert!(!harness.path(LAUNCHER).exists());
    assert_eq!(std::fs::read_to_string(harness.path(".local/bin/other-tool")).unwrap(), "tool");
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn remove_keeps_a_codex_the_user_swapped_in_after_installing() {
    let harness = Harness::start().await;
    harness.request("install").await;
    harness.write(LAUNCHER, "#!/bin/sh\necho swapped\n");

    let removed = harness.request("remove").await;

    assert_eq!(removed, result("remove", false), "{removed}");
    assert_eq!(std::fs::read_to_string(harness.path(LAUNCHER)).unwrap(), "#!/bin/sh\necho swapped\n");
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn remove_restores_a_launcher_the_app_installed() {
    let harness = Harness::start().await;
    write_app_install(&harness, &[".local", ".local/bin"]);

    let removed = harness.request("remove").await;

    assert_eq!(removed, result("remove", false), "{removed}");
    assert!(!harness.path(".local").exists());
    assert!(!harness.path(".purrdr/codex-launcher").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn remove_without_an_install_changes_nothing() {
    let harness = Harness::start().await;
    harness.write(LAUNCHER, "#!/bin/sh\necho my own codex\n");

    let removed = harness.request("remove").await;

    assert_eq!(removed, result("remove", false));
    assert_eq!(std::fs::read_to_string(harness.path(LAUNCHER)).unwrap(), "#!/bin/sh\necho my own codex\n");
}

// MARK: - 權限與宣告

#[tokio::test]
async fn read_only_device_cannot_install_or_remove_but_can_read_the_status() {
    let harness = Harness::start().await;

    let install = harness.send_read_only(json!({"type": "codex_launcher.install", "request_id": "r1"})).await;
    let remove = harness.send_read_only(json!({"type": "codex_launcher.remove", "request_id": "r1"})).await;
    let status = harness.send_read_only(json!({"type": "codex_launcher.status", "request_id": "r1"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status, result("status", false));
    assert!(!harness.path(".purrdr/codex-launcher").exists() && !harness.path(".local").exists() && !harness.path("Documents").exists());
}

#[tokio::test]
async fn welcome_announces_the_codex_launcher_feature() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("codex_launcher")), "{welcome}");
}

// MARK: - 啟動器本身的行為(POSIX sh)

#[cfg(unix)]
mod launcher_script {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::*;

    /// 在 PATH 上放一個假的「真 codex」,把收到的參數一行一個印出來。
    struct Scene {
        harness: Harness,
        real_bin: PathBuf,
    }

    async fn scene() -> Scene {
        let harness = Harness::start().await;
        harness.request("install").await;
        let real_bin = harness.path("real-bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        let real = real_bin.join("codex");
        std::fs::write(
            &real,
            "#!/bin/sh\nfor argument in \"$@\"; do printf '%s\\n' \"$argument\"; done\nsleep \"${FAKE_CODEX_SLEEP:-0}\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        Scene { harness, real_bin }
    }

    impl Scene {
        fn run(&self, environment: &[(&str, &str)], arguments: &[&str]) -> (i32, Vec<String>) {
            let home = self.harness.home.path();
            let path = format!("{}:{}:/usr/bin:/bin", home.join(".local/bin").display(), self.real_bin.display());
            let mut command = Command::new(home.join(LAUNCHER));
            command.env_clear().env("HOME", home).env("PATH", path).args(arguments);
            for (name, value) in environment {
                command.env(name, value);
            }
            let output = command.output().unwrap();
            let lines = String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect();
            (output.status.code().unwrap(), lines)
        }
    }

    #[tokio::test]
    async fn outside_a_herdr_pane_the_arguments_pass_through_unchanged() {
        let scene = scene().await;

        let (code, lines) = scene.run(&[], &["--no-daemon", "resume", "a b"]);

        assert_eq!(code, 0);
        assert_eq!(lines, ["--no-daemon", "resume", "a b"]);
    }

    const PANE: [(&str, &str); 3] = [("HERDR_ENV", "1"), ("HERDR_PANE_ID", "p_1"), ("HERDR_SOCKET_PATH", "/tmp/a\"b.sock")];

    #[tokio::test]
    async fn inside_a_herdr_pane_exactly_one_no_daemon_is_added_and_no_config_override() {
        let scene = scene().await;

        let (code, lines) = scene.run(&PANE, &["resume", "a b"]);

        assert_eq!(code, 0);
        assert_eq!(lines, ["--no-daemon", "resume", "a b"]);
    }

    #[tokio::test]
    async fn inside_a_herdr_pane_a_no_daemon_the_user_already_gave_is_not_repeated() {
        let scene = scene().await;

        let (_, lines) = scene.run(&PANE, &["--no-daemon", "--no-daemon", "resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[tokio::test]
    async fn inside_a_herdr_pane_arguments_after_the_double_dash_are_left_alone() {
        let scene = scene().await;

        let (_, lines) = scene.run(&PANE, &["--", "--no-daemon", "x"]);

        assert_eq!(lines, ["--no-daemon", "--", "--no-daemon", "x"]);
    }

    #[tokio::test]
    async fn a_pane_id_alone_also_counts_as_inside_a_pane() {
        let scene = scene().await;

        let (_, lines) = scene.run(&[("HERDR_PANE_ID", "p_1")], &["resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[tokio::test]
    async fn outside_a_herdr_pane_no_no_daemon_is_added() {
        let scene = scene().await;

        let (_, lines) = scene.run(&[], &["resume", "--", "x"]);

        assert_eq!(lines, ["resume", "--", "x"]);
    }

    #[tokio::test]
    async fn a_doubled_no_daemon_from_the_app_and_the_herdr_alias_is_collapsed() {
        let scene = scene().await;

        let (code, lines) = scene.run(&[], &["--no-daemon", "--no-daemon", "resume"]);

        assert_eq!(code, 0);
        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[tokio::test]
    async fn no_daemon_after_the_double_dash_is_left_alone() {
        let scene = scene().await;

        let (_, lines) = scene.run(&[], &["--no-daemon", "--", "--no-daemon", "--no-daemon"]);

        assert_eq!(lines, ["--no-daemon", "--", "--no-daemon", "--no-daemon"]);
    }

    // MARK: 依 Codex 標題設定決定連不連共用 daemon(#230、ADR-0028)

    #[cfg(target_os = "macos")]
    const MARKER: &str = ".purrdr/codex-launcher/title-unverified";
    const TITLE_CONFIG: &str = "[tui]\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\n";

    impl Scene {
        fn write_config(&self, relative: &str, contents: &str) {
            self.harness.write(relative, contents);
        }

        #[cfg(target_os = "macos")]
        fn written_seconds_ago(&self, relative: &str, seconds: u64) {
            crate::support::set_written_seconds_ago(&self.harness.path(relative), seconds);
        }

        #[cfg(target_os = "macos")]
        /// 假的 `herdr pane get`:印出一個 pane,標題取自 `FAKE_TITLE`;`FAKE_PANE_GONE=1` 時像 pane 不存在一樣失敗。
        fn install_fake_herdr(&self) {
            let path = self.real_bin.join("herdr");
            std::fs::write(
                &path,
                "#!/bin/sh\n[ \"${FAKE_PANE_GONE:-}\" = 1 ] && { echo '{\"error\":{\"code\":\"pane_not_found\"}}'; exit 1; }\n[ -n \"${FAKE_OUTPUT:-}\" ] && { printf '%s\\n' \"$FAKE_OUTPUT\"; exit 0; }\nprintf '{\"id\":\"x\",\"result\":{\"pane\":{\"agent_session\":{\"id\":\"019e1111-2222-7333-8444-555566667777\"},\"pane_id\":\"p_1\",\"terminal_title\":\"%s\"},\"type\":\"pane_info\"}}\\n' \"${FAKE_TITLE:-}\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        #[cfg(target_os = "macos")]
        /// `limit`:預期會寫標記時給 `HANG_LIMIT`,預期不寫時給觀察窗。
        async fn wait_for_marker(&self, limit: std::time::Duration) -> bool {
            let give_up_at = std::time::Instant::now() + limit;
            while std::time::Instant::now() < give_up_at {
                if self.harness.path(MARKER).exists() {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            false
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_thread_id_title_setting_keeps_the_pane_on_the_shared_daemon() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);

        let (code, lines) = scene.run(&PANE, &["resume", "a b"]);

        assert_eq!(code, 0);
        assert_eq!(lines, ["resume", "a b"], "已設定 thread-id 標題:不加 --no-daemon");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_no_daemon_the_user_gave_is_still_kept_with_a_thread_id_title_setting() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);

        let (_, lines) = scene.run(&PANE, &["--no-daemon", "resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_the_title_setting_is_read_from_codex_home_when_set() {
        let scene = scene().await;
        let codex_home = scene.harness.path("elsewhere");
        scene.write_config("elsewhere/config.toml", TITLE_CONFIG);
        scene.write_config(".codex/config.toml", "[tui]\nterminal_title = [\"project\"]\n");
        let mut environment = PANE.to_vec();
        environment.push(("CODEX_HOME", codex_home.to_str().unwrap()));

        let (_, lines) = scene.run(&environment, &["resume"]);

        assert_eq!(lines, ["resume"], "CODEX_HOME 底下有 thread-id");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_codex_home_without_the_setting_wins_over_a_home_config_that_has_it() {
        let scene = scene().await;
        let codex_home = scene.harness.path("elsewhere");
        scene.write_config("elsewhere/config.toml", "[tui]\nterminal_title = [\"project\"]\n");
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        let mut environment = PANE.to_vec();
        environment.push(("CODEX_HOME", codex_home.to_str().unwrap()));

        let (_, lines) = scene.run(&environment, &["resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_multi_line_array_and_single_quotes_count() {
        let scene = scene().await;
        scene.write_config(
            ".codex/config.toml",
            "model = \"x\"\n[tui]\nterminal_title = [\n  \"project\",\n  'thread-id', # 我們加的\n]\n",
        );

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_string_value_is_not_an_array_so_it_does_not_count() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", "[tui]\nterminal_title = \"thread-id\"\n");
        let (_, plain) = scene.run(&PANE, &["resume"]);
        scene.write_config(".codex/config.toml", "[tui]\nterminal_title = \"thread-id\"\n[features]\nhooks = [\"a\"]\n");
        let (_, followed_by_table) = scene.run(&PANE, &["resume"]);
        scene.write_config(".codex/config.toml", "[tui]\nterminal_title = \"thread-id\"\n[features]\nhooks = true\n");
        let (_, followed_by_closing_bracket) = scene.run(&PANE, &["resume"]);

        assert_eq!(plain, ["--no-daemon", "resume"]);
        assert_eq!(followed_by_table, ["--no-daemon", "resume"], "字串值不能一路吃到下一個含 ] 的行");
        assert_eq!(followed_by_closing_bracket, ["--no-daemon", "resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_only_the_tui_table_counts() {
        let scene = scene().await;
        scene.write_config(
            ".codex/config.toml",
            "[other]\nterminal_title = [\"thread-id\"]\n[tui]\nnotifications = true\n[profiles.x]\nterminal_title = [\"thread-id\"]\n",
        );

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_commented_out_or_unrelated_mention_does_not_count() {
        let scene = scene().await;
        scene.write_config(
            ".codex/config.toml",
            "[tui]\n# terminal_title = [\"thread-id\"]\nstatus_line = [\"thread-id\"]\nterminal_title = [\"project\"] # thread-id\n",
        );

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"]);
    }

    #[tokio::test]
    async fn without_a_thread_id_title_setting_the_pane_keeps_no_daemon() {
        let scene = scene().await;

        let (_, without_config) = scene.run(&PANE, &["resume"]);
        scene.write_config(".codex/config.toml", "[tui]\nterminal_title = [\"spinner\", \"project\"]\n");
        let (_, without_item) = scene.run(&PANE, &["resume"]);

        assert_eq!(without_config, ["--no-daemon", "resume"]);
        assert_eq!(without_item, ["--no-daemon", "resume"]);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn off_macos_the_pane_always_keeps_no_daemon_even_with_a_thread_id_title_setting() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(
            lines,
            ["--no-daemon", "resume"],
            "Linux 沒實測、Windows 另有 PowerShell 啟動器:保守維持 --no-daemon"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_marker_newer_than_the_config_brings_back_no_daemon() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.written_seconds_ago(".codex/config.toml", 60);
        scene.written_seconds_ago("real-bin/codex", 60);
        scene.harness.write(MARKER, "");

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["--no-daemon", "resume"], "上次標題沒生效:不再省略");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_marker_older_than_the_config_is_ignored_because_the_setting_changed() {
        let scene = scene().await;
        scene.written_seconds_ago("real-bin/codex", 120);
        scene.harness.write(MARKER, "");
        scene.written_seconds_ago(MARKER, 60);
        scene.write_config(".codex/config.toml", TITLE_CONFIG);

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["resume"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_marker_older_than_the_codex_binary_is_ignored_because_codex_was_upgraded() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.written_seconds_ago(".codex/config.toml", 120);
        scene.written_seconds_ago("real-bin/codex", 120);
        scene.harness.write(MARKER, "");
        scene.written_seconds_ago(MARKER, 60);
        let real = scene.real_bin.join("codex");
        let contents = std::fs::read(&real).unwrap();
        std::fs::write(&real, contents).unwrap();

        let (_, lines) = scene.run(&PANE, &["resume"]);

        assert_eq!(lines, ["resume"]);
    }

    #[cfg(target_os = "macos")]
    const WATCH: [(&str, &str); 4] = [
        ("HERDR_ENV", "1"),
        ("HERDR_PANE_ID", "p_1"),
        ("PURRDR_CODEX_TITLE_WAIT", "2"),
        ("FAKE_CODEX_SLEEP", "5"),
    ];

    /// 以 [`WATCH`] 執行完之後還要看多久:執行本身等假的 Codex 睡完 5 秒,看標題的 2 秒期限早就過了,只留給背景的收尾。
    #[cfg(target_os = "macos")]
    const AFTER_WATCH: std::time::Duration = std::time::Duration::from_secs(1);

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_title_without_a_thread_id_marks_the_setting_as_not_working() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", "spinner project"));

        let (_, lines) = scene.run(&environment, &["resume"]);

        assert_eq!(lines, ["resume"]);
        assert!(scene.wait_for_marker(HANG_LIMIT).await, "標題一直沒有 thread ID:要寫標記檔");
    }

    /// 從已安裝的啟動器取出 `title_wait_seconds` 函式,在 sh 裡以指定的環境算出期限值(不啟動 Codex、不等待)。
    #[cfg(target_os = "macos")]
    fn title_wait_deadline(scene: &Scene, wait: Option<&str>) -> String {
        let script = std::fs::read_to_string(scene.harness.home.path().join(LAUNCHER)).unwrap();
        let start = script.find("title_wait_seconds() {").expect("啟動器要有 title_wait_seconds");
        let body = &script[start..];
        let function = &body[..body.find("\n}\n").expect("函式要有結尾") + 3];
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!("{function}\ntitle_wait_seconds"))
            .env_remove("PURRDR_CODEX_TITLE_WAIT");
        if let Some(wait) = wait {
            command.env("PURRDR_CODEX_TITLE_WAIT", wait);
        }
        String::from_utf8(command.output().unwrap().stdout).unwrap()
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_non_numeric_wait_falls_back_to_the_default_deadline() {
        let scene = scene().await;

        for wait in ["abc", "", "1.5", "-3", "10s", " 5"] {
            assert_eq!(title_wait_deadline(&scene, Some(wait)), "30", "不是純數字({wait:?}):退回預設 30 秒");
        }
        assert_eq!(title_wait_deadline(&scene, None), "30", "沒設定:預設 30 秒");
        assert_eq!(title_wait_deadline(&scene, Some("7")), "7", "純數字:照用");
        assert_eq!(title_wait_deadline(&scene, Some("0")), "0");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_title_with_a_thread_id_prefix_leaves_no_marker() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", "⠋ proj 019e5c1a-2b3c-7d4e-8f9a-1b2c3..."));

        scene.run(&environment, &["resume"]);

        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await, "標題有 thread ID:不能留標記");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_thread_id_only_in_another_field_does_not_count_as_a_title() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", ""));

        scene.run(&environment, &["resume"]);

        assert!(
            scene.wait_for_marker(HANG_LIMIT).await,
            "fake herdr 的 agent_session 帶完整 UUID,但標題沒有:仍算沒生效"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_only_the_interactive_entry_points_start_the_title_watcher() {
        let interactive: &[&[&str]] = &[
            &[],
            &["resume"],
            &["fork"],
            &["--search"],
            // 帶值的旗標:值不是子命令,仍是互動式 TUI。
            &["--model", "gpt-5"],
            &["-c", "model=x", "--search"],
            &["--model", "gpt-5", "resume"],
            &["hello world"],
        ];
        let not_interactive: &[&[&str]] = &[
            &["exec", "hi"],
            &["e", "hi"],
            &["review"],
            &["mcp", "list"],
            &["mcp-server"],
            &["app-server"],
            &["app"],
            &["login"],
            &["logout"],
            &["proxy"],
            &["completion", "zsh"],
            &["apply"],
            &["a"],
            &["cloud"],
            &["debug"],
            &["features", "list"],
            &["sandbox"],
        ];

        for (arguments, scene) in watched_at_once(interactive).await {
            assert!(scene.wait_for_marker(HANG_LIMIT).await, "{arguments:?}");
        }
        let scenes = watched_at_once(not_interactive).await;
        tokio::time::sleep(quiet_window(AFTER_WATCH)).await;
        for (arguments, scene) in scenes {
            assert!(!scene.harness.path(MARKER).exists(), "{arguments:?}");
        }
    }

    /// 每組參數各在自己的家目錄執行一次,標題都沒有 thread ID;同時跑,一起等假的 Codex 結束。
    #[cfg(target_os = "macos")]
    async fn watched_at_once<'a>(cases: &[&'a [&'a str]]) -> Vec<(&'a [&'a str], Scene)> {
        let mut scenes = Vec::new();
        for arguments in cases {
            let scene = scene().await;
            scene.write_config(".codex/config.toml", TITLE_CONFIG);
            scene.install_fake_herdr();
            scenes.push((*arguments, scene));
        }
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", "spinner project"));
        std::thread::scope(|threads| {
            for (arguments, scene) in &scenes {
                let environment = &environment;
                threads.spawn(move || scene.run(environment, arguments));
            }
        });
        scenes
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_pretty_printed_title_with_a_thread_id_leaves_no_marker() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push((
            "FAKE_OUTPUT",
            r#"{"result":{"pane":{"terminal_title": "⠋ proj 019e5c1a-2b3c-7d4e-8f9a-1b2c3d4e5f60"}}}"#,
        ));

        scene.run(&environment, &["resume"]);

        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await, "冒號後有空白的 JSON 也要讀得到標題");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_unparseable_pane_output_reaches_no_conclusion() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_OUTPUT", "not json at all"));

        scene.run(&environment, &["resume"]);

        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await, "看不懂的輸出:不下結論、不寫標記");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_pane_that_is_gone_or_a_missing_herdr_leaves_no_marker() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        let mut environment = WATCH.to_vec();
        scene.run(&environment, &["resume"]);
        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await, "找不到 herdr:無從驗證,不寫標記");

        scene.install_fake_herdr();
        environment.push(("FAKE_PANE_GONE", "1"));
        scene.run(&environment, &["resume"]);
        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await, "pane 已不存在:不寫標記");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_codex_exiting_before_the_deadline_leaves_no_marker() {
        let scene = scene().await;
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let environment = [
            ("HERDR_ENV", "1"),
            ("HERDR_PANE_ID", "p_1"),
            ("PURRDR_CODEX_TITLE_WAIT", "2"),
            ("FAKE_TITLE", ""),
        ];

        scene.run(&environment, &["--version"]);

        assert!(
            !scene.wait_for_marker(quiet_window(std::time::Duration::from_secs(4))).await,
            "Codex 很快就結束(標題已被還原成空):不寫標記"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_no_daemon_launch_starts_no_watcher() {
        let scene = scene().await;
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", ""));

        scene.run(&environment, &["resume"]);

        assert!(
            !scene.wait_for_marker(quiet_window(AFTER_WATCH)).await,
            "沒有設定 thread-id(--no-daemon):沒有東西要驗證"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn on_macos_a_successful_launch_clears_an_old_marker() {
        let scene = scene().await;
        scene.written_seconds_ago("real-bin/codex", 120);
        scene.harness.write(MARKER, "");
        scene.written_seconds_ago(MARKER, 60);
        scene.write_config(".codex/config.toml", TITLE_CONFIG);
        scene.install_fake_herdr();
        let mut environment = WATCH.to_vec();
        environment.push(("FAKE_TITLE", "019e5c1a-2b3c-7d4e-8f9a-1b2c3d4e5f60"));

        scene.run(&environment, &["resume"]);

        assert!(!scene.wait_for_marker(quiet_window(AFTER_WATCH)).await);
    }

    #[tokio::test]
    async fn without_a_real_codex_on_the_path_it_exits_127() {
        let scene = scene().await;
        std::fs::remove_file(scene.real_bin.join("codex")).unwrap();

        let (code, lines) = scene.run(&[], &["--version"]);

        assert_eq!(code, 127);
        assert!(lines.is_empty());
    }
}

// MARK: - 啟動器本身的行為(PowerShell,Windows 上的 PowerShell 7 與 5.1)

#[cfg(windows)]
mod powershell_script {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use super::*;

    /// PATH 上放一個假的「真 codex」(`codex.ps1`),把收到的參數一行一個印出來;`FAKE_CODEX_SLEEP` 秒後以 `FAKE_CODEX_EXIT` 結束。
    /// 也放一個假的 `herdr.ps1`:`pane get` 印出標題為 `FAKE_TITLE` 的 Pane;`FAKE_PANE_GONE=1` 時像 Pane 不存在一樣失敗。
    struct Scene {
        harness: Harness,
        real_bin: PathBuf,
    }

    async fn scene() -> Scene {
        let harness = Harness::start().await;
        harness.request("install").await;
        let real_bin = harness.path("real-bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        std::fs::write(
            real_bin.join("codex.ps1"),
            "foreach ($argument in $args) { [Console]::Out.WriteLine($argument) }\r\n\
             if ($env:FAKE_CODEX_SLEEP) { Start-Sleep -Seconds ([int]$env:FAKE_CODEX_SLEEP) }\r\n\
             if ($env:FAKE_CODEX_EXIT) { exit ([int]$env:FAKE_CODEX_EXIT) }\r\n",
        )
        .unwrap();
        std::fs::write(
            real_bin.join("herdr.ps1"),
            "if ($env:FAKE_PANE_GONE -eq '1') { '{\"error\":{\"code\":\"pane_not_found\"}}'; exit 1 }\r\n\
             $title = [string]$env:FAKE_TITLE\r\n\
             @{ id = 'x'; result = @{ pane = @{ agent_session = @{ id = '019e1111-2222-7333-8444-555566667777' }; pane_id = 'p_1'; terminal_title = $title }; type = 'pane_info' } } | ConvertTo-Json -Depth 5 -Compress\r\n",
        )
        .unwrap();
        Scene { harness, real_bin }
    }

    struct Outcome {
        code: i32,
        lines: Vec<String>,
        errors: String,
    }

    const IN_PANE: [(&str, &str); 3] = [("HERDR_ENV", "1"), ("HERDR_PANE_ID", "p_1"), ("HERDR_SOCKET_PATH", r"C:\tmp\a.sock")];
    const NOT_ELEVATED: (&str, &str) = ("PURRDR_CODEX_ELEVATED", "0");
    const MARKER: &str = ".purrdr/codex-launcher/title-unverified";
    const TITLE_CONFIG: &str = "[tui]\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\n";
    const TITLE_WITH_ID: &str = "proj | 019e5c1a-2b3c-7d4e-8f9a-1b2c3...";

    impl Scene {
        fn run(&self, shell: &str, with_codex_on_path: bool, in_herdr_pane: bool, script: &str) -> Option<Outcome> {
            let environment: &[(&str, &str)] = if in_herdr_pane { &IN_PANE } else { &[] };
            self.run_in(shell, with_codex_on_path, environment, script)
        }

        /// 以 `-NoProfile` 啟動 shell、dot-source 安裝寫入的 profile,再執行 `script`;shell 不存在就回 `None`(略過)。
        /// 家目錄指到測試的暫存資料夾,不讀這台電腦真的 Codex 設定。
        fn run_in(&self, shell: &str, with_codex_on_path: bool, environment: &[(&str, &str)], script: &str) -> Option<Outcome> {
            let profile = self.harness.path(PROFILE_7);
            let mut paths: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
            paths.retain(|path| !path.join("codex.ps1").exists() && !path.join("codex.cmd").exists() && !path.join("codex.exe").exists());
            if with_codex_on_path {
                paths.insert(0, self.real_bin.clone());
            }
            // 自己的隱藏主控台：平行測試的 Windows PowerShell 結束時會改回共用主控台的標題(#270)。
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // 提升狀態不走環境變數(使用者設了不該關掉保護):以 ELEVATED 偽變數指定,改成 dot-source 後覆寫區塊的 Test-PurrdrElevated。
            let mut elevation_override = String::new();
            for (name, value) in environment {
                if *name == "PURRDR_CODEX_ELEVATED" {
                    elevation_override = format!("function Test-PurrdrElevated {{ {} }}; ", if *value == "1" { "$true" } else { "$false" });
                }
            }
            let mut command = Command::new(shell);
            command
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!(". '{}'; {elevation_override}{script}; exit $LASTEXITCODE", profile.display()))
                .env("PATH", std::env::join_paths(paths).unwrap())
                .env("USERPROFILE", self.harness.path(""))
                .env("HOME", self.harness.path(""));
            for name in [
                "HERDR_ENV",
                "HERDR_PANE_ID",
                "HERDR_SOCKET_PATH",
                "HERDR_BIN_PATH",
                "CODEX_HOME",
                "PURRDR_CODEX_TITLE_WAIT",
            ] {
                command.env_remove(name);
            }
            for (name, value) in environment.iter().filter(|(name, _)| *name != "PURRDR_CODEX_ELEVATED") {
                command.env(name, value);
            }
            let output = command.output().ok()?;
            Some(Outcome {
                code: output.status.code().unwrap(),
                lines: String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect(),
                errors: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }

        /// 在 Pane 裡、非提升權限,加上 `extra` 環境變數執行 `codex resume`。
        fn launch(&self, shell: &str, extra: &[(&str, &str)]) -> Option<Outcome> {
            let mut environment = IN_PANE.to_vec();
            environment.push(NOT_ELEVATED);
            environment.extend_from_slice(extra);
            self.run_in(shell, true, &environment, "codex resume")
        }

        fn marker_exists(&self) -> bool {
            self.harness.path(MARKER).exists()
        }

        /// 檔案的修改時間設成現在加 `offset_seconds`(可為負)。
        fn touch(&self, relative: &str, offset_seconds: i64) {
            let path = self.harness.path(relative);
            if !path.exists() {
                self.harness.write(relative, "");
            }
            let now = std::time::SystemTime::now();
            let when = if offset_seconds >= 0 {
                now + std::time::Duration::from_secs(offset_seconds as u64)
            } else {
                now - std::time::Duration::from_secs(offset_seconds.unsigned_abs())
            };
            std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
        }
    }

    const SHELLS: [&str; 2] = ["pwsh", "powershell"];

    #[tokio::test]
    async fn outside_a_herdr_pane_the_function_does_not_exist_and_arguments_pass_through_unchanged() {
        let scene = scene().await;
        for shell in SHELLS {
            let Some(outcome) = scene.run(shell, true, false, "codex --no-daemon --no-daemon resume 'a b'") else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "--no-daemon", "resume", "a b"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn inside_a_herdr_pane_exactly_one_no_daemon_is_added_and_no_config_override() {
        let scene = scene().await;
        for shell in SHELLS {
            let Some(outcome) = scene.run(shell, true, true, "codex resume 'a b'") else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "resume", "a b"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn inside_a_herdr_pane_a_doubled_no_daemon_is_collapsed_and_double_quotes_survive() {
        let scene = scene().await;
        for shell in SHELLS {
            let Some(outcome) = scene.run(shell, true, true, r#"codex --no-daemon -c 'key="value"' --no-daemon"#) else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "-c", r#"key="value""#], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn without_a_real_codex_on_the_path_it_says_so_and_exits_127() {
        let scene = scene().await;
        for shell in SHELLS {
            let Some(outcome) = scene.run(shell, false, true, "codex --version") else {
                continue;
            };
            assert_eq!(outcome.code, 127, "{shell}");
            assert!(outcome.lines.is_empty(), "{shell}: {:?}", outcome.lines);
            assert!(outcome.errors.contains("couldn't find Codex"), "{shell}: {}", outcome.errors);
        }
    }

    // MARK: 共用 daemon(raychiutw/purrdr.host#261、ADR-0028)

    #[tokio::test]
    async fn a_thread_id_title_setting_keeps_a_non_elevated_pane_on_the_shared_daemon() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        for shell in SHELLS {
            let Some(outcome) = scene.launch(shell, &[("FAKE_TITLE", TITLE_WITH_ID)]) else {
                continue;
            };
            assert_eq!(outcome.lines, ["resume"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn an_elevated_terminal_keeps_no_daemon_because_codex_cannot_start_the_daemon_there() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        let environment = [IN_PANE[0], IN_PANE[1], IN_PANE[2], ("PURRDR_CODEX_ELEVATED", "1")];
        for shell in SHELLS {
            let Some(outcome) = scene.run_in(shell, true, &environment, "codex resume") else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "resume"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn a_no_daemon_the_user_gave_is_kept_with_the_setting_and_starts_no_watcher() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        let mut environment = IN_PANE.to_vec();
        environment.extend([
            NOT_ELEVATED,
            ("PURRDR_CODEX_TITLE_WAIT", "1"),
            ("FAKE_CODEX_SLEEP", "4"),
            ("FAKE_TITLE", "proj"),
        ]);
        for shell in SHELLS {
            let Some(outcome) = scene.run_in(shell, true, &environment, "codex --no-daemon resume") else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "resume"], "{shell}: {}", outcome.errors);
            assert!(!scene.marker_exists(), "{shell}:沒連 daemon 就不檢查標題");
        }
    }

    #[tokio::test]
    async fn the_setting_is_read_from_codex_home_and_a_utf8_bom_file_counts() {
        let scene = scene().await;
        scene
            .harness
            .write("codex-home/config.toml", &format!("\u{feff}# 標題\r\n{}", TITLE_CONFIG.replace('\n', "\r\n")));
        let codex_home = scene.harness.path("codex-home");
        for shell in SHELLS {
            let Some(outcome) = scene.launch(shell, &[("CODEX_HOME", codex_home.to_str().unwrap()), ("FAKE_TITLE", TITLE_WITH_ID)]) else {
                continue;
            };
            assert_eq!(outcome.lines, ["resume"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn codex_home_without_the_setting_wins_over_a_home_config_that_has_it() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        scene.harness.write("codex-home/config.toml", "model = \"x\"\n");
        let codex_home = scene.harness.path("codex-home");
        for shell in SHELLS {
            let Some(outcome) = scene.launch(shell, &[("CODEX_HOME", codex_home.to_str().unwrap())]) else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "resume"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn only_a_thread_id_item_in_the_tui_terminal_title_array_counts() {
        let counted = [
            "[tui]\nterminal_title = [\n  'project',\n  'thread-id', # 行尾註解\n]\n",
            "tui.terminal_title = [\"thread-id\"]\n",
        ];
        let not_counted = [
            "[tui]\nterminal_title = \"thread-id\"\n",
            "[other]\nterminal_title = [\"thread-id\"]\n",
            "[TUI]\nterminal_title = [\"thread-id\"]\n",
            "[tui]\n# terminal_title = [\"thread-id\"]\nterminal_title = [\"project\"]\n",
            "[tui]\nterminal_title = [\"project\"] # \"thread-id\"\n",
            "[tui]\nterminal_title = [\"thread-id-like\"]\n",
        ];
        let scene = scene().await;
        for shell in SHELLS {
            for (configs, expected) in [(&counted[..], vec!["resume"]), (&not_counted[..], vec!["--no-daemon", "resume"])] {
                for config in configs {
                    scene.harness.write(".codex/config.toml", config);
                    let Some(outcome) = scene.launch(shell, &[("FAKE_TITLE", TITLE_WITH_ID)]) else {
                        continue;
                    };
                    assert_eq!(outcome.lines, expected, "{shell}: {config:?} {}", outcome.errors);
                }
            }
        }
    }

    #[tokio::test]
    async fn a_marker_newer_than_the_config_and_codex_brings_back_no_daemon() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        scene.touch(".codex/config.toml", -60);
        scene.touch("real-bin/codex.ps1", -60);
        scene.touch(MARKER, 0);
        for shell in SHELLS {
            let Some(outcome) = scene.launch(shell, &[]) else {
                continue;
            };
            assert_eq!(outcome.lines, ["--no-daemon", "resume"], "{shell}: {}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn a_marker_older_than_the_config_or_codex_is_ignored_and_cleared_once_the_title_works() {
        let scene = scene().await;
        for (shell, newer) in SHELLS.iter().flat_map(|shell| [(*shell, ".codex/config.toml"), (*shell, "real-bin/codex.ps1")]) {
            scene.harness.write(".codex/config.toml", TITLE_CONFIG);
            scene.touch(".codex/config.toml", -60);
            scene.touch("real-bin/codex.ps1", -60);
            scene.touch(MARKER, -30);
            scene.touch(newer, 0);
            let Some(outcome) = scene.launch(
                shell,
                &[("PURRDR_CODEX_TITLE_WAIT", "10"), ("FAKE_CODEX_SLEEP", "8"), ("FAKE_TITLE", TITLE_WITH_ID)],
            ) else {
                continue;
            };
            assert_eq!(outcome.lines, ["resume"], "{shell} {newer}: {}", outcome.errors);
            assert!(!scene.marker_exists(), "{shell} {newer}:標題有 thread ID,舊標記要清掉");
        }
    }

    #[tokio::test]
    async fn a_title_that_never_shows_a_thread_id_marks_the_setting_as_not_working() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        for shell in SHELLS {
            let _ = std::fs::remove_file(scene.harness.path(MARKER));
            let Some(outcome) = scene.launch(shell, &[("PURRDR_CODEX_TITLE_WAIT", "2"), ("FAKE_CODEX_SLEEP", "10"), ("FAKE_TITLE", "proj")]) else {
                continue;
            };
            assert_eq!(outcome.lines, ["resume"], "{shell}: {}", outcome.errors);
            assert!(scene.marker_exists(), "{shell}:標題一直沒有 thread ID,要寫標記");
        }
    }

    #[tokio::test]
    async fn a_non_interactive_subcommand_starts_no_title_watcher_and_leaves_no_marker() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        for shell in SHELLS {
            let _ = std::fs::remove_file(scene.harness.path(MARKER));
            let mut environment = IN_PANE.to_vec();
            environment.extend([
                NOT_ELEVATED,
                ("PURRDR_CODEX_TITLE_WAIT", "2"),
                ("FAKE_CODEX_SLEEP", "5"),
                ("FAKE_CODEX_EXIT", "3"),
                ("FAKE_TITLE", "proj"),
            ]);
            let Some(outcome) = scene.run_in(shell, true, &environment, "codex exec hi") else {
                continue;
            };
            assert_eq!(outcome.lines, ["exec", "hi"], "{shell}: {}", outcome.errors);
            assert!(!scene.marker_exists(), "{shell}:exec 不會改標題,不能寫標記(即使結束碼不是 0)");
        }
    }

    #[tokio::test]
    async fn an_interactive_launch_with_a_flag_value_is_still_watched() {
        // `codex --model x`:旗標的值不是子命令,仍是互動式 TUI,標題沒有 thread ID 要寫標記。
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        for shell in SHELLS {
            let _ = std::fs::remove_file(scene.harness.path(MARKER));
            let mut environment = IN_PANE.to_vec();
            environment.extend([
                NOT_ELEVATED,
                ("PURRDR_CODEX_TITLE_WAIT", "2"),
                ("FAKE_CODEX_SLEEP", "10"),
                ("FAKE_TITLE", "proj"),
            ]);
            let Some(outcome) = scene.run_in(shell, true, &environment, "codex --model gpt-5") else {
                continue;
            };
            assert_eq!(outcome.lines, ["--model", "gpt-5"], "{shell}: {}", outcome.errors);
            assert!(scene.marker_exists(), "{shell}:帶值的旗標不是子命令,要看標題並在沒有 thread ID 時寫標記");
        }
    }

    #[tokio::test]
    async fn while_codex_waits_on_a_startup_menu_the_title_is_still_the_shells_and_the_deadline_does_not_run() {
        // 「Update available」、信任 hooks、sandbox 設定選單等著選的時候,Pane 標題仍是 shell 自己的(#261 實測)。
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        let mut environment = IN_PANE.to_vec();
        environment.extend([
            NOT_ELEVATED,
            ("PURRDR_CODEX_TITLE_WAIT", "2"),
            ("FAKE_CODEX_SLEEP", "8"),
            ("FAKE_TITLE", "purrdr-test-shell-title"),
        ]);
        for shell in SHELLS {
            let _ = std::fs::remove_file(scene.harness.path(MARKER));
            let Some(outcome) = scene.run_in(
                shell,
                true,
                &environment,
                "$Host.UI.RawUI.WindowTitle = 'purrdr-test-shell-title'; codex resume",
            ) else {
                continue;
            };
            assert_eq!(outcome.lines, ["resume"], "{shell}: {}", outcome.errors);
            assert!(!scene.marker_exists(), "{shell}:標題還是 shell 的(Codex 停在選單),不能逾時");
        }
    }

    #[tokio::test]
    async fn codex_failing_before_any_thread_id_title_marks_the_setting_as_not_working() {
        // 只有單一執行檔(沒有完整套件)時,不帶 --no-daemon 的 Codex 會立刻以 1 結束(#261 實測)。
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        for shell in SHELLS {
            let _ = std::fs::remove_file(scene.harness.path(MARKER));
            let Some(outcome) = scene.launch(shell, &[("FAKE_CODEX_EXIT", "1"), ("FAKE_TITLE", "")]) else {
                continue;
            };
            assert_eq!(outcome.code, 1, "{shell}: {}", outcome.errors);
            assert!(scene.marker_exists(), "{shell}:Codex 失敗且沒看過 thread ID,下次要回到 --no-daemon");
        }
    }

    #[tokio::test]
    async fn codex_ending_normally_before_the_deadline_or_a_missing_pane_leaves_no_marker() {
        let scene = scene().await;
        scene.harness.write(".codex/config.toml", TITLE_CONFIG);
        let cases: [&[(&str, &str)]; 2] = [
            &[("PURRDR_CODEX_TITLE_WAIT", "4"), ("FAKE_CODEX_SLEEP", "1"), ("FAKE_TITLE", "proj")],
            &[("PURRDR_CODEX_TITLE_WAIT", "1"), ("FAKE_CODEX_SLEEP", "6"), ("FAKE_PANE_GONE", "1")],
        ];
        for shell in SHELLS {
            for case in cases {
                let Some(outcome) = scene.launch(shell, case) else {
                    continue;
                };
                assert_eq!(outcome.lines, ["resume"], "{shell} {case:?}: {}", outcome.errors);
                std::thread::sleep(std::time::Duration::from_secs(5));
                assert!(!scene.marker_exists(), "{shell} {case:?}:不能下結論");
            }
        }
    }
}
