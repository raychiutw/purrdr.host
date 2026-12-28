//! `purrdr tailscale set|off|status` 的命令列:解析參數、接上真正的系統與終端機。

use std::io::{BufRead, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{Value, json};

use super::ServeStatus;
use super::TailscaleError;
use super::setup::{Consent, OffOutcome, SetOutcome, SetRequest, StatusReport, TailscaleSetup};
use crate::install::HostEnvironment;
use crate::install::non_interactive::asks_questions;
use crate::install::system::CliHostSystem;

/// `purrdr tailscale` 的子命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleCommand {
    Set {
        https_port: Option<u16>,
        assume_yes: bool,
        json: bool,
        state_directory: Option<PathBuf>,
    },
    Off {
        json: bool,
        state_directory: Option<PathBuf>,
    },
    Status {
        json: bool,
        state_directory: Option<PathBuf>,
    },
}

const USAGE: &str = "usage: purrdr tailscale set [--https-port <port>] [--yes] [--json] | off [--json] | status [--json]  [--state-dir <dir>]";

impl TailscaleCommand {
    /// 解析 `tailscale` 之後的參數。
    pub fn parse(arguments: &[String]) -> Result<TailscaleCommand, TailscaleError> {
        let invalid = |message: String| TailscaleError::InvalidArguments(format!("{message}\n{USAGE}"));
        let (action, rest) = arguments.split_first().ok_or_else(|| invalid("missing command".into()))?;
        let (mut https_port, mut assume_yes, mut json, mut state_directory) = (None, false, false, None);
        let mut rest = rest.iter();
        while let Some(argument) = rest.next() {
            match argument.as_str() {
                "--https-port" if action == "set" => {
                    let value = rest.next().ok_or_else(|| invalid("--https-port needs a port".into()))?;
                    https_port = Some(
                        value
                            .parse::<u16>()
                            .ok()
                            .filter(|port| *port != 0)
                            .ok_or_else(|| invalid(format!("--https-port: {value} is not a port (1-65535)")))?,
                    );
                }
                "--yes" if action == "set" => assume_yes = true,
                "--json" => json = true,
                "--state-dir" => state_directory = Some(PathBuf::from(rest.next().ok_or_else(|| invalid("--state-dir needs a folder".into()))?)),
                other => return Err(invalid(format!("unknown argument: {other}"))),
            }
        }
        match action.as_str() {
            "set" => Ok(TailscaleCommand::Set {
                https_port,
                assume_yes,
                json,
                state_directory,
            }),
            "off" => Ok(TailscaleCommand::Off { json, state_directory }),
            "status" => Ok(TailscaleCommand::Status { json, state_directory }),
            other => Err(invalid(format!("unknown command: tailscale {other}"))),
        }
    }

    fn json(&self) -> bool {
        match self {
            TailscaleCommand::Set { json, .. } | TailscaleCommand::Off { json, .. } | TailscaleCommand::Status { json, .. } => *json,
        }
    }

    fn state_directory(&self) -> Option<&PathBuf> {
        match self {
            TailscaleCommand::Set { state_directory, .. }
            | TailscaleCommand::Off { state_directory, .. }
            | TailscaleCommand::Status { state_directory, .. } => state_directory.as_ref(),
        }
    }

    /// 失敗時說明「重跑」的指令。
    fn rerun(&self, error: &TailscaleError) -> String {
        match self {
            TailscaleCommand::Set { https_port, .. } => {
                let mut rerun = "purrdr tailscale set".to_owned();
                if let Some(https_port) = https_port {
                    rerun.push_str(&format!(" --https-port {https_port}"));
                }
                if matches!(error, TailscaleError::ConsentRequired { .. }) {
                    rerun.push_str(" --yes");
                }
                rerun
            }
            TailscaleCommand::Off { .. } => "purrdr tailscale off".to_owned(),
            TailscaleCommand::Status { .. } => "purrdr tailscale status".to_owned(),
        }
    }
}

/// 執行指令並回傳結束碼。
pub fn run(arguments: &[String]) -> ExitCode {
    let command = match TailscaleCommand::parse(arguments) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{}", error.explain(""));
            return ExitCode::from(2);
        }
    };
    let json = command.json();
    let environment = match HostEnvironment::from_process() {
        Ok(environment) => environment,
        Err(error) => return finish_error(json, &TailscaleError::Io(error.to_string()), "purrdr tailscale"),
    };
    let state_directory = command
        .state_directory()
        .cloned()
        .unwrap_or_else(|| crate::state_directory::default_state_directory(&environment.home));
    let mut setup = TailscaleSetup::new(environment.platform, state_directory, CliHostSystem { json });
    match run_with(&mut setup, &command) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => finish_error(json, &error, &command.rerun(&error)),
    }
}

/// 以 `setup` 執行 `command`,回傳要印到 stdout 的內容。
fn run_with(setup: &mut TailscaleSetup<CliHostSystem>, command: &TailscaleCommand) -> Result<String, TailscaleError> {
    match command {
        TailscaleCommand::Set {
            https_port, assume_yes, json, ..
        } => {
            let variable = |name: &str| std::env::var(name).ok();
            let asks = asks_questions(*assume_yes, *json, variable, std::io::stdin().is_terminal(), std::io::stdout().is_terminal());
            let consent = if *assume_yes {
                Consent::Agreed
            } else if asks {
                Consent::Ask
            } else {
                Consent::Unavailable
            };
            let outcome = setup.set(
                &SetRequest {
                    https_port: *https_port,
                    consent,
                },
                ask_on_terminal,
            )?;
            for warning in &outcome.warnings {
                eprintln!("warning: {warning}");
            }
            Ok(if *json { set_json(&outcome).to_string() } else { describe_set(&outcome) })
        }
        TailscaleCommand::Off { json, .. } => {
            let outcome = setup.off()?;
            Ok(if *json { off_json(&outcome).to_string() } else { describe_off(&outcome) })
        }
        TailscaleCommand::Status { json, .. } => {
            let report = setup.status()?;
            Ok(if *json { status_json(&report).to_string() } else { describe_status(&report) })
        }
    }
}

fn ask_on_terminal(notice: &str) -> bool {
    println!("{notice}\n\nContinue? [y/N] ");
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).is_ok() && matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

fn finish_error(json: bool, error: &TailscaleError, rerun: &str) -> ExitCode {
    if json {
        println!("{}", error_json(error, rerun));
    } else {
        eprintln!("{}", error.explain(rerun));
    }
    ExitCode::FAILURE
}

/// `--json` 失敗時的輸出:錯誤種類與說明。
pub fn error_json(error: &TailscaleError, rerun: &str) -> Value {
    json!({ "ok": false, "error": { "kind": error.kind(), "message": error.explain(rerun) } })
}

/// `--json` `set` 成功時的輸出。
pub fn set_json(outcome: &SetOutcome) -> Value {
    json!({ "ok": true, "https_address": outcome.https_address, "https_port": outcome.https_port, "warnings": outcome.warnings })
}

/// `--json` `off` 成功時的輸出。
pub fn off_json(outcome: &OffOutcome) -> Value {
    json!({
        "ok": true,
        "was_set": outcome.was_set,
        "serve_removed": outcome.serve_removed,
        "serve_left": outcome.serve_left,
        "address_cleared": outcome.address_cleared,
    })
}

/// `--json` `status` 的輸出;`state` 是 `not_set`、`configured`、`not_configured`、`taken` 或 `unavailable`。
pub fn status_json(report: &StatusReport) -> Value {
    match report {
        StatusReport::NotSet => json!({ "ok": true, "state": "not_set" }),
        StatusReport::Set {
            https_address,
            https_port,
            serve,
        } => {
            let (state, detail) = match serve {
                ServeStatus::Configured(target) => ("configured", Some(target.clone())),
                ServeStatus::NotConfigured => ("not_configured", None),
                ServeStatus::Other(handlers) => ("taken", Some(handlers.clone())),
                ServeStatus::Unavailable(message) => ("unavailable", Some(message.clone())),
            };
            json!({ "ok": true, "state": state, "detail": detail, "https_address": https_address, "https_port": https_port })
        }
    }
}

fn describe_set(outcome: &SetOutcome) -> String {
    format!(
        "Tailscale is set up.\n  HTTPS address: {}\nNext: run `{}` to add a phone or a computer with this address.",
        outcome.https_address, outcome.pair_command
    )
}

fn describe_off(outcome: &OffOutcome) -> String {
    if !outcome.was_set {
        return "Tailscale is not set up; nothing to remove.".to_owned();
    }
    let mut lines = vec!["Tailscale setup removed.".to_owned()];
    lines.push(match (&outcome.serve_removed, &outcome.serve_left) {
        (_, Some(handlers)) => format!("  tailscale serve now serves something else ({handlers}); left unchanged."),
        (true, None) => "  removed the tailscale serve that Purrdr set.".to_owned(),
        (false, None) => "  tailscale serve was already gone.".to_owned(),
    });
    lines.push(if outcome.address_cleared {
        "  cleared the HTTPS address.".to_owned()
    } else {
        "  the HTTPS address was changed since, so it was kept.".to_owned()
    });
    lines.join("\n")
}

fn describe_status(report: &StatusReport) -> String {
    match report {
        StatusReport::NotSet => "Tailscale: not set up (run `purrdr tailscale set`).".to_owned(),
        StatusReport::Set {
            https_address,
            https_port,
            serve,
        } => {
            let line = match serve {
                ServeStatus::Configured(target) => format!("configured (HTTPS {https_port} -> {target})"),
                ServeStatus::NotConfigured => format!("not configured (HTTPS {https_port} is empty; run `purrdr tailscale set`)"),
                ServeStatus::Other(handlers) => format!("HTTPS {https_port} is used by another service ({handlers})"),
                ServeStatus::Unavailable(message) => format!("unknown ({message})"),
            };
            format!("Tailscale: {line}\n  HTTPS address: {https_address}")
        }
    }
}
