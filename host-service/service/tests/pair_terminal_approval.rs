//! 第一台裝置經中繼配對,由主機終端機核准(raychiutw/purrdr.host#332、ADR-0032):
//! `purrdr pair --wait` 與 `relay set` 之後的配對畫面,提示輸入手機顯示的 6 位數驗證碼;錯 5 次、結束都作廢。
//! 手機端以 `redeem_pairing_code_for_relay`(服務兌換配對碼的同一個函式)代替,終端機的輸入由通道一行一行餵進去。

use crate::support::HANG_LIMIT;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use purrdr_host_service::device_store::{AppKeyScope, Approval, DeviceStore, NewPairingCode, PairingFailure};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use sha2::{Digest, Sha256};

const POLL: Duration = Duration::from_millis(20);
const RELAY_KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

/// 一行一行從測試餵進來的輸入;送出端放掉就是 EOF。
struct Feed {
    lines: Receiver<String>,
    current: Vec<u8>,
    position: usize,
}

impl Read for Feed {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.current.len() {
            match self.lines.recv() {
                Ok(line) => {
                    self.current = line.into_bytes();
                    self.position = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.current.len() - self.position);
        buffer[..count].copy_from_slice(&self.current[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

#[derive(Clone, Default)]
struct SharedOutput(Arc<Mutex<Vec<u8>>>);

impl Write for SharedOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Screen {
    typed: Option<Sender<String>>,
    output: SharedOutput,
    finished: JoinHandle<Result<(), String>>,
}

impl Screen {
    pub(crate) fn start(command: &str, state_directory: &Path) -> Screen {
        Screen::start_with(command, state_directory, false)
    }

    /// 輸入與輸出都是終端機。
    pub(crate) fn start_in_terminal(command: &str, state_directory: &Path) -> Screen {
        Screen::start_with(command, state_directory, true)
    }

    fn start_with(command: &str, state_directory: &Path, in_terminal: bool) -> Screen {
        let (typed, lines) = channel();
        let output = SharedOutput::default();
        let mut arguments: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
        arguments.extend(["--state-dir".to_owned(), state_directory.to_string_lossy().into_owned()]);
        let mut sink = output.clone();
        let finished = std::thread::spawn(move || {
            let input = BufReader::new(Feed {
                lines,
                current: Vec::new(),
                position: 0,
            });
            management::run_screen(
                &arguments,
                Platform::current(),
                &SocketEnvironment::default(),
                in_terminal,
                Box::new(input),
                &mut sink,
                POLL,
            )
        });
        Screen {
            typed: Some(typed),
            output,
            finished,
        }
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.0.lock().unwrap()).into_owned()
    }

    pub(crate) fn wait_for(&self, expected: &str) -> String {
        let deadline = Instant::now() + HANG_LIMIT;
        loop {
            let text = self.text();
            if text.contains(expected) {
                return text;
            }
            assert!(Instant::now() < deadline, "等不到 {expected:?}:\n{text}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 輸出裡 `Pairing code:` 那行的配對碼。
    pub(crate) fn pairing_code(&self) -> String {
        let text = self.wait_for("Pairing code:");
        let line = text.lines().find(|line| line.contains("Pairing code:")).unwrap();
        line.split_whitespace().nth(2).unwrap().to_owned()
    }

    pub(crate) fn type_line(&self, line: &str) {
        self.typed.as_ref().unwrap().send(format!("{line}\n")).unwrap();
    }

    /// 輸入結束(EOF)。
    pub(crate) fn end_input(&mut self) {
        self.typed.take();
    }

    /// 按 Enter 關閉畫面,回結果與完整輸出;已經自己結束的畫面不算錯。
    pub(crate) fn close(mut self) -> (Result<(), String>, String) {
        let _ = self.typed.as_ref().unwrap().send("\n".to_owned());
        self.end_input();
        self.finish()
    }

    /// 等畫面結束,回結果與完整輸出。
    pub(crate) fn finish(self) -> (Result<(), String>, String) {
        let result = self.finished.join().unwrap();
        let text = String::from_utf8_lossy(&self.output.0.lock().unwrap()).into_owned();
        (result, text)
    }
}

fn redeem_over_relay(store: &DeviceStore, code: &str) -> Result<purrdr_host_service::device_store::IssuedDevice, PairingFailure> {
    store.redeem_pairing_code_for_relay(code, "新的 iPhone", SystemTime::now())
}

fn wrong_code_for(verification_code: &str) -> &'static str {
    if verification_code == "111111" { "222222" } else { "111111" }
}

#[test]
fn the_first_device_is_approved_by_typing_the_verification_code_in_the_terminal() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", state.path());

    let issued = redeem_over_relay(&store, &screen.pairing_code()).expect("正在執行的 `purrdr pair` 發的碼,沒有已核准裝置也能經中繼配對");
    assert_eq!(issued.device.approval, Approval::Pending, "中繼永遠不自動核准");
    let verification_code = issued.device.verification_code.clone().unwrap();
    screen.wait_for("verification code");
    screen.type_line(&verification_code);
    screen.wait_for("Approved");

    let device = store.devices().unwrap().remove(0);
    assert_eq!(device.approval, Approval::Approved);
    assert!(
        store
            .app_keys(SystemTime::now())
            .unwrap()
            .iter()
            .all(|entry| entry.scope != AppKeyScope::Device),
        "app 金鑰在經配對連線送出核准事件時才核發(帶雜湊以外的明文只有那一次)"
    );
    let (result, output) = screen.close();
    assert!(result.is_ok(), "{result:?}");
    assert!(!output.contains(&verification_code), "輸出不含驗證碼:\n{output}");
}

#[test]
fn five_wrong_codes_cancel_the_pairing() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", state.path());
    let issued = redeem_over_relay(&store, &screen.pairing_code()).unwrap();
    let wrong = wrong_code_for(issued.device.verification_code.as_deref().unwrap());

    for _ in 0..5 {
        screen.type_line(wrong);
    }
    screen.wait_for("cancelled");

    let device = store.devices().unwrap().remove(0);
    assert_eq!(device.approval, Approval::Denied);
    assert!(store.app_keys(SystemTime::now()).unwrap().is_empty(), "沒核准就沒有 app 金鑰");
    let (_, output) = screen.close();
    assert!(output.contains("(4 of 5)"), "{output}");
}

#[test]
fn closing_pair_cancels_its_pending_device_and_voids_its_codes() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    // 先有一台可核准的裝置:之後兌換才會是「作廢」而不是「沒有已核准裝置」。
    store.issue_device("已核准", false, SystemTime::now()).unwrap();
    let screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", state.path());
    let pending_code = screen.pairing_code();
    let pending = redeem_over_relay(&store, &pending_code).unwrap();
    screen.wait_for("verification code");
    let unused = store.create_pairing_code(false, SystemTime::now()).unwrap();

    let (result, _) = screen.close();

    assert!(result.is_ok(), "{result:?}");
    let device = store
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.device_id == pending.device.device_id)
        .unwrap();
    assert_eq!(device.approval, Approval::Denied, "pair 結束時待核准一併作廢");
    // 這次 `pair` 發出的碼已作廢(其他人在別處發的碼不受影響)。
    assert!(redeem_over_relay(&store, &unused.code).is_ok());
}

#[test]
fn a_code_that_pair_issued_stops_working_once_pair_has_closed() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    store.issue_device("已核准", false, SystemTime::now()).unwrap();
    let screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", state.path());
    let code = screen.pairing_code();

    let (result, _) = screen.close();

    assert!(result.is_ok(), "{result:?}");
    assert!(matches!(redeem_over_relay(&store, &code), Err(PairingFailure::Invalid)));
}

#[test]
fn without_a_running_pair_the_first_device_is_refused_over_the_relay() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let code = store.create_pairing_code(false, SystemTime::now()).unwrap();

    assert!(matches!(redeem_over_relay(&store, &code.code), Err(PairingFailure::NoApprovedDevice)));
}

#[test]
fn a_pair_that_stopped_beating_no_longer_accepts_its_code() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let start = SystemTime::now();
    let issue = |session: &str, now| {
        let code = store
            .create_pairing_code_with(
                &NewPairingCode {
                    read_only: false,
                    terminal_session: Some(session.to_owned()),
                    pairing_app_key_sha256: None,
                    ..NewPairingCode::default()
                },
                now,
            )
            .unwrap();
        store.touch_terminal_session(session, now).unwrap();
        code.code
    };
    let alive = issue("alive", start);
    let dead = issue("dead", start);
    // `alive` 持續更新心跳;`dead` 的行程已經不在。
    store.touch_terminal_session("alive", start + Duration::from_secs(60)).unwrap();

    let later = start + Duration::from_secs(60);
    assert!(store.redeem_pairing_code_for_relay(&alive, "手機", later).is_ok());
    assert!(matches!(
        store.redeem_pairing_code_for_relay(&dead, "手機", later),
        Err(PairingFailure::NoApprovedDevice)
    ));
}

#[test]
fn a_terminal_approval_that_nobody_answers_expires_after_ten_minutes() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let start = SystemTime::now();
    let code = store
        .create_pairing_code_with(
            &NewPairingCode {
                read_only: false,
                terminal_session: Some("screen".to_owned()),
                pairing_app_key_sha256: None,
                ..NewPairingCode::default()
            },
            start,
        )
        .unwrap();
    store.touch_terminal_session("screen", start).unwrap();
    let issued = store.redeem_pairing_code_for_relay(&code.code, "手機", start).unwrap();

    let before_deadline = start + Duration::from_secs(9 * 60);
    assert_eq!(store.terminal_pending("screen", before_deadline).unwrap().len(), 1);
    let after_deadline = start + Duration::from_secs(10 * 60 + 1);
    assert!(store.terminal_pending("screen", after_deadline).unwrap().is_empty(), "逾時後終端機不再提示");
    let expired = store.expire_pending(after_deadline).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].device_id, issued.device.device_id);
    assert!(matches!(
        store.authenticate(&issued.device_token),
        Err(purrdr_host_service::device_store::TokenRejection::Revoked(_))
    ));
}

#[test]
fn a_pairing_app_key_leaves_the_room_list_five_minutes_after_its_code() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let start = SystemTime::now();
    store
        .create_pairing_code_with(
            &NewPairingCode {
                read_only: false,
                terminal_session: None,
                pairing_app_key_sha256: Some("ab".repeat(32)),
                ..NewPairingCode::default()
            },
            start,
        )
        .unwrap();

    let hashes_at = |offset: Duration| -> Vec<String> { store.app_keys(start + offset).unwrap().into_iter().map(|entry| entry.hash).collect() };
    assert!(hashes_at(Duration::from_secs(4 * 60 + 59)).contains(&"ab".repeat(32)));
    assert!(!hashes_at(Duration::from_secs(5 * 60 + 1)).contains(&"ab".repeat(32)));
}

#[test]
fn relay_set_continues_into_the_pair_screen_with_the_relay_fields_in_the_link() {
    let state = tempfile::tempdir().unwrap();
    std::fs::write(
        state.path().join("host-identity.json"),
        format!(r#"{{"noise_secret":"{}","signing_seed":"{}"}}"#, "42".repeat(32), "17".repeat(32)),
    )
    .unwrap();
    let screen = Screen::start("relay set", state.path());
    screen.type_line(&setup_code(RELAY_KEY, "https://relay.example"));

    let output = screen.wait_for("Pairing code:");

    assert!(output.contains("Relay set up"), "{output}");
    let link = output
        .lines()
        .find_map(|line| line.strip_prefix("  Link:         "))
        .expect("有印出連結")
        .to_owned();
    assert!(link.contains("&ru=relay.example&"), "{link}");
    let pairing_app_key = crate::support::relay_app::pairing_app_key_of_link(&link);
    assert_eq!(pairing_app_key.len(), 64);
    assert!(!output.contains(RELAY_KEY), "輸出不含主機中繼金鑰");
    // 配對用 app 金鑰的雜湊進房間清單,5 分鐘作廢。
    let store = DeviceStore::new(state.path());
    let expected_hash = hex(&Sha256::digest(unhex(&pairing_app_key)));
    let listed = store.app_keys(SystemTime::now()).unwrap();
    assert!(listed.iter().any(|entry| entry.scope == AppKeyScope::Pairing && entry.hash == expected_hash));
    let expired = store.app_keys(SystemTime::now() + Duration::from_secs(5 * 60 + 5)).unwrap();
    assert!(
        expired.iter().all(|entry| entry.hash != expected_hash),
        "配對用 app 金鑰跟配對碼一起 5 分鐘作廢"
    );
    let (result, _) = screen.close();
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn the_screen_ends_when_input_ends() {
    let state = tempfile::tempdir().unwrap();
    let mut screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", state.path());
    screen.wait_for("Pairing code:");

    screen.typed.take();

    assert!(screen.finished.join().unwrap().is_ok());
}

pub(crate) fn setup_code(key_hex: &str, url: &str) -> String {
    let mut signed = unhex(key_hex);
    signed.extend_from_slice(url.as_bytes());
    let checksum = Sha256::digest(&signed);
    signed.extend_from_slice(&checksum[..4]);
    format!("purrdr-relay-v1:{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signed))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}
