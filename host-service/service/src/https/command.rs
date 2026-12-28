//! `purrdr https set|remove|off|status|rotate` 的命令列(ADR-0036、ADR-0044)。

use std::path::PathBuf;
use std::process::ExitCode;

use super::{AddressProvider, OffOutcome, RemoveOutcome, SetOutcome, StatusReport};
use crate::install::HostEnvironment;

const USAGE: &str =
    "usage: purrdr https set <host or IP>[:<port>] [--listen-port <port> | --public-ca] | remove <address> | off | status | rotate  [--state-dir <dir>]";

/// 解析後的 `https` 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpsCommand {
    Set {
        address: String,
        /// 沒指定時沿用目前監聽的埠。
        listen_port: Option<u16>,
        public_ca: bool,
        state_directory: Option<PathBuf>,
    },
    Remove {
        address: String,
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
        if !matches!(action.as_str(), "set" | "remove" | "off" | "status" | "rotate") {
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
                positional if matches!(action.as_str(), "set" | "remove") && address.is_none() => address = Some(positional.to_owned()),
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
                    listen_port,
                    public_ca,
                    state_directory,
                })
            }
            "remove" => Ok(HttpsCommand::Remove {
                address: address.ok_or_else(|| invalid("the address is missing"))?,
                state_directory,
            }),
            "off" => Ok(HttpsCommand::Off { state_directory }),
            "status" => Ok(HttpsCommand::Status { state_directory }),
            _ => Ok(HttpsCommand::Rotate { state_directory }),
        }
    }

    fn state_directory(&self) -> &Option<PathBuf> {
        match self {
            HttpsCommand::Set { state_directory, .. }
            | HttpsCommand::Remove { state_directory, .. }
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
                let address = super::set_public_ca(&state_directory, &address)?;
                Ok(describe_set_public_ca(&address, &super::pair_command(&state_directory, &address)))
            }
            HttpsCommand::Set { address, listen_port, .. } => {
                let outcome = super::set(&state_directory, &address, listen_port)?;
                Ok(describe_set(&outcome, &super::pair_command(&state_directory, &outcome.https_address)))
            }
            HttpsCommand::Remove { address, .. } => super::remove(&state_directory, &address).map(|outcome| describe_remove(&outcome)),
            HttpsCommand::Off { .. } => super::off(&state_directory).map(|outcome| describe_off(&outcome)),
            HttpsCommand::Status { .. } => super::status(&state_directory).map(|report| describe_status(&report)),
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

fn describe_set_public_ca(address: &str, pair_command: &str) -> String {
    format!(
        "HTTPS address set (public CA).\n  HTTPS address: {address}\n\
         The host service opens no listener for it: your reverse proxy terminates TLS and forwards to 127.0.0.1. \
         Next: run `{pair_command}` to add a phone or a computer; it checks your proxy's certificate the usual way, so there is no TLS fingerprint."
    )
}

/// 還在的位址,一行一個;沒有時說明。
fn describe_remaining(remaining: &[String]) -> String {
    if remaining.is_empty() {
        return "No HTTPS address is left.".to_owned();
    }
    format!("Still set:\n  {}", remaining.join("\n  "))
}

fn describe_remove(outcome: &RemoveOutcome) -> String {
    let listener = if outcome.listener_stopped {
        " The TLS listener stops within a few seconds."
    } else {
        ""
    };
    format!(
        "Removed {}. New devices can no longer pair with it.{listener}\n{}",
        outcome.removed,
        describe_remaining(&outcome.remaining)
    )
}

fn describe_off(outcome: &OffOutcome) -> String {
    if !outcome.was_set {
        return "HTTPS was not set; nothing to turn off.".to_owned();
    }
    let mut lines = vec!["HTTPS turned off. The TLS listener stops within a few seconds.".to_owned()];
    lines.extend(outcome.removed.iter().map(|address| format!("  removed {address}")));
    lines.push(describe_remaining(&outcome.remaining));
    lines.join("\n")
}

fn describe_provider(provider: AddressProvider) -> &'static str {
    match provider {
        AddressProvider::Listener => "this host service (TLS fingerprint in the QR code)",
        AddressProvider::PublicCa => "public CA (your reverse proxy terminates TLS)",
        AddressProvider::Tailscale => "Tailscale",
        AddressProvider::Other => "set in config.json",
    }
}

fn describe_status(report: &StatusReport) -> String {
    if report.addresses.is_empty() {
        return "HTTPS: not configured (see `purrdr https set`).".to_owned();
    }
    let mut lines = vec!["HTTPS addresses (`purrdr pair` lets you choose; --address picks one):".to_owned()];
    lines.extend(
        report
            .addresses
            .iter()
            .map(|published| format!("  {}  {}", published.address, describe_provider(published.provider))),
    );
    match (
        report.listen_port,
        report.addresses.iter().find_map(|published| published.tls_fingerprint.as_deref()),
    ) {
        (Some(port), Some(fingerprint)) => {
            let listening = if super::is_listening(port) { "yes" } else { "no" };
            lines.push(format!(
                "TLS listener of this host service:\n  Listening port: {port}\n  Listening:      {listening}\n  TLS fingerprint: {fingerprint}"
            ));
        }
        _ => lines.push("TLS listener of this host service: off".to_owned()),
    }
    lines.join("\n")
}

fn describe_rotate(outcome: &SetOutcome) -> String {
    format!(
        "TLS key rotated.\n  TLS fingerprint: {}\n\
         The running host service switches to the new key within a few seconds. Devices that connect to this host service's own HTTPS addresses must pair again: run `purrdr pair --wait`.",
        outcome.fingerprint
    )
}

fn describe_set(outcome: &SetOutcome, pair_command: &str) -> String {
    let port = outcome.listen_port;
    format!(
        "HTTPS listener set.\n  HTTPS address:   {}\n  Listening port:  {port} (all network interfaces; shared by every address of this host service)\n  TLS fingerprint: {}\n\
         Open TCP port {port} in your firewall and forward it on your router to this computer; Purrdr changes neither \
         (on Windows, allow the host service when the firewall asks).\n\
         The running host service starts listening within a few seconds. Next: run `{pair_command}` to add a phone or a computer; its QR code or link carries the TLS fingerprint.",
        outcome.https_address, outcome.fingerprint
    )
}
