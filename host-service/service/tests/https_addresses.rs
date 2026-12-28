//! 主機可以同時有多個 HTTPS 位址(raychiutw/purrdr.host#501、ADR-0044):新增、移除、關閉互不影響,
//! 每個位址都能配對,新舊版本的設定互相讀得懂。

use crate::install_support::{FQDN, FakeSystem, TestHost};
use crate::support;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::install::InstallPlatform;
use purrdr_host_service::management;
use purrdr_host_service::tailscale::setup::{Consent, SetRequest, TailscaleSetup};
use serde_json::{Value, json};

const HOME: &str = "https://192.168.1.20:47821";
const PUBLIC: &str = "https://203.0.113.5:47821";
const PROXY: &str = "https://purrdr.example.com";

/// 狀態資料夾,以真的執行檔跑 `purrdr https`。
struct Host {
    home: tempfile::TempDir,
}

impl Host {
    fn new() -> Host {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("state")).unwrap();
        support::pair_first_device(&home.path().join("state"));
        Host { home }
    }

    fn state(&self) -> std::path::PathBuf {
        self.home.path().join("state")
    }

    fn https(&self, arguments: &[&str]) -> Output {
        https(&self.state(), arguments)
    }

    fn done(&self, arguments: &[&str]) -> String {
        done(&self.state(), arguments)
    }

    fn write(&self, name: &str, content: Value) {
        std::fs::write(self.state().join(name), content.to_string()).unwrap();
    }
}

/// 家目錄指到狀態資料夾:萬一誤啟動服務也不碰真的家目錄。
fn https(state: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .arg("https")
        .args(arguments)
        .arg("--state-dir")
        .arg(state)
        .env("HOME", state)
        .env("USERPROFILE", state)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn done(state: &Path, arguments: &[&str]) -> String {
    let output = https(state, arguments);
    assert!(output.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn refused(output: &Output) -> String {
    assert!(!output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_file(state: &Path, name: &str) -> Option<Value> {
    Some(serde_json::from_str(&std::fs::read_to_string(state.join(name)).ok()?).unwrap())
}

/// 舊版主機服務讀到的位址:`config.json` 的單一欄位。
fn address_an_older_version_reads(state: &Path) -> Option<String> {
    json_file(state, "config.json")?["https_address"].as_str().map(str::to_owned)
}

/// `https status` 印出的位址,依順序。
fn listed(state: &Path) -> Vec<String> {
    done(state, &["status"])
        .split_whitespace()
        .filter(|word| word.starts_with("https://"))
        .map(str::to_owned)
        .collect()
}

/// `purrdr pair` 印出的連結。
fn link(state: &Path, address: Option<&str>) -> String {
    let mut arguments = vec!["pair".to_owned(), "--state-dir".to_owned(), state.to_string_lossy().into_owned()];
    arguments.extend(address.into_iter().flat_map(|address| ["--address".to_owned(), address.to_owned()]));
    let output = management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();
    output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned()
}

fn fingerprint(state: &Path) -> Option<String> {
    purrdr_host_service::https::tls_fingerprint(state).unwrap()
}

fn tailscale(host: &TestHost) -> TailscaleSetup<FakeSystem> {
    TailscaleSetup::new(host.platform, host.service_directory(), FakeSystem::ready(&host.home.0))
}

fn set_up(setup: &mut TailscaleSetup<FakeSystem>, https_port: Option<u16>) -> String {
    let request = SetRequest {
        https_port,
        consent: Consent::Agreed,
    };
    setup.set(&request, |_| panic!("不該詢問")).unwrap().https_address
}

#[test]
fn setting_another_address_keeps_the_ones_already_there() {
    let host = Host::new();

    host.done(&["set", HOME]);
    host.done(&["set", PROXY, "--public-ca"]);
    host.done(&["set", PUBLIC]);

    assert_eq!(listed(&host.state()), [HOME, PROXY, PUBLIC]);
    assert_eq!(address_an_older_version_reads(&host.state()).as_deref(), Some(HOME));
}

#[test]
fn status_says_who_provides_each_address() {
    let host = Host::new();
    host.done(&["set", HOME]);
    host.done(&["set", PROXY, "--public-ca"]);

    let status = host.done(&["status"]);

    let line_of = |address: &str| status.lines().find(|line| line.contains(address)).unwrap_or_else(|| panic!("{status}"));
    assert!(line_of(HOME).contains("host service"), "{status}");
    assert!(line_of(PROXY).contains("public CA"), "{status}");
    assert!(status.contains(&fingerprint(&host.state()).unwrap()), "{status}");
}

#[test]
fn setting_the_same_address_again_updates_it_in_place() {
    let host = Host::new();
    host.done(&["set", "https://purrdr.example.com:443"]);
    host.done(&["set", HOME]);

    host.done(&["set", PROXY, "--public-ca"]);

    assert_eq!(listed(&host.state()), [PROXY, HOME], "埠 443 寫不寫是同一個位址");
    assert!(!link(&host.state(), Some(PROXY)).contains("tf="));
    assert!(link(&host.state(), Some(HOME)).contains("tf="));
}

#[test]
fn another_address_keeps_the_listening_port_unless_one_is_given() {
    let host = Host::new();
    host.done(&["set", HOME, "--listen-port", "9443"]);

    host.done(&["set", PUBLIC]);
    assert_eq!(json_file(&host.state(), "https.json").unwrap()["listen_port"], 9443);

    host.done(&["set", PUBLIC, "--listen-port", "9444"]);
    assert_eq!(json_file(&host.state(), "https.json").unwrap()["listen_port"], 9444);
}

#[test]
fn removing_one_address_keeps_the_others_and_the_fingerprint() {
    let host = Host::new();
    host.done(&["set", HOME]);
    host.done(&["set", PUBLIC]);
    host.done(&["set", PROXY, "--public-ca"]);
    let before = fingerprint(&host.state());

    host.done(&["remove", "192.168.1.20:47821"]);

    assert_eq!(listed(&host.state()), [PUBLIC, PROXY]);
    assert_eq!(fingerprint(&host.state()), before);
    assert_eq!(address_an_older_version_reads(&host.state()).as_deref(), Some(PUBLIC));
    assert_eq!(json_file(&host.state(), "https.json").unwrap()["https_address"], PUBLIC);

    host.done(&["remove", PUBLIC]);

    assert_eq!(listed(&host.state()), [PROXY]);
    assert_eq!(fingerprint(&host.state()), None, "沒有自己的位址就不監聽");
    host.done(&["remove", PROXY]);
    assert!(listed(&host.state()).is_empty());
    assert_eq!(address_an_older_version_reads(&host.state()), None);
}

#[test]
fn removing_an_address_that_is_not_there_changes_nothing() {
    let host = Host::new();
    host.done(&["set", HOME]);

    let message = refused(&host.https(&["remove", PUBLIC]));

    assert!(message.contains(PUBLIC) && message.contains("purrdr https status"), "{message}");
    assert_eq!(listed(&host.state()), [HOME]);
    refused(&host.https(&["remove"]));
}

#[test]
fn tailscale_and_https_only_touch_their_own_addresses() {
    let host = TestHost::new(InstallPlatform::Linux);
    let state = host.service_directory();
    std::fs::create_dir_all(&state).unwrap();
    let mut setup = tailscale(&host);
    let from_tailscale = set_up(&mut setup, None);
    done(&state, &["set", HOME]);
    assert_eq!(listed(&state), [from_tailscale.as_str(), HOME]);
    assert!(done(&state, &["status"]).contains("Tailscale"));

    done(&state, &["off"]);
    assert_eq!(listed(&state), [from_tailscale.as_str()]);

    done(&state, &["set", HOME]);
    let moved = set_up(&mut setup, Some(8443));
    assert_eq!(moved, format!("https://{FQDN}:8443"));
    assert_eq!(listed(&state), [moved.as_str(), HOME], "換埠是更新同一項");

    assert!(setup.off().unwrap().address_cleared);
    assert_eq!(listed(&state), [HOME]);
    assert!(fingerprint(&state).is_some());

    set_up(&mut setup, None);
    assert_eq!(listed(&state), [HOME, from_tailscale.as_str()]);
}

#[test]
fn an_address_tailscale_provides_is_changed_with_the_tailscale_command() {
    let host = TestHost::new(InstallPlatform::Linux);
    let state = host.service_directory();
    std::fs::create_dir_all(&state).unwrap();
    let address = set_up(&mut tailscale(&host), None);

    for arguments in [vec!["remove", &address], vec!["set", &address], vec!["set", &address, "--public-ca"]] {
        let message = refused(&https(&state, &arguments));
        assert!(message.contains("purrdr tailscale off"), "{message}");
    }

    assert_eq!(listed(&state), [address.as_str()]);
    assert_eq!(fingerprint(&state), None);
}

/// 舊版 `https set` 之後 `tailscale set` 留下的檔案。
fn settings_of_an_older_version(host: &Host) {
    host.write(
        "config.json",
        json!({"https_address": "https://studio.example.ts.net", "bridge_executable": "/opt/purrdr"}),
    );
    host.write("https.json", json!({"https_address": HOME, "mode": "listener", "listen_port": 9443}));
    host.write(
        "tailscale.json",
        json!({"https_port": 443, "port": 47820, "https_address": "https://studio.example.ts.net"}),
    );
}

#[test]
fn settings_written_by_an_older_version_keep_working() {
    let host = Host::new();
    host.done(&["set", HOME, "--listen-port", "9443"]);
    let before = fingerprint(&host.state());
    settings_of_an_older_version(&host);

    assert_eq!(listed(&host.state()), ["https://studio.example.ts.net", HOME]);
    assert_eq!(fingerprint(&host.state()), before);
    host.done(&["set", PUBLIC]);

    assert_eq!(listed(&host.state()), ["https://studio.example.ts.net", HOME, PUBLIC]);
    assert_eq!(fingerprint(&host.state()), before);
    let config = json_file(&host.state(), "config.json").unwrap();
    assert_eq!(config["https_address"], "https://studio.example.ts.net");
    assert_eq!(config["bridge_executable"], "/opt/purrdr");
    assert_eq!(
        json_file(&host.state(), "https.json").unwrap(),
        json!({"https_address": HOME, "mode": "listener", "listen_port": 9443}),
        "舊版照原格式讀"
    );
}

/// 降版後以舊版改了位址再升版:舊版不會更新清單,以它寫的為準。
#[test]
fn an_address_set_by_an_older_version_after_a_downgrade_wins_over_the_list() {
    let host = Host::new();
    host.done(&["set", HOME]);
    host.done(&["set", PROXY, "--public-ca"]);
    let mut config = json_file(&host.state(), "config.json").unwrap();

    config["https_address"] = json!(PUBLIC);
    host.write("config.json", config.clone());
    host.write("https.json", json!({"https_address": PUBLIC, "mode": "listener", "listen_port": 47821}));
    assert_eq!(listed(&host.state()), [PUBLIC]);

    config.as_object_mut().unwrap().remove("https_address");
    host.write("config.json", config);
    std::fs::remove_file(host.state().join("https.json")).unwrap();
    assert!(listed(&host.state()).is_empty());
}

/// 舊版只關掉不是第一個的那一項時,第一個位址不變,清單要看各自的設定還在不在。
#[test]
fn an_address_turned_off_by_an_older_version_is_gone_even_when_it_was_not_the_first() {
    let host = Host::new();
    settings_of_an_older_version(&host);
    host.done(&["set", HOME]);

    std::fs::remove_file(host.state().join("https.json")).unwrap();

    assert_eq!(listed(&host.state()), ["https://studio.example.ts.net"]);
}

#[test]
fn pair_uses_the_first_address_and_each_address_gets_its_own_fingerprint() {
    let host = Host::new();
    host.done(&["set", PROXY, "--public-ca"]);
    host.done(&["set", HOME]);
    host.done(&["set", PUBLIC]);
    let pinned = format!("&tf={}", fingerprint(&host.state()).unwrap());

    assert!(!link(&host.state(), None).contains("tf="));
    assert!(link(&host.state(), None).contains("purrdr.example.com"));
    for address in [HOME, PUBLIC] {
        assert!(link(&host.state(), Some(address)).ends_with(&pinned), "{address}");
    }
}

/// 給配對畫面與選位址用的介面。
#[test]
fn addresses_come_in_order_with_their_provider_and_fingerprint() {
    use purrdr_host_service::https::{AddressProvider, PublishedAddress, addresses};

    let host = Host::new();
    assert_eq!(addresses(&host.state()).unwrap(), []);
    host.write("config.json", json!({"https_address": "https://by-hand.example.com"}));
    host.done(&["set", PROXY, "--public-ca"]);
    host.done(&["set", HOME]);

    let published = |address: &str, provider, tls_fingerprint| PublishedAddress {
        address: address.to_owned(),
        provider,
        tls_fingerprint,
    };
    assert_eq!(
        addresses(&host.state()).unwrap(),
        [
            published("https://by-hand.example.com", AddressProvider::Other, None),
            published(PROXY, AddressProvider::PublicCa, None),
            published(HOME, AddressProvider::Listener, fingerprint(&host.state())),
        ]
    );
    host.done(&["off"]);
    assert_eq!(listed(&host.state()), ["https://by-hand.example.com"]);
}
