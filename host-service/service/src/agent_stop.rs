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

use crate::agent_controls_switch::LivePane;
use crate::agent_kind::AgentKind;
use crate::agent_pane::Pane;
use crate::agent_source::{AWAITS_ANSWER, ActFailure, ActResult, Outcome};
use crate::claude_composer;
use crate::connection::{error, guard_error, herdr_error, telling_reach};
use crate::herdr_client::HerdrFailure;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::pane_guard;
use crate::protocol::{
    AgentStatus, AgentStop, AgentStopOutcome, AgentStopResult, AgentStopTarget, AgentsPaneRowState, ErrorCode, ServerMessage, StructuredReadingState,
};
use crate::screen_agents::{agents_pane, clean_lines, indented_lines, is_pane_header};
use crate::screen_preview::is_spinner_like;

/// 送鍵後最多讀幾次畫面確認(每次之間 `pause`)。
const WAIT_ATTEMPTS: usize = 8;
/// 第一次 `ctrl+x ctrl+k` 後最多讀幾次找確認提示;提示約 3 秒就失效,不能等太久。
const HINT_ATTEMPTS: usize = 6;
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

impl From<Report> for ActResult {
    fn from(report: Report) -> Self {
        let refused = |reason: &str| Err(ActFailure::Refused(reason.to_owned()));
        match report.outcome {
            AgentStopOutcome::Stopped => Ok(Outcome::Confirmed),
            AgentStopOutcome::NotStopped => Ok(Outcome::Unproven),
            AgentStopOutcome::Unsupported => Err(ActFailure::Unsupported),
            AgentStopOutcome::Blocked => refused(AWAITS_ANSWER),
            AgentStopOutcome::Unreadable => refused("the screen could not be read"),
            _ => refused("no turn is running"),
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

/// 讀畫面;沒有輸入框(對話框、全畫面面板)或窗格欄位看不懂是 `None`。
fn activity(screen: &str) -> Option<Activity> {
    let lines = clean_lines(screen);
    let (top, bottom) = claude_composer::rows(&indented_lines(screen))?;
    // bash 模式:Esc 只會離開 bash 模式、頁尾也看不到背景 shell,當成讀不懂。
    if claude_composer::is_shell_prompt(&lines[top + 1]) {
        return None;
    }
    let status = status_line(screen, &lines[..top]);
    let below = &lines[bottom + 1..];
    let footer = &below[..below.iter().position(|line| is_pane_header(line)).unwrap_or(below.len())];
    let main_running = footer.iter().any(|line| line.contains(RUNNING_FOOTER)) || status.is_some_and(|line| is_spinner_like(line) && line.contains('…'));
    let pane = agents_pane(screen);
    let agents = match pane.state {
        StructuredReadingState::Found => {
            let running = pane.rows.iter().flatten().filter(|row| row.state == AgentsPaneRowState::Running).count();
            i64::try_from(running).unwrap_or(i64::MAX).saturating_add(pane.hidden_count.unwrap_or(0))
        }
        StructuredReadingState::None => status.and_then(waiting_agents).unwrap_or(0),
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

/// 輸入框上方的狀態列:由下往上第一個頂格的行。縮排的行(提示、工具輸出、回覆的續行)與排隊中的訊息(`❯`)不算,
/// 更上面的歷史訊息就算以轉圈符號開頭、含「…」也不是狀態列。
fn status_line<'a>(screen: &str, above: &'a [String]) -> Option<&'a str> {
    let indented: Vec<bool> = screen.split('\n').take(above.len()).map(|line| line.starts_with(char::is_whitespace)).collect();
    above
        .iter()
        .zip(indented)
        .rev()
        .find(|(line, indented)| !line.is_empty() && !indented && !line.starts_with('❯'))
        .map(|(line, _)| line.as_str())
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

#[derive(Debug)]
pub(crate) enum StopFailure {
    NoAgent,
    Herdr {
        method: &'static str,
        failure: HerdrFailure,
        may_have_reached: Option<bool>,
    },
}

pub(crate) async fn stop_in_pane(state: &HerdrState, pane_id: &str, target: AgentStopTarget) -> Result<Report, StopFailure> {
    let snapshot = state.snapshot().await.map_err(|failure| StopFailure::Herdr {
        method: SNAPSHOT_METHOD,
        failure,
        may_have_reached: Some(false),
    })?;
    let entry = snapshot.agent(pane_id).ok_or(StopFailure::NoAgent)?;
    let status = entry.agent_status.unwrap_or(AgentStatus::Unknown);
    let Some(agent) = entry.agent.as_deref().and_then(AgentKind::from_herdr) else {
        return Ok(Report::without_counts(AgentStopOutcome::Unsupported));
    };
    let mut pane = LivePane::new(state.client(), pane_id);
    let report = stop(&mut pane, agent, status, target).await;
    if let Some((method, failure)) = pane.failure {
        return Err(StopFailure::Herdr {
            method,
            failure,
            may_have_reached: pane.reach.0,
        });
    }
    if matches!(report.outcome, AgentStopOutcome::NotStopped | AgentStopOutcome::Unreadable) {
        note_unknown(Interpretation::AgentStop { agent: agent.herdr_name() }, None);
    }
    Ok(report)
}

/// `agent.stop`。
pub(crate) async fn handle(state: &HerdrState, request: AgentStop) -> ServerMessage {
    let target = request.target;
    if target == AgentStopTarget::Unrecognized {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "unknown target");
    }
    if let Err(failure) = pane_guard::check(state, &request.pane_id, request.expected_session.as_deref(), None).await {
        return guard_error(request.request_id, failure);
    }
    let report = match stop_in_pane(state, &request.pane_id, target).await {
        Ok(report) => report,
        Err(StopFailure::NoAgent) => return error(Some(request.request_id), ErrorCode::HerdrError, "pane has no agent"),
        Err(StopFailure::Herdr {
            method,
            failure,
            may_have_reached,
        }) => return telling_reach(herdr_error(request.request_id, method, failure), may_have_reached),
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
