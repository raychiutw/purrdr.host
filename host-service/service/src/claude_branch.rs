//! Claude Code 對話紀錄的分支(raychiutw/purrdr.host#201)。
//!
//! Claude Code 的 rewind(回到較早的訊息重來)、編輯過的 prompt、重新生成回覆，都不會刪紀錄:舊的行留在檔案裡，
//! 新行的 `parentUuid` 接回較早的行，檔案裡於是有好幾條分支。使用者看到的只有「目前的鏈」:
//! 從最後一則 user／assistant 紀錄沿 `parentUuid` 往回走到的那一條。
//!
//! - `current_branch_mask`:一批行(快照)裡哪些行屬於目前的鏈。
//! - `BranchTracker`:追蹤增量時，新行接不上鏈尾就代表 rewind，呼叫端要重送快照。
//!
//! 幾個刻意的處理:
//! - **工具結果與 `isMeta` 的 user 紀錄(附屬行)**:平行工具呼叫時每個結果各接在自己的 tool_use 上，後一個 assistant 只接最後一個結果，
//!   其餘結果看起來像分支的葉子;圖片來源註記、skill 說明也是同樣的附屬紀錄。附屬行不當鏈尾、不算分叉，只要它接在目前的鏈上就保留。
//! - **compact 邊界**的 `parentUuid` 是 null，`logicalParentUuid` 才指回壓縮前的最後一行，回溯時要接過去。
//! - **接不上的片段**:回溯到這批行裡找不到的 `parentUuid`(視窗切在中間、分叉點在視窗之外)時，只有與目前的鏈回溯到同一個缺的行才算同一串;
//!   回溯到不同缺口的片段與目前的鏈沒有已知的關係，保留不丟。
//! - **回到第一則訊息重來**:新的第一則 user 紀錄 `parentUuid` 是 null，與舊的第一則各自成為一個根;依「只留目前的鏈」，舊的那串視為舊分支。
//! - sidechain(subagent)、沒有 `uuid` 或沒有 `parentUuid` 欄位(格式不明)的行不參與，照舊保留。

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

/// 附屬行與鏈尾之前的鏈能被回頭接上的範圍(增量時，工具結果接在最近這幾則內的 tool_use 上才算數)。
const RECENT_PARTICIPANTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 一般的 user／assistant 紀錄:鏈上的節點、可當鏈尾。
    Prompt,
    /// 工具結果或 `isMeta` 的 user 紀錄。
    Side,
    /// 其他有 uuid 的行(attachment、system、progress…):只是串在鏈上。
    Other,
}

struct Line {
    uuid: String,
    parent: Option<String>,
    kind: Kind,
}

/// 讀出一行的鏈結資訊;沒有 uuid、sidechain 或解析不了的行回 `None`(不參與分支判斷)。
fn parse(line: &str) -> Option<Line> {
    if !line.contains("\"uuid\"") {
        return None;
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    if object.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let text = |key: &str| object.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
    let uuid = text("uuid")?;
    if !object.contains_key("parentUuid") {
        return None;
    }
    let parent = text("parentUuid").or_else(|| text("logicalParentUuid"));
    let kind = match object.get("type").and_then(Value::as_str) {
        Some("assistant") => Kind::Prompt,
        Some("user") => {
            if object.get("isMeta").and_then(Value::as_bool) == Some(true) || is_tool_result_only(&object) {
                Kind::Side
            } else {
                Kind::Prompt
            }
        }
        _ => Kind::Other,
    };
    Some(Line { uuid, parent, kind })
}

fn is_tool_result_only(object: &serde_json::Map<String, Value>) -> bool {
    let content = object.get("message").and_then(|message| message.get("content")).and_then(Value::as_array);
    content.is_some_and(|blocks| !blocks.is_empty() && blocks.iter().all(|block| block.get("type").and_then(Value::as_str) == Some("tool_result")))
}

/// 每行是否屬於目前的鏈(含附屬行,見模組說明);長度與 `lines` 相同。
pub fn current_branch_mask(lines: &[&str]) -> Vec<bool> {
    let parsed: Vec<Option<Line>> = lines.iter().map(|line| parse(line)).collect();
    let parent_of: HashMap<&str, Option<&str>> = parsed.iter().flatten().map(|line| (line.uuid.as_str(), line.parent.as_deref())).collect();
    let Some(leaf) = parsed.iter().flatten().rfind(|line| line.kind == Kind::Prompt) else {
        return vec![true; lines.len()];
    };

    let mut chain: HashSet<&str> = HashSet::new();
    let mut current = Some(leaf.uuid.as_str());
    while let Some(uuid) = current {
        if !chain.insert(uuid) {
            break;
        }
        current = parent_of.get(uuid).copied().flatten();
    }

    let mut tops: HashMap<&str, Top> = HashMap::new();
    let leaf_top = top_of(&parent_of, &mut tops, leaf.uuid.as_str());
    let mut kept_sides: HashSet<&str> = HashSet::new();
    parsed
        .iter()
        .map(|line| {
            let Some(line) = line else { return true };
            if chain.contains(line.uuid.as_str()) {
                return true;
            }
            // 回溯到另一個不在這批裡的行(分叉點不明)的片段:與目前的鏈沒有已知的關係，不當成舊分支。
            let top = top_of(&parent_of, &mut tops, line.uuid.as_str());
            if matches!(top, Top::Missing(_)) && top != leaf_top {
                return true;
            }
            let attached = line.kind == Kind::Side
                && line
                    .parent
                    .as_deref()
                    .is_some_and(|parent| chain.contains(parent) || kept_sides.contains(parent));
            if attached {
                kept_sides.insert(line.uuid.as_str());
            }
            attached
        })
        .collect()
}

/// 一行沿 parent 回溯到的最上面:明確的根(parentUuid 是 null,且沒有 logicalParentUuid),或這批行裡找不到的 parent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Top<'a> {
    Root(&'a str),
    Missing(&'a str),
}

fn top_of<'a>(parent_of: &HashMap<&'a str, Option<&'a str>>, cache: &mut HashMap<&'a str, Top<'a>>, start: &'a str) -> Top<'a> {
    let mut path: Vec<&'a str> = Vec::new();
    let mut current = start;
    let top = loop {
        if let Some(top) = cache.get(current) {
            break *top;
        }
        if path.contains(&current) {
            break Top::Root(current);
        }
        path.push(current);
        match parent_of.get(current).copied().flatten() {
            Some(parent) if parent_of.contains_key(parent) => current = parent,
            Some(parent) => break Top::Missing(parent),
            None => break Top::Root(current),
        }
    };
    for node in path {
        cache.insert(node, top);
    }
    top
}

/// 追蹤中的鏈尾。新行都接得上就是一般增量;接不上(接回較早的行)就是 rewind。
#[derive(Debug, Default)]
pub struct BranchTracker {
    /// 最後一個一般紀錄。
    tail: Option<String>,
    /// 鏈尾與它之後的附屬行:下一個一般紀錄接在其中之一都算接得上。
    anchors: HashSet<String>,
    /// 最近的一般紀錄(附屬行可以接在其中任何一個,例如平行工具呼叫的第一個結果)。
    recent: VecDeque<String>,
    /// 鏈尾之後的其他行(attachment、progress…)的 parent,用來穿過它們找到真正的父節點。
    others: HashMap<String, Option<String>>,
}

impl BranchTracker {
    /// 以快照看到的行建立:只重播目前的鏈。
    pub fn seeded(lines: &[&str]) -> Self {
        let mask = current_branch_mask(lines);
        let mut tracker = BranchTracker::default();
        for (line, _) in lines.iter().zip(mask).filter(|(_, keep)| *keep) {
            tracker.extend(line);
        }
        tracker
    }

    /// 接收一行新紀錄;`false` 表示它沒有接在目前的鏈尾(rewind)。狀態照樣前進。
    pub fn extend(&mut self, line: &str) -> bool {
        let Some(line) = parse(line) else { return true };
        let mut parent = line.parent.clone();
        // 壞掉的紀錄可能讓 parent 自己指自己或繞成環:走過的不再走(同 `top_of` 的環處理)。
        let mut visited: HashSet<&str> = HashSet::new();
        while let Some((id, through)) = parent.as_ref().and_then(|id| self.others.get_key_value(id)) {
            if !visited.insert(id.as_str()) {
                break;
            }
            parent = through.clone();
        }
        let attached = match &parent {
            None => self.tail.is_none(),
            Some(parent) => self.tail.is_none() || self.anchors.contains(parent) || (line.kind == Kind::Side && self.recent.contains(parent)),
        };
        match line.kind {
            Kind::Other => {
                self.others.insert(line.uuid, line.parent);
                return true;
            }
            Kind::Side => {
                if attached {
                    self.anchors.insert(line.uuid);
                }
            }
            Kind::Prompt => {
                self.recent.push_back(line.uuid.clone());
                if self.recent.len() > RECENT_PARTICIPANTS {
                    self.recent.pop_front();
                }
                self.anchors.clear();
                self.anchors.insert(line.uuid.clone());
                self.tail = Some(line.uuid);
                self.others.clear();
            }
        }
        attached
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在背景執行緒跑,逾時視為卡住(測試不能跟著卡死)。
    fn finishes_within_three_seconds<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver.recv_timeout(std::time::Duration::from_secs(3)).ok()
    }

    const PROMPT: &str = r#"{"type":"user","uuid":"P","parentUuid":null,"message":{"role":"user","content":"hi"}}"#;

    #[test]
    fn a_self_parented_line_does_not_hang_the_incremental_tracker() {
        let finished = finishes_within_three_seconds(|| {
            let mut tracker = BranchTracker::default();
            tracker.extend(PROMPT);
            tracker.extend(r#"{"type":"system","uuid":"S","parentUuid":"S"}"#);
            tracker.extend(r#"{"type":"assistant","uuid":"A","parentUuid":"S","message":{"role":"assistant","content":[]}}"#)
        });

        assert!(finished.is_some(), "extend 沒有結束:parentUuid 指向自己的行讓它無限迴圈");
    }

    #[test]
    fn a_parent_cycle_among_other_lines_does_not_hang_either() {
        let finished = finishes_within_three_seconds(|| {
            let mut tracker = BranchTracker::default();
            tracker.extend(PROMPT);
            tracker.extend(r#"{"type":"system","uuid":"X","parentUuid":"Y"}"#);
            tracker.extend(r#"{"type":"system","uuid":"Y","parentUuid":"X"}"#);
            tracker.extend(r#"{"type":"assistant","uuid":"A","parentUuid":"X","message":{"role":"assistant","content":[]}}"#)
        });

        assert!(finished.is_some(), "extend 沒有結束:兩行互為 parent 的環");
    }
}
