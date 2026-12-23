//! 在真的虛擬終端機裡從 bash 執行小工具並貼上(raychiutw/purrdr.host#457):第一行以外的內容不能流回 shell。
//! 都在連線之前就結束,不碰網路。
#![cfg(unix)]

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const LINK: &str =
    "purrdr://pair?address=&code=K7QM-2XPA&rk=Yw3NKWbEM2aRElRIu7JbT_QSpJxzLbLIq8G4WBvXEN0&hf=MAycBROKEN&ak=AKSECRETlpqeoqaqrrK2urw&ru=relay.invalid";
const PROMPT: &str = "then press Enter: ";

struct Terminal {
    input: Box<dyn Write + Send>,
    output: Receiver<Vec<u8>>,
    seen: String,
}

impl Terminal {
    /// 讀到出現 `text` 為止;等不到就失敗。
    fn wait_for(&mut self, text: &str) {
        while !self.seen.contains(text) {
            match self.output.recv_timeout(Duration::from_secs(30)) {
                Ok(bytes) => self.seen.push_str(&String::from_utf8_lossy(&bytes)),
                Err(error) => panic!("等不到 {text}({error}):{}", self.seen),
            }
        }
    }

    fn send(&mut self, text: &str) {
        self.input.write_all(text.as_bytes()).unwrap();
        self.input.flush().unwrap();
    }
}

/// 在 bash 裡執行工具、貼上 `paste`、離開 bash;回(畫面, shell 歷史)。
fn paste_into_the_tool(paste: &str) -> (String, String) {
    run_the_tool(|terminal| terminal.send(paste))
}

/// 在 bash 裡執行工具,在提示出現後做 `act`,等工具失敗結束後離開 bash;回(畫面, shell 歷史)。
fn run_the_tool(act: impl FnOnce(&mut Terminal)) -> (String, String) {
    let home = tempfile::tempdir().unwrap();
    let history = home.path().join("history");
    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new("bash");
    command.args(["--norc", "--noprofile", "-i"]);
    command.env_clear();
    command.env("PATH", "/usr/bin:/bin");
    command.env("HOME", home.path());
    command.env("HISTFILE", &history);
    command.env("TERM", "dumb");
    command.env("PS1", "ready$ ");
    let mut shell = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let (sender, output) = channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(length @ 1..) = reader.read(&mut buffer) {
            if sender.send(buffer[..length].to_vec()).is_err() {
                return;
            }
        }
    });
    let mut terminal = Terminal {
        input: pair.master.take_writer().unwrap(),
        output,
        seen: String::new(),
    };
    terminal.wait_for("ready$ ");
    terminal.send(&format!("{}; echo tool-ended-$?\n", env!("CARGO_BIN_EXE_purrdr-relay-cli")));
    terminal.wait_for(PROMPT);
    act(&mut terminal);
    terminal.wait_for("tool-ended-1");
    terminal.send("echo shell-still-works-$((40 + 2))\n");
    terminal.wait_for("shell-still-works-42");
    terminal.send("exit\n");
    shell.wait().unwrap();
    while let Ok(bytes) = terminal.output.recv_timeout(Duration::from_secs(5)) {
        terminal.seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    (terminal.seen, std::fs::read_to_string(history).unwrap())
}

fn assert_nothing_leaked((screen, history): &(String, String)) {
    for part in ["purrdr://", "K7QM", "Yw3NKW", "MAyc", "AKSECRET", "relay.invalid", "command not found"] {
        assert!(!screen.contains(part), "{part} 出現在畫面:{screen}");
        assert!(!history.contains(part), "{part} 出現在 shell 歷史:{history}");
    }
}

#[test]
fn pasting_the_whole_output_of_pair_leaks_nothing_and_says_to_paste_one_line() {
    let result = paste_into_the_tool(&format!("  Pairing code: K7QM-2XPA\n  Link:         {LINK}\n"));
    assert_nothing_leaked(&result);
    assert!(result.0.contains("Paste only the link line"), "{}", result.0);
}

#[test]
fn pasting_a_wrapped_link_leaks_nothing_and_says_to_paste_one_line() {
    let result = paste_into_the_tool(&format!("{}\n{}\n{}\n", &LINK[..50], &LINK[50..100], &LINK[100..]));
    assert_nothing_leaked(&result);
    assert!(result.0.contains("Paste only the link line"), "{}", result.0);
}

#[test]
fn lines_pasted_while_the_tool_is_working_are_neither_shown_nor_run() {
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = relay.local_addr().unwrap().port();
    let key = "Yw3NKWbEM2aRElRIu7JbT_QSpJxzLbLIq8G4WBvXEN0";
    let (screen, history) = run_the_tool(|terminal| {
        terminal.send(&format!(
            "purrdr://pair?address=&code=K7QM-2XPA&rk={key}&hf={key}&ru=127.0.0.1:{port}&ak={key}\n"
        ));
        terminal.wait_for("Connecting");
        let connected = relay.accept().unwrap();
        for _ in 0..5 {
            terminal.send("echo pasted-$((40 + 1))\n");
        }
        terminal.send("echo unfinished");
        drop((relay, connected));
    });
    for part in ["pasted-", "unfinished"] {
        assert!(!screen.contains(part), "{part} 出現在畫面:{screen}");
        assert!(!history.contains(part), "{part} 出現在 shell 歷史:{history}");
    }
}

#[test]
fn one_damaged_line_stays_hidden_and_gets_the_usual_sentence() {
    let result = paste_into_the_tool(&format!("{LINK}\n"));
    assert_nothing_leaked(&result);
    assert!(result.0.contains("not a complete Purrdr relay pairing link"), "{}", result.0);
}
