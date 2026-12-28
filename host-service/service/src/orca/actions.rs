use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::calls::{CallFailure, OrcaCalls, Reply};
use crate::agent_source::{ActFailure, ActResult, Outcome};
use crate::running_service::unix_millis;
use crate::text_format::hex;

const TURNED_AWAY: [&str; 4] = ["method_not_found", "method_not_supported", "invalid_argument", "unauthorized"];
const OPERATION_PERIOD_MS: u64 = 12 * 60 * 60 * 1000;
const NOTHING_RUNS: &str = "no turn is running";
const STOP_CHECKS: usize = 15;
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(200);

pub(super) async fn send(calls: &OrcaCalls, session_id: &str, text: &str, key: &str) -> ActResult {
    let mut fields = message(text);
    fields["delivery"] = json!("queue-if-active");
    deliver(calls, session_id, fields, key).await
}

/// 插進正在進行的那一輪;沒有在進行就開始新的一輪。
pub(super) async fn steer(calls: &OrcaCalls, session_id: &str, text: &str, key: &str) -> ActResult {
    deliver(calls, session_id, message(text), key).await
}

fn message(text: &str) -> Value {
    json!({ "body": { "kind": "message", "role": "user", "blocks": [{ "type": "text", "text": text.trim_end() }] } })
}

async fn deliver(calls: &OrcaCalls, session_id: &str, fields: Value, key: &str) -> ActResult {
    match mutate(calls, "agentSession.send", session_id, fields, key).await? {
        Some(result) => sent(&result["value"]),
        None => Ok(Outcome::Unproven),
    }
}

fn sent(value: &Value) -> ActResult {
    let submission = &value["submission"];
    match (value["queued"]["state"].as_str(), submission["dispatchState"].as_str()) {
        (Some("waiting" | "dispatched" | "returned"), _) | (_, Some("pending")) => Ok(Outcome::Accepted),
        (Some("withdrawn"), _) => refused("the message was withdrawn in Orca"),
        (_, Some("accepted")) => Ok(Outcome::Confirmed),
        (_, Some("rejected")) if submission["keptAsQueuedMessageId"].is_string() => Ok(Outcome::Accepted),
        (_, Some("rejected")) => refused(submission["reason"].as_str().unwrap_or("the agent did not take the message")),
        _ => Ok(Outcome::Unproven),
    }
}

pub(super) async fn stop(calls: &OrcaCalls, session_id: &str, key: &str) -> ActResult {
    let before = latest_page(calls, session_id).await.ok_or(ActFailure::Unavailable)?;
    if before["working"] == false {
        return refused(NOTHING_RUNS);
    }
    let turn = running_turn(&before);
    let fields = turn.map_or_else(|| json!({}), |turn| json!({ "turnId": turn }));
    match mutate(calls, "agentSession.cancel", session_id, fields, key).await? {
        Some(result) if result["value"]["cancelled"] == true => {}
        Some(result) if result["value"]["cancelled"] == false && result["replayed"] == false => return refused(NOTHING_RUNS),
        _ => return Ok(Outcome::Unproven),
    }
    for _ in 0..STOP_CHECKS {
        if latest_page(calls, session_id).await.is_some_and(|page| has_ended(&page, turn)) {
            return Ok(Outcome::Confirmed);
        }
        tokio::time::sleep(STOP_CHECK_INTERVAL).await;
    }
    Ok(Outcome::Accepted)
}

async fn latest_page(calls: &OrcaCalls, session_id: &str) -> Option<Value> {
    let params = json!({ "sessionId": session_id, "direction": "tail", "limit": 1 });
    let mut history = calls.call("agentSession.history", params).await.ok()?;
    history["page"].is_object().then(|| history["page"].take())
}

fn running_turn(page: &Value) -> Option<&str> {
    let turn = &page["latestTurn"]["turn"];
    turn["turnId"].as_str().filter(|_| turn["state"] == "running")
}

fn has_ended(page: &Value, stopped: Option<&str>) -> bool {
    let has_moved_on = stopped.is_some() && page["latestTurn"].is_object() && running_turn(page) != stopped;
    page["working"] == false || has_moved_on
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mutation {
    pub method: &'static str,
    pub signed_as: &'static str,
}

pub(super) async fn submit(calls: &OrcaCalls, mutation: Mutation, session_id: &str, fields: Value, key: &str) -> Reply {
    let mut params = json!({ "envelope": {
        "sessionId": session_id,
        "clientOperationId": operation_id(key, unix_millis(SystemTime::now())),
        "expectedRuntimeFence": null,
        "payloadFingerprint": fingerprint(mutation.signed_as, session_id, &fields),
    } });
    if let (Value::Object(params), Value::Object(fields)) = (&mut params, fields) {
        params.extend(fields);
    }
    calls.call(mutation.method, params).await
}

async fn mutate(calls: &OrcaCalls, method: &'static str, session_id: &str, fields: Value, key: &str) -> Result<Option<Value>, ActFailure> {
    let mutation = Mutation { method, signed_as: method };
    match submit(calls, mutation, session_id, fields, key).await {
        Ok(result) if result["ok"] == true => Ok(Some(result)),
        Ok(result) => match refusal(&result["refusal"]) {
            Some(failure) => Err(failure),
            None => Ok(None),
        },
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) if TURNED_AWAY.contains(&code.as_str()) => refused(&code),
        Err(CallFailure::Refused(_) | CallFailure::Disconnected | CallFailure::NoAnswer) => Ok(None),
    }
}

fn refusal(refusal: &Value) -> Option<ActFailure> {
    let code = refusal["code"].as_str()?;
    if code == "agent_session_operation_unknown" && refusal["details"]["reason"] != "rewindUnconfirmed" {
        return None;
    }
    Some(ActFailure::Refused(refusal["message"].as_str().unwrap_or(code).to_owned()))
}

fn refused<T>(reason: &str) -> Result<T, ActFailure> {
    Err(ActFailure::Refused(reason.to_owned()))
}

fn operation_id(key: &str, now: u64) -> String {
    let digest = hex(&Sha256::digest(key));
    format!("{:013}-{}", now - now % OPERATION_PERIOD_MS, &digest[..32])
}

fn fingerprint(method: &str, session_id: &str, fields: &Value) -> String {
    let signed = json!({ "method": method, "sessionId": session_id, "fields": fields });
    hex(&Sha256::digest(sorted(&signed).to_string()))
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let fields: BTreeMap<&String, &Value> = fields.iter().collect();
            Value::Object(Map::from_iter(fields.into_iter().map(|(key, value)| (key.clone(), sorted(value)))))
        }
        Value::Array(values) => values.iter().map(sorted).collect(),
        other => other.clone(),
    }
}
