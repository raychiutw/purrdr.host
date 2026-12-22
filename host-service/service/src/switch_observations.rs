//! 已確認的 Agent 控制切換,記成比對話紀錄新的觀察(raychiutw/purrdr.host#437,ADR-0041)。
//!
//! 為什麼需要:工作中以面板或指令切換時,Claude Code **不寫任何指令輸出**到對話紀錄;同一輪後續回覆的 effort 仍是舊的
//! (2.1.356 實測)。只讀紀錄與畫面,切換後的讀取會回舊值。
//!
//! 來源先後只在 [`precedence`]:畫面上比切換新的值 > 切換之後紀錄裡的相同欄位 > 切換的觀察。順序只看紀錄位置
//! (位元組位移)與「之後有沒有新的一輪」,不看時間。紀錄或畫面勝出後觀察即失效;換 session、Agent 結束時清掉。
//! 只存在記憶體,主機服務重啟後回到只讀紀錄與畫面。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::agent_controls;
use crate::agent_controls_switch::{effort_outputs, model_key, model_outputs, ultracode_outputs};
use crate::agent_kind::AgentKind;
use crate::conversation::ConversationFacts;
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
}

#[derive(Debug, Default)]
struct PaneObservations {
    session: Option<String>,
    transcript: Option<PathBuf>,
    values: Vec<(Control, Observation)>,
    /// 這個 session 切不到 plan(Shift+Tab 輪替沒有、`/plan` 也不切模式)。
    plan_unreachable: bool,
}

/// 讀取時套用的結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Observed {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub ultracode: Option<String>,
    pub plan_unreachable: bool,
}

/// 全主機服務共用(每條連線看到同一份)。以 Pane 為鍵,session 不同就整份丟掉。只記 Claude Code。
#[derive(Debug, Clone, Default)]
pub(crate) struct SwitchObservations {
    panes: Arc<Mutex<HashMap<String, PaneObservations>>>,
}

/// 讀取與記錄時看到的現況。
pub(crate) struct Current<'a> {
    pub pane_id: &'a str,
    pub session: Option<&'a str>,
    pub transcript: Option<&'a Path>,
    pub screen: Option<&'a str>,
}

impl SwitchObservations {
    /// 記下一次已確認的切換。讀檔,要在 blocking 執行緒呼叫。
    pub(crate) fn record(&self, current: &Current, control: Control, value: &str) {
        let observation = Observation {
            value: value.to_owned(),
            offset: current.transcript.map_or(0, complete_length),
            new_turn: false,
            screen_baseline: current.screen.map(|screen| screen_outputs(control, screen)).unwrap_or_default(),
        };
        let mut panes = self.panes.lock().unwrap();
        let pane = pane_for(&mut panes, current);
        // 換模型後能不能進 plan 可能不同,重新試。
        if control == Control::Model {
            pane.plan_unreachable = false;
        }
        pane.values.retain(|(existing, _)| *existing != control);
        pane.values.push((control, observation));
    }

    /// 切換沒確認到結果:畫面與紀錄自己說話。
    pub(crate) fn forget(&self, pane_id: &str, control: Control) {
        if let Some(pane) = self.panes.lock().unwrap().get_mut(pane_id) {
            pane.values.retain(|(existing, _)| *existing != control);
        }
    }

    pub(crate) fn mark_plan_unreachable(&self, current: &Current) {
        pane_for(&mut self.panes.lock().unwrap(), current).plan_unreachable = true;
    }

    /// 還有效的觀察;順便丟掉失效的。讀檔,要在 blocking 執行緒呼叫。
    pub(crate) fn observed(&self, current: &Current) -> Observed {
        let mut panes = self.panes.lock().unwrap();
        let Some(pane) = panes.get_mut(current.pane_id) else {
            return Observed::default();
        };
        if pane.session.as_deref() != current.session {
            panes.remove(current.pane_id);
            return Observed::default();
        }
        // 紀錄檔換了(同一個 session 理應不會):舊位置沒有意義。
        if let Some(path) = current.transcript {
            if pane.transcript.as_deref().is_some_and(|known| known != path) {
                pane.values.clear();
            }
            pane.transcript = Some(path.to_owned());
        }
        pane.values.retain_mut(|(control, observation)| {
            let Some(records) = current.transcript.map_or(Some(Vec::new()), |path| read_new(path, *control, observation)) else {
                return false;
            };
            let screen = current.screen.and_then(|screen| newer_on_screen(*control, screen, observation));
            match precedence(*control, &observation.value, &records, screen.as_deref()) {
                Verdict::Observation => true,
                Verdict::Record => false,
                Verdict::Screen(value) => {
                    observation.value = value;
                    observation.screen_baseline = current.screen.map(|screen| screen_outputs(*control, screen)).unwrap_or_default();
                    true
                }
            }
        });
        let mut observed = Observed {
            plan_unreachable: pane.plan_unreachable,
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

    /// herdr 快照:Pane 不見、不再是 Claude Code、換了 session 的觀察清掉。
    pub(crate) fn retain(&self, snapshot: &Value) {
        let mut panes = self.panes.lock().unwrap();
        if panes.is_empty() {
            return;
        }
        let agents = snapshot["snapshot"]["agents"].as_array();
        panes.retain(|pane_id, pane| {
            agents.into_iter().flatten().any(|agent| {
                agent["pane_id"] == pane_id.as_str()
                    && agent["agent"].as_str().and_then(AgentKind::from_herdr) == Some(AgentKind::Claude)
                    && agent["agent_session"]["value"]
                        .as_str()
                        .is_none_or(|session| pane.session.as_deref() == Some(session))
            })
        });
    }
}

fn pane_for<'a>(panes: &'a mut HashMap<String, PaneObservations>, current: &Current) -> &'a mut PaneObservations {
    let pane = panes.entry(current.pane_id.to_owned()).or_default();
    if pane.session.as_deref() != current.session {
        *pane = PaneObservations {
            session: current.session.map(str::to_owned),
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
    let mut reader = BufReader::new(file.take(READ_MAXIMUM_BYTES));
    let mut records = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let length = reader.read_until(b'\n', &mut line).ok()?;
        if length == 0 || line.last() != Some(&b'\n') {
            return Some(records);
        }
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
}

/// 使用者的新提示,或工作中排隊、現在處理到的訊息:之後的回覆用新的設定。
fn starts_turn(object: &Value) -> bool {
    if object["type"] == "attachment" {
        return object["attachment"]["type"] == "queued_command";
    }
    if object["type"] != "user" || object["isMeta"] == true || object["isSidechain"] == true {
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
    !["<command-name>", "<local-command", "[Request interrupted"]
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
