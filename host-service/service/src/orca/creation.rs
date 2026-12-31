use std::time::Duration;

use serde_json::Value;

use super::calls::OrcaCalls;
use super::link::OrcaFeatures;
use super::supervisor::OrcaState;
use crate::protocol::{AdeCannotCreate, AdeCannotCreateReason, AdeCreatableKind};

pub(super) const BOTS_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const KINDS: [AdeCreatableKind; 4] = [
    AdeCreatableKind::Chat,
    AdeCreatableKind::Project,
    AdeCreatableKind::Bot,
    AdeCreatableKind::BotGroup,
];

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
    let bots = async {
        match creates_bots || groups {
            true => bots_trouble(&calls).await,
            false => None,
        }
    };
    let (plain_chats, bots) = tokio::join!(plain_chats_trouble(&calls, features), bots);
    let outdated = |is_supported: bool| (!is_supported).then_some(AdeCannotCreateReason::Outdated);
    let mut creates = Vec::new();
    let mut cannot_create = Vec::new();
    for (kind, trouble) in KINDS
        .into_iter()
        .zip([plain_chats, outdated(launches), outdated(creates_bots).or(bots), outdated(groups).or(bots)])
    {
        match trouble {
            None => creates.push(kind),
            Some(reason) => cannot_create.push(AdeCannotCreate { kind, reason }),
        }
    }
    (creates, cannot_create)
}

/// 不能新增一般聊天的原因:它開在 Orca 不屬於任何專案的那個工作區,使用者可以關掉。
pub(super) async fn plain_chats_trouble(calls: &OrcaCalls, features: OrcaFeatures) -> Option<AdeCannotCreateReason> {
    if !features.launches {
        return Some(AdeCannotCreateReason::Outdated);
    }
    let status = calls.call_within("status.get", Value::Null, STATUS_TIMEOUT).await;
    match status.map(|status| status["floatingWorkspaceEnabled"].as_bool()) {
        Ok(Some(true)) => None,
        Ok(Some(false)) => Some(AdeCannotCreateReason::TurnedOff),
        Ok(None) => Some(AdeCannotCreateReason::Outdated),
        Err(_) => Some(AdeCannotCreateReason::Unknown),
    }
}

async fn bots_trouble(calls: &OrcaCalls) -> Option<AdeCannotCreateReason> {
    match calls.call_within("bots.list", Value::Null, BOTS_LIST_TIMEOUT).await {
        Ok(listing) if listing["botsEnabled"] == false => Some(AdeCannotCreateReason::TurnedOff),
        Ok(_) => None,
        Err(_) => Some(AdeCannotCreateReason::Unknown),
    }
}
