//! 配對畫面先選手機或電腦(raychiutw/purrdr.host#503、ADR-0044):電腦只給一行可以拷貝的連結,手機的 QR code 只放一種連線方式。

use std::path::Path;
use std::time::SystemTime;

use purrdr_host_service::device_store::DeviceStore;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey};
use purrdr_host_service::{https, management};
use purrdr_relay_wire::device_link::{DeviceInvitation, parse_device_link};

use crate::pair_terminal_approval::Screen;
use crate::support::pair_first_device;

const OWN: &str = "https://studio-mac.local:47821";
const PROXY: &str = "https://purrdr.example.com";
const WAITING: &str = "Press Enter to close";
const FIRST_QUESTION: &str = "What do you want to add?";
const ROUTE_QUESTION: &str = "How will it connect?";

/// 還沒有裝置的主機。
fn host(addresses: &[&str], with_relay: bool) -> tempfile::TempDir {
    let state = tempfile::tempdir().unwrap();
    for address in addresses {
        match *address {
            PROXY => drop(https::set_public_ca(state.path(), address).unwrap()),
            _ => drop(https::set(state.path(), address, 0).unwrap()),
        }
    }
    if with_relay {
        let pairing = Pairing {
            key: RelayKey::parse(&"ab12".repeat(16)).unwrap(),
            relay_url: "https://purrdr-relay.example.workers.dev".to_owned(),
        };
        PairingStore::new(state.path()).save(&pairing).unwrap();
        write_identity(state.path());
    }
    state
}

fn write_identity(state: &Path) {
    let identity = format!(r#"{{"noise_secret":"{}","signing_seed":"{}"}}"#, "42".repeat(32), "17".repeat(32));
    std::fs::write(state.join("host-identity.json"), identity).unwrap();
}

fn run(command: &str, state: &Path) -> Result<String, String> {
    let mut arguments: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    arguments.extend(["--state-dir".to_owned(), state.to_string_lossy().into_owned()]);
    management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now())
}

/// QR code 最後一列的寬度,沒有 QR code 是 0;第一列前面可能接著選單的提示(測試的輸入沒有回顯)。
fn qr_columns(text: &str) -> usize {
    text.lines().rfind(|line| line.contains(['█', '▀', '▄'])).map_or(0, |line| line.chars().count())
}

/// 自成一行、前面沒有任何東西的連結。
fn bare_link(text: &str) -> DeviceInvitation {
    let line = text
        .lines()
        .find(|line| line.starts_with("purrdr://"))
        .unwrap_or_else(|| panic!("連結沒有自成一行:\n{text}"));
    parse_device_link(line).expect("整行就是連結")
}

fn phone_link(text: &str) -> DeviceInvitation {
    let line = text.lines().find_map(|line| line.trim().strip_prefix("Link:")).expect("有印出連結");
    parse_device_link(line).unwrap()
}

fn addresses(invitation: &DeviceInvitation) -> Vec<&str> {
    invitation.addresses.iter().map(|entry| entry.address.as_str()).collect()
}

#[test]
fn a_computer_gets_one_line_to_copy_with_every_way_to_connect_and_is_approved_on_the_same_screen() {
    let state = host(&[OWN, PROXY], true);
    pair_first_device(state.path());
    let screen = Screen::start_in_terminal("pair", state.path());
    let question = screen.wait_for("Choose [");
    assert!(question.contains(FIRST_QUESTION) && !question.contains("Pairing code:"), "{question}");

    screen.type_line("2");
    let text = screen.wait_for(WAITING);

    assert_eq!(qr_columns(&text), 0, "{text}");
    assert!(!text.contains(ROUTE_QUESTION), "{text}");
    let invitation = bare_link(&text);
    assert_eq!(addresses(&invitation), [OWN, PROXY]);
    assert!(invitation.addresses[0].tls_fingerprint.is_some() && invitation.addresses[1].tls_fingerprint.is_none());
    assert!(invitation.relay.is_some());
    assert!(text.contains("Waiting for the new device"), "{text}");

    let store = DeviceStore::new(state.path());
    let issued = store
        .redeem_pairing_code_for_relay(&invitation.pairing_code, "工作用電腦", SystemTime::now())
        .unwrap();
    let asked = screen.wait_for("wants to pair");
    assert!(asked.contains("shown on the new device"), "{asked}");
    screen.type_line(&issued.device.verification_code.unwrap());
    screen.wait_for("Approved \"工作用電腦\"");
    let (result, text) = screen.close();
    result.unwrap();
    assert!(!text.replace("A phone or tablet", "").contains("phone"), "{text}");
}

#[test]
fn the_computer_option_skips_the_question() {
    let state = host(&[PROXY], false);

    let screen = Screen::start_in_terminal("pair --computer", state.path());
    let text = screen.wait_for(WAITING);

    assert!(!text.contains(FIRST_QUESTION), "{text}");
    assert_eq!(addresses(&bare_link(&text)), [PROXY]);
    screen.close().0.unwrap();
}

#[test]
fn a_computer_tries_the_given_address_first() {
    let state = host(&[OWN, PROXY], false);

    let screen = Screen::start_in_terminal(&format!("pair --computer --address {PROXY}"), state.path());
    let invitation = bare_link(&screen.wait_for(WAITING));

    assert_eq!(addresses(&invitation), [PROXY, OWN]);
    assert!(invitation.addresses[0].tls_fingerprint.is_none() && invitation.addresses[1].tls_fingerprint.is_some());
    screen.close().0.unwrap();
}

#[test]
fn a_computer_shows_the_fingerprint_to_compare_only_for_the_tls_of_the_host_itself() {
    let state = host(&[OWN, PROXY], false);
    pair_first_device(state.path());
    let fingerprint = https::tls_fingerprint(state.path()).unwrap().unwrap();
    let line = format!("  TLS fingerprint: {fingerprint}");

    let own = run("pair --computer", state.path()).unwrap();
    let proxy = run(&format!("pair --computer --address {PROXY}"), state.path()).unwrap();
    let phone = run("pair --phone", state.path()).unwrap();

    assert!(own.lines().any(|printed| printed == line), "{own}");
    assert!(!proxy.contains("TLS fingerprint"), "{proxy}");
    assert!(!phone.contains("TLS fingerprint"), "{phone}");
}

#[test]
fn a_phone_chooses_one_way_to_connect_and_the_qr_code_carries_only_that() {
    let state = host(&[PROXY, OWN], true);

    let screen = Screen::start_in_terminal("pair", state.path());
    screen.wait_for(FIRST_QUESTION);
    screen.type_line("1");
    let question = screen.wait_for(ROUTE_QUESTION);
    assert!(!question.contains("Pairing code:"), "{question}");
    screen.type_line("2");
    let text = screen.wait_for(WAITING);
    let invitation = phone_link(&text);
    assert_eq!(addresses(&invitation), [OWN]);
    assert!(invitation.addresses[0].tls_fingerprint.is_some() && invitation.relay.is_none());
    assert!((1..=49).contains(&qr_columns(&text)), "QR 有 {} 欄", qr_columns(&text));
    screen.close().0.unwrap();

    let screen = Screen::start_in_terminal("pair --phone", state.path());
    let question = screen.wait_for("Choose [");
    assert!(!question.contains(FIRST_QUESTION), "{question}");
    screen.type_line("3");
    let text = screen.wait_for(WAITING);
    let line = text.lines().find(|line| line.contains("Link:")).unwrap();
    assert!(line.contains("://pair?address=&code="), "App 讀得懂的中繼連結,位址是空的:{line}");
    assert!(phone_link(&text).relay.is_some());
    screen.close().0.unwrap();
}

#[test]
fn a_phone_sees_the_qr_code_right_away_when_there_is_one_way_to_connect() {
    let state = host(&[OWN], false);
    pair_first_device(state.path());

    let screen = Screen::start_in_terminal("pair --phone", state.path());
    let text = screen.wait_for("Approve the new device on a paired device.");

    assert!(!text.contains("Choose ["), "{text}");
    assert!(qr_columns(&text) > 0, "{text}");
    screen.close().0.unwrap();
}

#[test]
fn a_phone_uses_the_given_address_without_asking() {
    let state = host(&[OWN, PROXY], true);

    let screen = Screen::start_in_terminal(&format!("pair --phone --address {PROXY}"), state.path());
    let text = screen.wait_for(WAITING);

    assert!(!text.contains("Choose ["), "{text}");
    let invitation = phone_link(&text);
    assert_eq!(addresses(&invitation), [PROXY]);
    assert!(invitation.relay.is_none());
    screen.close().0.unwrap();
}

#[test]
fn relay_set_shows_the_relay_qr_code_without_asking() {
    let state = host(&[OWN], false);
    write_identity(state.path());
    let screen = Screen::start_in_terminal("relay set", state.path());
    screen.type_line(&crate::pair_terminal_approval::setup_code(&"ab12".repeat(16), "https://relay.example"));

    let text = screen.wait_for(WAITING);

    assert!(!text.contains("Choose ["), "{text}");
    let invitation = phone_link(&text);
    assert!(invitation.addresses.is_empty() && invitation.relay.is_some());
    assert!(qr_columns(&text) > 0, "{text}");
    screen.close().0.unwrap();
}

#[test]
fn leaving_the_question_issues_nothing() {
    let state = host(&[OWN], false);
    let mut screen = Screen::start_in_terminal("pair", state.path());
    screen.wait_for("Choose [");

    screen.end_input();

    let (result, text) = screen.finish();
    result.unwrap();
    assert!(!text.contains("Pairing code:"), "{text}");
    assert!(!state.path().join("devices.json").exists());
}

#[test]
fn outside_a_terminal_nothing_is_asked_and_nothing_waits() {
    let state = host(&[OWN, PROXY], true);
    pair_first_device(state.path());

    let plain = run("pair", state.path()).unwrap();
    let computer = run("pair --computer", state.path()).unwrap();
    let phone = run("pair --phone", state.path()).unwrap();

    assert!(phone_link(&plain).relay.is_some(), "照原本的輸出:第一個位址加中繼");
    assert_eq!(addresses(&phone_link(&plain)), [OWN]);
    assert_eq!(addresses(&bare_link(&computer)), [OWN, PROXY]);
    assert_eq!(qr_columns(&computer), 0);
    assert_eq!(addresses(&phone_link(&phone)), [OWN]);
    assert!(phone_link(&phone).relay.is_none());
    for text in [plain, computer, phone] {
        assert!(!text.contains("Choose [") && !text.contains(WAITING), "{text}");
    }
}

#[test]
fn phone_and_computer_exclude_each_other_and_belong_to_pair_only() {
    let state = host(&[OWN], false);

    let both = run("pair --phone --computer", state.path()).unwrap_err();

    assert!(both.contains("--phone and --computer cannot be used together"), "{both}");
    for command in ["devices --phone", "file-roots list --computer"] {
        assert!(run(command, state.path()).unwrap_err().starts_with("usage:"), "{command}");
    }
}

/// `CI` 只影響安裝;在真的終端機裡配對照樣先問。
#[cfg(unix)]
#[test]
fn a_terminal_is_still_a_terminal_when_ci_is_set() {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::Read;

    let state = host(&[OWN], false);
    let terminal = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_purrdr-host-service"));
    command.args(["pair", "--state-dir", &state.path().to_string_lossy()]);
    command.env_clear();
    command.env("HOME", state.path());
    command.env("CI", "true");
    let mut child = terminal.slave.spawn_command(command).unwrap();
    drop(terminal.slave);
    let mut reader = terminal.master.try_clone_reader().unwrap();
    let (sender, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(length @ 1..) = reader.read(&mut buffer) {
            if sender.send(buffer[..length].to_vec()).is_err() {
                return;
            }
        }
    });

    let mut seen = String::new();
    while !seen.contains("Choose [") {
        match output.recv_timeout(crate::support::HANG_LIMIT) {
            Ok(bytes) => seen.push_str(&String::from_utf8_lossy(&bytes)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    child.wait().unwrap();
    assert!(seen.contains(FIRST_QUESTION), "{seen}");
}
