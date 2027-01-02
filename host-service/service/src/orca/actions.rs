use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::background::{self, Background};
use super::calls::{CallFailure, OrcaCalls, Reply};
use crate::agent_source::{ActFailure, ActResult, BackgroundWork, Outcome};
use crate::running_service::unix_millis;
use crate::text_format::hex;

const TURNED_AWAY: [&str; 4] = ["method_not_found", "method_not_supported", "invalid_argument", "unauthorized"];
const OPERATION_PERIOD_MS: u64 = 12 * 60 * 60 * 1000;
const NOTHING_RUNS: &str = "no turn is running";
const STOP_CHECKS: usize = 15;
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(200);
const BACKGROUND_CHECKS: usize = 10;
const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(5);
const STEER_CHECKS: usize = 15;
const STEER_CHECK_INTERVAL: Duration = Duration::from_millis(200);
const RECENT_ITEMS: usize = 40;

pub(super) async fn send(calls: &OrcaCalls, session_id: &str, text: &str, images: &[String], key: &str) -> ActResult {
    let mut fields = message(text);
    if !images.is_empty() {
        let blocks = fields["body"]["blocks"].as_array_mut().expect("message 給的是陣列");
        blocks.retain(|block| block["text"] != "");
        blocks.extend(images.iter().map(|path| json!({ "type": "image-ref", "path": path })));
    }
    fields["delivery"] = json!("queue-if-active");
    match mutate(calls, "agentSession.send", session_id, fields, key).await? {
        Some(result) => sent(&result["value"]),
        None => Ok(Outcome::Unproven),
    }
}

/// 插進正在進行的那一輪;沒有在進行就開始新的一輪。Agent 收下才是 `Confirmed`。
pub(super) async fn steer(calls: &OrcaCalls, session_id: &str, text: &str, key: &str) -> ActResult {
    let Some(result) = mutate(calls, "agentSession.send", session_id, message(text), key).await? else {
        return Ok(Outcome::Unproven);
    };
    let outcome = sent(&result["value"])?;
    let id = &result["value"]["clientMessageId"];
    if outcome != Outcome::Accepted || !id.is_string() {
        return Ok(outcome);
    }
    for _ in 0..STEER_CHECKS {
        let page = latest_page(calls, session_id, RECENT_ITEMS).await.unwrap_or_default();
        let is_ours = |submission: &&Value| submission["clientMessageId"] == *id || submission["queuedMessageId"] == *id;
        if let Some(submission) = page["submissions"].as_array().into_iter().flatten().find(is_ours)
            && dispatched(submission)? == Outcome::Confirmed
        {
            return Ok(Outcome::Confirmed);
        }
        tokio::time::sleep(STEER_CHECK_INTERVAL).await;
    }
    Ok(Outcome::Accepted)
}

/// 這個項目之後,使用者已經送出一則訊息(送達中也算)。
pub(super) async fn is_followed_by_message(calls: &OrcaCalls, session_id: &str, item: &Value) -> Option<bool> {
    let page = latest_page(calls, session_id, RECENT_ITEMS).await?;
    let is_later = |submission: &Value| {
        let is_sent = submission["source"]["kind"] == "user" && submission["dispatchState"] != "rejected";
        is_sent && submission["submittedSequence"].as_u64() > item["sequence"].as_u64()
    };
    Some(page["submissions"].as_array().is_some_and(|submissions| submissions.iter().any(is_later)))
}

fn message(text: &str) -> Value {
    json!({ "body": { "kind": "message", "role": "user", "blocks": [{ "type": "text", "text": text.trim_end() }] } })
}

fn sent(value: &Value) -> ActResult {
    match value["queued"]["state"].as_str() {
        Some("waiting" | "dispatched" | "returned") => Ok(Outcome::Accepted),
        Some("withdrawn") => refused("the message was withdrawn in Orca"),
        _ => dispatched(&value["submission"]),
    }
}

fn dispatched(submission: &Value) -> ActResult {
    match submission["dispatchState"].as_str() {
        Some("pending") => Ok(Outcome::Accepted),
        Some("accepted") => Ok(Outcome::Confirmed),
        Some("rejected") if submission["keptAsQueuedMessageId"].is_string() => Ok(Outcome::Accepted),
        Some("rejected") => refused(submission["reason"].as_str().unwrap_or("the agent did not take the message")),
        _ => Ok(Outcome::Unproven),
    }
}

pub(super) async fn stop(calls: &OrcaCalls, session_id: &str, key: &str) -> ActResult {
    let before = latest_page(calls, session_id, 1).await.ok_or(ActFailure::Unavailable)?;
    if before["working"] == false {
        return refused(NOTHING_RUNS);
    }
    let background = Background::of(&before);
    let turn = running_turn(&before);
    let fields = turn.map_or_else(|| json!({}), |turn| json!({ "turnId": turn }));
    match mutate(calls, "agentSession.cancel", session_id, fields, key).await? {
        Some(result) if result["value"]["cancelled"] == true => {}
        Some(result) if result["value"]["cancelled"] == false && result["replayed"] == false => return refused(NOTHING_RUNS),
        _ => return Ok(Outcome::Unproven),
    }
    for _ in 0..STOP_CHECKS {
        if let Some(page) = latest_page(calls, session_id, 1).await.filter(|page| has_ended(page, turn)) {
            let counting = stopped_background(calls, session_id, &background, Background::of(&page));
            let stopped = tokio::time::timeout(BACKGROUND_TIMEOUT, counting).await.ok().flatten();
            return Ok(stopped.map_or(Outcome::Confirmed, Outcome::StoppedWith));
        }
        tokio::time::sleep(STOP_CHECK_INTERVAL).await;
    }
    Ok(Outcome::Accepted)
}

/// 跟著這一輪停掉的背景工作。這一輪結束後它們才陸續停,所以等一下再數;有的 Agent 會留著它們。
async fn stopped_background(calls: &OrcaCalls, session_id: &str, before: &Background, mut left: Background) -> Option<BackgroundWork> {
    let all = before.work()?;
    for _ in 0..BACKGROUND_CHECKS {
        if before.gone_from(&left) == Some(all) {
            break;
        }
        tokio::time::sleep(STOP_CHECK_INTERVAL).await;
        left = background::read(calls, session_id).await;
    }
    before.gone_from(&left)
}

pub(super) async fn latest_page(calls: &OrcaCalls, session_id: &str, items: usize) -> Option<Value> {
    let params = json!({ "sessionId": session_id, "direction": "tail", "limit": items });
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

pub(super) async fn mutate(calls: &OrcaCalls, method: &'static str, session_id: &str, fields: Value, key: &str) -> Result<Option<Value>, ActFailure> {
    let mutation = Mutation { method, signed_as: method };
    match submit(calls, mutation, session_id, fields, key).await {
        Ok(result) if result["ok"] == true => Ok(Some(result)),
        Ok(result) => match refusal(&result["refusal"]) {
            Some(failure) => Err(failure),
            None => Ok(None),
        },
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) if turned_away(&code) => refused(&code),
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

pub(super) fn turned_away(code: &str) -> bool {
    TURNED_AWAY.contains(&code)
}

pub(super) fn refused<T>(reason: &str) -> Result<T, ActFailure> {
    Err(ActFailure::Refused(reason.to_owned()))
}

pub(super) fn operation_id(key: &str, now: u64) -> String {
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
