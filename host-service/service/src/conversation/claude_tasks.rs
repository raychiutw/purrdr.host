//! Claude Code 以 Task 工具列的待辦。紀錄裡只有一次次的建立與更新,要從頭累積;漏看了什麼就不給清單。

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use super::{parse_time, todo, todo_status};
use crate::protocol::ConversationTodo;
use crate::transcript_json::string;

/// 互動模式在全部完成後這麼久就自己清掉清單,紀錄裡不會寫(錄製 2.1.358)。
const CLEARED_AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default)]
pub(super) struct ClaudeTasks {
    /// 還沒有結果的呼叫。
    calls: HashMap<String, Call>,
    tasks: BTreeMap<u64, ConversationTodo>,
    /// 看過建立的編號,刪掉的也算。Claude Code 依序編,刪掉的不再用,所以缺號就是漏看了。值是當時的 `changes`。
    created: BTreeMap<u64, u64>,
    /// 看過 `TaskList` 的整份清單時,裡面最大的編號;之前漏看的不再重要。
    listed_up_to: Option<u64>,
    /// 有一次改動對不起來。
    lost: bool,
    /// 改動了幾次,用來分出呼叫等結果時才發生的改動。
    changes: u64,
    changed_at: Option<SystemTime>,
}

#[derive(Debug, Clone)]
enum Call {
    /// `highest` 是呼叫當時看過的最大編號。
    Create {
        highest: u64,
        changes: u64,
    },
    Update(Value),
    List {
        changes: u64,
    },
}

impl ClaudeTasks {
    /// Agent 的一次工具呼叫。
    pub(super) fn call(&mut self, block: &Map<String, Value>) {
        let Some(id) = string(block, "id") else { return };
        let call = match string(block, "name") {
            Some("TaskCreate") => Call::Create {
                highest: self.highest(),
                changes: self.changes,
            },
            Some("TaskUpdate") => Call::Update(block.get("input").cloned().unwrap_or_default()),
            Some("TaskList") => Call::List { changes: self.changes },
            _ => return,
        };
        self.calls.insert(id.to_owned(), call);
    }

    /// 使用者那一行裡的工具結果;是 Task 工具的才回 `true`。
    pub(super) fn answer(&mut self, line: &Map<String, Value>) -> bool {
        let content = line.get("message").and_then(|message| message.get("content")).and_then(Value::as_array);
        let mut is_about_tasks = false;
        for block in content.into_iter().flatten().filter_map(Value::as_object) {
            let Some(call) = string(block, "tool_use_id").and_then(|id| self.calls.remove(id)) else {
                continue;
            };
            if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            is_about_tasks = true;
            let result = line.get("toolUseResult").unwrap_or(&Value::Null);
            let applied = match call {
                Call::Create { highest, changes } => self.create(result, line, highest, changes),
                Call::Update(input) => self.update(&input, result, line),
                Call::List { changes } => self.replace(result, changes),
            };
            self.lost |= applied.is_none();
        }
        is_about_tasks
    }

    /// 整份清單,照編號;漏看了什麼就沒有。
    pub(super) fn todos(&self) -> Option<Vec<ConversationTodo>> {
        let starts_whole = self.listed_up_to.is_some() || self.created.contains_key(&1);
        (!self.lost && starts_whole && self.has_no_gap()).then(|| self.tasks.values().cloned().collect())
    }

    fn has_no_gap(&self) -> bool {
        match (self.created.keys().next(), self.created.keys().next_back()) {
            (Some(first), Some(last)) => last - first == self.created.len() as u64 - 1,
            _ => true,
        }
    }

    fn highest(&self) -> u64 {
        let seen = [self.created.keys().next_back(), self.tasks.keys().next_back(), self.listed_up_to.as_ref()];
        seen.into_iter().flatten().copied().max().unwrap_or_default()
    }

    fn create(&mut self, result: &Value, line: &Map<String, Value>, highest_when_asked: u64, changes_when_asked: u64) -> Option<()> {
        let task = result.get("task")?;
        let id = id_of(task, "id")?;
        if id <= highest_when_asked || (id == 1 && self.lost) {
            self.start_over(changes_when_asked);
        }
        if self.was_cleared(line) {
            self.tasks.clear();
        }
        let created = todo(task, "subject")?;
        self.tasks.entry(id).or_insert(created);
        self.changed(line);
        self.created.insert(id, self.changes);
        Some(())
    }

    /// 編號重來了(fork 之後):只有 `changes` 之後建立的還在。
    fn start_over(&mut self, changes: u64) {
        self.created.retain(|_, created_at| *created_at > changes);
        self.tasks.retain(|id, _| self.created.contains_key(id));
        self.listed_up_to = None;
        self.lost = false;
    }

    fn was_cleared(&self, line: &Map<String, Value>) -> bool {
        let waited = time_of(line).zip(self.changed_at).and_then(|(now, before)| now.duration_since(before).ok());
        string(line, "entrypoint") == Some("cli")
            && self.tasks.values().all(|task| task.status == "completed")
            && waited.is_some_and(|waited| waited >= CLEARED_AFTER)
    }

    fn update(&mut self, input: &Value, result: &Value, line: &Map<String, Value>) -> Option<()> {
        let id = id_of(result, "taskId")?;
        if !result.get("success")?.as_bool()? {
            let is_gone = result.get("error").and_then(Value::as_str) == Some("Task not found");
            if is_gone && self.was_cleared(line) {
                self.tasks.clear();
            }
            return (!is_gone || !self.tasks.contains_key(&id)).then_some(());
        }
        self.changed(line);
        let change = result.get("statusChange");
        let status = change.and_then(|change| change.get("to")).or_else(|| input.get("status"));
        let task = self.tasks.get_mut(&id)?;
        if let Some(before) = change.and_then(|change| change.get("from")) {
            let is_known = task.status == todo_status(Some(before)) || task.status == todo_status(status);
            is_known.then_some(())?;
        }
        if status.and_then(Value::as_str) == Some("deleted") {
            self.tasks.remove(&id);
            return Some(());
        }
        if let Some(renamed) = todo(input, "subject") {
            task.text = renamed.text;
        }
        if status.is_some() {
            task.status = todo_status(status).to_owned();
        }
        Some(())
    }

    fn replace(&mut self, result: &Value, changes_when_asked: u64) -> Option<()> {
        let listed = result.get("tasks")?.as_array()?;
        let tasks = listed
            .iter()
            .map(|task| Some((id_of(task, "id")?, todo(task, "subject")?)))
            .collect::<Option<BTreeMap<_, _>>>()?;
        if self.changes != changes_when_asked {
            return Some(());
        }
        let last_listed = tasks.keys().next_back().copied().unwrap_or_default();
        let last_created = self.created.keys().next_back().copied().unwrap_or_default();
        if self.todos().is_none() || !tasks.keys().all(|id| self.created.contains_key(id)) {
            self.created.clear();
        }
        self.tasks = tasks;
        self.listed_up_to = Some(last_listed.max(last_created));
        self.lost = false;
        Some(())
    }

    fn changed(&mut self, line: &Map<String, Value>) {
        self.changes += 1;
        self.changed_at = time_of(line);
    }
}

fn time_of(line: &Map<String, Value>) -> Option<SystemTime> {
    string(line, "timestamp").and_then(parse_time)
}

fn id_of(value: &Value, field: &str) -> Option<u64> {
    value.get(field)?.as_str()?.parse().ok()
}
