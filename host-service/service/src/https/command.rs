//! `purrdr https set <位址>` 的命令列(ADR-0036)。

use std::path::PathBuf;
use std::process::ExitCode;

use super::{DEFAULT_LISTEN_PORT, HttpsMode, OffOutcome, SetOutcome, StatusReport};
use crate::install::HostEnvironment;

const USAGE: &str = "usage: purrdr https set <host or IP>[:<port>] [--listen-port <port> | --public-ca] | off | status | rotate  [--state-dir <dir>]";

/// 解析後的 `https` 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpsCommand {
    Set {
        address: String,
        listen_port: u16,
        public_ca: bool,
        state_directory: Option<PathBuf>,
    },
    Off {
        state_directory: Option<PathBuf>,
    },
    Status {
        state_directory: Option<PathBuf>,
    },
    Rotate {
        state_directory: Option<PathBuf>,
    },
}

impl HttpsCommand {
    /// 解析 `https` 之後的參數。
    pub fn parse(arguments: &[String]) -> Result<HttpsCommand, String> {
        let invalid = |message: &str| format!("{message}\n{USAGE}");
        let (action, rest) = arguments.split_first().ok_or_else(|| invalid("missing command"))?;
        if !matches!(action.as_str(), "set" | "off" | "status" | "rotate") {
            return Err(invalid(&format!("unknown command: https {action}")));
        }
        let mut address = None;
        let mut listen_port = None;
        let mut public_ca = false;
        let mut state_directory = None;
        let mut rest = rest.iter();
        while let Some(argument) = rest.next() {
            match argument.as_str() {
                "--state-dir" => state_directory = Some(PathBuf::from(rest.next().ok_or_else(|| invalid("--state-dir needs a folder"))?)),
                "--listen-port" if action == "set" => {
                    let port = rest.next().ok_or_else(|| invalid("--listen-port needs a port"))?;
                    listen_port = Some(
                        port.parse::<u16>()
                            .ok()
                            .filter(|port| *port != 0)
                            .ok_or_else(|| invalid("--listen-port must be 1-65535"))?,
                    );
                }
                "--public-ca" if action == "set" => public_ca = true,
                flag if flag.starts_with("--") => return Err(invalid(&format!("unknown argument: {flag}"))),
                positional if action == "set" && address.is_none() => address = Some(positional.to_owned()),
                _ => return Err(invalid("unexpected argument")),
            }
        }
        match action.as_str() {
            "set" => {
                if public_ca && listen_port.is_some() {
                    return Err(invalid("--public-ca opens no listener, so it cannot be combined with --listen-port"));
                }
                Ok(HttpsCommand::Set {
                    address: address.ok_or_else(|| invalid("the address is missing"))?,
                    listen_port: listen_port.unwrap_or(DEFAULT_LISTEN_PORT),
                    public_ca,
                    state_directory,
                })
            }
            "off" => Ok(HttpsCommand::Off { state_directory }),
            "status" => Ok(HttpsCommand::Status { state_directory }),
            _ => Ok(HttpsCommand::Rotate { state_directory }),
        }
    }

    fn state_directory(&self) -> &Option<PathBuf> {
        match self {
            HttpsCommand::Set { state_directory, .. }
            | HttpsCommand::Off { state_directory }
            | HttpsCommand::Status { state_directory }
            | HttpsCommand::Rotate { state_directory } => state_directory,
        }
    }
}

/// 執行指令並回傳結束碼。
pub fn run(arguments: &[String]) -> ExitCode {
    let result = HttpsCommand::parse(arguments).and_then(|command| {
        let state_directory = match command.state_directory() {
            Some(directory) => directory.clone(),
            None => {
                let environment = HostEnvironment::from_process().map_err(|error| error.to_string())?;
                crate::state_directory::default_state_directory(&environment.home)
            }
        };
        match command {
            HttpsCommand::Set { address, public_ca: true, .. } => {
                super::set_public_ca(&state_directory, &address).map(|address| describe_set_public_ca(&address))
            }
            HttpsCommand::Set { address, listen_port, .. } => super::set(&state_directory, &address, listen_port).map(|outcome| describe_set(&outcome)),
            HttpsCommand::Off { .. } => super::off(&state_directory).map(|outcome| describe_off(&outcome)),
            HttpsCommand::Status { .. } => super::status(&state_directory).map(|report| describe_status(report.as_ref())),
            HttpsCommand::Rotate { .. } => super::rotate(&state_directory).map(|outcome| describe_rotate(&outcome)),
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

fn describe_set_public_ca(address: &str) -> String {
    format!(
        "HTTPS address set (public CA).\n  HTTPS address: {address}\n\
         The host service opens no listener: your reverse proxy terminates TLS and forwards to 127.0.0.1. The pairing QR code carries no TLS fingerprint."
    )
}

fn describe_off(outcome: &OffOutcome) -> String {
    match (outcome.was_set, outcome.address_cleared) {
        (false, _) => "HTTPS was not set; nothing to turn off.".to_owned(),
        (true, true) => "HTTPS turned off. The TLS listener stops within a few seconds and the HTTPS address is cleared.".to_owned(),
        (true, false) => {
            "HTTPS turned off. The TLS listener stops within a few seconds. The HTTPS address in config.json was changed since `https set`, so it is kept."
                .to_owned()
        }
    }
}

fn describe_status(report: Option<&StatusReport>) -> String {
    let Some(report) = report else {
        return "HTTPS: not configured (see `purrdr https set`).".to_owned();
    };
    let port = match report.mode {
        HttpsMode::Listener { listen_port } => listen_port,
        HttpsMode::PublicCa => {
            return format!(
                "HTTPS: public CA (your reverse proxy terminates TLS)\n  HTTPS address:  {}\n  Listening:      no (the host service opens no listener)\n  TLS fingerprint: none (the QR code is not pinned)",
                report.https_address
            );
        }
    };
    let listening = if super::is_listening(port) { "yes" } else { "no" };
    format!(
        "HTTPS: direct TLS listener\n  HTTPS address:  {}\n  Listening port: {port}\n  Listening:      {listening}\n  TLS fingerprint: {}",
        report.https_address,
        report.fingerprint.as_deref().unwrap_or("unavailable")
    )
}

fn describe_rotate(outcome: &SetOutcome) -> String {
    format!(
        "TLS key rotated.\n  TLS fingerprint: {}\n\
         The running host service switches to the new key within a few seconds. Devices that use this HTTPS address must pair again: run `purrdr pair --wait`.",
        outcome.fingerprint
    )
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
