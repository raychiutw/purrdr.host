//! workflow 進度解析(raychiutw/purrdr.host#162)。規則與 app 的 `WorkflowRun.parse` 相同，兩端共用 `protocol/workflow-cases.json`。
//! 認不得的內容回 `None`,不猜。

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::protocol::{TranscriptWorkflowKind, WorkflowAgent, WorkflowAgentState, WorkflowPhase, WorkflowRun};
use crate::workflow_script::declared_phases;

/// journal 裡認得的行種類;一行都沒有就是認不得。
const JOURNAL_TYPES: [&str; 3] = ["launched", "started", "result"];

/// 解析 run 檔或 journal 的原樣文字;認不得回 `None`。
pub fn parse(source: TranscriptWorkflowKind, content: &str) -> Option<WorkflowRun> {
    match source {
        TranscriptWorkflowKind::Run => parse_run_file(content),
        TranscriptWorkflowKind::Journal => parse_journal(content),
        TranscriptWorkflowKind::Unrecognized => None,
    }
}

/// 補上是第幾個階段與總數。總數看腳本宣告的;執行中是已經開始的階段裡宣告順序最後的那一個,有沒宣告過的就不知道。
pub fn with_phase_position(mut run: WorkflowRun, script: Option<&str>) -> WorkflowRun {
    let Some(declared) = script.and_then(declared_phases) else {
        return run;
    };
    let position = |phase: &WorkflowPhase| declared.iter().position(|title| *title == phase.title);
    let started: Option<Vec<usize>> = run.phases.iter().map(position).collect();
    let current = started.filter(|_| run.is_running).and_then(|started| started.into_iter().max());
    run.current_phase = current.and_then(|current| i64::try_from(current + 1).ok());
    run.phase_count = i64::try_from(declared.len()).ok();
    run
}

/// run 檔(寬鬆解析):不是完整的 JSON 物件(例如寫一半)就是認不得。
fn parse_run_file(content: &str) -> Option<WorkflowRun> {
    let Value::Object(object) = serde_json::from_str::<Value>(content).ok()? else {
        return None;
    };
    let status = object.get("status").and_then(Value::as_str).map(str::to_lowercase);
    let mut phases: Vec<WorkflowPhase> = objects(object.get("phases"))
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(index, phase)| WorkflowPhase {
            title: string(phase.get("title")).unwrap_or_else(|| default_phase_title(index as i64)),
            detail: string(phase.get("detail")),
            agents: Vec::new(),
        })
        .collect();
    let mut phase_position: HashMap<i64, usize> = (0..phases.len()).map(|index| (index as i64, index)).collect();

    for entry in objects(object.get("workflowProgress")).unwrap_or_default() {
        match entry.get("type").and_then(Value::as_str) {
            Some("workflow_phase") => {
                let Some(index) = integer(entry.get("index")) else {
                    continue;
                };
                if phase_position.contains_key(&index) {
                    continue;
                }
                phases.push(WorkflowPhase {
                    title: string(entry.get("title")).unwrap_or_else(|| default_phase_title(index)),
                    detail: None,
                    agents: Vec::new(),
                });
                phase_position.insert(index, phases.len() - 1);
            }
            Some("workflow_agent") => {
                let phase_index = integer(entry.get("phaseIndex")).unwrap_or(0);
                let position = *phase_position.entry(phase_index).or_insert_with(|| {
                    phases.push(WorkflowPhase {
                        title: string(entry.get("phaseTitle")).unwrap_or_else(|| default_phase_title(phase_index)),
                        detail: None,
                        agents: Vec::new(),
                    });
                    phases.len() - 1
                });
                let activity = [string(entry.get("lastToolName")), string(entry.get("lastToolSummary"))]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                phases[position].agents.push(WorkflowAgent {
                    agent_id: string(entry.get("agentId")),
                    label: string(entry.get("label")).unwrap_or_else(|| "Agent".to_owned()),
                    model: string(entry.get("model")),
                    state: agent_state(entry.get("state").and_then(Value::as_str)),
                    duration_ms: integer(entry.get("durationMs")),
                    tokens: integer(entry.get("tokens")),
                    tool_calls: integer(entry.get("toolCalls")),
                    activity: (!activity.is_empty()).then_some(activity),
                    result_preview: string(entry.get("resultPreview")),
                    error: string(entry.get("error")),
                });
            }
            _ => {}
        }
    }

    Some(WorkflowRun {
        name: string(object.get("workflowName")),
        summary: string(object.get("summary")),
        is_running: status.is_none_or(|status| ["running", "pending", "queued", "started"].contains(&status.as_str())),
        phases,
        logs: strings(object.get("logs")).unwrap_or_default(),
        duration_ms: integer(object.get("durationMs")),
        agent_count: integer(object.get("agentCount")),
        total_tokens: integer(object.get("totalTokens")),
        current_phase: None,
        phase_count: None,
    })
}

/// journal(執行中持續附加):phase 依首次出現順序分組;有 result 即完成(有 error 失敗),其他執行中。
/// 看不懂的行(撕裂的最後一行)略過;有內容卻一行都不認得就是認不得。
fn parse_journal(content: &str) -> Option<WorkflowRun> {
    let mut phases: Vec<WorkflowPhase> = Vec::new();
    let mut location: HashMap<String, (usize, usize)> = HashMap::new();
    let mut has_content = false;
    let mut recognized = false;
    for line in content.split('\n').filter(|line| !line.is_empty()) {
        has_content = true;
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = object.get("type").and_then(Value::as_str);
        recognized |= kind.is_some_and(|kind| JOURNAL_TYPES.contains(&kind));
        let Some(agent_id) = string(object.get("agentId")) else {
            continue;
        };
        match kind {
            Some("started") => {
                if location.contains_key(&agent_id) {
                    continue;
                }
                let title = string(object.get("phase")).unwrap_or_else(|| "Agents".to_owned());
                let phase = phases.iter().position(|phase| phase.title == title).unwrap_or_else(|| {
                    phases.push(WorkflowPhase {
                        title,
                        detail: None,
                        agents: Vec::new(),
                    });
                    phases.len() - 1
                });
                phases[phase].agents.push(WorkflowAgent {
                    agent_id: Some(agent_id.clone()),
                    label: string(object.get("label")).unwrap_or_else(|| "Agent".to_owned()),
                    model: None,
                    state: WorkflowAgentState::Running,
                    duration_ms: None,
                    tokens: None,
                    tool_calls: None,
                    activity: None,
                    result_preview: None,
                    error: None,
                });
                location.insert(agent_id, (phase, phases[phase].agents.len() - 1));
            }
            Some("result") => {
                let Some(&(phase, agent)) = location.get(&agent_id) else {
                    continue;
                };
                let target = &mut phases[phase].agents[agent];
                if let Some(error) = string(object.get("error")).filter(|error| !error.is_empty()) {
                    target.state = WorkflowAgentState::Failed;
                    target.error = Some(error);
                } else {
                    target.state = WorkflowAgentState::Completed;
                    target.result_preview = string(object.get("result"));
                }
            }
            _ => {}
        }
    }
    if has_content && !recognized {
        return None;
    }
    Some(WorkflowRun {
        name: None,
        summary: None,
        is_running: true,
        phases,
        logs: Vec::new(),
        duration_ms: None,
        agent_count: None,
        total_tokens: None,
        current_phase: None,
        phase_count: None,
    })
}

/// done／completed／cached 完成,error／failed／killed 失敗,其他執行中。
fn agent_state(state: Option<&str>) -> WorkflowAgentState {
    match state.map(str::to_lowercase).as_deref() {
        Some("done" | "completed" | "cached") => WorkflowAgentState::Completed,
        Some("error" | "failed" | "killed") => WorkflowAgentState::Failed,
        _ => WorkflowAgentState::Running,
    }
}

fn default_phase_title(index: i64) -> String {
    format!("Phase {}", index.saturating_add(1))
}

fn string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

/// 數字取整數部分;字串、布林、null 不算數字。
fn integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_number()?;
    number.as_i64().or_else(|| number.as_f64().map(|float| float as i64))
}

/// 陣列裡每個元素都是物件才算;有一個不是就整個當作沒有。
fn objects(value: Option<&Value>) -> Option<Vec<&Map<String, Value>>> {
    value?.as_array()?.iter().map(Value::as_object).collect()
}

/// 陣列裡每個元素都是字串才算;有一個不是就整個當作沒有。
fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_array()?.iter().map(|item| item.as_str().map(str::to_owned)).collect()
}
