use std::io::{BufRead, Read};
use std::path::Path;
use std::time::SystemTime;

use super::link::{ConnectFailure, OrcaFeatures};
use super::pairing::{Pairing, PairingStore};
use super::published_status;
use super::supervisor::OrcaState;
use crate::audit_log::{AuditEvent, AuditLog};

pub const USAGE: &str = "usage: purrdr orca connect | status | disconnect  [--state-dir <dir>]";
const LINK_ARGUMENT_REFUSED: &str = "the pairing link is not accepted as an argument (it would show in the process list and the shell history): run `purrdr orca connect` and paste the link. If it was a real link, replace it with `orca pair --mobile --address 127.0.0.1 --rotate`";
const MAX_LINK_BYTES: u64 = 16 * 1024;

pub fn reads_link(arguments: &[String]) -> bool {
    arguments
        .split_first()
        .is_some_and(|(command, rest)| command == "orca" && rest.iter().any(|argument| argument == "connect") && check(rest).is_ok())
}

pub(crate) fn check(arguments: &[String]) -> Result<(), String> {
    let mut actions = 0;
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        match argument.as_str() {
            "--state-dir" => {
                remaining.next();
            }
            "connect" | "status" | "disconnect" if actions == 0 => actions += 1,
            _ if arguments.first().is_some_and(|action| action == "connect") => return Err(LINK_ARGUMENT_REFUSED.to_owned()),
            _ => return Err(USAGE.to_owned()),
        }
    }
    if actions == 1 { Ok(()) } else { Err(USAGE.to_owned()) }
}

pub(crate) fn run(state_directory: &Path, action: &str, now: SystemTime, input: &mut dyn BufRead) -> Result<String, String> {
    match action {
        "connect" => connect(state_directory, now, input),
        "status" => status(state_directory, now),
        "disconnect" => disconnect(state_directory, now),
        _ => Err(USAGE.to_owned()),
    }
}

fn connect(state_directory: &Path, now: SystemTime, input: &mut dyn BufRead) -> Result<String, String> {
    let mut line = String::new();
    Read::take(input, MAX_LINK_BYTES)
        .read_line(&mut line)
        .map_err(|_| "cannot read the pairing link from stdin".to_owned())?;
    let link = line.trim_start_matches('\u{feff}').trim();
    if link.is_empty() {
        return Err("no pairing link on stdin; run `orca pair --mobile --address 127.0.0.1`, then `purrdr orca connect` and paste the link".to_owned());
    }
    let pairing = Pairing::from_link(link).map_err(|error| error.to_string())?;
    PairingStore::new(state_directory)
        .save(&pairing)
        .map_err(|error| format!("cannot save the Orca pairing in {}: {error}", state_directory.display()))?;
    audit(state_directory, "connected", now);
    Ok("Orca pairing saved. The running host service connects within a few seconds; check with `purrdr orca status`.\n".to_owned())
}

fn status(state_directory: &Path, now: SystemTime) -> Result<String, String> {
    let pairing = PairingStore::new(state_directory).load().map_err(|error| {
        format!(
            "cannot read the Orca pairing in {}: {error}; run `purrdr orca connect` again",
            state_directory.display()
        )
    })?;
    let Some(pairing) = pairing else {
        return Ok("Orca is not set up; the host service makes no connection to Orca. To connect, run `purrdr orca connect`.\n".to_owned());
    };
    let message = match published_status::read(state_directory, &pairing, now) {
        None => {
            "Orca is set up, but the host service has not reported a connection. If you just ran `purrdr orca connect`, wait a few seconds; otherwise check `purrdr status`.".to_owned()
        }
        Some(OrcaState::NotConfigured | OrcaState::Connecting) => "Connecting to Orca.".to_owned(),
        Some(OrcaState::Connected(features)) => connected(&features),
        Some(OrcaState::Failed(ConnectFailure::NotRunning)) => {
            "Orca is not running (nothing answers at the paired address). The host service keeps trying and connects when Orca starts.".to_owned()
        }
        Some(OrcaState::Failed(ConnectFailure::PairingRejected)) => {
            "The Orca pairing is no longer valid. Run `orca pair --mobile --address 127.0.0.1`, then `purrdr orca connect` with the new link.".to_owned()
        }
        Some(OrcaState::Failed(ConnectFailure::NotMobile)) => {
            "Orca says this pairing is not a mobile pairing, so it is not used. Run `orca pair --mobile --address 127.0.0.1`, then `purrdr orca connect` with the new link.".to_owned()
        }
        Some(OrcaState::Failed(ConnectFailure::Incompatible)) => {
            "This Orca version is not compatible with this host service. Update Orca and the host service; it tries again every few minutes.".to_owned()
        }
    };
    Ok(format!("{message}\n  Address: {}\n", pairing.address))
}

fn connected(features: &OrcaFeatures) -> String {
    let missing: Vec<&str> = [
        (features.chats, "chats"),
        (features.sends, "sending messages"),
        (features.stops, "stopping an agent"),
        (features.answers, "answering questions and approvals"),
        (features.terminal_screen, "terminal screens"),
        (features.groups, "posting to bot groups"),
        (features.launches, "starting agents in projects"),
        (features.creates_bots, "creating bots"),
        (features.suggests, "suggested prompts"),
    ]
    .into_iter()
    .filter_map(|(available, name)| (!available).then_some(name))
    .collect();
    if missing.is_empty() {
        "Connected to Orca.".to_owned()
    } else {
        format!("Connected to Orca. This Orca version does not support: {}.", missing.join(", "))
    }
}

fn disconnect(state_directory: &Path, now: SystemTime) -> Result<String, String> {
    let store = PairingStore::new(state_directory);
    let revoke = store.load().ok().flatten().map(|pairing| revoke_hint(&pairing));
    let removed = store
        .remove()
        .map_err(|error| format!("cannot remove the Orca pairing in {}: {error}", state_directory.display()))?;
    if !removed {
        return Ok("Orca is not set up.\n".to_owned());
    }
    audit(state_directory, "disconnected", now);
    let revoke = revoke.unwrap_or_else(|| REVOKE_FROM_LIST.to_owned());
    Ok(format!(
        "Orca pairing removed from this computer. The running host service disconnects within a few seconds.\nOrca still accepts the old pairing until you revoke it there: {revoke}\n"
    ))
}

const REVOKE_FROM_LIST: &str = "run `orca pair devices` to find it, then `orca pair revoke <id>`";

pub(crate) fn revoke_hint(pairing: &Pairing) -> String {
    match &pairing.device_id {
        Some(id) => format!("run `orca pair revoke {id}`"),
        None => REVOKE_FROM_LIST.to_owned(),
    }
}

fn audit(state_directory: &Path, action: &'static str, now: SystemTime) {
    AuditLog::new(state_directory).record(AuditEvent::OrcaPairing { action }, now);
}
