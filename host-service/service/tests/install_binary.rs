//! 執行檔的 install／uninstall／status 子命令(#62)。只跑不改系統的情境：家目錄是暫存資料夾。

use crate::install_support;

use std::process::{Command, Output};

use install_support::TempDirectory;

/// 以暫存家目錄執行主機服務的執行檔。
fn run(home: &TempDirectory, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(arguments)
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env_remove("XDG_CONFIG_HOME")
        .env("HERDR_SOCKET_PATH", "purrdr-binary-test-missing-socket")
        .output()
        .unwrap()
}

#[test]
fn status_reports_not_installed_without_changing_home() {
    let home = TempDirectory::new("binary-status");

    let output = run(&home, &["status"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("host service: not installed"), "{stdout}");
    // 執行測試的電腦有沒有裝 herdr 都可能;沒有人在聽的 socket 不會回報在跑。
    assert!(stdout.contains("herdr: not running") || stdout.contains("herdr: not installed"), "{stdout}");
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn uninstall_without_install_says_so() {
    let home = TempDirectory::new("binary-uninstall");

    let output = run(&home, &["uninstall"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not installed"), "{output:?}");
}

#[test]
fn invalid_install_arguments_exit_with_usage_error() {
    let home = TempDirectory::new("binary-arguments");

    let output = run(&home, &["install", "--bind", "0.0.0.0"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown argument: --bind"), "{output:?}");
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn windows_background_executable_is_built_alongside() {
    assert!(std::path::Path::new(env!("CARGO_BIN_EXE_purrdr-host-service-background")).is_file());
}

/// 一行安裝腳本與 app 的更新提示都靠它認版本(#198)。
#[test]
fn version_flag_prints_version_without_touching_home() {
    let home = TempDirectory::new("binary-version");

    for flag in ["--version", "-V"] {
        let output = run(&home, &[flag]);

        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("purrdr-host-service {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

/// `--help` 列出所有安裝參數、對應的環境變數與說明網址(raychiutw/purrdr.host#85)。
#[test]
fn help_lists_every_install_option_environment_variable_and_the_help_links() {
    let home = TempDirectory::new("binary-help");

    for flag in ["--help", "help"] {
        let output = run(&home, &[flag]);

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        for expected in [
            "--port",
            "--session",
            "--yes",
            "--auto-update",
            "--no-auto-update",
            "--path",
            "--no-path",
            "--json",
            "PURRDR_PORT",
            "PURRDR_SESSION",
            "PURRDR_AUTO_UPDATE",
            "PURRDR_ADD_TO_PATH",
            "PURRDR_YES",
            "https://raychiutw.github.io/purrdr/host-service/#install-options",
            "https://raychiutw.github.io/purrdr/host-service/llms.txt",
        ] {
            assert!(stdout.contains(expected), "{flag} 缺少 {expected}:\n{stdout}");
        }
        // 安裝與 Tailscale 脫鉤(ADR-0035):安裝選項裡不再有 Tailscale 的選項,也不說需要 Tailscale。
        for forbidden in ["--no-tailscale", "PURRDR_TAILSCALE", "PURRDR_HTTPS_PORT", "tailscale serve", "SSH only"] {
            assert!(!stdout.contains(forbidden), "{flag} 不該有 {forbidden}:\n{stdout}");
        }
        assert!(stdout.contains("purrdr tailscale set"), "{flag}:\n{stdout}");
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

/// 假的系統指令(只放在 PATH,而且 PATH 裡只有它們,真的 `launchctl`／`systemctl` 等絕對碰不到):
/// `tailscale` 的 `version` 成功、`status --json` 回 `state`、`serve status --json` 回空，其他子命令失敗;
/// `id` 回 501;其餘(launchctl、systemctl、reg、taskkill、codesign…)只把呼叫記進 `calls.log` 然後失敗。
/// 真的 `launchctl bootout` 的 label 全機共用，不受暫存 HOME 影響，曾因此卸掉開發機上的主機服務。
#[cfg(unix)]
struct FakeCommands {
    bin: std::path::PathBuf,
    log: std::path::PathBuf,
    _directory: TempDirectory,
}

#[cfg(unix)]
impl FakeCommands {
    fn new(state: &str) -> FakeCommands {
        use std::os::unix::fs::PermissionsExt;
        let directory = TempDirectory::new("binary-fake-commands");
        let bin = directory.0.join("fake-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = directory.0.join("calls.log");
        let write = |name: &str, body: &str| {
            let script = bin.join(name);
            std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let status = format!(
            r#"{{"BackendState":"{state}","Self":{{"DNSName":"studio.tail1234.ts.net."}},"CurrentTailnet":{{"MagicDNSEnabled":true}},"CertDomains":["studio.tail1234.ts.net"]}}"#
        );
        write(
            "tailscale",
            &format!(
                "echo \"tailscale $*\" >> '{}'\ncase \"$1 $2\" in\n  'version ') echo 1.0;;\n  'status --json') echo '{status}';;\n  'serve status') echo '{{}}';;\n  'serve --bg') echo 'Available within your tailnet: https://studio.tail1234.ts.net'; exit 1;;\n  *) exit 1;;\nesac",
                log.display()
            ),
        );
        write("id", "echo 501");
        for name in [
            "launchctl",
            "systemctl",
            "reg",
            "taskkill",
            "codesign",
            "systemd-run",
            "powershell.exe",
            "cmd.exe",
        ] {
            write(name, &format!("echo \"{name} $*\" >> '{}'\nexit 1", log.display()));
        }
        FakeCommands {
            bin,
            log,
            _directory: directory,
        }
    }

    /// 安裝不碰 Tailscale:紀錄裡沒有任何 tailscale 呼叫。
    fn assert_never_ran_tailscale(&self) {
        let calls = self.calls();
        assert!(!calls.to_lowercase().contains("tailscale"), "安裝不該執行 tailscale:{calls:?}");
    }

    /// 假指令被呼叫的紀錄(沒有呼叫時是空字串)。
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// 在沒有終端機(stdin 是 /dev/null)的情況下跑安裝;PATH 只有假指令。
#[cfg(unix)]
fn run_install_with_fake_tailscale(home: &TempDirectory, commands: &FakeCommands, arguments: &[&str]) -> Output {
    run_install_with_environment(home, commands, arguments, &[])
}

/// 同上，另外設定 `environment` 裡的環境變數。
/// 環境變數先全清，只放最小的 allow-list(PATH 是假指令資料夾、HOME／USERPROFILE 是暫存家目錄、TMPDIR),
/// 開發者環境裡的 `PURRDR_*`、`HERDR_SESSION`、`CI` 等都不會影響結果。
#[cfg(unix)]
fn run_install_with_environment(home: &TempDirectory, commands: &FakeCommands, arguments: &[&str], environment: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"));
    command
        .args(arguments)
        .env_clear()
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("PATH", &commands.bin)
        .envs(environment.iter().copied())
        .stdin(std::process::Stdio::null());
    if let Some(temporary) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", temporary);
    }
    command.output().unwrap()
}

#[cfg(unix)]
#[test]
fn install_without_a_terminal_and_without_yes_never_asks_and_never_runs_tailscale() {
    let home = TempDirectory::new("binary-no-prompt");
    let commands = FakeCommands::new("Running");

    let output = run_install_with_fake_tailscale(&home, &commands, &["install", "--port", "47999"]);

    // 假的 launchctl／systemctl 一律失敗,所以走到登入自動啟動才停;重點是沒有同意的問題、沒碰 Tailscale。
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr.contains("Local port: 47999 (argument)"), "中途停止也要印出各項設定與來源:{stderr}");
    assert!(!stderr.contains("consent"), "{stderr}");
    commands.assert_never_ran_tailscale();
}

#[cfg(unix)]
#[test]
fn json_install_prints_one_json_object_on_stdout_and_never_runs_tailscale() {
    let home = TempDirectory::new("binary-json-failure");
    let commands = FakeCommands::new("NeedsLogin");

    let output = run_install_with_fake_tailscale(&home, &commands, &["install", "--json", "--port", "47999"]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("stdout 不是單一 JSON:{error}\n{output:?}"));
    assert_eq!(json["ok"], false);
    assert_eq!(json["error"]["kind"], "autostart_failed", "{json}");
    assert_eq!(json["settings"]["port"], serde_json::json!({ "value": 47999, "source": "argument" }), "{json}");
    assert_eq!(json["settings"].get("https_port"), None, "{json}");
    assert!(json["rerun_command"].as_str().unwrap().contains("--json"), "{json}");
    commands.assert_never_ran_tailscale();
}

/// 安裝走到失敗而 roll_back 時，只會呼叫到 PATH 上的假指令:假 `launchctl` 有紀錄、真的沒被碰到。
/// (假的自動啟動失敗 → 回復 → `launchctl bootout`;若 PATH 沒隔離，這會卸掉開發機真的服務。)
#[cfg(unix)]
#[test]
fn rollback_after_a_failed_install_only_reaches_the_fake_system_commands() {
    let home = TempDirectory::new("binary-rollback");
    let commands = FakeCommands::new("Running");

    let output = run_install_with_fake_tailscale(&home, &commands, &["install", "--yes", "--json", "--no-path"]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["error"]["kind"], "autostart_failed", "{json}");
    commands.assert_never_ran_tailscale();
    // 各平台只接受自己的回復指令:macOS 是 launchctl bootout,Linux 是 systemctl。
    let calls = commands.calls();
    let (expected, other) = if cfg!(target_os = "macos") {
        ("launchctl bootout", "systemctl")
    } else {
        ("systemctl --user disable", "launchctl")
    };
    assert!(calls.contains(expected), "回復應呼叫到假的 {expected}(代表 PATH 已隔離):{calls:?}");
    assert!(!calls.contains(other), "不該呼叫到 {other}:{calls:?}");
}

/// 讀 stdout 的單一 JSON 物件;不是 JSON 就讓測試失敗。
#[cfg(unix)]
fn stdout_json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("stdout 不是單一 JSON:{error}\n{output:?}"))
}

/// `--json` 時連參數解析失敗也輸出 JSON(kind `invalid_arguments`),結束碼維持用法錯誤的 2。
#[cfg(unix)]
#[test]
fn json_reports_argument_errors_as_json() {
    let home = TempDirectory::new("binary-json-arguments");
    let commands = FakeCommands::new("Running");

    for arguments in [
        &["install", "--json", "--path", "--no-path"][..],
        &["install", "--json", "--bind", "0.0.0.0"][..],
        &["install", "--port", "--json"][..],
    ] {
        let output = run_install_with_fake_tailscale(&home, &commands, arguments);

        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        let json = stdout_json(&output);
        assert_eq!(json["ok"], false, "{arguments:?}");
        assert_eq!(json["error"]["kind"], "invalid_arguments", "{arguments:?}: {json}");
        assert!(!json["error"]["message"].as_str().unwrap().is_empty());
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

/// `PURRDR_YES` 不合法時，`--json` 也輸出 JSON(kind `invalid_environment`)。
#[cfg(unix)]
#[test]
fn json_reports_an_invalid_purrdr_yes_as_json() {
    let home = TempDirectory::new("binary-json-invalid-yes");
    let commands = FakeCommands::new("Running");

    let output = run_install_with_environment(&home, &commands, &["install", "--json"], &[("PURRDR_YES", "maybe")]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let json = stdout_json(&output);
    assert_eq!(json["error"]["kind"], "invalid_environment", "{json}");
    assert!(json["error"]["message"].as_str().unwrap().contains("PURRDR_YES"), "{json}");
}

/// 抓不到家目錄(`HOME` 沒設)時，`--json` 也輸出 JSON(kind `host_environment`)。
#[cfg(unix)]
#[test]
fn json_reports_a_missing_home_as_json() {
    let commands = FakeCommands::new("Running");

    let output = Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["install", "--json"])
        .env_clear()
        .env("PATH", &commands.bin)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let json = stdout_json(&output);
    assert_eq!(json["error"]["kind"], "host_environment", "{json}");
    assert!(json["error"]["message"].as_str().unwrap().contains("HOME"), "{json}");
}

/// 環境變數不合法時，說明與 JSON 的重跑指令都要先清掉那個變數，照著貼才真的能跑。
#[cfg(unix)]
#[test]
fn an_invalid_environment_variable_comes_with_a_rerun_that_clears_it() {
    let home = TempDirectory::new("binary-invalid-env-rerun");
    let commands = FakeCommands::new("Running");

    let json_output = run_install_with_environment(&home, &commands, &["install", "--json"], &[("PURRDR_PORT", "abc")]);
    let text_output = run_install_with_environment(&home, &commands, &["install"], &[("PURRDR_PORT", "abc")]);

    let json = stdout_json(&json_output);
    assert!(json["rerun_command"].as_str().unwrap().starts_with("unset PURRDR_PORT; "), "{json}");
    assert!(json["error"]["message"].as_str().unwrap().contains("unset PURRDR_PORT; "), "{json}");
    let stderr = String::from_utf8_lossy(&text_output.stderr);
    assert!(stderr.contains("unset PURRDR_PORT; "), "{stderr}");
}
