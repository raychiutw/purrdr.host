//! 從標準輸入讀配對連結,完成配對並列出主機的聊天。不接受參數:參數會留在 shell 歷史與程序清單。

use std::io::{self, IsTerminal};
use std::process::ExitCode;

use purrdr_relay_cli::terminal::{self, Typed};
use purrdr_relay_client::Client;

const USAGE: &str = "This tool takes no arguments. Run it and paste the pairing link from `purrdr pair`, or send the link to its standard input.";

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => ExitCode::from(130),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<bool> {
    let link = if io::stdin().is_terminal() {
        let typed = terminal::read_hidden("Paste the pairing link (it stays hidden), then press Enter: ");
        println!();
        match typed? {
            Typed::Line(line) => line,
            Typed::MultipleLines => {
                println!("More than one line was pasted, so nothing was used. Paste only the link line, unbroken.");
                return Ok(false);
            }
        }
    } else {
        purrdr_relay_cli::read_link(&mut io::stdin().lock())?
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    runtime.block_on(purrdr_relay_cli::pair_and_list_chats(&Client::new(), &link, &mut io::stdout()))
}
