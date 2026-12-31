//! 對話紀錄裡還在跑的背景 Agent。只有 Claude Code 會寫這些紀錄。
//!
//! 啟動、叫回來與結束都在主對話紀錄裡,帶子 Agent 的識別碼;種類在 `subagents/` 的 `meta.json`。
//! 識別碼不會出現在終端機畫面上,停止時只能用名稱對,所以名稱分不出來的不給識別碼。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::Path;

use serde_json::Value;

use crate::agent_stop_one::{Target, is_shown_as};
use crate::transcript::TranscriptFailure;
use crate::transcript_reads::{is_safe_delegation_id, subagents_folder};

/// 子 Agent 這一輪做完、自己開的背景工作還在跑時,通知裡的字樣(2.1.358);狀態寫的是 `completed`。
const STILL_WAITING: &str = "stopped with background work of its own still running";

/// Agent 以 TaskStop 停掉背景工作的結果(2.1.358);停的是背景指令或 workflow 時沒有結束通知。
const STOPPED_BY_AGENT: &str = "Successfully stopped task: ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    pub id: String,
    pub name: String,
    pub kind: Option<String>,
    /// 自己這一輪做完了,在等自己開的背景工作;`/tasks` 上沒有它。
    pub is_waiting: bool,
    /// 畫面上看得出是它。
    pub can_be_told_apart: bool,
}

impl Running {
    /// 在畫面上認它要看的東西;分不出是哪一個時沒有。
    pub fn target(&self) -> Option<Target> {
        self.can_be_told_apart
            .then(|| Target::agent(&self.name, self.kind.as_deref().unwrap_or_default()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Running,
    /// 自己這一輪做完了,在等自己開的背景工作,做完會再接著做。
    Waiting,
    Killed,
    /// 自己做完或失敗。
    Ended,
}

/// 紀錄裡啟動過的背景 Agent:識別碼與名稱依啟動順序,以及每一個現在的狀態。
struct Launched {
    names: Vec<(String, String)>,
    fates: HashMap<String, Fate>,
}

fn launched(transcript: &Path) -> Result<Launched, TranscriptFailure> {
    let file = std::fs::File::open(transcript).map_err(|failure| match failure.kind() {
        ErrorKind::NotFound => TranscriptFailure::Absent,
        _ => TranscriptFailure::Unreadable,
    })?;
    let mut names: Vec<(String, String)> = Vec::new();
    let mut fates = HashMap::new();
    for line in BufReader::new(file).split(b'\n') {
        let line = line.map_err(|_| TranscriptFailure::Unreadable)?;
        match event(&line) {
            Some(Event::Launched { id, name }) => {
                if !names.iter().any(|(known, _)| *known == id) {
                    names.push((id.clone(), name));
                }
                fates.insert(id, Fate::Running);
            }
            Some(Event::Resumed(id)) => {
                fates.insert(id, Fate::Running);
            }
            Some(Event::Told { id, fate }) => {
                fates.insert(id, fate);
            }
            None => {}
        }
    }
    Ok(Launched { names, fates })
}

/// 紀錄裡沒有這一個時是空的。
pub(crate) fn fate(transcript: &Path, id: &str) -> Result<Option<Fate>, TranscriptFailure> {
    Ok(launched(transcript)?.fates.get(id).copied())
}

/// 還在跑的,依啟動順序。
pub(crate) fn running(transcript: &Path) -> Result<Vec<Running>, TranscriptFailure> {
    let Launched { names: mut launched, fates } = launched(transcript)?;
    launched.retain(|(id, _)| matches!(fates.get(id), Some(Fate::Running | Fate::Waiting)));
    let folder = subagents_folder(transcript);
    let nested = nested_names(&folder);
    let names: Vec<String> = launched.iter().map(|(_, name)| name.clone()).chain(nested).collect();
    Ok(launched
        .into_iter()
        .map(|(id, name)| {
            let kind = meta(&folder, &id).and_then(|meta| meta["agentType"].as_str().map(str::to_owned));
            let same_names = names.iter().filter(|other| is_shown_as(other, &name)).count();
            let is_waiting = fates.get(&id) == Some(&Fate::Waiting);
            Running {
                is_waiting,
                can_be_told_apart: !is_waiting && kind.is_some() && !name.trim().is_empty() && same_names == 1,
                id,
                name,
                kind,
            }
        })
        .collect())
}

pub(crate) enum Event {
    Launched { id: String, name: String },
    Resumed(String),
    Told { id: String, fate: Fate },
}

/// 一行說了哪個背景工作怎麼了;背景指令與 workflow 的結束也是同樣的寫法,識別碼是它們的 task id。
pub(crate) fn event(line: &[u8]) -> Option<Event> {
    let line = std::str::from_utf8(line).ok()?;
    let is_result = ["\"async_launched\"", "\"resumedAgentId\"", STOPPED_BY_AGENT]
        .iter()
        .any(|sign| line.contains(sign));
    if !is_result && !line.contains("<task-id>") {
        return None;
    }
    let record: Value = serde_json::from_str(line).ok()?;
    let id = |value: &Value| value.as_str().filter(|id| is_safe_delegation_id(id)).map(str::to_owned);
    let result = &record["toolUseResult"];
    if result["status"] == "async_launched" {
        return Some(Event::Launched {
            id: id(&result["agentId"])?,
            name: result["description"].as_str().unwrap_or_default().to_owned(),
        });
    }
    if let Some(id) = id(&result["resumedAgentId"]) {
        return Some(Event::Resumed(id));
    }
    if result["message"].as_str().is_some_and(|message| message.starts_with(STOPPED_BY_AGENT)) {
        let (id, fate) = (id(&result["task_id"])?, Fate::Killed);
        return Some(Event::Told { id, fate });
    }
    let told = match record["type"].as_str()? {
        "queue-operation" if record["operation"] == "enqueue" => record["content"].as_str(),
        "user" => record["message"]["content"].as_str(),
        _ => None,
    }?;
    let (_, rest) = told.trim_start().strip_prefix("<task-notification>")?.split_once("<task-id>")?;
    let (id, rest) = rest.split_once("</task-id>")?;
    let rest = rest.split_once("<result>").map_or(rest, |(about, _)| about);
    let fate = match () {
        () if !rest.contains("<status>") => return None,
        () if rest.contains("<status>killed</status>") => Fate::Killed,
        () if rest.contains(STILL_WAITING) => Fate::Waiting,
        () => Fate::Ended,
    };
    Some(Event::Told { id: id.to_owned(), fate })
}

fn meta(folder: &Path, id: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(folder.join(format!("agent-{id}.meta.json"))).ok()?).ok()
}

/// 子 Agent 自己啟動的子 Agent 也會列在同一份清單上,但不在主對話紀錄裡;不知道有沒有結束,一律當成同名。
fn nested_names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().filter_map(Result::ok);
    entries
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".meta.json"))
        .filter_map(|entry| serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok())
        .filter(|meta| meta["spawnDepth"].as_i64().is_some_and(|depth| depth > 1))
        .filter_map(|meta| meta["description"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests;
