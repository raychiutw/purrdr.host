//! `purrdr https set <位址>` 的命令列(ADR-0036)。

use std::path::PathBuf;
use std::process::ExitCode;

use super::{DEFAULT_LISTEN_PORT, SetOutcome};
use crate::install::HostEnvironment;

const USAGE: &str = "usage: purrdr https set <host or IP>[:<port>]  [--state-dir <dir>]";

/// 解析後的 `https` 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpsCommand {
    Set { address: String, state_directory: Option<PathBuf> },
}

impl HttpsCommand {
    /// 解析 `https` 之後的參數。
    pub fn parse(arguments: &[String]) -> Result<HttpsCommand, String> {
        let invalid = |message: &str| format!("{message}\n{USAGE}");
        let (action, rest) = arguments.split_first().ok_or_else(|| invalid("missing command"))?;
        if action != "set" {
            return Err(invalid(&format!("unknown command: https {action}")));
        }
        let mut address = None;
        let mut state_directory = None;
        let mut rest = rest.iter();
        while let Some(argument) = rest.next() {
            match argument.as_str() {
                "--state-dir" => state_directory = Some(PathBuf::from(rest.next().ok_or_else(|| invalid("--state-dir needs a folder"))?)),
                flag if flag.starts_with("--") => return Err(invalid(&format!("unknown argument: {flag}"))),
                positional if address.is_none() => address = Some(positional.to_owned()),
                _ => return Err(invalid("only one address is expected")),
            }
        }
        Ok(HttpsCommand::Set {
            address: address.ok_or_else(|| invalid("the address is missing"))?,
            state_directory,
        })
    }
}

/// 執行指令並回傳結束碼。
pub fn run(arguments: &[String]) -> ExitCode {
    let result = HttpsCommand::parse(arguments).and_then(|command| match command {
        HttpsCommand::Set { address, state_directory } => {
            let state_directory = match state_directory {
                Some(directory) => directory,
                None => {
                    let environment = HostEnvironment::from_process().map_err(|error| error.to_string())?;
                    crate::state_directory::default_state_directory(&environment.home)
                }
            };
            super::set(&state_directory, &address, DEFAULT_LISTEN_PORT).map(|outcome| describe_set(&outcome))
        }
    });
    match result {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

fn describe_set(outcome: &SetOutcome) -> String {
    let port = outcome.listen_port;
    format!(
        "HTTPS listener set.\n  HTTPS address:   {}\n  Listening port:  {port} (all network interfaces)\n  TLS fingerprint: {}\n\
         Open TCP port {port} in your firewall and forward it on your router to this computer; Purrdr changes neither \
         (on Windows, allow the host service when the firewall asks).\n\
         The running host service starts listening within a few seconds. Next: run `purrdr pair`; its QR code carries the TLS fingerprint.",
        outcome.https_address, outcome.fingerprint
    )
}
