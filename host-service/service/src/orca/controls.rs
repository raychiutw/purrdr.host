//! Orca 原生聊天的模型、推理強度與權限模式(#523):`agentSession.options` 與 `agentSession.setOption`。
//!
//! Orca 只記下選擇;Agent 有沒有用上要看它後來的回報:模型與推理強度看 `current.confirmed`,權限模式看狀態裡的
//! `runningPermissionMode`。都沒有回報就是下一輪才生效。

use std::time::Duration;

use serde_json::{Value, json};

use super::actions::{mutate, turned_away};
use super::calls::{CallFailure, OrcaCalls};
use crate::agent_source::{ActFailure, SwitchEnd};
use crate::protocol::{AgentControlValue, AgentControlsState, AgentModelOption, AgentSwitchControl};

const CHECKS: usize = 5;
const CHECK_INTERVAL: Duration = Duration::from_millis(200);
const PLAN: &str = "plan";
/// 只有它的模型清單會說支不支援 `auto`,沒說的 Orca 也不給選。
pub(super) const CLAUDE: &str = "claude";

/// 協定的權限模式與 Orca 的;照面板的順序。
const MODES: [(&str, &str); 4] = [
    ("normal", "ask"),
    ("acceptEdits", "accept-edits"),
    ("bypassPermissions", "full-access"),
    ("auto", "auto"),
];

/// Orca 不回報一種 Agent 有哪些權限模式,照 Orca 1.4.326 的對照表;不在這裡的沒有權限模式。
fn modes_of(agent: &str) -> &'static [&'static str] {
    match agent {
        "claude" | "antigravity" | "qwen-code" | "devin" | "codebuddy" => &["ask", "accept-edits", "full-access", "auto"],
        "codex" | "copilot" | "kimi" | "goose" | "droid" | "minimax-code" | "muse" => &["ask", "full-access", "auto"],
        "hermes" | "zcode" => &["ask", "accept-edits", "full-access"],
        "grok" | "opencode" | "opencode2" | "omp" | "cursor" | "kiro" | "kilo" | "mimo-code" | "gemini" | "cline" | "dsh" | "qoder-cn" => {
            &["ask", "full-access"]
        }
        _ => &[],
    }
}

pub(super) async fn read(calls: &OrcaCalls, session_id: &str) -> Result<Value, ActFailure> {
    match calls.call("agentSession.options", json!({ "sessionId": session_id })).await {
        Ok(options) => Ok(options),
        Err(CallFailure::Refused(code)) if turned_away(&code) => Err(ActFailure::Unsupported),
        Err(_) => Err(ActFailure::Unavailable),
    }
}

/// `running` 是 Agent 正在用的權限模式。
pub(super) fn shown(options: &Value, agent: Option<&str>, running: Option<&str>) -> AgentControlsState {
    let current = &options["current"];
    let models: Vec<&Value> = options["models"].as_array().into_iter().flatten().collect();
    let model = current["model"].as_str().filter(|model| !model.is_empty());
    let row = models.iter().find(|row| row["id"].as_str() == model);
    let efforts: Vec<String> = row.map(|row| offered_efforts(row)).unwrap_or_default();
    let effort = current["effort"].as_str();
    let knows_efforts = row.is_some_and(|row| row["effortsKnown"] != false);
    let offers_auto = agent != Some(CLAUDE) || row.is_some_and(|row| row["supportsAutoMode"] == true);
    let modes = agent.map(modes_of).unwrap_or_default();
    let is_offered = |theirs: &str| modes.contains(&theirs) && (theirs != "auto" || offers_auto);
    let mut permission_mode_options: Vec<String> = MODES
        .iter()
        .filter(|(_, theirs)| is_offered(theirs))
        .map(|(ours, _)| (*ours).to_owned())
        .collect();
    let has_plan = current["interactionMode"].is_string();
    if has_plan {
        let before = permission_mode_options
            .iter()
            .filter(|mode| ["normal", "acceptEdits"].contains(&mode.as_str()))
            .count();
        permission_mode_options.insert(before, PLAN.to_owned());
    }
    AgentControlsState {
        agent: agent.map(str::to_owned),
        agent_version: None,
        model: model.map_or_else(unknown, |model| AgentControlValue {
            display: Some(row.and_then(|row| row["label"].as_str()).unwrap_or(model).to_owned()),
            ..known(model)
        }),
        effort: match effort {
            Some(effort) => known(effort),
            None if knows_efforts && efforts.is_empty() => unsupported(),
            None => unknown(),
        },
        permission_mode: match permission_mode(current, running) {
            Some(mode) => known(mode),
            None if modes.is_empty() && !has_plan => unsupported(),
            None => unknown(),
        },
        approval_policy: None,
        permission_mode_options,
        effort_options_source: (!efforts.is_empty()).then(|| "catalog".to_owned()),
        effort_options: efforts,
        ultracode: Some(unsupported()),
        model_options: (options["modelsKnown"] != false).then(|| models.iter().filter_map(|row| model_option(row)).collect()),
    }
}

pub(super) fn offered_modes(agent: &str) -> impl Iterator<Item = &'static str> {
    let modes = modes_of(agent);
    MODES.iter().filter(|(_, theirs)| modes.contains(theirs)).map(|(ours, _)| *ours)
}

pub(super) fn orca_mode(ours: &str) -> Option<&'static str> {
    MODES.iter().find(|(known, _)| *known == ours).map(|(_, theirs)| *theirs)
}

fn offered_efforts(row: &Value) -> Vec<String> {
    let levels = ["efforts", "chatEfforts"].into_iter().filter_map(|field| row[field].as_array()).flatten();
    levels.filter_map(|level| level["value"].as_str()).map(str::to_owned).collect()
}

fn model_option(row: &Value) -> Option<AgentModelOption> {
    let value = row["id"].as_str().filter(|id| !id.is_empty() && row["hidden"] != true)?;
    Some(AgentModelOption {
        value: value.to_owned(),
        display: row["label"].as_str().unwrap_or(value).to_owned(),
    })
}

fn permission_mode(current: &Value, running: Option<&str>) -> Option<&'static str> {
    if current["interactionMode"] == PLAN {
        return Some(PLAN);
    }
    let chosen = running.or(current["permissionMode"].as_str())?;
    if chosen == "own" {
        own_mode(current["reportedPermissionMode"].as_str()?)
    } else {
        ours(chosen)
    }
}

fn ours(theirs: &str) -> Option<&'static str> {
    MODES.iter().find(|(_, known)| *known == theirs).map(|(ours, _)| *ours)
}

/// 照 Agent 自己的設定時,Orca 原樣轉交 Agent 回報的名稱。
fn own_mode(reported: &str) -> Option<&'static str> {
    match reported {
        "default" => Some("normal"),
        "dontAsk" => Some("dontAsk"),
        PLAN => Some(PLAN),
        reported => MODES
            .iter()
            .find(|(known, _)| *known == reported)
            .map(|(known, _)| *known)
            .or_else(|| ours(reported)),
    }
}

fn known(value: &str) -> AgentControlValue {
    AgentControlValue {
        state: "known".to_owned(),
        value: Some(value.to_owned()),
        display: None,
        source: None,
    }
}

fn unknown() -> AgentControlValue {
    without_value("unknown")
}

fn unsupported() -> AgentControlValue {
    without_value("unsupported")
}

fn without_value(state: &str) -> AgentControlValue {
    AgentControlValue {
        state: state.to_owned(),
        value: None,
        display: None,
        source: None,
    }
}

pub(super) async fn switch(
    calls: &OrcaCalls,
    session_id: &str,
    control: AgentSwitchControl,
    value: &str,
    key: &str,
    running: impl Fn() -> Option<String>,
) -> Result<SwitchEnd, ActFailure> {
    let picks: Vec<(&str, &str)> = match control {
        AgentSwitchControl::Model => vec![("model", value)],
        AgentSwitchControl::Effort => vec![("effort", value)],
        AgentSwitchControl::PermissionMode if value == PLAN => vec![("interactionMode", PLAN)],
        AgentSwitchControl::PermissionMode => {
            let (_, theirs) = MODES.iter().find(|(ours, _)| *ours == value).ok_or(ActFailure::Unsupported)?;
            let is_planning = read(calls, session_id).await?["current"]["interactionMode"] == PLAN;
            let leaving = is_planning.then_some(("interactionMode", "default"));
            [("permissionMode", *theirs)].into_iter().chain(leaving).collect()
        }
        AgentSwitchControl::Ultracode | AgentSwitchControl::Unrecognized => return Err(ActFailure::Unsupported),
    };
    for (index, (option, value)) in picks.iter().enumerate() {
        let fields = json!({ "key": option, "value": value });
        match mutate(calls, "agentSession.setOption", session_id, fields, &format!("{key}:{option}")).await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(SwitchEnd::Unproven),
            Err(_) if index > 0 => return Ok(SwitchEnd::Unproven),
            Err(failure) => return Err(failure),
        }
    }
    let [(option, value)] = picks[..] else { return Ok(SwitchEnd::NextTurn) };
    if option == "interactionMode" {
        return Ok(SwitchEnd::NextTurn);
    }
    for attempt in 0..CHECKS {
        if attempt > 0 {
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
        let is_in_effect = if option == "permissionMode" {
            running().as_deref() == Some(value)
        } else {
            read(calls, session_id)
                .await
                .is_ok_and(|options| is_confirmed(&options["current"], option, value))
        };
        if is_in_effect {
            return Ok(SwitchEnd::InEffect);
        }
    }
    Ok(SwitchEnd::NextTurn)
}

fn is_confirmed(current: &Value, option: &str, value: &str) -> bool {
    current[option] == value
        && current["confirmed"]
            .as_array()
            .is_some_and(|confirmed| confirmed.iter().any(|known| known == option))
}
