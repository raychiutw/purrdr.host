//! 已確認的 Agent 控制切換,記成比對話紀錄新的觀察(raychiutw/purrdr.host#437,ADR-0041)。
//!
//! 為什麼需要:工作中以面板或指令切換時,Claude Code **不寫任何指令輸出**到對話紀錄;同一輪後續回覆的 effort 仍是舊的
//! (2.1.356 實測)。只讀紀錄與畫面,切換後的讀取會回舊值。
//!
//! 來源先後只在 [`precedence`]:畫面上比切換新的值 > 切換之後紀錄裡的相同欄位 > 切換的觀察。順序只看紀錄位置
//! (位元組位移)與「之後有沒有新的一輪」,不看時間。紀錄或畫面勝出後觀察即失效;換 session、Agent 結束時清掉。
//! 只存在記憶體,主機服務重啟後回到只讀紀錄與畫面。
//!
//! 併發:每次讀取在讀畫面前取一個順序號([`SwitchObservations::ticket`]),比觀察舊的畫面不採用;讀檔時不持有鎖。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::agent_controls;
use crate::agent_controls_switch::{effort_outputs, model_key, model_outputs, ultracode_outputs};
use crate::agent_kind::AgentKind;
use crate::claude_transcript::is_harness;
use crate::conversation::ConversationFacts;
use crate::herdr_snapshot::HerdrSnapshot;
use crate::protocol::AgentSwitchControl as Control;

/// 切換之後紀錄裡出現的同一欄位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// 指令輸出、權限模式紀錄:明寫的設定。
    Setting,
    /// 回覆帶的值,之前已有切換後的新一輪。
    NewTurnReply,
    /// 回覆帶的值,但屬於切換當下還在跑的那一輪(effort 仍是舊的)。
    InFlightReply,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub value: String,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// 切換的值仍是最新的。
    Observation,
    /// 紀錄已經跟上或更新:觀察失效。
    Record,
    /// 畫面上有比切換新的值(使用者在終端機改了):以它取代觀察。
    Screen(String),
}

fn same(control: Control, left: &str, right: &str) -> bool {
    if control == Control::Model {
        let (left, right) = (model_key(left), model_key(right));
        left == right || left.contains(&right) || right.contains(&left)
    } else {
        left == right
    }
}

/// 來源先後。`screen` 是畫面上**比切換新**的值(呼叫端已排除切換前就在畫面上的舊輸出)。
pub(crate) fn precedence(control: Control, observed: &str, records: &[Record], screen: Option<&str>) -> Verdict {
    if let Some(seen) = screen
        && !same(control, seen, observed)
    {
        return Verdict::Screen(seen.to_owned());
    }
    let caught_up = records
        .iter()
        .any(|record| record.origin != Origin::InFlightReply || same(control, &record.value, observed));
    if caught_up { Verdict::Record } else { Verdict::Observation }
}

/// 切換成功時記下的觀察。
#[derive(Debug, Clone)]
struct Observation {
    value: String,
    /// 紀錄已讀到的位置(之後的內容才算新)。
    offset: u64,
    /// 切換之後出現過新的一輪(新的提示或排隊中的訊息被處理)。
    new_turn: bool,
    /// 記下時畫面上的指令輸出值;同一個值的次數變多才算新的。
    screen_baseline: Vec<String>,
    /// 記下時的順序號(辨認是不是同一筆觀察)。
    recorded: u64,
    /// 最後一次採用畫面的讀取順序號;比它舊的讀取手上是舊畫面。
    screen_ticket: u64,
}

#[derive(Debug, Default)]
struct PaneObservations {
    session: Option<String>,
    transcript: Option<PathBuf>,
    /// 這份記錄建立時的順序號:更早開始的讀取看到別的 session 時不清掉它。
    since: u64,
    values: Vec<(Control, Observation)>,
    /// Shift+Tab 輪一圈沒看到 plan 時的模型(`model_key`;讀不出是空字串)。換模型後重新判斷。
    plan_unreachable: Option<String>,
}

/// 讀取時套用的結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Observed {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub ultracode: Option<String>,
    pub plan_unreachable: Option<String>,
}

/// 全主機服務共用(每條連線看到同一份)。以 Pane 為鍵,session 不同就整份丟掉。只記 Claude Code。
#[derive(Debug, Clone, Default)]
pub(crate) struct SwitchObservations {
    panes: Arc<Mutex<HashMap<String, PaneObservations>>>,
    tickets: Arc<AtomicU64>,
}

/// 讀取與記錄時看到的現況。
pub(crate) struct Current<'a> {
    pub pane_id: &'a str,
    pub session: Option<&'a str>,
    pub transcript: Option<&'a Path>,
    pub screen: Option<&'a str>,
    /// 這次讀取的順序號(`ticket`);記錄觀察時不看。
    pub ticket: u64,
}

impl SwitchObservations {
    /// 一次讀取的順序號:在讀畫面之前取。
    pub(crate) fn ticket(&self) -> u64 {
        self.tickets.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 記下一次已確認的切換。讀檔,要在 blocking 執行緒呼叫。
    pub(crate) fn record(&self, current: &Current, control: Control, value: &str) {
        let offset = current.transcript.map_or(0, complete_length);
        let recorded = self.ticket();
        let observation = Observation {
            value: value.to_owned(),
            offset,
            new_turn: false,
            screen_baseline: current.screen.map(|screen| screen_outputs(control, screen)).unwrap_or_default(),
            recorded,
            screen_ticket: recorded,
        };
        let mut panes = self.panes.lock().unwrap();
        let pane = pane_for(&mut panes, current, recorded);
        pane.values.retain(|(existing, _)| *existing != control);
        pane.values.push((control, observation));
    }

    /// 切換沒確認到結果:畫面與紀錄自己說話。
    pub(crate) fn forget(&self, pane_id: &str, control: Control) {
        if let Some(pane) = self.panes.lock().unwrap().get_mut(pane_id) {
            pane.values.retain(|(existing, _)| *existing != control);
        }
    }

    pub(crate) fn mark_plan_unreachable(&self, current: &Current, model: Option<&str>) {
        let since = self.ticket();
        pane_for(&mut self.panes.lock().unwrap(), current, since).plan_unreachable = Some(model.map(model_key).unwrap_or_default());
    }

    /// 還有效的觀察;順便丟掉失效的。讀檔,要在 blocking 執行緒呼叫。
    pub(crate) fn observed(&self, current: &Current) -> Observed {
        // 先複製出來:讀紀錄檔時不持有全域鎖。
        let pending = {
            let mut panes = self.panes.lock().unwrap();
            let Some(pane) = panes.get_mut(current.pane_id) else {
                return Observed::default();
            };
            if pane.session.as_deref() != current.session {
                if current.ticket > pane.since {
                    panes.remove(current.pane_id);
                }
                return Observed::default();
            }
            // 紀錄檔換了(同一個 session 理應不會):舊位置沒有意義。
            if let Some(path) = current.transcript {
                if pane.transcript.as_deref().is_some_and(|known| known != path) {
                    pane.values.clear();
                }
                pane.transcript = Some(path.to_owned());
            }
            pane.values.clone()
        };
        let judged: Vec<(Control, Observation, Option<Observation>)> = pending
            .into_iter()
            .map(|(control, before)| {
                let after = judge(control, before.clone(), current);
                (control, before, after)
            })
            .collect();

        let mut panes = self.panes.lock().unwrap();
        let Some(pane) = panes.get_mut(current.pane_id).filter(|pane| pane.session.as_deref() == current.session) else {
            return Observed::default();
        };
        for (control, before, after) in judged {
            let Some(index) = pane
                .values
                .iter()
                .position(|(existing, stored)| *existing == control && stored.recorded == before.recorded)
            else {
                continue;
            };
            let Some(after) = after else {
                pane.values.remove(index);
                continue;
            };
            let stored = &mut pane.values[index].1;
            if after.screen_ticket > stored.screen_ticket {
                stored.value = after.value;
                stored.screen_baseline = after.screen_baseline;
                stored.screen_ticket = after.screen_ticket;
            }
            if after.offset > stored.offset {
                stored.offset = after.offset;
                stored.new_turn = after.new_turn;
            }
        }
        let mut observed = Observed {
            plan_unreachable: pane.plan_unreachable.clone(),
            ..Observed::default()
        };
        for (control, observation) in &pane.values {
            let slot = match control {
                Control::Model => &mut observed.model,
                Control::Effort => &mut observed.effort,
                Control::PermissionMode => &mut observed.permission_mode,
                Control::Ultracode => &mut observed.ultracode,
                Control::Unrecognized => continue,
            };
            *slot = Some(observation.value.clone());
        }
        observed
    }

    /// 已經不在的 Pane 的觀察清掉。
    pub(crate) fn keep_only(&self, is_listed: impl Fn(&str) -> bool) {
        self.panes.lock().unwrap().retain(|pane_id, _| is_listed(pane_id));
    }

    /// herdr 快照:Pane 不見、不再是 Claude Code、換了 session 的觀察清掉。
    pub(crate) fn retain(&self, snapshot: &HerdrSnapshot) {
        let mut panes = self.panes.lock().unwrap();
        if panes.is_empty() {
            return;
        }
        panes.retain(|pane_id, pane| {
            snapshot.agents.iter().any(|agent| {
                agent.pane_id.as_ref() == Some(pane_id)
                    && agent.agent.as_deref().and_then(AgentKind::from_herdr) == Some(AgentKind::Claude)
                    && agent.session_id().is_none_or(|session| pane.session.as_deref() == Some(session))
            })
        });
    }
}

/// 讀紀錄新增的部分與畫面,判斷這筆觀察是否還有效(`None` = 失效)。
fn judge(control: Control, mut observation: Observation, current: &Current) -> Option<Observation> {
    let records = match current.transcript {
        Some(path) => read_new(path, control, &mut observation)?,
        None => Vec::new(),
    };
    // 比觀察舊的讀取:畫面是切換前(或上一個畫面值之前)的。
    let screen = current.screen.filter(|_| current.ticket > observation.screen_ticket);
    let newer = screen.and_then(|screen| newer_on_screen(control, screen, &observation));
    match precedence(control, &observation.value, &records, newer.as_deref()) {
        Verdict::Observation => Some(observation),
        Verdict::Record => None,
        Verdict::Screen(value) => {
            observation.value = value;
            observation.screen_baseline = screen.map(|screen| screen_outputs(control, screen)).unwrap_or_default();
            observation.screen_ticket = current.ticket;
            Some(observation)
        }
    }
}

fn pane_for<'a>(panes: &'a mut HashMap<String, PaneObservations>, current: &Current, ticket: u64) -> &'a mut PaneObservations {
    let pane = panes.entry(current.pane_id.to_owned()).or_insert_with(|| PaneObservations {
        since: ticket,
        ..PaneObservations::default()
    });
    if pane.session.as_deref() != current.session {
        *pane = PaneObservations {
            session: current.session.map(str::to_owned),
            since: ticket,
            ..PaneObservations::default()
        };
    }
    if let Some(path) = current.transcript {
        pane.transcript = Some(path.to_owned());
    }
    pane
}

/// 一次最多讀這麼多新內容;更多的下次接著讀。
const READ_MAXIMUM_BYTES: u64 = 8 * 1024 * 1024;

/// 檔案裡到最後一個完整行為止的長度。
fn complete_length(path: &Path) -> u64 {
    const TAIL: u64 = 1024 * 1024;
    let read = || -> std::io::Result<u64> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let start = length.saturating_sub(TAIL);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(TAIL).read_to_end(&mut tail)?;
        Ok(tail.iter().rposition(|byte| *byte == b'\n').map_or(length, |at| start + at as u64 + 1))
    };
    read().unwrap_or(0)
}

/// 觀察位置之後新增的完整行裡,這一項的紀錄;推進位置。檔案比位置短(被換掉)或讀不到回 `None`。
/// 讀不到紀錄檔本身(還沒建立)時呼叫端不會走到這裡。
fn read_new(path: &Path, control: Control, observation: &mut Observation) -> Option<Vec<Record>> {
    let mut file = File::open(path).ok()?;
    if file.metadata().ok()?.len() < observation.offset {
        return None;
    }
    file.seek(SeekFrom::Start(observation.offset)).ok()?;
    // 一次讀到上限為止,但每一行都讀完整:超過上限的單行(大圖的提示)位置照樣前進。
    let mut reader = BufReader::new(file);
    let mut records = Vec::new();
    let mut line = Vec::new();
    let mut consumed = 0;
    while consumed < READ_MAXIMUM_BYTES {
        line.clear();
        let length = reader.read_until(b'\n', &mut line).ok()?;
        if length == 0 || line.last() != Some(&b'\n') {
            break;
        }
        consumed += length as u64;
        observation.offset += length as u64;
        let text = String::from_utf8_lossy(&line);
        let Ok(object) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if starts_turn(&object) {
            observation.new_turn = true;
        }
        if let Some(record) = record_of(control, &object, &text, observation.new_turn) {
            records.push(record);
        }
    }
    Some(records)
}

/// 對話紀錄 `offset` 之後新增的 Ultracode 指令輸出(最後一筆)。讀檔,要在 blocking 執行緒呼叫。
pub(crate) fn recorded_ultracode_since(path: &Path, offset: u64) -> Option<String> {
    let mut observation = Observation {
        value: String::new(),
        offset,
        new_turn: false,
        screen_baseline: Vec::new(),
        recorded: 0,
        screen_ticket: 0,
    };
    read_new(path, Control::Ultracode, &mut observation)?.pop().map(|record| record.value)
}

/// 切換前先記下紀錄的位置。
pub(crate) fn transcript_mark(path: &Path) -> u64 {
    complete_length(path)
}

/// 使用者新送出的提示:之後的回覆用新的設定。系統寫的行(compact 摘要、任務通知等,判斷同對話解析的 `is_harness`)、
/// 插進進行中那一輪的排隊訊息(attachment)、工具結果、指令紀錄都不是。
fn starts_turn(object: &Value) -> bool {
    let Some(line) = object.as_object() else {
        return false;
    };
    if object["type"] != "user" || object["isSidechain"] == true || is_harness(line) {
        return false;
    }
    let content = &object["message"]["content"];
    let text = match content {
        Value::String(text) => text.as_str(),
        Value::Array(blocks) => {
            if blocks.iter().any(|block| block["type"] == "tool_result") {
                return false;
            }
            blocks.iter().find_map(|block| block["text"].as_str()).unwrap_or_default()
        }
        _ => return false,
    };
    !["<command-name>", "<local-command", "<task-notification>", "[Request interrupted"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// 這一行對這一項說了什麼(判讀與 `agent.controls` 讀紀錄同一套)。
fn record_of(control: Control, object: &Value, line: &str, new_turn: bool) -> Option<Record> {
    let mut facts = ConversationFacts::default();
    facts.apply(AgentKind::Claude, line);
    let value = match control {
        Control::Model => facts.metadata().and_then(|metadata| metadata.model),
        Control::Effort => facts.metadata().and_then(|metadata| metadata.effort),
        Control::PermissionMode => facts.permission_mode().map(str::to_owned),
        Control::Ultracode => facts.ultracode().map(str::to_owned),
        Control::Unrecognized => None,
    }?;
    let origin = match (object["type"].as_str(), new_turn) {
        (Some("assistant"), false) => Origin::InFlightReply,
        (Some("assistant"), true) => Origin::NewTurnReply,
        _ => Origin::Setting,
    };
    Some(Record { value, origin })
}

/// 畫面上這一項的指令輸出值,由上到下。
fn screen_outputs(control: Control, screen: &str) -> Vec<String> {
    match control {
        Control::Model => model_outputs(screen).into_iter().map(|(name, _)| name).collect(),
        Control::Effort => effort_outputs(screen).into_iter().map(|(level, _)| level).collect(),
        Control::Ultracode => ultracode_outputs(screen).into_iter().filter(|state| state != "unavailable").collect(),
        Control::PermissionMode | Control::Unrecognized => Vec::new(),
    }
}

/// 畫面上比觀察新的值:狀態列(目前狀態),或多出來的指令輸出(切換前就在畫面上的不算)。
fn newer_on_screen(control: Control, screen: &str, observation: &Observation) -> Option<String> {
    if control == Control::PermissionMode {
        let seen = agent_controls::parse_claude_permission_mode(screen)?;
        // 一般模式沒有標示,只能推測;觀察到的是有標示的模式時,推測成一般代表已經切走了。
        return (seen.explicit || observation.value != "normal").then(|| seen.mode.to_owned());
    }
    let status = agent_controls::parse_claude_status_line(screen);
    let shown = match control {
        Control::Effort => status.map(|status| status.effort),
        Control::Ultracode => status.map(|status| if status.ultracode { "on" } else { "off" }.to_owned()),
        _ => None,
    };
    if let Some(shown) = shown.filter(|shown| !same(control, shown, &observation.value)) {
        return Some(shown);
    }
    let outputs = screen_outputs(control, screen);
    let last = outputs.last()?;
    let count = |list: &[String]| list.iter().filter(|value| *value == last).count();
    (count(&outputs) > count(&observation.screen_baseline)).then(|| last.clone())
}

#[cfg(test)]
mod tests;
