use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::link::{ConnectFailure, OrcaFeatures};
use super::pairing::Pairing;
use super::supervisor::OrcaState;
use crate::running_service::unix_millis;

pub const FILE: &str = "orca-status.json";
const FRESH_FOR: Duration = Duration::from_secs(20);

#[derive(Serialize, Deserialize)]
struct Published {
    pairing: String,
    state: State,
    updated_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
enum State {
    Connecting,
    Connected {
        chats: bool,
        sends: bool,
        stops: bool,
        answers: bool,
        terminal_screen: bool,
        #[serde(default)]
        groups: bool,
        #[serde(default)]
        launches: bool,
        #[serde(default)]
        creates_bots: bool,
        #[serde(default)]
        suggests: bool,
        #[serde(default)]
        attaches: bool,
        #[serde(default)]
        group_attaches: bool,
        #[serde(default)]
        items: bool,
        #[serde(default)]
        dedupes_item_replies: bool,
    },
    NotRunning,
    PairingRejected,
    NotMobile,
    Incompatible,
}

pub(crate) fn write(state_directory: &Path, pairing: &Pairing, state: OrcaState, now: SystemTime) {
    let state = match state {
        OrcaState::NotConfigured => return,
        OrcaState::Connecting => State::Connecting,
        OrcaState::Connected(features) => State::Connected {
            chats: features.chats,
            sends: features.sends,
            stops: features.stops,
            answers: features.answers,
            terminal_screen: features.terminal_screen,
            groups: features.groups,
            launches: features.launches,
            creates_bots: features.creates_bots,
            suggests: features.suggests,
            attaches: features.attaches,
            group_attaches: features.group_attaches,
            items: features.items,
            dedupes_item_replies: features.dedupes_item_replies,
        },
        OrcaState::Failed(ConnectFailure::NotRunning) => State::NotRunning,
        OrcaState::Failed(ConnectFailure::PairingRejected) => State::PairingRejected,
        OrcaState::Failed(ConnectFailure::NotMobile) => State::NotMobile,
        OrcaState::Failed(ConnectFailure::Incompatible) => State::Incompatible,
    };
    let published = Published {
        pairing: pairing.fingerprint(),
        state,
        updated_at_ms: unix_millis(now),
    };
    let bytes = serde_json::to_vec(&published).expect("狀態可序列化");
    let _ = crate::atomic_file::write_atomically_with_mode(&state_directory.join(FILE), &bytes, Some(0o600));
}

pub(crate) fn clear(state_directory: &Path) {
    let _ = std::fs::remove_file(state_directory.join(FILE));
}

pub fn read(state_directory: &Path, pairing: &Pairing, now: SystemTime) -> Option<OrcaState> {
    let published: Published = serde_json::from_slice(&std::fs::read(state_directory.join(FILE)).ok()?).ok()?;
    let age = unix_millis(now).abs_diff(published.updated_at_ms);
    if published.pairing != pairing.fingerprint() || u128::from(age) > FRESH_FOR.as_millis() {
        return None;
    }
    Some(match published.state {
        State::Connecting => OrcaState::Connecting,
        State::Connected {
            chats,
            sends,
            stops,
            answers,
            terminal_screen,
            groups,
            launches,
            creates_bots,
            suggests,
            attaches,
            group_attaches,
            items,
            dedupes_item_replies,
        } => OrcaState::Connected(OrcaFeatures {
            chats,
            sends,
            stops,
            answers,
            terminal_screen,
            groups,
            launches,
            creates_bots,
            suggests,
            attaches,
            group_attaches,
            items,
            dedupes_item_replies,
        }),
        State::NotRunning => OrcaState::Failed(ConnectFailure::NotRunning),
        State::PairingRejected => OrcaState::Failed(ConnectFailure::PairingRejected),
        State::NotMobile => OrcaState::Failed(ConnectFailure::NotMobile),
        State::Incompatible => OrcaState::Failed(ConnectFailure::Incompatible),
    })
}
