//! Antigravity 的 hook(raychiutw/purrdr.host#130):
//! - 安裝在全域 `~/.gemini/config/hooks.json`,只增刪自己的項目、可完整還原;
//! - hook 永遠 fail-open:不輸出任何東西、結束碼 0(agy 的 hook 出錯、逾時、回 `{}` 都會擋工具);
//! - 主機服務執行檔不在(升級中、被移除)時，外層指令安靜結束。
//!
//! 一律用暫存家目錄，絕不碰真正的 `~/.gemini`。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use purrdr_host_service::antigravity_hook::{AntigravityHook, HOOK_COMMAND};
use serde_json::{Value, json};

const HOOKS_FILE: &str = ".gemini/config/hooks.json";

fn home_with_gemini() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
    home
}

fn hooks_path(home: &Path) -> PathBuf {
    home.join(HOOKS_FILE)
}

fn read_hooks(home: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(hooks_path(home)).unwrap()).unwrap()
}

fn hook(home: &Path) -> AntigravityHook {
    AntigravityHook::new(Some(home.to_path_buf()))
}

// MARK: - 安裝與還原(Windows 尚未實測 agy 如何執行指令，不開放)

#[cfg(unix)]
mod settings {
    use super::*;

    #[test]
    fn install_adds_one_entry_for_pre_and_post_tool_use_that_runs_the_wrapper_command() {
        let home = home_with_gemini();

        hook(home.path()).install().unwrap();

        let entry = &read_hooks(home.path())["purrdr"];
        for event in ["PreToolUse", "PostToolUse"] {
            let handler = &entry[event][0]["hooks"][0];
            assert_eq!(entry[event][0]["matcher"], "", "{event} 對所有工具");
            assert_eq!(handler["type"], "command");
            assert_eq!(handler["command"], HOOK_COMMAND);
            assert!(handler["timeout"].as_u64().unwrap() <= 10, "{event} 的 timeout 要短");
        }
        assert!(hook(home.path()).is_installed());
    }

    #[test]
    fn install_twice_keeps_a_single_entry() {
        let home = home_with_gemini();

        hook(home.path()).install().unwrap();
        hook(home.path()).install().unwrap();

        assert_eq!(read_hooks(home.path()).as_object().unwrap().len(), 1);
    }

    #[test]
    fn install_keeps_the_users_own_hooks_and_restore_removes_only_ours() {
        let home = home_with_gemini();
        let users = json!({"mine": {"PreToolUse": [{"matcher": "run_command", "hooks": [{"type": "command", "command": "echo hi", "timeout": 3}]}]}});
        std::fs::create_dir_all(hooks_path(home.path()).parent().unwrap()).unwrap();
        std::fs::write(hooks_path(home.path()), users.to_string()).unwrap();

        hook(home.path()).install().unwrap();
        let installed = read_hooks(home.path());
        assert_eq!(installed["mine"], users["mine"]);
        assert!(installed.get("purrdr").is_some());

        hook(home.path()).restore().unwrap();

        assert_eq!(read_hooks(home.path()), users);
        assert!(!hook(home.path()).is_installed());
    }

    #[test]
    fn restore_deletes_the_file_and_directories_the_install_created() {
        let home = home_with_gemini();

        hook(home.path()).install().unwrap();
        hook(home.path()).restore().unwrap();

        assert!(!hooks_path(home.path()).exists());
        assert!(!home.path().join(".gemini/config").exists());
        assert!(home.path().join(".gemini").exists(), "不是我們建的資料夾要留著");
        assert!(!home.path().join(".purrdr/antigravity-hook").exists());
    }

    #[test]
    fn restore_keeps_a_config_directory_that_existed_before() {
        let home = home_with_gemini();
        std::fs::create_dir_all(home.path().join(".gemini/config")).unwrap();
        std::fs::write(home.path().join(".gemini/config/other.json"), "{}").unwrap();

        hook(home.path()).install().unwrap();
        hook(home.path()).restore().unwrap();

        assert!(!hooks_path(home.path()).exists());
        assert!(home.path().join(".gemini/config/other.json").exists());
    }

    #[test]
    fn restore_keeps_an_existing_empty_hooks_file() {
        let home = home_with_gemini();
        std::fs::create_dir_all(hooks_path(home.path()).parent().unwrap()).unwrap();
        std::fs::write(hooks_path(home.path()), "{}").unwrap();

        hook(home.path()).install().unwrap();
        hook(home.path()).restore().unwrap();

        assert_eq!(read_hooks(home.path()), json!({}));
    }

    #[test]
    fn reinstall_still_remembers_that_the_first_install_created_the_file() {
        let home = home_with_gemini();

        hook(home.path()).install().unwrap();
        hook(home.path()).install().unwrap();
        hook(home.path()).restore().unwrap();

        assert!(!hooks_path(home.path()).exists());
    }

    #[test]
    fn restore_keeps_what_the_user_added_to_our_file_after_install() {
        let home = home_with_gemini();
        hook(home.path()).install().unwrap();
        let mut current = read_hooks(home.path());
        current["later"] = json!({"Stop": []});
        std::fs::write(hooks_path(home.path()), current.to_string()).unwrap();

        hook(home.path()).restore().unwrap();

        assert_eq!(read_hooks(home.path()), json!({"later": {"Stop": []}}));
    }

    #[test]
    fn restore_without_install_does_nothing() {
        let home = home_with_gemini();
        std::fs::create_dir_all(hooks_path(home.path()).parent().unwrap()).unwrap();
        std::fs::write(hooks_path(home.path()), r#"{"mine":{}}"#).unwrap();

        hook(home.path()).restore().unwrap();

        assert_eq!(std::fs::read_to_string(hooks_path(home.path())).unwrap(), r#"{"mine":{}}"#);
    }

    #[test]
    fn install_refuses_a_hooks_file_that_is_not_json_and_leaves_it_alone() {
        let home = home_with_gemini();
        std::fs::create_dir_all(hooks_path(home.path()).parent().unwrap()).unwrap();
        std::fs::write(hooks_path(home.path()), "not json").unwrap();

        let result = hook(home.path()).install();

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(hooks_path(home.path())).unwrap(), "not json");
    }

    #[test]
    fn install_without_antigravity_writes_nothing() {
        let home = tempfile::tempdir().unwrap();

        let result = hook(home.path()).install();

        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }
}

// MARK: - hook 指令本身

fn pre_tool_use(tool: &str) -> String {
    json!({"hookEventName": "PreToolUse", "conversationId": "c0ffee-1234", "toolCall": {"id": "t1", "name": tool, "args": {}}, "stepIdx": 3}).to_string()
}

fn post_tool_use(tool: &str) -> String {
    json!({"hookEventName": "PostToolUse", "conversationId": "c0ffee-1234", "toolCall": {"id": "t1", "name": tool, "args": {}}, "stepIdx": 3}).to_string()
}

struct HookRun {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    elapsed: Duration,
}

/// 把真正的執行檔放進假家目錄的安裝位置。
#[cfg(unix)]
fn install_executable(home: &Path) {
    let bin = home.join(".purrdr/host-service/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_purrdr-host-service"), bin.join("purrdr-host-service")).unwrap();
}

/// 以 shell 執行安裝進設定檔的那串指令，和 agy 一樣。
#[cfg(unix)]
fn run_command(home: &Path, input: &str) -> HookRun {
    use std::io::Write as _;
    let started = Instant::now();
    let mut child = std::process::Command::new("sh")
        .args(["-c", HOOK_COMMAND])
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    HookRun {
        stdout: output.stdout,
        stderr: output.stderr,
        code: output.status.code(),
        elapsed: started.elapsed(),
    }
}

fn assert_silent_success(run: &HookRun) {
    assert_eq!(run.code, Some(0));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "", "不能輸出任何東西(連 `{{}}` 都會擋工具)");
    assert_eq!(String::from_utf8_lossy(&run.stderr), "");
}

#[cfg(unix)]
#[test]
fn command_is_silent_and_exits_zero_when_the_executable_is_missing() {
    let home = tempfile::tempdir().unwrap();

    let run = run_command(home.path(), &pre_tool_use("run_command"));

    assert_silent_success(&run);
}

#[cfg(unix)]
#[test]
fn command_is_silent_and_exits_zero_when_the_executable_cannot_run() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join(".purrdr/host-service/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("purrdr-host-service"), "garbage, not an executable").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(bin.join("purrdr-host-service"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let run = run_command(home.path(), &pre_tool_use("run_command"));

    assert_silent_success(&run);
}

#[cfg(unix)]
#[test]
fn command_is_silent_and_exits_zero_for_tool_events_and_garbage_input() {
    let home = tempfile::tempdir().unwrap();
    install_executable(home.path());

    for input in [
        pre_tool_use("run_command"),
        post_tool_use("run_command"),
        pre_tool_use("ask_question"),
        "not json".to_owned(),
        String::new(),
        "{}".to_owned(),
    ] {
        let run = run_command(home.path(), &input);
        assert_silent_success(&run);
        assert!(run.elapsed < Duration::from_secs(2), "處理時間要遠低於 timeout: {:?}", run.elapsed);
    }
}

#[cfg(unix)]
#[test]
fn command_stays_silent_when_the_state_directory_cannot_be_written() {
    let home = tempfile::tempdir().unwrap();
    install_executable(home.path());
    std::fs::write(home.path().join(".purrdr/antigravity-hook"), "a file where the directory should be").unwrap();

    let run = run_command(home.path(), &pre_tool_use("ask_question"));

    assert_silent_success(&run);
}

fn marker_path(home: &Path) -> PathBuf {
    home.join(".purrdr/antigravity-hook/waiting/c0ffee-1234.json")
}

#[cfg(unix)]
#[test]
fn ask_question_leaves_a_marker_until_it_is_answered() {
    let home = tempfile::tempdir().unwrap();
    install_executable(home.path());

    run_command(home.path(), &pre_tool_use("ask_question"));
    let marker: Value = serde_json::from_slice(&std::fs::read(marker_path(home.path())).unwrap()).unwrap();
    assert_eq!(marker["toolName"], "ask_question");
    assert_eq!(marker["conversationId"], "c0ffee-1234");
    assert!(marker["at"].as_u64().is_some());

    run_command(home.path(), &post_tool_use("ask_question"));
    assert!(!marker_path(home.path()).exists());
}

#[cfg(unix)]
#[test]
fn other_tools_never_leave_a_marker_and_never_guess_at_approval() {
    let home = tempfile::tempdir().unwrap();
    install_executable(home.path());

    run_command(home.path(), &pre_tool_use("run_command"));

    assert!(!marker_path(home.path()).exists(), "PreToolUse 無法分辨等核准與長指令(#126)");
    assert!(!home.path().join(".purrdr/antigravity-hook/waiting").exists());
}

#[cfg(unix)]
#[test]
fn a_conversation_id_that_could_escape_the_directory_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    install_executable(home.path());
    let hostile = json!({"hookEventName": "PreToolUse", "conversationId": "../../escape", "toolCall": {"name": "ask_question"}}).to_string();

    let run = run_command(home.path(), &hostile);

    assert_silent_success(&run);
    assert!(!home.path().join(".purrdr/escape.json").exists());
    assert!(!home.path().join(".purrdr/antigravity-hook/waiting").exists());
}
