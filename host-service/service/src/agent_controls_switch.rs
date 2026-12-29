//! `agent.controls.switch`(raychiutw/purrdr.host#345、purrdr.ios#1401):由主機切換一個 Pane 的模型、effort、權限模式。
//!
//! 取代 app 自己送 `/model`、`/effort`、Shift+Tab 再讀畫面驗證。三件事都沿用 `agent.controls` 同一套:
//! - 能不能切、可選項:`agent_controls::can_switch` 與 `resolve` 回報的 `permission_mode_options`、`effort_options`;
//! - 切換後的確認:用 `resolve` 讀畫面(權限模式),或讀指令的輸出行(`Set model to …`、`Set effort level to …`);
//! - 看不懂就回 `not_applied` 並記判讀診斷(只記 Agent 種類、版本與哪一項,不記內容)。
//!
//! 順序與驗證規則(從 app 的 `AgentControlSwitcher` 搬來):
//! - 權限模式:Shift+Tab 輪替到目標,每次按完等 0.3 秒再讀畫面,最多 6 次;輪替一圈回到看過的模式就停(`mode_not_in_cycle`)。
//! - 模型:送 `/model`、在面板上移動游標、按 `s`(只用在這個 session;永不送數字)、必要時答「Switch model?」確認。
//! - effort:送 `/effort`、在滑桿上移動、按 `s`。
//!   確認鍵刻意用 `s`(只用於這個 session),與 app 原本按 Enter(存成預設)不同:由手機切換不該悄悄改掉主機上的預設。
//!
//! `switched` 一律代表已確認:權限模式讀畫面標示,模型與 effort 讀指令的輸出行(含「已經是目標」的 `Kept model as …`),
//! 讀不到確認回 `not_applied`。「不能切」的拒絕不送鍵;唯一例外是面板上找不到該模型或該級時,已送開面板指令並按 Esc 取消。
//!
//! 不碰 herdr:實際送鍵與讀畫面經 [`Pane`],案例表在 `protocol/agent-controls-switch-cases.json`。

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::agent_controls::{self, ControlSource, ControlState, ControlValue, Controls, Gathered, Inputs, can_switch, resolve, switch_needs_idle};
use crate::agent_kind::AgentKind;
use crate::agent_pane::Pane;
use crate::claude_composer;
use crate::connection::{guard_error, herdr_error, telling_reach};
use crate::conversation::{CommandOutput, parse_command_output};
use crate::herdr_client::{HerdrClient, HerdrFailure, Reach};
use crate::herdr_state::HerdrState;
use crate::http::blocking;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::pane_guard;
use crate::protocol::{AgentControlsSwitch, AgentControlsSwitchResult, AgentStatus, AgentSwitchControl, AgentSwitchOutcome, AgentSwitchReason, ServerMessage};
use crate::switch_observations::{self, Current, SwitchObservations};
use crate::transcript::TranscriptEnvironment;

/// 切換後最多送幾次 Shift+Tab(輪替最長 5 格,多留 1 次容錯)。
const MAXIMUM_SWITCH_ATTEMPTS: usize = 6;
/// Antigravity 的畫面可能還沒重畫:讀到的模式沒變時最多再讀幾次才再按。
const STALE_REREADS: usize = 2;
/// 等面板、確認訊息出現時最多讀幾次(每次之間 `pause`)。
pub(crate) const WAIT_ATTEMPTS: usize = 8;
/// 模型名稱的長度上限(畫面上的名稱都短;更長的一定不是模型)。
const MAXIMUM_MODEL_LENGTH: usize = 80;

/// 切換的結果。`verified` 是畫面確認的值(只有 `Switched` 有),結果的狀態以它為準(對話紀錄要等下一輪才寫入)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    pub outcome: AgentSwitchOutcome,
    pub reason: Option<AgentSwitchReason>,
    pub verified: Option<String>,
}

impl Report {
    fn switched(value: &str) -> Self {
        Report {
            outcome: AgentSwitchOutcome::Switched,
            reason: None,
            verified: Some(value.to_owned()),
        }
    }

    pub(crate) fn refused(outcome: AgentSwitchOutcome, reason: AgentSwitchReason) -> Self {
        Report {
            outcome,
            reason: Some(reason),
            verified: None,
        }
    }

    pub(crate) fn not_applied(reason: AgentSwitchReason) -> Self {
        Self::refused(AgentSwitchOutcome::NotApplied, reason)
    }

    /// 狀態就是切換前讀到的,不必重讀。
    pub(crate) fn leaves_things_alone(&self) -> bool {
        matches!(self.outcome, AgentSwitchOutcome::Unsupported | AgentSwitchOutcome::Busy)
    }

    /// 按了鍵卻沒確認到結果:要記判讀診斷(固定類別,不含內容)。
    pub(crate) fn needs_diagnostic(&self) -> bool {
        self.outcome == AgentSwitchOutcome::NotApplied
            && matches!(
                self.reason,
                Some(
                    AgentSwitchReason::ScreenUnreadable | AgentSwitchReason::PanelNotFound | AgentSwitchReason::NotReached | AgentSwitchReason::ModeNotInCycle
                )
            )
    }
}

/// 一次切換的輸入。
pub(crate) struct Request<'a> {
    pub agent: AgentKind,
    /// herdr 回報的 Agent 狀態。
    pub status: AgentStatus,
    pub control: AgentSwitchControl,
    pub value: &'a str,
    /// 切換前讀到的控制(可選項在這裡,與 `agent.controls` 同一份)。
    pub controls: &'a Controls,
}

/// 不必碰 Pane 就能決定的拒絕:Agent 沒有這項、目標不在可選項、Agent 現在不能切。
pub(crate) fn precheck(request: &Request) -> Result<(), Report> {
    if !can_switch(request.agent, request.control) {
        return Err(Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::AgentUnsupported));
    }
    let offered = match request.control {
        AgentSwitchControl::PermissionMode => request.controls.permission_mode_options.contains(&request.value),
        AgentSwitchControl::Effort => request.controls.effort_options.iter().any(|level| level == &request.value.to_ascii_lowercase()),
        AgentSwitchControl::Model => is_plausible_model(request.value),
        AgentSwitchControl::Ultracode => matches!(request.value, "on" | "off"),
        AgentSwitchControl::Unrecognized => false,
    };
    if !offered {
        return Err(Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered));
    }
    // 等你回覆時 Shift+Tab 變成「核准」、面板也不會出現;工作中能不能切看設定表(`switch_needs_idle`)。
    if request.status == AgentStatus::Blocked {
        return Err(Report::refused(AgentSwitchOutcome::Busy, AgentSwitchReason::WaitingForAnswer));
    }
    if request.status == AgentStatus::Working && switch_needs_idle(request.agent, request.control) {
        return Err(Report::refused(AgentSwitchOutcome::Busy, AgentSwitchReason::Working));
    }
    Ok(())
}

fn is_plausible_model(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= MAXIMUM_MODEL_LENGTH && !trimmed.chars().any(char::is_control)
}

/// 做一次切換。
pub(crate) async fn switch(pane: &mut impl Pane, request: &Request<'_>) -> Report {
    if let Err(report) = precheck(request) {
        return report;
    }
    let working = request.status == AgentStatus::Working;
    match request.control {
        AgentSwitchControl::PermissionMode => switch_permission_mode(pane, request).await,
        AgentSwitchControl::Effort => switch_effort(pane, request.value.trim(), working).await,
        AgentSwitchControl::Model => switch_model(pane, request.value.trim(), working).await,
        AgentSwitchControl::Ultracode => switch_ultracode(pane, request.value, working).await,
        AgentSwitchControl::Unrecognized => Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::AgentUnsupported),
    }
}

// MARK: - 權限模式

/// 只看畫面讀目前的權限模式(同 `agent.controls` 的 `resolve`,不帶對話紀錄:紀錄要等下一輪才寫入)。
fn screen_permission_mode(agent: AgentKind, screen: &str) -> Option<String> {
    resolve(&Inputs {
        agent: Some(agent),
        transcript: None,
        status_file: None,
        screen: Some(screen),
        model_catalog: None,
        observed: None,
    })
    .permission_mode
    .value
}

async fn switch_permission_mode(pane: &mut impl Pane, request: &Request<'_>) -> Report {
    let target = request.value;
    let read = |screen: Option<String>| screen.and_then(|screen| screen_permission_mode(request.agent, &screen));
    let Some(mut current) = read(pane.screen().await) else {
        return Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    };
    let mut visited: HashSet<String> = HashSet::from([current.clone()]);
    let mut attempts = 0;
    let mut readable = true;
    // 畫面看到模式變動過 = 按鍵有效、只是輪替裡沒有目標;從沒變過 = 按了沒生效。
    let mut moved = false;
    while current != target && attempts < MAXIMUM_SWITCH_ATTEMPTS {
        if !pane.send_keys(&["shift+tab"]).await {
            return Report::not_applied(AgentSwitchReason::NotReached);
        }
        attempts += 1;
        pane.pause().await;
        let Some(mut seen) = read(pane.screen().await) else {
            readable = false;
            break;
        };
        // Antigravity 的畫面可能還沒重畫(讀到的模式沒變):先再讀幾次,不要重複按而跳過目標。
        let mut rereads = 0;
        while request.agent == AgentKind::Antigravity && seen == current && rereads < STALE_REREADS {
            rereads += 1;
            pane.pause().await;
            match read(pane.screen().await) {
                Some(again) => seen = again,
                None => break,
            }
        }
        moved |= seen != current;
        let wrapped = seen != current && !visited.insert(seen.clone());
        current = seen;
        if wrapped && current != target {
            // 輪替繞了一圈回到看過的模式:目前的輪替裡沒有目標(與「按了沒生效」分開回報)。
            return Report::not_applied(AgentSwitchReason::ModeNotInCycle);
        }
    }
    if current == target {
        Report::switched(target)
    } else if readable {
        Report::not_applied(if moved {
            AgentSwitchReason::ModeNotInCycle
        } else {
            AgentSwitchReason::NotReached
        })
    } else {
        Report::not_applied(AgentSwitchReason::ScreenUnreadable)
    }
}

// MARK: - 模型與 effort(Claude Code 的面板)

/// Claude Code 的 slash 面板(從畫面解析;`/model` 的選項、`/effort` 的滑桿、「Switch model?」確認)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Panel {
    pub options: Vec<PanelOption>,
    /// 滑桿的層級名稱(小寫)與目前位置。
    pub slider: Option<(Vec<String>, Option<usize>)>,
    /// 提示行上的動作鍵(herdr 鍵名,例 `enter`、`s`、`esc`)。
    pub action_keys: Vec<String>,
    /// 提示行明寫 `enter to use this session only`。
    pub enter_is_session_only: bool,
    /// 畫面有「Switch model?」。
    pub is_switch_confirmation: bool,
    /// 畫面有「Select model」(`/model` 的面板)。
    pub is_model_picker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelOption {
    pub label: String,
    pub is_current: bool,
    pub is_cursor: bool,
}

fn is_top_rule(line: &str) -> bool {
    line.trim().chars().take_while(|character| *character == '▔').count() >= 8
}

/// 預設版面(沒有 `tui: fullscreen`)的面板頂端是一條 `─`,和對話框、輸入框同一種線;只認得緊接著這些標題的。
const CLASSIC_PANEL_TITLES: [&str; 3] = ["Select model", "Effort", "Switch model?"];

fn is_classic_rule(line: &str) -> bool {
    line.starts_with("──────────")
}

/// 預設版面的面板內容:最後一條「下一個非空行是面板標題」的分隔線到下一條分隔線(工作中面板下面還有輸入框)之間。
fn classic_panel_body(lines: &[String]) -> Option<&[String]> {
    let top = (0..lines.len()).rev().find(|&index| {
        is_classic_rule(&lines[index])
            && lines[index + 1..]
                .iter()
                .find(|line| !line.is_empty())
                .is_some_and(|line| CLASSIC_PANEL_TITLES.contains(&line.trim()))
    })?;
    let body = &lines[top + 1..];
    let end = body.iter().position(|line| is_classic_rule(line)).unwrap_or(body.len());
    Some(&body[..end])
}

/// 面板:全螢幕版面是頂端 8 個以上 `▔` 之後,預設版面見 [`classic_panel_body`];沒有提示行時要有選項且沒有輸入框分隔
/// (「Switch model?」確認)。認不出回 `None`。
pub(crate) fn parse_panel(screen: &str) -> Option<Panel> {
    let lines: Vec<String> = strip_ansi(screen)
        .split('\n')
        .map(|line| line.replace('\r', "").replace('\t', "    ").trim_end().to_owned())
        .collect();
    let body = match lines.iter().rposition(|line| is_top_rule(line)) {
        Some(top) => &lines[top + 1..],
        None => classic_panel_body(&lines)?,
    };
    let hint = body.iter().rposition(|line| {
        // 提示列的大小寫隨版本變(2.1.349 是 `Esc to cancel`,2.1.352 起全小寫),不分大小寫比對。
        let lowered = line.to_ascii_lowercase();
        ["cancel", "close", "exit", "go back"]
            .iter()
            .any(|word| lowered.contains(&format!("esc to {word}")))
    });
    let content = hint.map_or(body, |hint| &body[..hint]);
    let options = parse_options(content);
    if hint.is_none() && (options.is_empty() || body.iter().any(|line| line.contains("────────"))) {
        return None;
    }
    let mut panel = Panel {
        options,
        is_switch_confirmation: body.iter().any(|line| line.contains("Switch model?")),
        is_model_picker: body.iter().any(|line| line.trim() == "Select model"),
        ..Panel::default()
    };
    if let Some(index) = content.iter().position(|line| line.contains('▲') && line.contains('─'))
        && let Some(levels) = content.get(index + 1)
    {
        panel.slider = Some(parse_slider(&content[index], levels));
    }
    panel.action_keys = hint.map(|hint| action_keys(&body[hint])).unwrap_or_default();
    panel.enter_is_session_only = hint.is_some_and(|hint| {
        body[hint]
            .split(" · ")
            .any(|segment| segment.trim().eq_ignore_ascii_case("enter to use this session only"))
    });
    Some(panel)
}

fn strip_ansi(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            if characters.peek() == Some(&'[') {
                characters.next();
                for next in characters.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
        } else {
            result.push(character);
        }
    }
    result
}

/// `[❯›↑↓] NN. 標籤  細節`;`✔`、`(current)` 標示目前值。
fn parse_options(lines: &[String]) -> Vec<PanelOption> {
    let mut options = Vec::new();
    for line in lines {
        let mut rest = line.trim_start();
        let mut is_cursor = false;
        if let Some(first) = rest.chars().next()
            && "❯›↑↓".contains(first)
        {
            is_cursor = first == '❯' || first == '›';
            rest = rest[first.len_utf8()..].trim_start();
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || digits > 2 || !rest[digits..].starts_with('.') {
            continue;
        }
        let after = rest[digits + 1..].trim();
        if after.is_empty() {
            continue;
        }
        let mut text = after.to_owned();
        let mut is_current = false;
        for marker in ["✔", "(current)"] {
            if text.contains(marker) {
                is_current = true;
                text = text.replace(marker, "");
            }
        }
        let label = text.split("  ").next().unwrap_or_default().trim().to_owned();
        if label.is_empty() {
            continue;
        }
        options.push(PanelOption { label, is_current, is_cursor });
    }
    options
}

/// `▲` 的欄位對到下一行的哪個層級名(落在名稱範圍內,否則取中心最近的);層級只取 `─` 軌道範圍內開始的字。
fn parse_slider(marker: &str, levels_line: &str) -> (Vec<String>, Option<usize>) {
    let marker: Vec<char> = marker.chars().collect();
    let column = marker.iter().position(|character| *character == '▲');
    let track = column.map(|column| {
        let mut start = column;
        while start > 0 && marker[start - 1] == '─' {
            start -= 1;
        }
        let mut end = column + 1;
        while end < marker.len() && marker[end] == '─' {
            end += 1;
        }
        start..end
    });
    let characters: Vec<char> = levels_line.chars().chain([' ']).collect();
    let mut levels: Vec<(String, usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (index, character) in characters.iter().enumerate() {
        if *character == ' ' {
            if let Some(begin) = start.take() {
                levels.push((characters[begin..index].iter().collect::<String>().to_ascii_lowercase(), begin, index));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(track) = &track {
        levels.retain(|level| track.contains(&level.1));
    }
    let current = column.and_then(|column| {
        levels
            .iter()
            .position(|level| level.1 <= column && column < level.2)
            .or_else(|| (0..levels.len()).min_by_key(|&index| (levels[index].1 + levels[index].2).abs_diff(2 * column)))
    });
    (levels.into_iter().map(|level| level.0).collect(), current)
}

/// 提示行(` · ` 分段,每段 `<Key> to|for <文字>`)上的按鍵;數字鍵永不收(數字會直接選定並存成預設)。
fn action_keys(line: &str) -> Vec<String> {
    line.split(" · ")
        .filter_map(|part| {
            let segment = part.trim();
            let (key, rest) = segment.split_once(' ')?;
            let rest = rest.trim_start();
            if !(rest.starts_with("to ") || rest.starts_with("for ")) {
                return None;
            }
            match key.to_ascii_lowercase().as_str() {
                "enter" | "return" => Some("enter".to_owned()),
                "esc" => Some("esc".to_owned()),
                "tab" => Some("tab".to_owned()),
                "space" => Some("space".to_owned()),
                _ => {
                    let mut characters = key.chars();
                    let letter = characters.next()?;
                    (characters.next().is_none() && letter.is_alphabetic()).then(|| letter.to_ascii_lowercase().to_string())
                }
            }
        })
        .collect()
}

/// 模型名稱的比對鍵:小寫、去 `[…]` 尾碼、去開頭的 `claude`、去尾端日期、非英數收成單一空白。
/// `claude-sonnet-5-5`、`Sonnet 5.5`、`sonnet 5.5` 都是 `sonnet 5 5`。
pub(crate) fn model_key(name: &str) -> String {
    let lowered = name.to_lowercase();
    let without_suffix = lowered.split('[').next().unwrap_or_default();
    let words: Vec<&str> = without_suffix
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let words = words.strip_prefix(&["claude"]).unwrap_or(&words);
    let words = match words.last() {
        Some(last) if last.len() == 8 && last.chars().all(|character| character.is_ascii_digit()) => &words[..words.len() - 1],
        _ => words,
    };
    words.join(" ")
}

/// 畫面上所有 `Set model to X …`／`Kept model as X`(`/model` 的本地輸出)的 (X, 是否 `for this session only`),依畫面由上到下;
/// 判讀與對話紀錄共用 `parse_command_output`。
pub(crate) fn model_outputs(screen: &str) -> Vec<(String, bool)> {
    output_lines(screen)
        .iter()
        .filter_map(|line| match parse_command_output(line)? {
            CommandOutput::Model { name, session_only } => Some((name, session_only)),
            _ => None,
        })
        .collect()
}

/// 畫面上所有指令本地輸出行(去 ANSI、去 `⎿` 前綴、去前後空白),依畫面由上到下。工作中的結果不寫 `⎿` 行,
/// 而是輸入框附近的通知:自成一行(去空白後照常認得),或靠右接在頁尾提示後面(另外拆出來)。
fn output_lines(screen: &str) -> Vec<String> {
    strip_ansi(screen)
        .lines()
        .flat_map(|line| {
            let line = line.trim().trim_start_matches('⎿').trim();
            std::iter::once(line).chain(footer_notification(line))
        })
        .map(str::to_owned)
        .collect()
}

/// 頁尾提示行右側、隔著一大段空白的通知。
fn footer_notification(line: &str) -> Option<&str> {
    let is_footer = line.starts_with('⏵')
        || line.starts_with('⏸')
        || ["esc to interrupt", "(shift+tab to cycle)", "? for shortcuts"]
            .iter()
            .any(|hint| line.contains(hint));
    let gap = is_footer.then(|| line.rfind("   ")).flatten()?;
    Some(line[gap..].trim())
}

/// 畫面上所有 `Set effort level to X (…)` 的 (X(小寫), 是否 `this session only`);判讀與對話紀錄共用 `parse_command_output`。
pub(crate) fn effort_outputs(screen: &str) -> Vec<(String, bool)> {
    output_lines(screen)
        .iter()
        .filter(|line| line.starts_with("Set effort level to "))
        .filter_map(|line| match parse_command_output(line)? {
            CommandOutput::Effort { level, session_only } => Some((level, session_only)),
            _ => None,
        })
        .collect()
}

/// 指令輸出的清單與切換前不同,才算這次的新輸出(舊的輸出還留在畫面上時不能當成這次的結果)。
fn new_last<T: Clone + PartialEq>(outputs: Vec<T>, baseline: &[T]) -> Option<T> {
    if outputs.as_slice() == baseline { None } else { outputs.last().cloned() }
}

/// 反覆讀畫面直到 `found` 認得(最多 `WAIT_ATTEMPTS` 次,之間 `pause`);沒讀到畫面或認不得回 `None`。
pub(crate) async fn wait_for<T>(pane: &mut impl Pane, found: impl Fn(&str) -> Option<T>) -> Option<T> {
    for attempt in 0..WAIT_ATTEMPTS {
        if attempt > 0 {
            pane.pause().await;
        }
        if let Some(value) = pane.screen().await.as_deref().and_then(&found) {
            return Some(value);
        }
    }
    None
}

/// 這個畫面上我們打開的面板(`/model`、`/effort`、「Switch model?」);權限對話框之類不算。
fn own_panel(screen: &str) -> Option<Panel> {
    parse_panel(screen).filter(|panel| panel.slider.is_some() || panel.is_switch_confirmation || panel.is_model_picker)
}

async fn composer_content(pane: &mut impl Pane) -> Option<Vec<String>> {
    pane.styled_screen().await.as_deref().and_then(claude_composer::content)
}

/// 打 slash 指令的唯一入口(模型、effort、Ultracode,工作中與閒置都走這裡;不加回音:先送字再送 Enter)。
///
/// **使用者的草稿絕不可被送出或弄髒**:打字前整個輸入框必須是空的(暗色提示不算),否則一個鍵都不送;打字後整個輸入框
/// 只有這個指令才按 Enter。期間使用者打了字時,只在自己打的字是結尾時刪掉它;分不出來就留著、不按 Enter,回 `input_not_empty`。
pub(crate) async fn send_command(pane: &mut impl Pane, command: &str) -> Result<(), Report> {
    let unreadable = || Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    let not_empty = || Report::not_applied(AgentSwitchReason::InputNotEmpty);
    let not_reached = || Report::not_applied(AgentSwitchReason::NotReached);
    if !composer_content(pane).await.ok_or_else(unreadable)?.is_empty() {
        return Err(not_empty());
    }
    if !pane.send_text(command).await {
        return Err(not_reached());
    }
    for _ in 0..WAIT_ATTEMPTS {
        pane.pause().await;
        let content = composer_content(pane).await.ok_or_else(unreadable)?;
        match content.as_slice() {
            // 畫面還沒重畫完。
            [] => {}
            [only] if only != command && command.starts_with(only.as_str()) => {}
            [only] if only == command => {
                return if pane.send_keys(&["enter"]).await { Ok(()) } else { Err(not_reached()) };
            }
            [.., last] => {
                if last.ends_with(command) {
                    pane.send_keys(&vec!["backspace"; command.chars().count()]).await;
                }
                return Err(not_empty());
            }
        }
    }
    Err(unreadable())
}

/// 取消面板。閒置時直接按 Esc。工作中(`working`)Esc 會中斷目前這一輪,只在認得出自己的面板時才按,之後只有讀到
/// **不一樣**的自己的面板(「Switch model?」退回模型面板)才再按:同一個畫面可能只是還沒重畫(#428)。
/// 面板可能晚一點才畫出來,沒看到時也等滿次數。
async fn cancel(pane: &mut impl Pane, working: bool) {
    if !working {
        pane.send_keys(&["esc"]).await;
        return;
    }
    let mut pressed_on: Option<Panel> = None;
    for _ in 0..WAIT_ATTEMPTS {
        match pane.screen().await.as_deref().map(own_panel) {
            Some(Some(panel)) if pressed_on.as_ref() != Some(&panel) => {
                if !pane.send_keys(&["esc"]).await {
                    return;
                }
                pressed_on = Some(panel);
            }
            Some(None) if pressed_on.is_some() => return,
            _ => {}
        }
        pane.pause().await;
    }
}

/// 面板的確認鍵:只有 `s`(只用在這個 session)。**沒有 `s` 不退回 Enter**:Enter 會把選擇存成使用者的新 session 預設,
/// 主機切換不能偷偷改使用者的預設,找不到就取消面板、回報失敗(#373)。
fn confirm_key(panel: &Panel) -> Option<&'static str> {
    panel.action_keys.iter().any(|key| key == "s").then_some("s")
}

async fn switch_effort(pane: &mut impl Pane, target: &str, working: bool) -> Report {
    let target = target.to_ascii_lowercase();
    if let Err(report) = send_command(pane, "/effort").await {
        return report;
    }
    let Some((panel, baseline)) = wait_for(pane, |screen| {
        parse_panel(screen)
            .filter(|panel| panel.slider.is_some())
            .map(|panel| (panel, effort_outputs(screen)))
    })
    .await
    else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::PanelNotFound);
    };
    let Some((levels, Some(current))) = panel.slider.clone() else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    };
    let Some(wanted) = levels.iter().position(|level| level == &target) else {
        // 面板上沒有這一級(目前模型不支援):已送 /effort 開了面板,按 Esc 取消,設定沒有改。
        cancel(pane, working).await;
        return Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered);
    };
    let mut panel = panel;
    if wanted != current {
        let keys = vec![if wanted < current { "left" } else { "right" }; wanted.abs_diff(current)];
        if !pane.send_keys(&keys).await {
            cancel(pane, working).await;
            return Report::not_applied(AgentSwitchReason::NotReached);
        }
        // 提示列隨滑桿位置變(2.1.356:停在 max 時只有 `enter`),重讀移到目標後的面板。
        match wait_for(pane, |screen| {
            parse_panel(screen).filter(|panel| matches!(panel.slider, Some((_, Some(at))) if at == wanted))
        })
        .await
        {
            Some(moved) => panel = moved,
            // 讀不到移動後的面板:只信移動前的 `s`,它的 Enter 宣告不算數。
            None => panel.enter_is_session_only = false,
        }
    }
    // `s`;沒有 `s` 時只有提示明寫 enter 也只用於這個 session 才按 Enter(否則 Enter 會存成預設)。
    let Some(confirm) = confirm_key(&panel).or(panel.enter_is_session_only.then_some("enter")) else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::ConfirmNotSessionOnly);
    };
    if !pane.send_keys(&[confirm]).await {
        return Report::not_applied(AgentSwitchReason::NotReached);
    }
    let confirmed = wait_for(pane, |screen| new_last(effort_outputs(screen), &baseline)).await;
    if confirmed.is_none() && working {
        cancel(pane, working).await;
    }
    match confirmed {
        // 只有 `(this session only)` 才算;`(saved as your default …)` 代表存進了使用者設定(副作用),當成失敗留診斷。
        Some((level, true)) if level == target => Report::switched(&target),
        Some(_) => Report::not_applied(AgentSwitchReason::NotReached),
        None => Report::not_applied(AgentSwitchReason::ScreenUnreadable),
    }
}

/// 畫面上所有 `/effort ultracode` 的本地輸出(錄製 2.1.349),依畫面由上到下:`on`、`off`、`unavailable`。
pub(crate) fn ultracode_outputs(screen: &str) -> Vec<String> {
    output_lines(screen)
        .iter()
        .filter_map(|line| match parse_command_output(line)? {
            CommandOutput::Ultracode(state) => Some(state.to_owned()),
            CommandOutput::UltracodeUnavailable => Some("unavailable".to_owned()),
            CommandOutput::Effort { .. } | CommandOutput::Model { .. } => None,
        })
        .collect()
}

/// 閒置時的確認:對話紀錄新增的指令輸出 > 狀態列 > 畫面上的新輸出行。只比畫面輸出行的話,舊的同一行捲走時看起來沒變。
async fn idle_ultracode_result(pane: &mut impl Pane, target: &str, baseline: &[String]) -> Option<String> {
    for attempt in 0..WAIT_ATTEMPTS {
        if attempt > 0 {
            pane.pause().await;
        }
        if let Some(recorded) = pane.recorded_ultracode().await {
            return Some(recorded);
        }
        let Some(screen) = pane.screen().await else {
            continue;
        };
        let shown = agent_controls::parse_claude_status_line(&screen).map(|status| if status.ultracode { "on" } else { "off" });
        if shown == Some(target) {
            return Some(target.to_owned());
        }
        if let Some(result) = new_last(ultracode_outputs(&screen), baseline) {
            return Some(result);
        }
    }
    None
}

/// 直接指令 `/effort ultracode`(關閉是 `/effort ultracode off`),讀輸出行確認;不開面板、不按 Tab。
async fn switch_ultracode(pane: &mut impl Pane, target: &str, working: bool) -> Report {
    let baseline = pane.screen().await.map(|screen| ultracode_outputs(&screen)).unwrap_or_default();
    let command = if target == "on" { "/effort ultracode" } else { "/effort ultracode off" };
    if let Err(report) = send_command(pane, command).await {
        return report;
    }
    let result = if working {
        wait_for(pane, |screen| new_last(ultracode_outputs(screen), &baseline)).await
    } else {
        idle_ultracode_result(pane, target, &baseline).await
    };
    match result {
        Some(result) if result == target => Report::switched(target),
        Some(result) if result == "unavailable" => Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered),
        Some(_) => Report::not_applied(AgentSwitchReason::NotReached),
        None => Report::not_applied(AgentSwitchReason::ScreenUnreadable),
    }
}

/// 畫面回報的模型名稱是不是目標(比對鍵相同,或回報的名稱含目標鍵)。
fn model_matches(reported: &str, wanted_key: &str) -> bool {
    let reported = model_key(reported);
    reported == wanted_key || reported.contains(wanted_key)
}

async fn switch_model(pane: &mut impl Pane, target: &str, working: bool) -> Report {
    let wanted_key = model_key(target);
    if wanted_key.is_empty() {
        return Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered);
    }
    if let Err(report) = send_command(pane, "/model").await {
        return report;
    }
    let Some((panel, baseline)) = wait_for(pane, |screen| {
        parse_panel(screen)
            .filter(|panel| !panel.options.is_empty() && !panel.is_switch_confirmation)
            .map(|panel| (panel, model_outputs(screen)))
    })
    .await
    else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::PanelNotFound);
    };
    let Some(wanted) = panel.options.iter().position(|option| model_key(&option.label) == wanted_key) else {
        // 面板上沒有這個模型:已送 /model 開了面板,按 Esc 取消,設定沒有改。
        cancel(pane, working).await;
        return Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered);
    };
    let label = panel.options[wanted].label.clone();
    if panel.options[wanted].is_current {
        // 已經是目標:取消面板(Claude 會寫 `Kept model as …`),再以同一套讀取確認目前值,不只信面板上的 ✔。
        cancel(pane, working).await;
        return match wait_for(pane, |screen| new_last(model_outputs(screen), &baseline)).await {
            Some((name, true)) if model_matches(&name, &wanted_key) => Report::switched(&label),
            Some(_) => Report::not_applied(AgentSwitchReason::NotReached),
            None => Report::not_applied(AgentSwitchReason::ScreenUnreadable),
        };
    }
    let Some(cursor) = panel.options.iter().position(|option| option.is_cursor) else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    };
    let Some(confirm) = confirm_key(&panel) else {
        cancel(pane, working).await;
        return Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    };
    if wanted != cursor {
        let keys = vec![if wanted < cursor { "up" } else { "down" }; wanted.abs_diff(cursor)];
        if !pane.send_keys(&keys).await {
            cancel(pane, working).await;
            return Report::not_applied(AgentSwitchReason::NotReached);
        }
    }
    if !pane.send_keys(&[confirm]).await {
        return Report::not_applied(AgentSwitchReason::NotReached);
    }
    // 對話進行中換模型時 Claude 會再問一次「Switch model?」(游標預設在「Yes, switch」)。
    let outcome = wait_for(pane, |screen| {
        if let Some(name) = new_last(model_outputs(screen), &baseline) {
            return Some(Ok(name));
        }
        parse_panel(screen)
            .filter(|panel| panel.is_switch_confirmation && panel.options.first().is_some_and(|option| option.label.starts_with("Yes")))
            .map(|_| Err(()))
    })
    .await;
    let confirmed = match outcome {
        Some(Ok(output)) => Some(output),
        Some(Err(())) => {
            if !pane.send_keys(&["enter"]).await {
                return Report::not_applied(AgentSwitchReason::NotReached);
            }
            wait_for(pane, |screen| new_last(model_outputs(screen), &baseline)).await
        }
        None => None,
    };
    let Some((name, session_only)) = confirmed else {
        if working {
            cancel(pane, working).await;
        }
        return Report::not_applied(AgentSwitchReason::ScreenUnreadable);
    };
    // 只有 `for this session only`(或沒寫入的 `Kept model as`)才算;`and saved as your default` 是存進了使用者設定,當成失敗留診斷。
    if session_only && model_matches(&name, &wanted_key) {
        Report::switched(&label)
    } else {
        Report::not_applied(AgentSwitchReason::NotReached)
    }
}

// MARK: - 接 herdr

/// 按完鍵等畫面重畫的時間。
const REDRAW_PAUSE: Duration = Duration::from_millis(300);

/// 真的 Pane:經 herdr 讀畫面、送字、送鍵。送出失敗的 herdr 錯誤留著,由 `handle` 回給 app。
pub(crate) struct LivePane<'a> {
    herdr: &'a HerdrClient,
    pane_id: &'a str,
    pub(crate) failure: Option<(&'static str, HerdrFailure)>,
    /// 對話紀錄與切換開始時的位置(確認指令輸出用)。
    transcript: Option<(PathBuf, u64)>,
    /// 送過字或鍵(含失敗的嘗試:可能已部分送達)。
    sent_keys: bool,
    pub(crate) reach: Reach,
}

impl<'a> LivePane<'a> {
    pub(crate) fn new(herdr: &'a HerdrClient, pane_id: &'a str) -> Self {
        LivePane {
            herdr,
            pane_id,
            failure: None,
            transcript: None,
            sent_keys: false,
            reach: Reach::Never,
        }
    }

    async fn send(&mut self, method: &'static str, params: serde_json::Value) -> bool {
        let sent = self.herdr.request(method, params).await;
        self.reach = self.reach.after(&sent);
        match sent {
            Ok(_) => true,
            Err(failure) => {
                self.failure.get_or_insert((method, failure));
                false
            }
        }
    }
}

impl Pane for LivePane<'_> {
    async fn screen(&mut self) -> Option<String> {
        agent_controls::visible_screen(self.herdr, self.pane_id).await
    }

    async fn styled_screen(&mut self) -> Option<String> {
        let params = json!({"pane_id": self.pane_id, "source": "visible", "format": "ansi"});
        let result = self.herdr.request("pane.read", params).await.ok()?;
        result["read"]["text"].as_str().map(str::to_owned)
    }

    async fn recorded_ultracode(&mut self) -> Option<String> {
        let (path, mark) = self.transcript.clone()?;
        blocking(move || switch_observations::recorded_ultracode_since(&path, mark)).await
    }

    async fn send_text(&mut self, text: &str) -> bool {
        self.sent_keys = true;
        self.send("pane.send_text", json!({"pane_id": self.pane_id, "text": text})).await
    }

    async fn send_keys(&mut self, keys: &[&str]) -> bool {
        self.sent_keys = true;
        self.send("pane.send_keys", json!({"pane_id": self.pane_id, "keys": keys})).await
    }

    async fn pause(&mut self) {
        tokio::time::sleep(REDRAW_PAUSE).await;
    }
}

/// 切換後看到的事記成觀察:Claude Code 工作中的切換不寫進紀錄,之後的讀取靠它。
/// `screen` 要是切換「之後」的畫面。
pub(crate) async fn observe(
    observations: &SwitchObservations,
    pane_id: &str,
    before: &Gathered,
    control: AgentSwitchControl,
    requested: &str,
    report: &Report,
    screen: impl Future<Output = Option<String>>,
) {
    if before.kind != Some(AgentKind::Claude) {
        return;
    }
    let current = |screen| Current {
        pane_id,
        session: before.session.as_deref(),
        transcript: before.transcript_path.as_deref(),
        screen,
        ticket: 0,
    };
    if report.reason == Some(AgentSwitchReason::ModeNotInCycle) && requested == "plan" {
        // Shift+Tab 輪一圈沒看到 plan:這個模型之後的可選項不再列它。
        observations.mark_plan_unreachable(&current(None), before.controls.model.value.as_deref());
    }
    let Some(value) = report.verified.clone() else {
        return;
    };
    let screen = screen.await;
    let (observations, pane_id) = (observations.clone(), pane_id.to_owned());
    let (session, path) = (before.session.clone(), before.transcript_path.clone());
    blocking(move || {
        observations.record(
            &Current {
                pane_id: &pane_id,
                session: session.as_deref(),
                transcript: path.as_deref(),
                screen: screen.as_deref(),
                ticket: 0,
            },
            control,
            &value,
        );
        Some(())
    })
    .await;
}

/// 按了鍵卻沒確認到結果時留診斷(只記 Agent 種類、版本與哪一項)。
pub(crate) fn note(report: &Report, agent: AgentKind, control: AgentSwitchControl, version: Option<&str>) {
    if report.needs_diagnostic() {
        note_unknown(
            Interpretation::AgentSwitch {
                agent: agent.herdr_name(),
                control: control_name(control),
            },
            version,
        );
    }
}

/// 對話紀錄與切換開始時的位置(確認指令輸出用)。
pub(crate) async fn transcript_mark(path: Option<PathBuf>) -> Option<(PathBuf, u64)> {
    let path = path?;
    blocking(move || {
        let mark = switch_observations::transcript_mark(&path);
        Some((path, mark))
    })
    .await
}

/// 送過鍵的重讀後要回給 app 的狀態。
pub(crate) fn settled(mut after: Gathered, control: AgentSwitchControl, report: &Report) -> Gathered {
    if let Some(verified) = report.verified.as_deref().filter(|_| after.kind != Some(AgentKind::Claude)) {
        after.controls = confirmed(after.controls, control, verified);
    }
    after
}

/// 切換後的狀態(Claude Code 以外):重讀的結果,已確認生效的那一項以畫面確認的值為準(對話紀錄要等下一輪才寫入)。
fn confirmed(mut controls: Controls, control: AgentSwitchControl, verified: &str) -> Controls {
    let value = match control {
        AgentSwitchControl::Model => &mut controls.model,
        AgentSwitchControl::Effort => &mut controls.effort,
        AgentSwitchControl::Ultracode => &mut controls.ultracode,
        AgentSwitchControl::PermissionMode => &mut controls.permission_mode,
        AgentSwitchControl::Unrecognized => return controls,
    };
    // 模型的 value 保持主機一向回報的形式(模型識別碼);畫面確認的是面板名稱,放 display。
    *value = if control == AgentSwitchControl::Model {
        ControlValue {
            state: ControlState::Known,
            value: value.value.clone().or_else(|| Some(verified.to_owned())),
            display: Some(verified.to_owned()),
            source: Some(ControlSource::Screen),
        }
    } else {
        ControlValue {
            state: ControlState::Known,
            value: Some(verified.to_owned()),
            display: None,
            source: Some(ControlSource::Screen),
        }
    };
    controls
}

/// 診斷用的固定控制名稱(不含內容)。
fn control_name(control: AgentSwitchControl) -> &'static str {
    match control {
        AgentSwitchControl::Model => "model",
        AgentSwitchControl::Effort => "effort",
        AgentSwitchControl::Ultracode => "ultracode",
        AgentSwitchControl::PermissionMode => "permission_mode",
        AgentSwitchControl::Unrecognized => "other",
    }
}

/// `agent.controls.switch`。
pub(crate) async fn handle(herdr: &HerdrClient, state: &HerdrState, environment: &TranscriptEnvironment, request: AgentControlsSwitch) -> ServerMessage {
    let control = request.control;
    if let Err(failure) = pane_guard::check(state, &request.pane_id, request.expected_session.as_deref(), None).await {
        return guard_error(request.request_id, failure);
    }
    let before = match agent_controls::gather(herdr, state, environment, &request.request_id, &request.pane_id).await {
        Ok(gathered) => gathered,
        Err(message) => return telling_reach(*message, Reach::Never),
    };
    let report = match before.kind {
        None => Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::AgentUnsupported),
        Some(agent) => {
            let mut pane = LivePane::new(herdr, &request.pane_id);
            pane.transcript = transcript_mark(before.transcript_path.clone()).await;
            let report = switch(
                &mut pane,
                &Request {
                    agent,
                    status: before.status,
                    control,
                    value: &request.value,
                    controls: &before.controls,
                },
            )
            .await;
            // 送過鍵卻沒確認到結果:Pane 的狀態不明,舊的切換不能再當成事實。
            if pane.sent_keys && report.verified.is_none() {
                state.switch_observations().forget(&request.pane_id, control);
            }
            if let Some((method, failure)) = pane.failure {
                return telling_reach(herdr_error(request.request_id, method, failure), pane.reach);
            }
            note(&report, agent, control, before.version.as_deref());
            report
        }
    };
    let screen = agent_controls::visible_screen(state.client(), &request.pane_id);
    observe(state.switch_observations(), &request.pane_id, &before, control, &request.value, &report, screen).await;
    // 沒送任何鍵時狀態就是切換前讀到的;送過鍵的重讀一次。
    let after = if report.leaves_things_alone() {
        before
    } else {
        match agent_controls::gather(herdr, state, environment, &request.request_id, &request.pane_id).await {
            Ok(gathered) => settled(gathered, control, &report),
            Err(message) => return *message,
        }
    };
    ServerMessage::AgentControlsSwitchResult(AgentControlsSwitchResult {
        request_id: request.request_id,
        control,
        requested: request.value,
        outcome: report.outcome,
        reason: report.reason,
        controls: after.into_state(),
    })
}

#[cfg(test)]
mod tests;
