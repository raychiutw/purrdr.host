//! `agent.stop`(raychiutw/purrdr.host#429、purrdr.ios#1577):由主機停止 Claude Code 目前這一輪,或停掉背景子代理。
//!
//! 主回合結束、只剩背景子代理時 herdr 仍回報 working,app 送 Esc 停不到任何東西。這裡自己讀畫面判斷、送鍵、確認:
//! - **主回合在跑**:頁尾有 `esc to interrupt`,或輸入框上方有 `…` 的 spinner 行。
//! - **背景子代理**:窗格裡執行中的列(含 `↓ N more`);沒有窗格時看輸入框上方的 `Waiting for N background agent`。
//! - **背景指令**(run_in_background 的 shell):頁尾的 `N shell`。`ctrl+x ctrl+k` 停不掉它們,只回報個數。
//!
//! 保守原則:判不出來就不送鍵。herdr 說 working 但畫面上找不到任何解釋(面板蓋住、畫面太窄截斷)是 `unreadable`;
//! Agent 在等回覆時一律不送(Esc、ctrl+x 會回答或取消對話框)。
//! 停背景子代理要按兩次 `ctrl+x ctrl+k`,第一次之後約 3 秒內有效:看到確認提示立刻送第二次,沒看到就不送。
//! 主回合的 Esc 只送一次:閒置時連按兩次會打開回到先前訊息的選單。
//!
//! 不碰 herdr:送鍵與讀畫面經 [`Pane`],案例表在 `protocol/agent-stop-cases.json`(Claude Code 2.1.355 真實錄製)。

use crate::agent_controls_switch::{LivePane, Pane};
use crate::agent_kind::AgentKind;
use crate::connection::{error, guard_error, herdr_error};
use crate::herdr_client::HerdrClient;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::pane_guard;
use crate::protocol::{
    AgentStatus, AgentStop, AgentStopOutcome, AgentStopResult, AgentStopTarget, AgentsPaneRowState, ErrorCode, ServerMessage, StructuredReadingState,
};
use crate::screen_agents::{agents_pane, clean_lines, is_pane_header, is_prompt};
use crate::screen_preview::is_spinner_like;

/// 送鍵後最多讀幾次畫面確認(每次之間 `pause`)。
const WAIT_ATTEMPTS: usize = 8;
/// 第一次 `ctrl+x ctrl+k` 後最多讀幾次找確認提示;提示約 3 秒就失效,不能等太久。
const HINT_ATTEMPTS: usize = 6;
/// spinner 與等待行只看輸入框上方這幾個非空行,更上面是對話歷史。
const STATUS_WINDOW: usize = 6;
const RUNNING_FOOTER: &str = "esc to interrupt";
const KILL_HINT: &str = "ctrl+x ctrl+k again to stop background agents";
const KILL_KEYS: [&str; 2] = ["ctrl+x", "ctrl+k"];

/// 停止的結果。兩個個數是最後一次讀得出的畫面看到、還在跑的數量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Report {
    pub outcome: AgentStopOutcome,
    pub background_agents: Option<i64>,
    pub background_shells: Option<i64>,
}

impl Report {
    fn without_counts(outcome: AgentStopOutcome) -> Self {
        Report {
            outcome,
            background_agents: None,
            background_shells: None,
        }
    }

    fn with(outcome: AgentStopOutcome, activity: Activity) -> Self {
        Report {
            outcome,
            background_agents: Some(activity.agents),
            background_shells: Some(activity.shells),
        }
    }
}

/// 畫面上正在跑的東西。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Activity {
    main_running: bool,
    agents: i64,
    shells: i64,
}

/// 輸入框的分隔線:至少 10 個 `─` 開頭、`─` 結尾(上緣可能嵌著 ultracode 或分支標題)。
fn is_composer_rule(line: &str) -> bool {
    line.starts_with("──────────") && line.ends_with('─')
}

/// 最下面的輸入框(上分隔線、`❯` 起頭的輸入、下分隔線;草稿可以多行)的上下緣行號。
fn composer(lines: &[String]) -> Option<(usize, usize)> {
    let rules: Vec<usize> = (0..lines.len()).filter(|&index| is_composer_rule(&lines[index])).collect();
    rules
        .windows(2)
        .rev()
        .map(|pair| (pair[0], pair[1]))
        .find(|&(top, bottom)| bottom > top + 1 && is_prompt(&lines[top + 1]))
}

/// 讀畫面;沒有輸入框(對話框、全畫面面板)或窗格欄位看不懂是 `None`。
fn activity(screen: &str) -> Option<Activity> {
    let lines = clean_lines(screen);
    let (top, bottom) = composer(&lines)?;
    let above: Vec<&str> = lines[..top]
        .iter()
        .rev()
        .map(String::as_str)
        .filter(|line| !line.is_empty())
        .take(STATUS_WINDOW)
        .collect();
    let below = &lines[bottom + 1..];
    let footer = &below[..below.iter().position(|line| is_pane_header(line)).unwrap_or(below.len())];
    let main_running = footer.iter().any(|line| line.contains(RUNNING_FOOTER)) || above.iter().any(|line| is_spinner_like(line) && line.contains('…'));
    let pane = agents_pane(screen);
    let agents = match pane.state {
        StructuredReadingState::Found => {
            let running = pane.rows.iter().flatten().filter(|row| row.state == AgentsPaneRowState::Running).count();
            i64::try_from(running).unwrap_or(i64::MAX).saturating_add(pane.hidden_count.unwrap_or(0))
        }
        StructuredReadingState::None => above.iter().find_map(|line| waiting_agents(line)).unwrap_or(0),
        _ => return None,
    };
    let segments = || footer.iter().flat_map(|line| line.split('·')).map(str::trim);
    let shells = segments()
        .find_map(|segment| counted(segment, "shell"))
        .or_else(|| {
            segments()
                .find_map(|segment| counted(segment, "background task"))
                .map(|tasks| (tasks - agents).max(0))
        })
        .unwrap_or(0);
    Some(Activity { main_running, agents, shells })
}

/// `<N> <單位>`(單複數)整段 → N。
fn counted(segment: &str, unit: &str) -> Option<i64> {
    let (count, rest) = segment.split_once(' ')?;
    (rest.strip_suffix('s').unwrap_or(rest) == unit).then(|| count.parse().ok()).flatten()
}

/// `✻ Waiting for 2 background agents to finish` → 2。
fn waiting_agents(line: &str) -> Option<i64> {
    let (_, rest) = line.split_once("Waiting for ")?;
    let (count, rest) = rest.split_once(' ')?;
    rest.starts_with("background agent").then(|| count.parse().ok()).flatten()
}

async fn read(pane: &mut impl Pane) -> Option<Activity> {
    pane.screen().await.and_then(|screen| activity(&screen))
}

/// 一直讀到 `stopped` 成立;回 `Ok(那次的畫面)`,或 `Err(最後一次讀得出的畫面)`。
async fn wait_until(pane: &mut impl Pane, mut last: Activity, stopped: impl Fn(&Activity) -> bool) -> Result<Activity, Activity> {
    for _ in 0..WAIT_ATTEMPTS {
        pane.pause().await;
        if let Some(seen) = read(pane).await {
            if stopped(&seen) {
                return Ok(seen);
            }
            last = seen;
        }
    }
    Err(last)
}

/// 做一次停止。
pub(crate) async fn stop(pane: &mut impl Pane, agent: AgentKind, status: AgentStatus, target: AgentStopTarget) -> Report {
    if !agent.screen_read().stop {
        return Report::without_counts(AgentStopOutcome::Unsupported);
    }
    if status == AgentStatus::Blocked {
        return Report::without_counts(AgentStopOutcome::Blocked);
    }
    let Some(seen) = read(pane).await else {
        return Report::without_counts(AgentStopOutcome::Unreadable);
    };
    // herdr 說在工作、畫面上卻找不到是什麼在跑:判不出來,不能回「沒有東西可停」。
    let unexplained = status == AgentStatus::Working && !seen.main_running && seen.agents == 0;
    match target {
        AgentStopTarget::Turn if seen.main_running => stop_turn(pane, seen).await,
        AgentStopTarget::Turn if seen.agents > 0 => Report::with(AgentStopOutcome::BackgroundOnly, seen),
        AgentStopTarget::Background if seen.agents > 0 => stop_background(pane, seen).await,
        _ if unexplained => Report::without_counts(AgentStopOutcome::Unreadable),
        _ => Report::with(AgentStopOutcome::NothingRunning, seen),
    }
}

async fn stop_turn(pane: &mut impl Pane, seen: Activity) -> Report {
    if !pane.send_keys(&["esc"]).await {
        return Report::with(AgentStopOutcome::NotStopped, seen);
    }
    match wait_until(pane, seen, |activity| !activity.main_running).await {
        Ok(after) => Report::with(AgentStopOutcome::Stopped, after),
        Err(last) => Report::with(AgentStopOutcome::NotStopped, last),
    }
}

async fn stop_background(pane: &mut impl Pane, mut seen: Activity) -> Report {
    if !pane.send_keys(&KILL_KEYS).await {
        return Report::with(AgentStopOutcome::NotStopped, seen);
    }
    let mut hinted = false;
    for _ in 0..HINT_ATTEMPTS {
        pane.pause().await;
        let Some(screen) = pane.screen().await else { continue };
        if let Some(activity) = activity(&screen) {
            seen = activity;
        }
        if clean_lines(&screen).iter().any(|line| line.contains(KILL_HINT)) {
            hinted = true;
            break;
        }
    }
    if !hinted || !pane.send_keys(&KILL_KEYS).await {
        return Report::with(AgentStopOutcome::NotStopped, seen);
    }
    match wait_until(pane, seen, |activity| activity.agents == 0).await {
        Ok(after) => Report::with(AgentStopOutcome::Stopped, after),
        Err(last) => Report::with(AgentStopOutcome::NotStopped, last),
    }
}

/// `agent.stop`。
pub(crate) async fn handle(herdr: &HerdrClient, state: &HerdrState, request: AgentStop) -> ServerMessage {
    let target = request.target;
    if target == AgentStopTarget::Unrecognized {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "unknown target");
    }
    if let Err(failure) = pane_guard::check(state, &request.pane_id, request.expected_session.as_deref(), None).await {
        return guard_error(request.request_id, failure);
    }
    let snapshot = match state.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(failure) => return herdr_error(request.request_id, SNAPSHOT_METHOD, failure),
    };
    let Some(entry) = snapshot["snapshot"]["agents"]
        .as_array()
        .and_then(|agents| agents.iter().find(|agent| agent["pane_id"] == request.pane_id.as_str()))
    else {
        return error(Some(request.request_id), ErrorCode::HerdrError, "pane has no agent");
    };
    let status = serde_json::from_value(entry["agent_status"].clone()).unwrap_or(AgentStatus::Unknown);
    let report = match entry["agent"].as_str().and_then(AgentKind::from_herdr) {
        None => Report::without_counts(AgentStopOutcome::Unsupported),
        Some(agent) => {
            let mut pane = LivePane::new(herdr, &request.pane_id);
            let report = stop(&mut pane, agent, status, target).await;
            if let Some((method, failure)) = pane.failure {
                return herdr_error(request.request_id, method, failure);
            }
            if matches!(report.outcome, AgentStopOutcome::NotStopped | AgentStopOutcome::Unreadable) {
                note_unknown(Interpretation::AgentStop { agent: agent.herdr_name() }, None);
            }
            report
        }
    };
    ServerMessage::AgentStopResult(AgentStopResult {
        request_id: request.request_id,
        target,
        outcome: report.outcome,
        background_agents: report.background_agents,
        background_shells: report.background_shells,
    })
}

#[cfg(test)]
mod tests;
