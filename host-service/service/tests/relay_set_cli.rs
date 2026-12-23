//! 以真實的執行檔跑 `purrdr relay ...`(raychiutw/purrdr.host#224):指令要真的進到管理指令(不是被當成啟動服務),
//! 設定碼從 stdin 收、不經命令列參數(行程清單與 shell 歷史看得到參數)。

use crate::support::HANG_LIMIT;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BINARY: &str = env!("CARGO_BIN_EXE_purrdr-host-service");
const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

/// 依 ADR-0032 組出設定碼(金鑰 `ab12…`、網址 `https://relay.example`)。
fn valid_setup_code() -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let mut signed = [0xab, 0x12].repeat(16);
    signed.extend_from_slice(b"https://relay.example");
    let checksum = Sha256::digest(&signed);
    signed.extend_from_slice(&checksum[..4]);
    format!("purrdr-relay-v1:{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signed))
}

/// 跑完(或逾時就結束掉)後的輸出;逾時回 None(代表指令沒有結束,例如被當成啟動服務)。
/// 家目錄與狀態資料夾都指到暫存資料夾:萬一誤啟動服務也不碰真的家目錄。
pub(crate) fn run(arguments: &[&str], stdin: &str, home: &Path) -> Option<Output> {
    let mut child = Command::new(BINARY)
        .args(arguments)
        .args(["--state-dir", &home.join("state").to_string_lossy()])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let deadline = Instant::now() + HANG_LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(child.wait_with_output().unwrap())
}

pub(crate) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn relay_commands_reach_the_management_commands_instead_of_starting_the_service() {
    let home = tempfile::tempdir().unwrap();
    let output = run(&["relay", "status"], "", home.path()).expect("`relay status` 要立刻結束,不能卡在啟動服務");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("No relay pairing"), "{}", text(&output.stdout));
}

#[test]
fn the_setup_code_given_on_stdin_is_stored_and_never_printed() {
    let home = tempfile::tempdir().unwrap();
    let output = run(&["relay", "set"], &format!("{}\n", valid_setup_code()), home.path()).expect("`relay set` 要立刻結束");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!text(&output.stdout).contains(KEY) && !text(&output.stderr).contains(KEY));
    let stored = std::fs::read_to_string(home.path().join("state/relay-pairing.json")).expect("配對檔要寫入 --state-dir");
    assert!(stored.contains(KEY) && stored.contains("https://relay.example"));
}

#[test]
fn the_old_key_stdin_option_fails_and_stores_nothing() {
    let home = tempfile::tempdir().unwrap();
    let output = run(
        &["relay", "set", "--key-stdin", "--ticket-endpoint", "https://backend.example/t"],
        &format!("{KEY}\n"),
        home.path(),
    )
    .expect("被拒絕要立刻結束");
    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("setup code"), "{stderr}");
    assert!(!stderr.contains(KEY) && !text(&output.stdout).contains(KEY));
    assert!(!home.path().join("state/relay-pairing.json").exists());
}

#[test]
fn a_setup_code_given_as_an_argument_is_refused_and_not_stored() {
    let home = tempfile::tempdir().unwrap();
    let code = valid_setup_code();
    let output = run(&["relay", "set", &code], "", home.path()).expect("被拒絕要立刻結束");
    assert!(!output.status.success());
    assert!(!text(&output.stderr).contains(&code) && !text(&output.stdout).contains(&code));
    assert!(!home.path().join("state/relay-pairing.json").exists());
}
