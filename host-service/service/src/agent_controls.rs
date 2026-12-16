//! Agent 控制讀取(raychiutw/purrdr.host#344、purrdr.ios#1401):一個 Pane 的目前模型、effort、權限模式與可選項。
//!
//! 來源優先序只在這裡(app 不讀畫面狀態列):
//! 1. status line 檔(Antigravity 裝了 status line 包裝時,`antigravity_usage::session_record` 存的 session 檔);
//! 2. 對話紀錄 metadata(模型、effort、Codex 核准政策;Claude 的權限模式);
//! 3. 畫面判讀(Antigravity 的畫面狀態列;Claude 的權限模式標示)。
//!
//! 權限模式比較特別:對話紀錄只在模式改變後才寫一行,所以畫面**有明確標示**(`accept edits on`、`plan mode on`…)時
//! 以畫面為準(畫面是目前狀態,紀錄可能還沒寫);畫面只能推測一般模式(沒有標示、閒置的輸入框)時以對話紀錄為準,
//! 因為自訂 status line 會蓋掉標示,推測不可靠。
//!
//! 純函式:不讀檔、不連 herdr、不讀時鐘;`resolve` 吃已經取得的輸入,共用案例在 `protocol/agent-controls-cases.json`。

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::agent_kind::AgentKind;
use crate::connection::{error, herdr_error};
use crate::conversation;
use crate::herdr_client::HerdrClient;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::http::blocking;
use crate::pane_terminal;
use crate::protocol::{AgentControlValue, AgentControls, AgentControlsResult, ErrorCode, ServerMessage};
use crate::service_log::ServiceLog;
use crate::transcript::{self, AgentSessionInfo, TranscriptEnvironment};

/// effort 由低到高(Claude Code、Antigravity 共用)。
pub(crate) const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Shift+Tab 輪替與面板的順序;`dontAsk` 只在目前就是它時另外附上。
const SWITCHABLE_ORDER: [&str; 5] = ["normal", "acceptEdits", "plan", "bypassPermissions", "auto"];
const CLAUDE_DEFAULT_MODES: [&str; 3] = ["normal", "acceptEdits", "plan"];
/// Antigravity 的輪替(auto → plan → default → accept-edits)能切到的四種,依面板順序。
const ANTIGRAVITY_MODES: [&str; 4] = ["normal", "acceptEdits", "plan", "auto"];

/// 一個來源讀到的 status line 狀態(status line 檔或畫面狀態列)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StatusLine {
    pub mode: Option<&'static str>,
    /// 去掉括號 effort 標示的顯示名稱。
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// 對話紀錄讀出的狀態(`ConversationFacts` 的子集)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TranscriptFacts {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub approval_policy: Option<String>,
    pub permission_mode: Option<String>,
    pub observed_permission_modes: Vec<String>,
}

pub(crate) struct Inputs<'a> {
    pub agent: Option<AgentKind>,
    pub transcript: Option<&'a TranscriptFacts>,
    pub status_file: Option<&'a StatusLine>,
    pub screen: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Controls {
    pub model: AgentControlValue,
    pub effort: AgentControlValue,
    pub permission_mode: AgentControlValue,
    pub approval_policy: Option<String>,
    pub permission_mode_options: Vec<String>,
    pub effort_options: Vec<String>,
}

impl Controls {
    /// 有這項控制卻讀不出來的項目(診斷用,只有名稱)。
    pub(crate) fn unknown_controls(&self) -> Vec<&'static str> {
        [("model", &self.model), ("effort", &self.effort), ("permission_mode", &self.permission_mode)]
            .into_iter()
            .filter(|(_, value)| value.state == "unknown")
            .map(|(name, _)| name)
            .collect()
    }
}

fn known(value: &str, display: Option<&str>, source: &str) -> AgentControlValue {
    AgentControlValue {
        state: "known".to_owned(),
        value: Some(value.to_owned()),
        display: display.map(str::to_owned),
        source: Some(source.to_owned()),
    }
}

fn without_value(state: &str) -> AgentControlValue {
    AgentControlValue {
        state: state.to_owned(),
        value: None,
        display: None,
        source: None,
    }
}

fn supports_effort(agent: AgentKind) -> bool {
    !matches!(agent, AgentKind::Grok)
}

fn supports_permission_mode(agent: AgentKind) -> bool {
    matches!(agent, AgentKind::Claude | AgentKind::Antigravity)
}

pub(crate) fn resolve(inputs: &Inputs) -> Controls {
    let Some(agent) = inputs.agent else {
        return Controls {
            model: without_value("unsupported"),
            effort: without_value("unsupported"),
            permission_mode: without_value("unsupported"),
            approval_policy: None,
            permission_mode_options: Vec::new(),
            effort_options: Vec::new(),
        };
    };
    let transcript = inputs.transcript.cloned().unwrap_or_default();
    let screen_line = (agent == AgentKind::Antigravity)
        .then(|| inputs.screen.and_then(parse_antigravity_status_line))
        .flatten();
    let status_file = (agent == AgentKind::Antigravity).then_some(inputs.status_file).flatten();

    let model = status_file
        .and_then(|line| line.model.as_deref().map(|name| known(name, Some(name), "status_line")))
        .or_else(|| {
            screen_line
                .as_ref()
                .and_then(|line| line.model.as_deref().map(|name| known(name, Some(name), "status_line")))
        })
        .or_else(|| transcript.model.as_deref().map(|name| known(name, None, "transcript")))
        .unwrap_or_else(|| without_value("unknown"));

    let effort = if supports_effort(agent) {
        status_file
            .and_then(|line| line.effort.as_deref())
            .map(|level| known(&level.to_ascii_lowercase(), None, "status_line"))
            .or_else(|| {
                screen_line
                    .as_ref()
                    .and_then(|line| line.effort.as_deref())
                    .map(|level| known(&level.to_ascii_lowercase(), None, "status_line"))
            })
            .or_else(|| transcript.effort.as_deref().map(|level| known(&level.to_ascii_lowercase(), None, "transcript")))
            .unwrap_or_else(|| without_value("unknown"))
    } else {
        without_value("unsupported")
    };

    let permission_mode = if supports_permission_mode(agent) {
        resolve_permission_mode(agent, &transcript, status_file, screen_line.as_ref(), inputs.screen)
    } else {
        without_value("unsupported")
    };

    let permission_mode_options = permission_mode_options(agent, &transcript, permission_mode.value.as_deref());
    Controls {
        model,
        effort,
        permission_mode,
        approval_policy: (agent == AgentKind::Codex).then(|| transcript.approval_policy.clone()).flatten(),
        permission_mode_options,
        effort_options: if matches!(agent, AgentKind::Claude | AgentKind::Antigravity) {
            EFFORT_LEVELS.iter().map(|level| (*level).to_owned()).collect()
        } else {
            Vec::new()
        },
    }
}

fn resolve_permission_mode(
    agent: AgentKind,
    transcript: &TranscriptFacts,
    status_file: Option<&StatusLine>,
    screen_line: Option<&StatusLine>,
    screen: Option<&str>,
) -> AgentControlValue {
    if agent == AgentKind::Antigravity {
        // 它的對話紀錄沒有權限模式。status line 檔沒有 cycle_mode 代表 default 模式。
        if let Some(mode) = status_file.and_then(|line| line.mode) {
            return known(mode, None, "status_line");
        }
        if let Some(mode) = screen_line.and_then(|line| line.mode) {
            return known(mode, None, "status_line");
        }
        return without_value("unknown");
    }
    let from_screen = screen.and_then(parse_claude_permission_mode);
    let from_transcript = transcript.permission_mode.as_deref();
    match (from_screen, from_transcript) {
        (Some(seen), _) if seen.explicit => known(seen.mode, None, "screen"),
        (_, Some(mode)) => known(mode, None, "transcript"),
        (Some(seen), None) => known(seen.mode, None, "screen"),
        (None, None) => without_value("unknown"),
    }
}

fn permission_mode_options(agent: AgentKind, transcript: &TranscriptFacts, current: Option<&str>) -> Vec<String> {
    match agent {
        AgentKind::Antigravity => ANTIGRAVITY_MODES.iter().map(|mode| (*mode).to_owned()).collect(),
        AgentKind::Claude => {
            let mut modes: Vec<&str> = SWITCHABLE_ORDER
                .iter()
                .copied()
                .filter(|mode| {
                    CLAUDE_DEFAULT_MODES.contains(mode) || transcript.observed_permission_modes.iter().any(|seen| seen == mode) || current == Some(*mode)
                })
                .collect();
            // 不詢問(dontAsk)不在輪替裡,只在目前就是它時附在最後顯示。
            if current == Some("dontAsk") {
                modes.push("dontAsk");
            }
            modes.into_iter().map(str::to_owned).collect()
        }
        _ => Vec::new(),
    }
}

// MARK: - status line 檔

/// 讀 Antigravity 包裝存的 session 檔(`{captured_at, session_id, status_line_input}`)。
/// 超過 `retention_seconds` 沒更新的不採用;`now` 是目前的 epoch 秒。認不出任何欄位回 `None`。
pub(crate) fn parse_status_file(file: &Value, now: u64, retention_seconds: u64) -> Option<StatusLine> {
    if file
        .get("captured_at")
        .and_then(Value::as_f64)
        .is_some_and(|captured| (now as f64) - captured > retention_seconds as f64)
    {
        return None;
    }
    let input = file.get("status_line_input")?;
    let model = input.get("model");
    let name = model
        .and_then(|model| model.get("id").or_else(|| model.get("display_name")))
        .and_then(Value::as_str);
    let effort = input
        .get("effort")
        .and_then(|effort| effort.get("level").and_then(Value::as_str).or_else(|| effort.as_str()))
        .or_else(|| model.and_then(|model| model.get("effort")).and_then(Value::as_str))
        .filter(|effort| EFFORT_LEVELS.contains(&effort.to_ascii_lowercase().as_str()));
    let mode = match input.get("cycle_mode") {
        Some(Value::String(text)) => antigravity_mode(text),
        // 沒有 cycle_mode(而且是 Antigravity 的檔,有 model 才算)= default 模式。
        None if name.is_some() => Some("normal"),
        _ => None,
    };
    if name.is_none() && effort.is_none() && mode.is_none() {
        return None;
    }
    Some(StatusLine {
        mode,
        model: name.map(display_model),
        effort: effort.map(str::to_ascii_lowercase),
    })
}

fn antigravity_mode(text: &str) -> Option<&'static str> {
    match text {
        "default" => Some("normal"),
        "auto" => Some("auto"),
        "accept-edits" => Some("acceptEdits"),
        "plan" => Some("plan"),
        _ => None,
    }
}

/// 模型名稱(`Gemini 4 Neon (Medium)`)去掉後面標示 effort 的括號,與畫面狀態列、對話紀錄的名稱一致。
fn display_model(name: &str) -> String {
    match name.rfind(" (") {
        Some(open) if name.ends_with(')') => name[..open].to_owned(),
        _ => name.to_owned(),
    }
}

// MARK: - 畫面判讀

/// Antigravity 畫面最底下一行的狀態列:右半段是「模式 · 模型 · effort」(default 模式沒有模式那一段);
/// 左邊可能有提示(`? for shortcuts`、`esc to cancel`),與右邊以兩個以上的空白隔開。
/// 只認畫面最後一個非空行;認不出回 `None`。
pub(crate) fn parse_antigravity_status_line(screen: &str) -> Option<StatusLine> {
    let last = screen.split('\n').rev().find(|line| !line.chars().all(char::is_whitespace))?;
    let text = last.trim();
    let chunk = after_last_wide_gap(text);
    let segments: Vec<&str> = chunk.split(" · ").map(str::trim).collect();
    if !(segments.len() == 2 || segments.len() == 3) || segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    let effort = segments[segments.len() - 1].to_ascii_lowercase();
    if !EFFORT_LEVELS.contains(&effort.as_str()) {
        return None;
    }
    let mode = if segments.len() == 3 {
        Some(antigravity_mode(segments[0])?)
    } else {
        Some("normal")
    };
    Some(StatusLine {
        mode,
        model: Some(segments[segments.len() - 2].to_owned()),
        effort: Some(effort),
    })
}

/// 最後一段連續兩個以上空白之後的文字;沒有就是整段。
fn after_last_wide_gap(text: &str) -> &str {
    let mut end_of_gap = None;
    let mut run_start: Option<usize> = None;
    let mut run_length = 0;
    for (index, character) in text.char_indices() {
        if character.is_whitespace() {
            run_start.get_or_insert(index);
            run_length += 1;
        } else {
            if run_length >= 2 {
                end_of_gap = Some(index);
            }
            run_start = None;
            run_length = 0;
        }
    }
    end_of_gap.map_or(text, |index| &text[index..])
}

/// 畫面認出的 Claude 權限模式;`explicit` 是畫面有明確標示(不是從「閒置輸入框」推測的一般模式)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScreenMode {
    pub mode: &'static str,
    pub explicit: bool,
}

/// Claude Code 在輸入框下一行顯示 `⏵⏵ accept edits on`、`⏸ plan mode on`、`⏵⏵ auto mode on`、`⏵⏵ bypass permissions on`、
/// `⏵⏵ don't ask on`、`⏸ manual mode on`;沒有標示時,`? for shortcuts`(閒置)或 `esc to interrupt`(工作中)、
/// 閒置的輸入框(兩條分隔線夾著 `❯`／`>`)推測為一般模式。認不出(不是 Claude 的輸入畫面、被面板蓋住)回 `None`。
pub(crate) fn parse_claude_permission_mode(screen: &str) -> Option<ScreenMode> {
    let lowered = screen.to_lowercase();
    let explicit = |mode| Some(ScreenMode { mode, explicit: true });
    if lowered.contains("bypass permissions on") {
        return explicit("bypassPermissions");
    }
    if lowered.contains("accept edits on") {
        return explicit("acceptEdits");
    }
    if lowered.contains("auto mode on") {
        return explicit("auto");
    }
    if lowered.contains("don't ask on") || lowered.contains("don\u{2019}t ask on") {
        return explicit("dontAsk");
    }
    if lowered.contains("plan mode on") {
        return explicit("plan");
    }
    if lowered.contains("manual mode on") {
        return explicit("normal");
    }
    if lowered.contains("? for shortcuts") || lowered.contains("esc to interrupt") || has_idle_input_box(screen) {
        return Some(ScreenMode {
            mode: "normal",
            explicit: false,
        });
    }
    None
}

/// 閒置的輸入框:兩條 `────` 分隔線夾著一行以 `❯` 或 `>` 開頭的輸入列(也認 `│ > ` 框線版);`❯ 1. Yes` 這種編號選項是對話框。
fn has_idle_input_box(screen: &str) -> bool {
    let lines: Vec<&str> = screen.split('\n').map(str::trim).collect();
    let is_rule = |line: &str| line.chars().count() >= 10 && line.chars().all(|character| character == '─' || character == '━');
    let is_prompt = |line: &str| {
        let text = line.strip_prefix('│').map_or(line, str::trim);
        let Some(rest) = text.strip_prefix('❯').or_else(|| text.strip_prefix('>')) else {
            return false;
        };
        let rest = rest.trim();
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        !(digits > 0 && rest[digits..].starts_with('.'))
    };
    (1..lines.len().saturating_sub(1)).any(|index| is_prompt(lines[index]) && is_rule(lines[index - 1]) && is_rule(lines[index + 1]))
}

// MARK: - 讀取(連 herdr、讀檔)

/// 診斷每種(Agent、版本、控制)組合只記一次,避免每次輪詢都寫一行。
fn first_time(key: String) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let mut seen = SEEN.get_or_init(Mutex::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    seen.len() < 256 && seen.insert(key)
}

/// 主機讀不出某項控制:只記類別(哪一項)與 Agent 種類、版本,不記畫面或對話內容。
fn record_unknown(log: &ServiceLog, agent: &str, version: Option<&str>, controls: &[&'static str]) {
    for control in controls {
        let version = version.unwrap_or("unknown");
        if first_time(format!("{agent}/{version}/{control}")) {
            log.record(&format!("agent controls unreadable: agent={agent} version={version} control={control}"));
        }
    }
}

/// 畫面可見區的文字;讀不到(herdr 失敗)回 `None`,不讓整個請求失敗。
async fn visible_screen(herdr: &HerdrClient, pane_id: &str) -> Option<String> {
    let result = herdr
        .request("pane.read", json!({"pane_id": pane_id, "source": "visible", "format": "text"}))
        .await
        .ok()?;
    result["read"]["text"].as_str().map(str::to_owned)
}

fn now_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// `agent.controls`:找出這個 Pane 的 Agent 與 session,取三種來源,依優先序合成。
pub(crate) async fn handle(
    herdr: &HerdrClient,
    state: &HerdrState,
    environment: &TranscriptEnvironment,
    log: &ServiceLog,
    request: AgentControls,
) -> ServerMessage {
    if !pane_terminal::is_valid_target(&request.pane_id) {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "invalid pane_id");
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
    let name = entry["agent"].as_str().unwrap_or_default().to_owned();
    let kind = AgentKind::from_herdr(&name);
    let session = entry["agent_session"]["value"].as_str().map(|value| AgentSessionInfo {
        agent: name.clone(),
        cwd: entry["cwd"].as_str().unwrap_or_default().to_owned(),
        kind: entry["agent_session"]["kind"].as_str().unwrap_or("id").to_owned(),
        value: value.to_owned(),
    });

    let (transcript, version) = match (kind, session.clone()) {
        (Some(kind), Some(session)) => {
            let environment = environment.clone();
            blocking(move || {
                let path = transcript::locate(&environment, &session).ok()?;
                conversation::facts_of(&path, kind).ok()
            })
            .await
            .map_or((None, None), |facts| {
                let version = facts.agent_version().map(str::to_owned);
                let observed = facts.observed_permission_modes().iter().map(|mode| (*mode).to_owned()).collect();
                let metadata = facts.metadata();
                (
                    Some(TranscriptFacts {
                        model: metadata.as_ref().and_then(|metadata| metadata.model.clone()),
                        effort: metadata.as_ref().and_then(|metadata| metadata.effort.clone()),
                        approval_policy: metadata.and_then(|metadata| metadata.approval_policy),
                        permission_mode: facts.permission_mode().map(str::to_owned),
                        observed_permission_modes: observed,
                    }),
                    version,
                )
            })
        }
        _ => (None, None),
    };

    let status_file = match (kind, &session, &environment.home) {
        (Some(AgentKind::Antigravity), Some(session), Some(home)) if crate::claude_usage::is_valid_session_id(&session.value) => {
            let path = home.join(crate::antigravity_usage::SESSIONS_DIRECTORY).join(format!("{}.json", session.value));
            blocking(move || crate::claude_usage::read_json_file(&path))
                .await
                .and_then(|file| parse_status_file(&file, now_seconds(), crate::antigravity_usage::SESSION_RETENTION.as_secs()))
        }
        _ => None,
    };

    let screen = if matches!(kind, Some(AgentKind::Claude | AgentKind::Antigravity)) {
        visible_screen(herdr, &request.pane_id).await
    } else {
        None
    };

    let controls = resolve(&Inputs {
        agent: kind,
        transcript: transcript.as_ref(),
        status_file: status_file.as_ref(),
        screen: screen.as_deref(),
    });
    if kind.is_some() {
        record_unknown(log, &name, version.as_deref(), &controls.unknown_controls());
    }
    ServerMessage::AgentControlsResult(AgentControlsResult {
        request_id: request.request_id,
        agent: kind.map(|_| name),
        agent_version: version,
        model: controls.model,
        effort: controls.effort,
        permission_mode: controls.permission_mode,
        approval_policy: controls.approval_policy,
        permission_mode_options: controls.permission_mode_options,
        effort_options: controls.effort_options,
    })
}

#[cfg(test)]
mod tests;
