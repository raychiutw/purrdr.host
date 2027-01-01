//! Orca 對話裡的背景工作區塊(`background-task`)。句子的寫法與 Orca 1.4.328 的 `native-chat-background-task-row.ts` 相同。

use serde_json::Value;

const KIND: &str = "background-task";

/// 同一則訊息裡的文字;每一段只能替一個背景工作說過話。
pub(super) struct Told<'a>(Vec<&'a str>);

impl<'a> Told<'a> {
    pub fn by(blocks: &'a [Value]) -> Self {
        let texts = blocks.iter().filter(|block| block["type"] == "text");
        Told(texts.filter_map(|block| block["text"].as_str()).collect())
    }

    pub fn already_says(&mut self, sentence: &str) -> bool {
        let index = self.0.iter().position(|told| *told == sentence);
        index.map(|index| self.0.swap_remove(index)).is_some()
    }
}

/// 不是背景工作,或缺了狀態或名稱時是 `None`。
pub(super) fn sentence(block: &Value) -> Option<String> {
    let text = |field: &str| block[field].as_str().filter(|_| block["type"] == KIND);
    let (state, label) = (text("state")?, text("label")?);
    let reported = |field| text(field).map(str::trim).filter(|text| !text.is_empty());
    if let Some(outcome) = reported("summary").or_else(|| reported("error")) {
        return Some(outcome.to_owned());
    }
    let noun = match text("kind") {
        Some("agent") => "agent",
        Some("workflow") => "workflow",
        Some("command") => "command",
        Some("monitor") => "monitor",
        _ => "task",
    };
    let named = if label.trim().is_empty() { String::new() } else { format!(" \"{label}\"") };
    let ending = match state {
        "working" | "monitoring" | "waiting" => return Some(format!("Started background {noun}{named}")),
        "done" => "finished",
        "blocked" => "failed",
        "idle" => "was stopped",
        _ => "stopped reporting",
    };
    Some(format!("Background {noun}{named} {ending}"))
}
