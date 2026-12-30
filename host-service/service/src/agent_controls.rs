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

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::agent_controls_switch::model_key;
use crate::agent_kind::AgentKind;
use crate::claude_composer;
use crate::connection::{error, herdr_error};
use crate::conversation;
use crate::herdr_client::HerdrClient;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::http::blocking;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::model_display;
use crate::pane_terminal;
use crate::protocol::{AgentControlValue, AgentControls, AgentControlsResult, AgentControlsState, AgentStatus, AgentSwitchControl, ErrorCode, ServerMessage};
use crate::switch_observations::{Current, Observed, SwitchObservations};
use crate::transcript::{self, AgentSessionInfo, TranscriptEnvironment};

/// effort 由低到高(沒有模型目錄可查時的預設,Claude Code、Antigravity 共用)。
pub(crate) const DEFAULT_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Shift+Tab 輪替與面板的順序。只列**可切換**的模式:`dontAsk` 只能從啟動參數或設定進入,不在輪替裡,所以不列。
const SWITCHABLE_ORDER: [&str; 5] = ["normal", "acceptEdits", "plan", "bypassPermissions", "auto"];
const CLAUDE_DEFAULT_MODES: [&str; 3] = ["normal", "acceptEdits", "plan"];
/// Antigravity 的輪替(auto → plan → default → accept-edits)能切到的四種,依面板順序。
const ANTIGRAVITY_MODES: [&str; 4] = ["normal", "acceptEdits", "plan", "auto"];

/// 一個 Agent 種類有哪些控制;三個控制的有無與選項規則只在這張表。
#[derive(Debug, Clone, Copy)]
struct AgentControlProfile {
    /// 這個 Agent 有 effort(讀得到目前值)。
    effort: bool,
    /// 能列出 effort 可選項(Claude Code、Antigravity:有切換用的面板與固定的分級)。
    effort_options: bool,
    permission_modes: PermissionModes,
    approval_policy: bool,
    /// 能由主機切換模型(`/model` 面板;只有 Claude Code 有真實錄製可依)。
    switchable_model: bool,
    /// 能由主機切換 effort(`/effort` 面板;只有 Claude Code 有真實錄製可依)。
    switchable_effort: bool,
    /// 權限模式的輪替只在閒置時驗證過(Antigravity);Claude 工作中 Shift+Tab 也安全。
    permission_switch_idle_only: bool,
    /// 有 Ultracode 開關(Claude Code 的 `/effort ultracode`;錄製 2.1.349)。
    ultracode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionModes {
    None,
    Claude,
    Antigravity,
}

fn profile(agent: AgentKind) -> AgentControlProfile {
    let base = AgentControlProfile {
        effort: true,
        effort_options: false,
        permission_modes: PermissionModes::None,
        approval_policy: false,
        switchable_model: false,
        switchable_effort: false,
        permission_switch_idle_only: false,
        ultracode: false,
    };
    match agent {
        AgentKind::Claude => AgentControlProfile {
            effort_options: true,
            permission_modes: PermissionModes::Claude,
            switchable_model: true,
            switchable_effort: true,
            ultracode: true,
            ..base
        },
        AgentKind::Antigravity => AgentControlProfile {
            effort_options: true,
            permission_modes: PermissionModes::Antigravity,
            permission_switch_idle_only: true,
            ..base
        },
        AgentKind::Codex => AgentControlProfile { approval_policy: true, ..base },
        AgentKind::Grok => AgentControlProfile { effort: false, ..base },
        AgentKind::Pi | AgentKind::Omp => base,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlState {
    Known,
    Unknown,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlSource {
    StatusLine,
    Transcript,
    Screen,
}

impl ControlSource {
    fn wire(self) -> &'static str {
        match self {
            ControlSource::StatusLine => "status_line",
            ControlSource::Transcript => "transcript",
            ControlSource::Screen => "screen",
        }
    }
}

/// effort 可選項的來源:模型目錄確定的,或沒有目錄資料時的預設分級。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffortOptionsSource {
    Catalog,
    Default,
}

impl EffortOptionsSource {
    pub(crate) fn wire(self) -> &'static str {
        match self {
            EffortOptionsSource::Catalog => "catalog",
            EffortOptionsSource::Default => "default",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ControlValue {
    pub state: ControlState,
    pub value: Option<String>,
    pub display: Option<String>,
    pub source: Option<ControlSource>,
}

impl ControlValue {
    fn known(value: &str, display: Option<&str>, source: ControlSource) -> Self {
        ControlValue {
            state: ControlState::Known,
            value: Some(value.to_owned()),
            display: display.map(str::to_owned),
            source: Some(source),
        }
    }

    fn without_value(state: ControlState) -> Self {
        ControlValue {
            state,
            value: None,
            display: None,
            source: None,
        }
    }

    fn unknown() -> Self {
        Self::without_value(ControlState::Unknown)
    }

    pub(crate) fn into_protocol(self) -> AgentControlValue {
        AgentControlValue {
            state: match self.state {
                ControlState::Known => "known",
                ControlState::Unknown => "unknown",
                ControlState::Unsupported => "unsupported",
            }
            .to_owned(),
            value: self.value,
            display: self.display,
            source: self.source.map(|source| source.wire().to_owned()),
        }
    }
}

/// 一個來源讀到的 status line 狀態(status line 檔或畫面狀態列)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StatusLine {
    pub mode: Option<&'static str>,
    /// 去掉括號 effort 標示的顯示名稱。
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Agent 版本(只有 status line 檔有)。
    pub version: Option<String>,
}

/// 對話紀錄讀出的狀態(`ConversationFacts` 的子集)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TranscriptFacts {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub approval_policy: Option<String>,
    pub permission_mode: Option<String>,
    pub observed_permission_modes: Vec<String>,
    /// 最後一筆 `/effort ultracode` 指令輸出的結果(`on`／`off`)。
    pub ultracode: Option<String>,
}

pub(crate) struct Inputs<'a> {
    pub agent: Option<AgentKind>,
    pub transcript: Option<&'a TranscriptFacts>,
    pub status_file: Option<&'a StatusLine>,
    pub screen: Option<&'a str>,
    /// Claude Code 的模型目錄快取原文(`model_catalog::read_claude_cache`);沒有就用預設分級。
    pub model_catalog: Option<&'a str>,
    /// 已確認、還沒被紀錄或畫面取代的切換(`switch_observations`)。
    pub observed: Option<&'a Observed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Controls {
    pub model: ControlValue,
    pub effort: ControlValue,
    pub permission_mode: ControlValue,
    pub approval_policy: Option<String>,
    pub permission_mode_options: Vec<&'static str>,
    pub effort_options: Vec<String>,
    /// 沒有 effort 可選項時沒有來源。
    pub effort_options_source: Option<EffortOptionsSource>,
    /// Ultracode 開關(`on`／`off`);只有 Claude Code 有。
    pub ultracode: ControlValue,
}

impl Controls {
    /// 有這項控制卻讀不出來的項目(診斷用,只有名稱)。
    pub(crate) fn unknown_controls(&self) -> Vec<&'static str> {
        [("model", &self.model), ("effort", &self.effort), ("permission_mode", &self.permission_mode)]
            .into_iter()
            .filter(|(_, value)| value.state == ControlState::Unknown)
            .map(|(name, _)| name)
            .collect()
    }
}

/// 模型的 value 一律是模型 id、display 是名稱(面板與指令輸出只給名稱);對不到 id 才保留名稱。
fn model_as_id(model: ControlValue, catalog: Option<&str>, transcript_model: Option<&str>) -> ControlValue {
    let Some(value) = model.value.as_deref().filter(|value| !value.starts_with("claude-")) else {
        return model;
    };
    let key = model_key(value);
    let entries: Value = catalog.and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
    let id = entries["catalog"]["config"]["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| {
            [&entry["id"], &entry["name"]]
                .iter()
                .any(|text| text.as_str().is_some_and(|text| model_key(text) == key))
        })
        .and_then(|entry| entry["id"].as_str())
        .or_else(|| transcript_model.filter(|id| model_key(id) == key));
    match id {
        Some(id) => ControlValue {
            display: Some(value.to_owned()),
            value: Some(id.to_owned()),
            ..model
        },
        None => model,
    }
}

pub(crate) fn resolve(inputs: &Inputs) -> Controls {
    let Some(agent) = inputs.agent else {
        let unsupported = || ControlValue::without_value(ControlState::Unsupported);
        return Controls {
            model: unsupported(),
            effort: unsupported(),
            permission_mode: unsupported(),
            approval_policy: None,
            permission_mode_options: Vec::new(),
            effort_options: Vec::new(),
            effort_options_source: None,
            ultracode: unsupported(),
        };
    };
    let profile = profile(agent);
    let transcript = inputs.transcript.cloned().unwrap_or_default();
    let observed = inputs.observed.cloned().unwrap_or_default();
    let switched = |value: &str, display: Option<&str>| ControlValue::known(value, display, ControlSource::Screen);
    // 狀態列兩個來源(檔、畫面),先找到的先用;只有 Antigravity 有。
    let screen_line = (profile.permission_modes == PermissionModes::Antigravity)
        .then(|| inputs.screen.and_then(parse_antigravity_status_line))
        .flatten();
    let status_lines: Vec<&StatusLine> = if profile.permission_modes == PermissionModes::Antigravity {
        [inputs.status_file, screen_line.as_ref()].into_iter().flatten().collect()
    } else {
        Vec::new()
    };

    let model = observed
        .model
        .as_deref()
        .map(|name| switched(name, Some(&model_display::display_name(name))))
        .or_else(|| {
            status_lines
                .iter()
                .find_map(|line| line.model.as_deref())
                .map(|name| ControlValue::known(name, Some(&model_display::display_name(name)), ControlSource::StatusLine))
        })
        .or_else(|| {
            transcript
                .model
                .as_deref()
                .map(|name| ControlValue::known(name, Some(&model_display::display_name(name)), ControlSource::Transcript))
        })
        .map(|model| match profile.switchable_model && inputs.agent == Some(AgentKind::Claude) {
            true => model_as_id(model, inputs.model_catalog, transcript.model.as_deref()),
            false => model,
        })
        .unwrap_or_else(ControlValue::unknown);

    let effort = if profile.effort {
        let lowered = |level: &str| level.to_ascii_lowercase();
        observed
            .effort
            .as_deref()
            .map(|level| switched(level, None))
            .or_else(|| {
                status_lines
                    .iter()
                    .find_map(|line| line.effort.as_deref())
                    .map(|level| ControlValue::known(&lowered(level), None, ControlSource::StatusLine))
            })
            .or_else(|| {
                transcript
                    .effort
                    .as_deref()
                    .map(|level| ControlValue::known(&lowered(level), None, ControlSource::Transcript))
            })
            .unwrap_or_else(ControlValue::unknown)
    } else {
        ControlValue::without_value(ControlState::Unsupported)
    };

    let permission_mode = match profile.permission_modes {
        PermissionModes::None => ControlValue::without_value(ControlState::Unsupported),
        PermissionModes::Antigravity => status_lines
            .iter()
            .find_map(|line| line.mode)
            .map(|mode| ControlValue::known(mode, None, ControlSource::StatusLine))
            .unwrap_or_else(ControlValue::unknown),
        PermissionModes::Claude => match (inputs.screen.and_then(parse_claude_permission_mode), observed.permission_mode.as_deref()) {
            (Some(seen), Some(mode)) if !seen.explicit => switched(mode, None),
            (None, Some(mode)) => switched(mode, None),
            _ => claude_permission_mode(&transcript, inputs.screen),
        },
    };

    let (effort_options, effort_options_source) = effort_options(agent, &profile, model.value.as_deref(), inputs.model_catalog);
    let mut permission_mode_options = permission_mode_options(profile.permission_modes, &transcript, permission_mode.value.as_deref());
    let model_now = model.value.as_deref().map(model_key).unwrap_or_default();
    if observed.plan_unreachable.as_ref() == Some(&model_now) && permission_mode.value.as_deref() != Some("plan") {
        permission_mode_options.retain(|mode| *mode != "plan");
    }
    Controls {
        permission_mode_options,
        model,
        effort,
        permission_mode,
        approval_policy: profile.approval_policy.then(|| transcript.approval_policy.clone()).flatten(),
        effort_options,
        effort_options_source,
        ultracode: match observed.ultracode.as_deref().filter(|_| profile.ultracode) {
            Some(value) => switched(value, None),
            None => ultracode(&profile, &transcript, inputs.screen),
        },
    }
}

/// Claude Code 閒置畫面狀態列上的 effort 與 Ultracode。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaudeStatusLine {
    pub effort: String,
    pub ultracode: bool,
}

/// Claude Code 閒置畫面的 effort 狀態列(錄製 2.1.349:`◐ medium · ultracode · /effort · …`,Ultracode 關閉時沒有 `ultracode` 段)。
/// 以 ` · ` 分段:有一段正好是 `/effort`、第一段以 effort 層級結尾才算認得;認得時回有沒有 `ultracode` 段。
/// 只看這一行:對話文字提到 ultracode 不算。
pub(crate) fn parse_claude_status_line(screen: &str) -> Option<ClaudeStatusLine> {
    screen.lines().rev().find_map(|line| {
        let segments: Vec<&str> = line.split(" · ").map(str::trim).collect();
        let first = segments.first()?.split_whitespace().last()?.to_ascii_lowercase();
        (segments.len() >= 2 && segments.contains(&"/effort") && DEFAULT_EFFORT_LEVELS.contains(&first.as_str())).then(|| ClaudeStatusLine {
            ultracode: segments.contains(&"ultracode"),
            effort: first.clone(),
        })
    })
}

/// Ultracode:只有 Claude Code 有。畫面認得出狀態列時以畫面為準(畫面是目前狀態);
/// 否則讀對話紀錄最後一筆 `/effort ultracode` 的輸出;都沒有是 unknown。面板與 status line JSON 都不是來源。
fn ultracode(profile: &AgentControlProfile, transcript: &TranscriptFacts, screen: Option<&str>) -> ControlValue {
    if !profile.ultracode {
        return ControlValue::without_value(ControlState::Unsupported);
    }
    match (
        screen.and_then(parse_claude_status_line).map(|status| status.ultracode),
        transcript.ultracode.as_deref(),
    ) {
        (Some(enabled), _) => ControlValue::known(if enabled { "on" } else { "off" }, None, ControlSource::Screen),
        (None, Some(value @ ("on" | "off"))) => ControlValue::known(value, None, ControlSource::Transcript),
        _ => ControlValue::unknown(),
    }
}

/// Claude 的權限模式:畫面有**明確標示**時一律以畫面為準(畫面是目前狀態,紀錄可能還沒寫);
/// 畫面只能推測一般模式時以對話紀錄為準;紀錄也沒有才用推測。
fn claude_permission_mode(transcript: &TranscriptFacts, screen: Option<&str>) -> ControlValue {
    let from_screen = screen.and_then(parse_claude_permission_mode);
    match (from_screen, transcript.permission_mode.as_deref()) {
        (Some(seen), _) if seen.explicit => ControlValue::known(seen.mode, None, ControlSource::Screen),
        (_, Some(mode)) => ControlValue::known(mode, None, ControlSource::Transcript),
        (Some(seen), None) => ControlValue::known(seen.mode, None, ControlSource::Screen),
        (None, None) => ControlValue::unknown(),
    }
}

fn permission_mode_options(modes: PermissionModes, transcript: &TranscriptFacts, current: Option<&str>) -> Vec<&'static str> {
    match modes {
        PermissionModes::None => Vec::new(),
        PermissionModes::Antigravity => ANTIGRAVITY_MODES.to_vec(),
        PermissionModes::Claude => SWITCHABLE_ORDER
            .iter()
            .copied()
            .filter(|mode| {
                CLAUDE_DEFAULT_MODES.contains(mode) || transcript.observed_permission_modes.iter().any(|seen| seen == mode) || current == Some(*mode)
            })
            .collect(),
    }
}

/// effort 可選項:Claude 的目前模型在模型目錄查得到就照目錄;查不到(沒有目錄、模型不在裡面、模型未知)
/// 或不是 Claude(Antigravity 沒有目錄)時給預設五級並標明是預設。其他 Agent 不列。
fn effort_options(agent: AgentKind, profile: &AgentControlProfile, model: Option<&str>, catalog: Option<&str>) -> (Vec<String>, Option<EffortOptionsSource>) {
    if !profile.effort_options {
        return (Vec::new(), None);
    }
    if agent == AgentKind::Claude
        && let Some(levels) = model.zip(catalog).and_then(|(model, catalog)| catalog_effort_levels(catalog, model))
    {
        return (levels, Some(EffortOptionsSource::Catalog));
    }
    (
        DEFAULT_EFFORT_LEVELS.iter().map(|level| (*level).to_owned()).collect(),
        Some(EffortOptionsSource::Default),
    )
}

/// 模型目錄快取(`catalog.config.models[]`)裡這個模型支援的 effort(小寫、依目錄順序)。
/// 模型以 id 完全相同或 id 是模型的開頭(後面接 `-` 或 `[`)比對,取最長的;找不到或沒有 `thinking.effort_options` 陣列回 `None`。
fn catalog_effort_levels(catalog: &str, model: &str) -> Option<Vec<String>> {
    let root: Value = serde_json::from_str(catalog).ok()?;
    let model = model.to_ascii_lowercase();
    let entry = root["catalog"]["config"]["models"]
        .as_array()?
        .iter()
        .filter(|entry| {
            entry["id"].as_str().is_some_and(|id| {
                let id = id.to_ascii_lowercase();
                model
                    .strip_prefix(&id)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-') || rest.starts_with('['))
            })
        })
        .max_by_key(|entry| entry["id"].as_str().map_or(0, str::len))?;
    let options = entry["thinking"]["effort_options"].as_array()?;
    Some(options.iter().filter_map(|option| option["id"].as_str()).map(str::to_ascii_lowercase).collect())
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
        .filter(|effort| DEFAULT_EFFORT_LEVELS.contains(&effort.to_ascii_lowercase().as_str()));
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
        version: input
            .get("version")
            .and_then(Value::as_str)
            .filter(|version| conversation::is_version(version))
            .map(str::to_owned),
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
    if !DEFAULT_EFFORT_LEVELS.contains(&effort.as_str()) {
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
        version: None,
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

/// 閒置的輸入框:上下緣(見 [`claude_composer`],上緣可能帶對話名稱)夾著一行以 `❯` 或 `>` 開頭的輸入列(也認 `│ > ` 框線版);`❯ 1. Yes` 這種編號選項是對話框。
fn has_idle_input_box(screen: &str) -> bool {
    // 只有頂格的行能是輸入列(縮排的 `❯`／`>` 是回覆內文或草稿續行),所以保留左側縮排。
    let lines: Vec<&str> = screen.split('\n').map(str::trim_end).collect();
    let is_prompt = |line: &str| {
        let text = line.strip_prefix('│').map_or(line, str::trim);
        let Some(rest) = text.strip_prefix('❯').or_else(|| text.strip_prefix('>')) else {
            return false;
        };
        let rest = rest.trim();
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        !(digits > 0 && rest[digits..].starts_with('.'))
    };
    (1..lines.len().saturating_sub(1))
        .any(|index| is_prompt(lines[index]) && claude_composer::is_top_edge(lines[index - 1], lines[index]) && claude_composer::is_rule(lines[index + 1]))
}

// MARK: - 讀取(連 herdr、讀檔)

/// 畫面可見區的文字;讀不到(herdr 失敗)回 `None`,不讓整個請求失敗。
pub(crate) async fn visible_screen(herdr: &HerdrClient, pane_id: &str) -> Option<String> {
    let result = herdr
        .request("pane.read", json!({"pane_id": pane_id, "source": "visible", "format": "text"}))
        .await
        .ok()?;
    result["read"]["text"].as_str().map(str::to_owned)
}

fn now_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// 這個 Agent 能不能由主機切換這一項:切換方式(Shift+Tab 輪替、`/model` 與 `/effort` 面板)的有無只在設定表。
pub(crate) fn can_switch(agent: AgentKind, control: AgentSwitchControl) -> bool {
    let profile = profile(agent);
    match control {
        AgentSwitchControl::PermissionMode => profile.permission_modes != PermissionModes::None,
        AgentSwitchControl::Model => profile.switchable_model,
        AgentSwitchControl::Effort => profile.switchable_effort,
        AgentSwitchControl::Ultracode => profile.ultracode,
        AgentSwitchControl::Unrecognized => false,
    }
}

/// 切換這一項是否只能在 Agent 閒置時做。Claude Code 工作中 `/model`、`/effort` 會立刻打開面板、不中斷目前這一輪
/// (2.1.355 實測,raychiutw/purrdr.host#428);Antigravity 的輪替只驗證過閒置。
pub(crate) fn switch_needs_idle(agent: AgentKind, control: AgentSwitchControl) -> bool {
    match control {
        AgentSwitchControl::Model | AgentSwitchControl::Effort | AgentSwitchControl::Ultracode => false,
        AgentSwitchControl::PermissionMode => profile(agent).permission_switch_idle_only,
        AgentSwitchControl::Unrecognized => false,
    }
}

/// 讀取一個 Pane 的 Agent 控制所需的全部(讀取與切換共用,切換前後各讀一次)。
pub(crate) struct Gathered {
    pub kind: Option<AgentKind>,
    /// herdr 回報的 agent 名稱。
    pub name: String,
    /// herdr 回報的 Agent 狀態。
    pub status: AgentStatus,
    pub version: Option<String>,
    pub controls: Controls,
    pub session: Option<String>,
    pub transcript_path: Option<PathBuf>,
}

impl Gathered {
    /// 寫成協定的狀態;讀取結果與切換結果共用這一個。
    pub(crate) fn into_state(self) -> AgentControlsState {
        AgentControlsState {
            agent: self.kind.map(|_| self.name),
            agent_version: self.version,
            model: self.controls.model.into_protocol(),
            effort: self.controls.effort.into_protocol(),
            permission_mode: self.controls.permission_mode.into_protocol(),
            approval_policy: self.controls.approval_policy,
            permission_mode_options: self.controls.permission_mode_options.into_iter().map(str::to_owned).collect(),
            effort_options: self.controls.effort_options,
            effort_options_source: self.controls.effort_options_source.map(|source| source.wire().to_owned()),
            ultracode: Some(self.controls.ultracode.into_protocol()),
            model_options: None,
        }
    }
}

/// 要讀的 Agent 與它的 session;不論由 herdr 或其他來源回報。
pub(crate) struct Subject {
    pub kind: Option<AgentKind>,
    /// 回報的 agent 名稱。
    pub name: String,
    pub status: AgentStatus,
    pub session: Option<AgentSessionInfo>,
}

/// 找出這個 Pane 的 Agent 與 session 再讀;讀不到 Pane 時回要送出的錯誤。
pub(crate) async fn gather(
    herdr: &HerdrClient,
    state: &HerdrState,
    environment: &TranscriptEnvironment,
    request_id: &str,
    pane_id: &str,
) -> Result<Gathered, Box<ServerMessage>> {
    if !pane_terminal::is_valid_target(pane_id) {
        return Err(Box::new(error(Some(request_id.to_owned()), ErrorCode::InvalidMessage, "invalid pane_id")));
    }
    let snapshot = match state.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(failure) => return Err(Box::new(herdr_error(request_id.to_owned(), SNAPSHOT_METHOD, failure))),
    };
    let Some(entry) = snapshot.agent(pane_id) else {
        return Err(Box::new(error(Some(request_id.to_owned()), ErrorCode::HerdrError, "pane has no agent")));
    };
    let name = entry.agent.clone().unwrap_or_default();
    let subject = Subject {
        kind: AgentKind::from_herdr(&name),
        name,
        status: entry.agent_status.unwrap_or(AgentStatus::Unknown),
        session: entry.session_info(),
    };
    Ok(read(environment, state.switch_observations(), pane_id, subject, visible_screen(herdr, pane_id)).await)
}

/// 取三種來源,依優先序合成。`screen` 只在這種 Agent 的畫面有用時才讀。
pub(crate) async fn read(
    environment: &TranscriptEnvironment,
    observations: &SwitchObservations,
    pane_id: &str,
    subject: Subject,
    screen: impl Future<Output = Option<String>>,
) -> Gathered {
    let Subject {
        kind,
        name,
        status,
        session: session_info,
    } = subject;
    let session = session_info.as_ref().map(|session| session.value.clone());
    let (transcript, version, transcript_path) = match (kind, session_info) {
        (Some(kind), Some(session)) => {
            let environment = environment.clone();
            blocking(move || {
                let path = transcript::locate(&environment, &session).ok()?;
                let facts = conversation::facts_of(&path, kind).ok()?;
                Some((path, facts))
            })
            .await
            .map_or((None, None, None), |(path, facts)| {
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
                        ultracode: facts.ultracode().map(str::to_owned),
                    }),
                    version,
                    Some(path),
                )
            })
        }
        _ => (None, None, None),
    };

    let status_file = match (kind, &session, &environment.home) {
        (Some(AgentKind::Antigravity), Some(session), Some(home)) if crate::claude_usage::is_valid_session_id(session) => {
            let path = home.join(crate::antigravity_usage::SESSIONS_DIRECTORY).join(format!("{session}.json"));
            blocking(move || crate::claude_usage::read_json_file(&path))
                .await
                .and_then(|file| parse_status_file(&file, now_seconds(), crate::antigravity_usage::SESSION_RETENTION.as_secs()))
        }
        _ => None,
    };

    // 順序號要在讀畫面之前取:比觀察舊的畫面不採用。
    let ticket = observations.ticket();
    let screen = if matches!(kind, Some(AgentKind::Claude | AgentKind::Antigravity)) {
        screen.await
    } else {
        None
    };

    // Antigravity 的版本在 status line 檔(沒有就是未知,不回報)。
    let version = version.or_else(|| status_file.as_ref().and_then(|line| line.version.clone()));
    let model_catalog = if kind == Some(AgentKind::Claude) {
        let directory = environment
            .claude_config_dir
            .clone()
            .or_else(|| environment.home.as_ref().map(|home| home.join(".claude")));
        blocking(move || directory.and_then(|directory| crate::model_catalog::read_claude_cache(&directory))).await
    } else {
        None
    };

    let observed = if kind == Some(AgentKind::Claude) {
        let (observations, pane_id, session) = (observations.clone(), pane_id.to_owned(), session.clone());
        let (path, screen) = (transcript_path.clone(), screen.clone());
        blocking(move || {
            Some(observations.observed(&Current {
                pane_id: &pane_id,
                session: session.as_deref(),
                transcript: path.as_deref(),
                screen: screen.as_deref(),
                ticket,
            }))
        })
        .await
    } else {
        None
    };

    let controls = resolve(&Inputs {
        observed: observed.as_ref(),
        agent: kind,
        transcript: transcript.as_ref(),
        status_file: status_file.as_ref(),
        screen: screen.as_deref(),
        model_catalog: model_catalog.as_deref(),
    });
    if let Some(kind) = kind {
        // 診斷用固定的 Agent 種類名稱,不用 herdr 回報的原字串;共用判讀診斷模組去重。
        for control in controls.unknown_controls() {
            note_unknown(
                Interpretation::AgentControl {
                    agent: kind.herdr_name(),
                    control,
                },
                version.as_deref(),
            );
        }
    }
    Gathered {
        kind,
        name,
        status,
        version,
        controls,
        session,
        transcript_path,
    }
}

/// `agent.controls`。
pub(crate) async fn handle(herdr: &HerdrClient, state: &HerdrState, environment: &TranscriptEnvironment, request: AgentControls) -> ServerMessage {
    match gather(herdr, state, environment, &request.request_id, &request.pane_id).await {
        Ok(gathered) => ServerMessage::AgentControlsResult(into_result(request.request_id, gathered.into_state())),
        Err(message) => *message,
    }
}

pub(crate) fn into_result(request_id: String, state: AgentControlsState) -> AgentControlsResult {
    AgentControlsResult {
        request_id,
        agent: state.agent,
        agent_version: state.agent_version,
        model: state.model,
        effort: state.effort,
        permission_mode: state.permission_mode,
        approval_policy: state.approval_policy,
        permission_mode_options: state.permission_mode_options,
        effort_options: state.effort_options,
        effort_options_source: state.effort_options_source,
        ultracode: state.ultracode,
        model_options: state.model_options,
    }
}

#[cfg(test)]
mod tests;
