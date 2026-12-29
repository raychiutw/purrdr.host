//! 對話紀錄裡還在跑的背景子代理(raychiutw/purrdr.host#549)。只有 Claude Code 會寫這些紀錄。
//!
//! 啟動、叫回來與結束都在主對話紀錄裡,帶子代理的識別碼;種類在 `subagents/` 的 `meta.json`。
//! 識別碼不會出現在終端機畫面上,停止時只能用名稱對,所以名稱分不出來的不給識別碼。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::Path;

use serde_json::Value;

use crate::agent_stop_one::{Target, is_shown_as};
use crate::transcript::TranscriptFailure;
use crate::transcript_reads::{is_safe_delegation_id, subagents_folder};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    pub id: String,
    pub name: String,
    pub kind: Option<String>,
    /// 畫面上看得出是它。
    pub can_be_told_apart: bool,
}

impl Running {
    /// 在畫面上認它要看的東西;分不出是哪一個時沒有。
    pub fn target(&self) -> Option<Target> {
        self.can_be_told_apart.then(|| Target {
            name: self.name.clone(),
            kind: self.kind.clone().unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Running,
    Killed,
    /// 自己做完或失敗。
    Ended,
}

/// 紀錄裡啟動過的背景子代理:識別碼與名稱依啟動順序,以及每一個現在的狀態。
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
            Some(Event::Ended { id, was_killed }) => {
                fates.insert(id, if was_killed { Fate::Killed } else { Fate::Ended });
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
    launched.retain(|(id, _)| fates.get(id) == Some(&Fate::Running));
    let folder = subagents_folder(transcript);
    let nested = nested_names(&folder);
    let names: Vec<String> = launched.iter().map(|(_, name)| name.clone()).chain(nested).collect();
    Ok(launched
        .into_iter()
        .map(|(id, name)| {
            let kind = meta(&folder, &id).and_then(|meta| meta["agentType"].as_str().map(str::to_owned));
            let same_names = names.iter().filter(|other| is_shown_as(other, &name)).count();
            Running {
                can_be_told_apart: kind.is_some() && !name.trim().is_empty() && same_names == 1,
                id,
                name,
                kind,
            }
        })
        .collect())
}

enum Event {
    Launched { id: String, name: String },
    Resumed(String),
    Ended { id: String, was_killed: bool },
}

fn event(line: &[u8]) -> Option<Event> {
    let line = std::str::from_utf8(line).ok()?;
    let is_result = line.contains("\"async_launched\"") || line.contains("\"resumedAgentId\"");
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
    let told = match record["type"].as_str()? {
        "queue-operation" if record["operation"] == "enqueue" => record["content"].as_str(),
        "user" => record["message"]["content"].as_str(),
        _ => None,
    }?;
    let (_, rest) = told.trim_start().strip_prefix("<task-notification>")?.split_once("<task-id>")?;
    let (ended, rest) = rest.split_once("</task-id>")?;
    rest.contains("<status>").then(|| Event::Ended {
        id: ended.to_owned(),
        was_killed: rest.contains("<status>killed</status>"),
    })
}

fn meta(folder: &Path, id: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(folder.join(format!("agent-{id}.meta.json"))).ok()?).ok()
}

/// 子代理自己啟動的子代理也會列在同一份清單上,但不在主對話紀錄裡;不知道有沒有結束,一律當成同名。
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
