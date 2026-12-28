//! `purrdr https set` 沒寫位址時在終端機選一個(raychiutw/purrdr.host#502):列出什麼、選了之後設定什麼。
//! 網路介面與電腦名稱都是假的,不看執行測試的電腦。

use std::net::IpAddr;
use std::path::Path;

use crate::install_support::ScriptedPrompter;

use purrdr_host_service::https::address_choice::{LocalNetwork, NetworkInterface};
use purrdr_host_service::https::command::execute;
use purrdr_host_service::https::{PublishedAddress, addresses};

fn interface(name: &str, ip: &str) -> NetworkInterface {
    NetworkInterface {
        name: name.to_owned(),
        ip: ip.parse::<IpAddr>().unwrap(),
        is_point_to_point: false,
    }
}

fn network(computer_name: Option<&str>, interfaces: &[(&str, &str)]) -> LocalNetwork {
    LocalNetwork {
        computer_name: computer_name.map(str::to_owned),
        interfaces: interfaces.iter().map(|(name, ip)| interface(name, ip)).collect(),
    }
}

fn home_network() -> LocalNetwork {
    network(Some("Study-Mac.local"), &[("en0", "192.168.1.20"), ("en7", "10.0.0.5")])
}

fn set(state: &Path, options: &[&str], network: LocalNetwork, answers: &[&str]) -> (Result<String, String>, ScriptedPrompter) {
    let mut arguments: Vec<String> = ["set", "--state-dir", &state.to_string_lossy()].map(str::to_owned).to_vec();
    arguments.extend(options.iter().map(|option| (*option).to_owned()));
    let mut prompter = ScriptedPrompter::new(answers);
    let result = execute(&arguments, Some(&mut prompter), || network);
    (result, prompter)
}

fn saved(state: &Path) -> Vec<String> {
    let published: Vec<PublishedAddress> = addresses(state).unwrap();
    published.into_iter().map(|address| address.address).collect()
}

fn is_untouched(state: &Path) -> bool {
    std::fs::read_dir(state).unwrap().next().is_none()
}

#[test]
fn enter_takes_the_computer_name_with_the_listening_port() {
    let state = tempfile::tempdir().unwrap();

    let (result, prompter) = set(state.path(), &[], home_network(), &[""]);

    assert!(result.unwrap().contains("https://study-mac.local:47821"));
    assert_eq!(saved(state.path()), ["https://study-mac.local:47821"]);
    for line in [
        "1) study-mac.local:47821  (this computer's name; keeps working when its IP changes)",
        "2) 192.168.1.20:47821  (en0)",
        "3) 10.0.0.5:47821  (en7)",
        "4) Enter another address",
        "5) Cancel",
    ] {
        assert!(prompter.transcript.contains(line), "缺少 {line:?}:\n{}", prompter.transcript);
    }
    assert_eq!(prompter.prompts, ["Choose [1]: "]);
}

#[test]
fn an_ip_can_be_chosen_and_the_other_addresses_stay() {
    let state = tempfile::tempdir().unwrap();
    set(state.path(), &["host.example.com:9000", "--listen-port", "9000"], home_network(), &[])
        .0
        .unwrap();

    set(state.path(), &[], home_network(), &["2"]).0.unwrap();

    assert_eq!(
        saved(state.path()),
        ["https://host.example.com:9000", "https://192.168.1.20:9000"],
        "沿用目前監聽的埠"
    );
}

#[test]
fn the_listed_addresses_use_the_requested_listening_port() {
    let state = tempfile::tempdir().unwrap();

    set(state.path(), &["--listen-port", "8443"], home_network(), &[""]).0.unwrap();

    assert_eq!(saved(state.path()), ["https://study-mac.local:8443"]);
}

#[test]
fn only_addresses_that_other_devices_on_the_network_can_reach_are_listed() {
    let state = tempfile::tempdir().unwrap();
    let mut network = network(
        None,
        &[
            ("lo0", "127.0.0.1"),
            ("en1", "169.254.7.7"),
            ("tailscale0", "100.100.1.2"),
            ("en2", "203.0.113.9"),
            ("en3", "fe80::1"),
            ("en0", "fd00:1:2::3"),
            ("en0", "172.20.0.9"),
            ("en0", "172.20.0.9"),
            ("docker0", "172.17.0.1"),
            ("br-0a1b2c3d4e5f", "172.18.0.1"),
            ("virbr0", "192.168.122.1"),
            ("bridge100", "192.168.64.1"),
            ("vEthernet (WSL (Hyper-V firewall))", "172.30.0.1"),
            ("VMware Network Adapter VMnet8", "192.168.200.1"),
        ],
    );
    network.interfaces.push(NetworkInterface {
        is_point_to_point: true,
        ..interface("utun4", "10.8.0.2")
    });

    let (_, prompter) = set(state.path(), &[], network, &["3"]);

    let listed: Vec<&str> = prompter
        .transcript
        .lines()
        .filter(|line| line.trim_start().starts_with(|first: char| first.is_ascii_digit()))
        .map(str::trim)
        .collect();
    assert_eq!(listed, ["1) 172.20.0.9:47821  (en0)", "2) Enter another address", "3) Cancel"]);
}

#[test]
fn a_network_with_only_ipv6_lists_its_private_address_but_not_tailscale() {
    let state = tempfile::tempdir().unwrap();
    let network = network(None, &[("Tailscale", "fd7a:115c:a1e0::5"), ("eth0", "2001:db8::4"), ("eth0", "fd00:1:2::3")]);

    set(state.path(), &[], network, &["1"]).0.unwrap();

    assert_eq!(saved(state.path()), ["https://[fd00:1:2::3]:47821"]);
}

#[test]
fn another_address_can_be_typed_and_a_bad_one_is_asked_again() {
    let state = tempfile::tempdir().unwrap();

    let (result, prompter) = set(state.path(), &[], home_network(), &["4", "http://nope", "home.example.com:8443"]);

    result.unwrap();
    assert!(prompter.transcript.contains("only https:// is supported"), "{}", prompter.transcript);
    assert_eq!(saved(state.path()), ["https://home.example.com:8443"]);
}

#[test]
fn with_nothing_to_list_the_address_is_typed() {
    let state = tempfile::tempdir().unwrap();

    let (result, prompter) = set(state.path(), &[], network(None, &[]), &["203.0.113.5:47821"]);

    result.unwrap();
    assert!(!prompter.transcript.contains("1)"), "{}", prompter.transcript);
    assert_eq!(saved(state.path()), ["https://203.0.113.5:47821"]);
}

#[test]
fn choosing_nothing_changes_nothing() {
    for answers in [&["5"][..], &[], &["4", ""], &["4"], &["9"]] {
        let state = tempfile::tempdir().unwrap();

        let (result, _) = set(state.path(), &[], home_network(), answers);

        assert_eq!(result.unwrap_err(), "No address was chosen; nothing was changed.", "{answers:?}");
        assert!(is_untouched(state.path()), "{answers:?}");
    }
}

#[test]
fn a_written_address_or_a_public_ca_asks_nothing() {
    let state = tempfile::tempdir().unwrap();

    let (written, prompter) = set(state.path(), &["203.0.113.5"], home_network(), &[]);
    written.unwrap();
    assert!(prompter.transcript.is_empty());

    let (public_ca, prompter) = set(state.path(), &["--public-ca"], home_network(), &[]);
    assert!(public_ca.unwrap_err().contains("the address is missing"));
    assert!(prompter.transcript.is_empty());
}
