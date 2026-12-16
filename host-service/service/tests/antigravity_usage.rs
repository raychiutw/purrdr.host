//! Antigravity 的方案用量與 status line 包裝(raychiutw/purrdr.host#142):
//! - 包裝就是主機服務執行檔的 `antigravity-statusline` 子命令：存下用得到的欄位，原本的 status line 照常執行;
//! - `antigravity_usage.install`／`remove`／`status` 與 `usage.antigravity`(協定);
//! - 主機服務啟動時接手 app 裝的舊腳本，不疊兩層。
//!
//! 外部行為只看協定的回應、子命令的輸出與暫存家目錄裡的檔案(絕不碰真正的家目錄;本機沒有 agy,輸入是官方文件的範例格式)。

use crate::support;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const SETTINGS: &str = ".gemini/antigravity-cli/settings.json";
// agy 在 Windows 以 cmd.exe 執行(不展開 ~、引號會被跳脫),指令見 agy-windows 實測(raychiutw/purrdr.host#164)。
#[cfg(unix)]
const WRAPPER_COMMAND: &str = "~/.purrdr/host-service/bin/purrdr-host-service antigravity-statusline";
#[cfg(windows)]
const WRAPPER_COMMAND: &str =
    r"cd /d %USERPROFILE%\.purrdr\host-service\bin 2>nul && (if exist purrdr-host-service.exe purrdr-host-service.exe antigravity-statusline) || exit /b 0";
#[cfg(unix)]
const OLD_WRAPPER_COMMAND: &str = "~/.purrdr/antigravity-usage/statusline.sh";

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn rfc3339(seconds: u64) -> String {
    humantime::format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs(seconds)).to_string()
}

/// agy 交給 status line 的輸入(官方文件範例，多了第三方 bucket、session_id 與用不到的欄位)。
fn status_line_input(gemini_week_resets: u64) -> Value {
    json!({
        "version": "1.5.20",
        "product": "antigravity",
        "session_id": "0b5c2f7e-1d2a-4c47-9a3e-5f1f7d1a2b3c",
        "plan_tier": "Pro",
        "cwd": "/Users/someone/secret-project",
        "model": {"id": "Gemini 4 Argon (Medium)", "display_name": "Gemini 4 Argon (Medium)", "effort": "medium"},
        "quota": {
            "gemini-5h": {"remaining_fraction": 0.875, "reset_time": rfc3339(now() + 3600), "reset_in_seconds": 3600},
            "gemini-weekly": {"remaining_fraction": 0.9378, "reset_time": rfc3339(gemini_week_resets), "reset_in_seconds": 560580},
            "3p-5h": {"remaining_fraction": 0.5, "disabled": true},
            "3p-weekly": {"remaining_fraction": 0.25, "reset_time": rfc3339(now() + 86_400)},
            "gemini-argon-wtu-weekly": {"remaining_fraction": 0.1}
        },
        "context_window": {"total_input_tokens": 88244, "context_window_size": 1048576, "used_percentage": 14.24, "remaining_percentage": 85.76},
        "cost": {"total_usd": 0.4213}
    })
}

// MARK: - 包裝子命令

struct WrapperRun {
    stdout: String,
    code: Option<i32>,
}

/// 以 `home` 為家目錄執行 `purrdr-host-service antigravity-statusline`。
fn run_wrapper(home: &Path, input: &str) -> WrapperRun {
    use std::io::Write as _;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .arg("antigravity-statusline")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    WrapperRun {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        code: output.status.code(),
    }
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))).unwrap()
}

#[test]
fn wrapper_saves_only_the_fields_it_uses() {
    let home = tempfile::tempdir().unwrap();
    let resets = now() + 500_000;

    // 期望值取自同一份輸入：重算會用到下一秒的 now()。
    let input = status_line_input(resets);

    let run = run_wrapper(home.path(), &input.to_string());

    assert_eq!(run.code, Some(0));
    assert_eq!(run.stdout, "", "沒有原本的 status line 就不輸出");
    let usage = read_json(home.path().join(".purrdr/antigravity-usage/usage.json"));
    assert!(usage["captured_at"].as_u64().unwrap() + 60 > now());
    assert_eq!(
        usage["status_line_input"],
        json!({
            "model": {"id": "Gemini 4 Argon (Medium)", "display_name": "Gemini 4 Argon (Medium)"},
            "quota": {
                "gemini-5h": input["quota"]["gemini-5h"],
                "gemini-weekly": {"remaining_fraction": 0.9378, "reset_time": rfc3339(resets), "reset_in_seconds": 560580},
                "3p-5h": {"remaining_fraction": 0.5, "disabled": true},
                "3p-weekly": input["quota"]["3p-weekly"]
            }
        })
    );
    let session = read_json(home.path().join(".purrdr/antigravity-usage/sessions/0b5c2f7e-1d2a-4c47-9a3e-5f1f7d1a2b3c.json"));
    assert_eq!(session["session_id"], "0b5c2f7e-1d2a-4c47-9a3e-5f1f7d1a2b3c");
    assert_eq!(
        session["status_line_input"],
        json!({
            "context_window": {"context_window_size": 1048576, "used_percentage": 14.24},
            "model": {"id": "Gemini 4 Argon (Medium)", "display_name": "Gemini 4 Argon (Medium)", "effort": "medium"},
            "version": "1.5.20"
        })
    );
}

#[test]
fn session_file_keeps_the_mode_and_effort_the_controls_read_needs() {
    let home = tempfile::tempdir().unwrap();
    let mut input = status_line_input(now() + 500_000);
    input["cycle_mode"] = json!("plan");
    input["effort"] = json!({"level": "high"});
    input["transcript_path"] = json!("/Users/someone/secret.jsonl");
    run_wrapper(home.path(), &input.to_string());

    let session = read_json(home.path().join(".purrdr/antigravity-usage/sessions/0b5c2f7e-1d2a-4c47-9a3e-5f1f7d1a2b3c.json"));
    let saved = &session["status_line_input"];
    assert_eq!(saved["cycle_mode"], "plan");
    assert_eq!(saved["effort"], json!({"level": "high"}));
    assert_eq!(saved.get("transcript_path"), None, "用不到的欄位不存");
}

#[test]
fn wrapper_without_quota_keeps_the_previous_usage() {
    let home = tempfile::tempdir().unwrap();
    run_wrapper(home.path(), &status_line_input(now() + 500_000).to_string());
    let before = std::fs::read_to_string(home.path().join(".purrdr/antigravity-usage/usage.json")).unwrap();

    let run = run_wrapper(home.path(), r#"{"version":"1.5.20","agent_state":"idle"}"#);
    let garbage = run_wrapper(home.path(), "not json");

    assert_eq!((run.code, garbage.code), (Some(0), Some(0)));
    assert_eq!(
        std::fs::read_to_string(home.path().join(".purrdr/antigravity-usage/usage.json")).unwrap(),
        before
    );
}

#[cfg(unix)]
#[test]
fn wrapper_runs_the_original_status_line_with_the_same_input_and_exit_code() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".purrdr/antigravity-usage")).unwrap();
    std::fs::write(
        home.path().join(".purrdr/antigravity-usage/original-command"),
        r#"cat > "$HOME/seen.json"; printf 'my line'; exit 3"#,
    )
    .unwrap();
    let input = status_line_input(now() + 500_000).to_string();

    let run = run_wrapper(home.path(), &input);

    assert_eq!(run.stdout, "my line");
    assert_eq!(run.code, Some(3));
    assert_eq!(std::fs::read_to_string(home.path().join("seen.json")).unwrap(), format!("{input}\n"));
    assert!(home.path().join(".purrdr/antigravity-usage/usage.json").is_file(), "先存再交給原本的");
}

#[test]
fn wrapper_runs_the_original_status_line_in_the_working_directory_agy_reports() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".purrdr/antigravity-usage")).unwrap();
    std::fs::write(home.path().join(".purrdr/antigravity-usage/original-command"), "echo x> marker.txt").unwrap();
    let mut input = status_line_input(now() + 500_000);
    input["cwd"] = json!(project.path().to_str().unwrap());

    run_wrapper(home.path(), &input.to_string());

    assert!(project.path().join("marker.txt").is_file(), "原本的 status line 要在 agy 回報的 cwd 執行");
}

/// agy 在 Windows 以 cmd.exe 執行指令(raychiutw/purrdr.host#164 實測)：不展開 ~、引號被跳脫，所以用 %USERPROFILE% 且不含引號。
#[cfg(windows)]
mod windows_shell {
    use super::*;

    fn run_in_cmd(home: &Path, input: &str) -> WrapperRun {
        use std::io::Write as _;
        let mut child = std::process::Command::new("cmd")
            .args(["/C", WRAPPER_COMMAND])
            .env("USERPROFILE", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        WrapperRun {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            code: output.status.code(),
        }
    }

    #[test]
    fn the_installed_command_runs_the_installed_executable_under_cmd() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".purrdr/host-service/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_purrdr-host-service"), bin.join("purrdr-host-service.exe")).unwrap();

        let run = run_in_cmd(home.path(), &status_line_input(now() + 500_000).to_string());

        assert_eq!(run.code, Some(0), "{}", run.stdout);
        assert!(home.path().join(".purrdr/antigravity-usage/usage.json").is_file());
    }

    #[test]
    fn the_installed_command_is_silent_when_the_executable_is_missing() {
        let home = tempfile::tempdir().unwrap();

        let without_directory = run_in_cmd(home.path(), "{}");
        std::fs::create_dir_all(home.path().join(".purrdr/host-service/bin")).unwrap();
        let without_executable = run_in_cmd(home.path(), "{}");

        assert_eq!((without_directory.code, without_directory.stdout.as_str()), (Some(0), ""));
        assert_eq!((without_executable.code, without_executable.stdout.as_str()), (Some(0), ""));
    }
}

// MARK: - 協定

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    /// 家目錄已有 `~/.gemini/antigravity-cli/`(裝了 Antigravity)。
    async fn start() -> Harness {
        Harness::start_after(|write, _| write(".gemini/antigravity-cli/.keep", "")).await
    }

    async fn start_after(prepare: impl FnOnce(&dyn Fn(&str, &str), &Path)) -> Harness {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().to_owned();
        let write = |relative: &str, contents: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        prepare(&write, home.path());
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

    async fn install(&self) -> Value {
        self.send(json!({"type": "antigravity_usage.install", "request_id": "i1"})).await
    }

    async fn remove(&self) -> Value {
        self.send(json!({"type": "antigravity_usage.remove", "request_id": "x1"})).await
    }

    async fn usage(&self) -> Value {
        self.send(json!({"type": "usage.antigravity", "request_id": "u1"})).await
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

fn state(kind: &str, request_id: &str, wrapper_active: bool, antigravity_found: bool) -> Value {
    json!({"type": kind, "request_id": request_id, "wrapper_active": wrapper_active, "antigravity_found": antigravity_found, "supported": true})
}

/// app(Swift `JSONEncoder`)寫的舊安裝紀錄:`/` 跳脫成 `\/`。
#[cfg(unix)]
fn app_journal(original: Option<&str>, installed: &str) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    let mut entry = json!({"path": SETTINGS, "installed": STANDARD.encode(installed)});
    if let Some(original) = original {
        entry["original"] = json!(STANDARD.encode(original));
    }
    json!({"version": 1, "entries": [entry]}).to_string().replace('/', "\\/")
}

#[tokio::test]
async fn usage_reports_each_group_and_period_and_drops_expired_ones() {
    let harness = Harness::start().await;
    let captured = now() - 60;
    harness.write(
        ".purrdr/antigravity-usage/usage.json",
        &json!({"captured_at": captured, "status_line_input": {
            "model": {"id": "Claude Sonnet 5"},
            "quota": {
                "gemini-5h": {"remaining_fraction": 0.875, "reset_time": "2020-01-01T00:00:00Z"},
                "gemini-weekly": {"remaining_fraction": 0.75, "reset_time": "2099-07-06T07:50:32Z"},
                "3p-5h": {"remaining_fraction": 0.5, "reset_in_seconds": 3600},
                "3p-weekly": {"remaining_fraction": 1.2}
            }
        }})
        .to_string(),
    );

    let usage = harness.usage().await;

    assert_eq!(
        usage,
        json!({
            "type": "usage.antigravity.result",
            "request_id": "u1",
            "wrapper_active": false,
            "antigravity_found": true,
            "captured_at": rfc3339(captured),
            "periods": [
                {"group": "gemini", "kind": "week", "used_percentage": 25.0, "resets_at": "2099-07-06T07:50:32Z"},
                {"group": "third_party", "kind": "five_hour", "used_percentage": 50.0, "resets_at": rfc3339(captured + 3600)},
                {"group": "third_party", "kind": "week", "used_percentage": 0.0}
            ],
            "model": "Claude Sonnet 5"
        }),
        "{usage}"
    );
}

#[tokio::test]
async fn disabled_buckets_are_not_reported() {
    let harness = Harness::start().await;
    harness.write(
        ".purrdr/antigravity-usage/usage.json",
        &json!({"captured_at": now(), "status_line_input": {"quota": {
            "gemini-5h": {"remaining_fraction": 0.5, "disabled": true},
            "gemini-weekly": {"remaining_fraction": 0.5, "disabled": false}
        }}})
        .to_string(),
    );

    let usage = harness.usage().await;

    assert_eq!(
        usage["periods"],
        json!([{"group": "gemini", "kind": "week", "used_percentage": 50.0}]),
        "{usage}"
    );
}

#[tokio::test]
async fn usage_without_antigravity_is_empty() {
    let harness = Harness::start_after(|_, _| {}).await;

    assert_eq!(
        harness.usage().await,
        json!({"type": "usage.antigravity.result", "request_id": "u1", "wrapper_active": false, "antigravity_found": false, "periods": []})
    );
}

#[tokio::test]
async fn install_keeps_the_original_status_line_and_remove_restores_byte_identically() {
    let harness = Harness::start().await;
    let original = "{\n  \"statusLine\": {\"type\": \"command\", \"command\": \"~/my/line.sh\", \"padding\": 1},\n  \"theme\": \"dark\"\n}\n";
    harness.write(SETTINGS, original);

    let installed = harness.install().await;

    assert_eq!(installed, state("antigravity_usage.install.result", "i1", true, true), "{installed}");
    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": WRAPPER_COMMAND, "enabled": true, "padding": 1}, "theme": "dark"})
    );
    assert_eq!(harness.read(".purrdr/antigravity-usage/original-command").as_deref(), Some("~/my/line.sh"));
    let journal: Value = serde_json::from_str(&harness.read(".purrdr/antigravity-usage/journal.json").unwrap()).unwrap();
    assert!(journal["entries"][0].get("installed").is_none(), "只存雜湊:{journal}");

    // 再裝一次:包裝不會被存成原本的。
    harness.install().await;
    assert_eq!(harness.read(".purrdr/antigravity-usage/original-command").as_deref(), Some("~/my/line.sh"));

    let removed = harness.remove().await;

    assert_eq!(removed, state("antigravity_usage.remove.result", "x1", false, true));
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(original));
    assert!(!harness.path(".purrdr/antigravity-usage").exists());
}

#[tokio::test]
async fn install_without_a_status_line_stacks_under_the_built_in_one_and_remove_deletes_the_new_file() {
    let harness = Harness::start().await;

    harness.install().await;

    assert_eq!(
        harness.settings(),
        json!({"statusLine": {"type": "command", "command": WRAPPER_COMMAND, "enabled": true, "stack_with_default": true}})
    );
    assert!(harness.read(".purrdr/antigravity-usage/original-command").is_none());
    harness.remove().await;
    assert!(harness.read(SETTINGS).is_none());
}

#[tokio::test]
async fn a_disabled_original_status_line_is_not_run() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, r#"{"statusLine": {"type": "command", "command": "~/off.sh", "enabled": false}}"#);

    harness.install().await;

    assert!(harness.read(".purrdr/antigravity-usage/original-command").is_none());
    assert_eq!(harness.settings()["statusLine"]["enabled"], true);
}

#[tokio::test]
async fn remove_after_the_user_edited_settings_only_undoes_the_status_line() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, r#"{"theme": "dark"}"#);
    harness.install().await;
    assert_eq!(harness.settings()["statusLine"]["command"], WRAPPER_COMMAND);
    let mut edited = harness.settings();
    edited["model"] = json!("gemini");
    harness.write(SETTINGS, &edited.to_string());

    harness.remove().await;

    assert_eq!(harness.settings(), json!({"model": "gemini", "theme": "dark"}));
}

#[tokio::test]
async fn install_refuses_broken_or_missing_settings_without_touching_files() {
    let missing = Harness::start_after(|_, _| {}).await;
    let broken = Harness::start().await;
    broken.write(SETTINGS, "{not json");

    let missing_reply = missing.install().await;
    let broken_reply = broken.install().await;

    assert_eq!(missing_reply["code"], "antigravity_not_found", "{missing_reply}");
    assert_eq!(broken_reply["code"], "antigravity_settings_not_json", "{broken_reply}");
    assert!(!missing.path(".gemini").exists());
    assert_eq!(broken.read(SETTINGS).as_deref(), Some("{not json"));
    assert!(!broken.path(".purrdr/antigravity-usage").exists());
}

#[tokio::test]
async fn read_only_device_cannot_install_or_remove_but_can_read() {
    let harness = Harness::start().await;

    let install = harness.send_read_only(json!({"type": "antigravity_usage.install", "request_id": "i2"})).await;
    let remove = harness.send_read_only(json!({"type": "antigravity_usage.remove", "request_id": "x2"})).await;
    let status = harness.send_read_only(json!({"type": "antigravity_usage.status", "request_id": "s2"})).await;
    let usage = harness.send_read_only(json!({"type": "usage.antigravity", "request_id": "u2"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(remove["code"], "read_only_device", "{remove}");
    assert_eq!(status, state("antigravity_usage.status.result", "s2", false, true));
    assert_eq!(usage["type"], "usage.antigravity.result");
    assert!(harness.read(SETTINGS).is_none());
}

#[tokio::test]
async fn session_context_includes_antigravity_sessions() {
    let harness = Harness::start().await;
    harness.write(
        ".purrdr/antigravity-usage/sessions/ag-1.json",
        &json!({"captured_at": 1_800_000_000, "session_id": "ag-1", "status_line_input": {"context_window": {"used_percentage": 14.24, "context_window_size": 1048576}}})
            .to_string(),
    );

    let reply = harness
        .send(json!({"type": "usage.session_context", "request_id": "c1", "session_ids": ["ag-1", "none"]}))
        .await;

    assert_eq!(
        reply["sessions"],
        json!([{"session_id": "ag-1", "captured_at": rfc3339(1_800_000_000), "used_percentage": 14.24, "context_window_size": 1048576}])
    );
}

#[tokio::test]
async fn remove_keeps_a_status_line_the_user_replaced_after_installing() {
    let harness = Harness::start().await;
    harness.write(SETTINGS, r#"{"theme": "dark"}"#);
    harness.install().await;
    assert_eq!(harness.settings()["statusLine"]["command"], WRAPPER_COMMAND);
    let replaced = r#"{"statusLine": {"type": "command", "command": "~/mine.sh"}, "theme": "light"}"#;
    harness.write(SETTINGS, replaced);

    let removed = harness.remove().await;

    assert_eq!(removed["type"], "antigravity_usage.remove.result", "{removed}");
    assert_eq!(harness.read(SETTINGS).as_deref(), Some(replaced));
    assert!(!harness.path(".purrdr/antigravity-usage").exists());
}

// MARK: - 接手舊腳本

#[cfg(unix)]
const OLD_ORIGINAL: &str = "{\n  \"statusLine\": { \"type\": \"command\", \"command\": \"~/old/line.sh\" }\n}\n";

#[cfg(unix)]
fn old_installed_settings() -> String {
    format!("{{\n  \"statusLine\" : {{\n    \"command\" : \"{OLD_WRAPPER_COMMAND}\",\n    \"enabled\" : true,\n    \"type\" : \"command\"\n  }}\n}}\n")
}

#[cfg(unix)]
#[tokio::test]
async fn startup_takes_over_the_apps_old_wrapper_and_remove_still_restores_the_original() {
    let harness = Harness::start_after(|write, _| {
        write(SETTINGS, &old_installed_settings());
        write(
            ".purrdr/antigravity-usage/journal.json",
            &app_journal(Some(OLD_ORIGINAL), &old_installed_settings()),
        );
        write(".purrdr/antigravity-usage/statusline.sh", "#!/bin/sh\n");
        write(".purrdr/antigravity-usage/original-command", "~/old/line.sh");
    })
    .await;

    assert_eq!(harness.settings()["statusLine"]["command"], WRAPPER_COMMAND, "換成執行檔，不疊兩層");
    assert!(!harness.path(".purrdr/antigravity-usage/statusline.sh").exists());
    assert_eq!(harness.read(".purrdr/antigravity-usage/original-command").as_deref(), Some("~/old/line.sh"));
    // 安裝:已經是包裝，維持原本的 original-command。
    harness.install().await;
    assert_eq!(harness.read(".purrdr/antigravity-usage/original-command").as_deref(), Some("~/old/line.sh"));

    harness.remove().await;

    assert_eq!(harness.read(SETTINGS).as_deref(), Some(OLD_ORIGINAL));
    assert!(!harness.path(".purrdr/antigravity-usage").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn startup_leaves_a_status_line_the_user_replaced_alone() {
    let replaced = r#"{"statusLine": {"type": "command", "command": "~/mine.sh"}}"#;
    let harness = Harness::start_after(|write, _| {
        write(SETTINGS, replaced);
        write(
            ".purrdr/antigravity-usage/journal.json",
            &app_journal(Some(OLD_ORIGINAL), &old_installed_settings()),
        );
    })
    .await;

    assert_eq!(harness.read(SETTINGS).as_deref(), Some(replaced));
}
