//! 一份 Claude Code 對話紀錄裡還沒做完的事:正在跑的指令、背景工作與 workflow。
//!
//! 紀錄只會往後加,所以記住讀到哪裡、只看新的行;檔案變短或讀過的部分變了就重讀。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::agent_stop_one::is_shown_as;
use crate::background_agents::{self, Event, Fate};
use crate::transcript::TranscriptFailure;
use crate::transcript_reads::is_safe_delegation_id;

/// Claude Code 執行指令的工具;Windows 上是 `PowerShell`。
const SHELL_TOOLS: [&str; 2] = ["Bash", "PowerShell"];
const ANCHOR_BYTES: usize = 1024;

#[derive(Debug, Default)]
pub(crate) struct OpenWork {
    read_to: u64,
    /// `read_to` 之前的最後一段,用來認出檔案換過了。
    anchor: Vec<u8>,
    message: Option<String>,
    shells: HashMap<String, Shell>,
    /// 還沒有結果的指令。
    unanswered: HashSet<String>,
    workflows: Vec<Workflow>,
    fates: HashMap<String, Fate>,
}

/// 一次執行指令的工具呼叫。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Shell {
    pub started: Option<SystemTime>,
    pub has_result: bool,
    pub background: Option<Background>,
}

/// 在背景執行的指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Background {
    pub task: String,
    /// 紀錄寫的輸出檔位置;舊版沒有。
    pub output: Option<PathBuf>,
}

#[derive(Debug)]
struct Workflow {
    run: String,
    task: String,
    name: String,
}

/// 一個 workflow 能不能單獨停。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkflowStanding {
    Running {
        name: String,
        task: String,
    },
    /// 還在跑,但畫面上分不出是哪一個。
    Ambiguous,
    Ended,
    /// 這份紀錄沒有它。
    Unknown,
}

impl OpenWork {
    pub fn read(transcript: &Path) -> Result<Self, TranscriptFailure> {
        let mut work = OpenWork::default();
        work.catch_up(transcript)?;
        Ok(work)
    }

    /// 讀進上次之後新增的完整行。
    pub fn catch_up(&mut self, transcript: &Path) -> Result<(), TranscriptFailure> {
        let unreadable = |_| TranscriptFailure::Unreadable;
        let mut file = File::open(transcript).map_err(|failure| match failure.kind() {
            ErrorKind::NotFound => TranscriptFailure::Absent,
            _ => TranscriptFailure::Unreadable,
        })?;
        file.seek(SeekFrom::Start(self.read_to - self.anchor.len() as u64)).map_err(unreadable)?;
        let mut before = Vec::new();
        file.by_ref().take(self.anchor.len() as u64).read_to_end(&mut before).map_err(unreadable)?;
        if before != self.anchor {
            *self = OpenWork::default();
            file.seek(SeekFrom::Start(0)).map_err(unreadable)?;
        }
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            reader.read_until(b'\n', &mut line).map_err(unreadable)?;
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.note(&line);
            self.read_to += line.len() as u64;
            self.anchor.extend_from_slice(&line[line.len().saturating_sub(ANCHOR_BYTES)..]);
            let excess = self.anchor.len().saturating_sub(ANCHOR_BYTES);
            self.anchor.drain(..excess);
        }
    }

    pub fn shell(&self, call: &str) -> Option<&Shell> {
        self.shells.get(call)
    }

    pub fn unanswered(&self) -> &HashSet<String> {
        &self.unanswered
    }

    pub fn background_tasks(&self) -> impl Iterator<Item = &str> {
        self.shells
            .values()
            .filter_map(|shell| shell.background.as_ref())
            .map(|background| background.task.as_str())
    }

    /// 紀錄裡沒有這個背景工作時是空的。
    pub fn has_ended(&self, task: &str) -> Option<bool> {
        self.fates.get(task).map(|fate| matches!(fate, Fate::Killed | Fate::Ended))
    }

    pub fn workflow(&self, run: &str) -> WorkflowStanding {
        let is_running = |workflow: &&Workflow| self.has_ended(&workflow.task) == Some(false);
        let Some(found) = self.workflows.iter().filter(is_running).find(|workflow| workflow.run == run) else {
            let was_launched = self.workflows.iter().any(|workflow| workflow.run == run);
            return if was_launched { WorkflowStanding::Ended } else { WorkflowStanding::Unknown };
        };
        let same_names = self.workflows.iter().filter(is_running).filter(|other| is_shown_as(&other.name, &found.name));
        if found.name.trim().is_empty() || same_names.count() > 1 {
            return WorkflowStanding::Ambiguous;
        }
        WorkflowStanding::Running {
            name: found.name.clone(),
            task: found.task.clone(),
        }
    }

    fn note(&mut self, line: &[u8]) {
        match background_agents::event(line) {
            Some(Event::Launched { id, .. } | Event::Resumed(id)) => {
                self.fates.insert(id, Fate::Running);
            }
            Some(Event::Told { id, fate }) => {
                self.fates.insert(id, fate);
            }
            None => {}
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        match record["type"].as_str() {
            Some("assistant") => self.note_calls(&record),
            Some("user") => self.note_results(&record),
            _ => {}
        }
    }

    fn note_calls(&mut self, record: &Value) {
        let message = record["message"]["id"].as_str();
        if message.is_none() || message != self.message.as_deref() {
            self.unanswered.clear();
            self.message = message.map(str::to_owned);
        }
        for call in blocks(record, "tool_use") {
            let is_shell = call["name"].as_str().is_some_and(|name| SHELL_TOOLS.contains(&name));
            let Some(id) = call["id"].as_str().filter(|_| is_shell) else {
                continue;
            };
            let started = record["timestamp"].as_str().and_then(|time| humantime::parse_rfc3339(time).ok());
            self.shells.insert(id.to_owned(), Shell { started, ..Shell::default() });
            self.unanswered.insert(id.to_owned());
        }
    }

    fn note_results(&mut self, record: &Value) {
        let outcome = &record["toolUseResult"];
        self.note_workflow(outcome);
        let mut answered = false;
        for result in blocks(record, "tool_result") {
            answered = true;
            let Some(id) = result["tool_use_id"].as_str() else {
                continue;
            };
            self.unanswered.remove(id);
            if let Some(shell) = self.shells.get_mut(id) {
                shell.has_result = true;
                shell.background = outcome["backgroundTaskId"]
                    .as_str()
                    .filter(|task| is_safe_delegation_id(task))
                    .map(|task| Background {
                        task: task.to_owned(),
                        output: outcome["backgroundOutputPath"].as_str().map(PathBuf::from),
                    });
            }
        }
        if !answered && outcome.is_null() {
            self.unanswered.clear();
        }
    }

    fn note_workflow(&mut self, outcome: &Value) {
        if outcome["taskType"] != "local_workflow" || outcome["status"] != "async_launched" {
            return;
        }
        let (Some(run), Some(task)) = (outcome["runId"].as_str(), outcome["taskId"].as_str()) else {
            return;
        };
        self.workflows.retain(|workflow| workflow.run != run);
        self.workflows.push(Workflow {
            run: run.to_owned(),
            task: task.to_owned(),
            name: outcome["workflowName"].as_str().unwrap_or_default().to_owned(),
        });
        self.fates.insert(task.to_owned(), Fate::Running);
    }
}

fn blocks<'a>(record: &'a Value, kind: &'static str) -> impl Iterator<Item = &'a Value> {
    let content = record["message"]["content"].as_array().into_iter().flatten();
    content.filter(move |block| block["type"] == kind)
}
