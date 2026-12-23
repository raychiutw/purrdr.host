//! 從標準輸入讀配對連結,完成配對並列出主機的聊天。不接受參數:參數會留在 shell 歷史與程序清單。

use std::io::{self, IsTerminal};
use std::process::ExitCode;

use purrdr_relay_cli::terminal::{self, Typed};
use purrdr_relay_cli::{Controls, Outcome};
use purrdr_relay_client::Client;
use tokio::sync::mpsc;

const USAGE: &str = "This tool takes no arguments. Run it and paste the pairing link from `purrdr pair`, or send the link to its standard input.";

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match run() {
        Ok(Outcome::Succeeded) => ExitCode::SUCCESS,
        Ok(Outcome::Failed) => ExitCode::FAILURE,
        Ok(Outcome::Stopped) => ExitCode::from(130),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => ExitCode::from(130),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<Outcome> {
    let interactive = io::stdin().is_terminal();
    let link = if interactive {
        let typed = terminal::read_hidden("Paste the pairing link (it stays hidden), then press Enter: ");
        println!();
        match typed? {
            Typed::Line(line) => line,
            Typed::MultipleLines => {
                println!("More than one line was pasted, so nothing was used. Paste only the link line, unbroken.");
                return Ok(Outcome::Failed);
            }
        }
    } else {
        purrdr_relay_cli::read_link(&mut io::stdin().lock())?
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    runtime.block_on(async {
        let controls = Controls {
            stop: stop_requests()?,
            list_again: interactive.then(entered_lines),
        };
        Ok(purrdr_relay_cli::pair_and_list_chats(&Client::new(), &link, &mut io::stdout(), controls).await)
    })
}

/// 回傳之後 Ctrl-C 就不再直接結束程式。Unix 上關掉終端機視窗與 `kill` 也算要求停止。
#[cfg(unix)]
fn stop_requests() -> io::Result<mpsc::Receiver<()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let (sender, stop) = mpsc::channel(2);
    for kind in [SignalKind::interrupt(), SignalKind::terminate(), SignalKind::hangup()] {
        let mut signals = signal(kind)?;
        let sender = sender.clone();
        tokio::spawn(async move {
            while signals.recv().await.is_some() {
                let _ = sender.try_send(());
            }
        });
    }
    Ok(stop)
}

#[cfg(windows)]
fn stop_requests() -> io::Result<mpsc::Receiver<()>> {
    let (sender, stop) = mpsc::channel(2);
    let mut signals = tokio::signal::windows::ctrl_c()?;
    tokio::spawn(async move {
        while signals.recv().await.is_some() {
            let _ = sender.try_send(());
        }
    });
    Ok(stop)
}

/// 每按一次 Enter 一則;輸入結束就關閉。
fn entered_lines() -> mpsc::Receiver<()> {
    let (sender, entered) = mpsc::channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lines() {
            if line.is_err() || sender.blocking_send(()).is_err() {
                return;
            }
        }
    });
    entered
}
