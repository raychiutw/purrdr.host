//! 小工具執行檔(raychiutw/purrdr.host#457):連結只從標準輸入讀,輸出不含連結內容。都在連線之前就結束,不碰網路。

use std::io::Write;
use std::process::{Command, Output, Stdio};

const LINK: &str =
    "purrdr://pair?address=&code=K7QM-2XPA&rk=Yw3NKWbEM2aRElRIu7JbT_QSpJxzLbLIq8G4WBvXEN0&hf=MAycBROKEN&ak=oKGio6SlpqeoqaqrrK2urw&ru=relay.example";

fn run(arguments: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_purrdr-relay-cli"))
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn all_output(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn assert_no_link(text: &str) {
    for part in ["purrdr://", "K7QM", "Yw3NKW", "MAyc", "oKGio6", "relay.example"] {
        assert!(!text.contains(part), "{part} 出現在:{text}");
    }
}

#[test]
fn a_link_given_as_an_argument_is_refused_and_not_repeated() {
    let output = run(&[LINK], "");
    assert_eq!(output.status.code(), Some(2));
    let text = all_output(&output);
    assert!(text.contains("takes no arguments"), "{text}");
    assert!(text.contains("from a file or a clipboard tool"), "{text}");
    assert_no_link(&text);
}

#[test]
fn a_damaged_link_from_standard_input_ends_with_one_sentence() {
    let output = run(&[], &format!("{LINK}\n"));
    assert_eq!(output.status.code(), Some(1));
    let text = all_output(&output);
    assert!(text.contains("not a complete Purrdr relay pairing link"), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert_no_link(&text);
}

#[test]
fn empty_input_is_an_invalid_link() {
    let output = run(&[], "");
    assert_eq!(output.status.code(), Some(1));
    assert!(all_output(&output).contains("not a complete"));
}

/// 中繼服務不回應時按 Ctrl-C、被 `kill`,或終端機視窗關掉。
#[cfg(unix)]
#[test]
fn being_told_to_stop_while_connecting_ends_with_the_usual_exit_code() {
    for signal in ["-INT", "-TERM", "-HUP"] {
        stopped_while_connecting(signal);
    }
}

#[cfg(unix)]
fn stopped_while_connecting(signal: &str) {
    use std::io::{BufRead, BufReader};

    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let key = "Yw3NKWbEM2aRElRIu7JbT_QSpJxzLbLIq8G4WBvXEN0";
    let port = relay.local_addr().unwrap().port();
    let link = format!("purrdr://pair?address=&code=K7QM-2XPA&rk={key}&hf={key}&ru=127.0.0.1:{port}&ak={key}\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_purrdr-relay-cli"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(link.as_bytes()).unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    output.read_line(&mut text).unwrap();
    assert!(text.starts_with("Connecting"), "{text}");
    assert!(Command::new("kill").args([signal, &child.id().to_string()]).status().unwrap().success());
    assert_eq!(child.wait().unwrap().code(), Some(130));
}
