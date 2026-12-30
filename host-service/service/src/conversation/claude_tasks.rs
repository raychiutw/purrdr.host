//! Claude Code 以 Task 工具列的待辦。紀錄裡只有一次次的建立與更新,要從頭累積;漏看了什麼就不給清單。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value};

use super::{todo, todo_status};
use crate::protocol::ConversationTodo;
use crate::transcript_json::string;

#[derive(Debug, Clone, Default)]
pub(super) struct ClaudeTasks {
    /// 還沒有結果的呼叫。
    calls: HashMap<String, Call>,
    tasks: BTreeMap<u64, ConversationTodo>,
    /// 看過建立的編號,刪掉的也算。Claude Code 從 1 依序編,刪掉的不再用,所以缺號就是漏看了。
    created: BTreeSet<u64>,
    /// 看過 `TaskList` 的整份清單,之前漏看的不再重要。
    listed_whole: bool,
    /// 有一次改動對不起來。
    lost: bool,
}

#[derive(Debug, Clone)]
enum Call {
    Create,
    Update(Value),
    List,
}

impl ClaudeTasks {
    /// Agent 的一次工具呼叫。
    pub(super) fn call(&mut self, block: &Map<String, Value>) {
        let Some(id) = string(block, "id") else { return };
        let call = match string(block, "name") {
            Some("TaskCreate") => Call::Create,
            Some("TaskUpdate") => Call::Update(block.get("input").cloned().unwrap_or_default()),
            Some("TaskList") => Call::List,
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
                Call::Create => self.create(result),
                Call::Update(input) => self.update(&input, result),
                Call::List => self.replace(result),
            };
            self.lost |= applied.is_none();
        }
        is_about_tasks
    }

    /// 整份清單,照編號;漏看了什麼就沒有。
    pub(super) fn todos(&self) -> Option<Vec<ConversationTodo>> {
        let saw_every_creation = self.created.last().is_some_and(|last| *last == self.created.len() as u64);
        (!self.lost && (self.listed_whole || saw_every_creation)).then(|| self.tasks.values().cloned().collect())
    }

    fn create(&mut self, result: &Value) -> Option<()> {
        let task = result.get("task")?;
        let id = id_of(task, "id")?;
        if id == 1 && (self.lost || self.tasks.contains_key(&1) || self.created.contains(&1)) {
            *self = ClaudeTasks {
                calls: std::mem::take(&mut self.calls),
                ..ClaudeTasks::default()
            };
        }
        self.tasks.insert(id, todo(task, "subject")?);
        self.created.insert(id).then_some(())
    }

    fn update(&mut self, input: &Value, result: &Value) -> Option<()> {
        if !result.get("success")?.as_bool()? {
            return Some(());
        }
        let id = id_of(result, "taskId")?;
        let status = result.get("statusChange").and_then(|change| change.get("to")).or_else(|| input.get("status"));
        if status.and_then(Value::as_str) == Some("deleted") {
            return self.tasks.remove(&id).map(|_| ());
        }
        let task = self.tasks.get_mut(&id)?;
        if let Some(renamed) = todo(input, "subject") {
            task.text = renamed.text;
        }
        if status.is_some() {
            task.status = todo_status(status).to_owned();
        }
        Some(())
    }

    fn replace(&mut self, result: &Value) -> Option<()> {
        let listed = result.get("tasks")?.as_array()?;
        self.tasks = listed
            .iter()
            .map(|task| Some((id_of(task, "id")?, todo(task, "subject")?)))
            .collect::<Option<_>>()?;
        self.listed_whole = true;
        self.lost = false;
        Some(())
    }
}

fn id_of(value: &Value, field: &str) -> Option<u64> {
    value.get(field)?.as_str()?.parse().ok()
}
