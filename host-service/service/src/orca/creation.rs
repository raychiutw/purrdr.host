use std::time::Duration;

use serde_json::Value;

use super::calls::OrcaCalls;
use super::link::OrcaFeatures;
use super::supervisor::OrcaState;
use crate::protocol::{AdeCannotCreate, AdeCannotCreateReason, AdeCreatableKind};

pub(super) const BOTS_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const KINDS: [AdeCreatableKind; 3] = [AdeCreatableKind::Project, AdeCreatableKind::Bot, AdeCreatableKind::BotGroup];

/// 現在能新增的,與不能新增的原因。
pub(super) async fn kinds(state: OrcaState, calls: Option<OrcaCalls>) -> (Vec<AdeCreatableKind>, Vec<AdeCannotCreate>) {
    let (features, calls) = match (state, calls) {
        (OrcaState::Connected(features), Some(calls)) => (features, calls),
        _ => {
            let unknown = |kind| AdeCannotCreate {
                kind,
                reason: AdeCannotCreateReason::Unknown,
            };
            return (Vec::new(), KINDS.map(unknown).to_vec());
        }
    };
    let OrcaFeatures {
        launches,
        creates_bots,
        groups,
        ..
    } = features;
    let bots = match creates_bots || groups {
        true => bots_trouble(&calls).await,
        false => None,
    };
    let outdated = |is_supported: bool| (!is_supported).then_some(AdeCannotCreateReason::Outdated);
    let mut creates = Vec::new();
    let mut cannot_create = Vec::new();
    for (kind, trouble) in KINDS
        .into_iter()
        .zip([outdated(launches), outdated(creates_bots).or(bots), outdated(groups).or(bots)])
    {
        match trouble {
            None => creates.push(kind),
            Some(reason) => cannot_create.push(AdeCannotCreate { kind, reason }),
        }
    }
    (creates, cannot_create)
}

async fn bots_trouble(calls: &OrcaCalls) -> Option<AdeCannotCreateReason> {
    match calls.call_within("bots.list", Value::Null, BOTS_LIST_TIMEOUT).await {
        Ok(listing) if listing["botsEnabled"] == false => Some(AdeCannotCreateReason::TurnedOff),
        Ok(_) => None,
        Err(_) => Some(AdeCannotCreateReason::Unknown),
    }
}
