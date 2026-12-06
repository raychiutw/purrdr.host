//! Pane 標題對應(raychiutw/purrdr.host#228、ADR-0028):以 Codex 寫在 Pane 終端機標題裡的 thread ID 前綴,
//! 判斷這個 Pane 是共用 daemon 裡哪一段 thread。有歧義就是未綁定,絕不猜。
//!
//! 只有「標題明確對到一個已載入的 thread」才覆蓋 herdr 的 `agent_session`:沒有證據(標題沒有 ID、對不到)時不動,
//! 因為以 `--no-daemon` 跑的 Pane,herdr 的值是對的,拿掉會讓預設設定下的所有 Codex 對話讀不到。

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::agent_kind::AgentKind;

/// 標題裡的 thread ID 至少要有這麼長(`8-4-4-4-` 加第五組的前 5 個字元)才拿來比對;更短的前綴太容易撞到別的 thread。
pub(crate) const MINIMUM_PREFIX: usize = 29;

/// 標題對應的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolution {
    /// 恰好對到 daemon 已載入的一個 thread。
    Bound(String),
    /// 標題裡有 thread ID,但對到多個 thread,或標題裡有多個不同的 ID:確定是連 daemon 的 Pane、卻分不出是哪一個。
    Ambiguous,
    /// 沒有證據:標題沒有 thread ID,或它對不到任何已載入的 thread(例如以 `--no-daemon` 跑的 Pane)。
    Unknown,
}

/// 這個標題對到 `loaded`(daemon 已載入的 thread ID)裡的哪一個。
/// 標題裡的 ID 可能被 Codex 截斷成前綴,也可能夾在其他標題項目之間。
pub(crate) fn resolution(title: Option<&str>, loaded: &[String]) -> Resolution {
    let Some(title) = title else {
        return Resolution::Unknown;
    };
    let mut prefixes = id_prefixes(title);
    prefixes.sort();
    prefixes.dedup();
    let prefix = match prefixes.as_slice() {
        [] => return Resolution::Unknown,
        [only] => only,
        _ => return Resolution::Ambiguous,
    };
    let mut matching = loaded.iter().filter(|id| id.to_ascii_lowercase().starts_with(prefix.as_str()));
    match (matching.next(), matching.next()) {
        (None, _) => Resolution::Unknown,
        (Some(only), None) => Resolution::Bound(only.clone()),
        (Some(_), Some(_)) => Resolution::Ambiguous,
    }
}

/// 這個標題對到哪一個 thread:恰好一個才回,其餘(含沒有證據)都沒有(測試用的簡寫)。
#[cfg(test)]
pub(crate) fn resolve(title: Option<&str>, loaded: &[String]) -> Option<String> {
    match resolution(title, loaded) {
        Resolution::Bound(thread) => Some(thread),
        Resolution::Ambiguous | Resolution::Unknown => None,
    }
}

/// 標題裡有沒有像 thread ID 的開頭:快照裡沒有任何 Codex Pane 有的話,不必問 daemon。
pub(crate) fn mentions_thread(title: Option<&str>) -> bool {
    title.is_some_and(|title| !id_prefixes(title).is_empty())
}

/// 這份快照需不需要 daemon 的已載入清單:有 Codex 的 Pane 或 Agent 標題裡帶 thread ID。
pub(crate) fn needs_loaded_threads(snapshot: &Value) -> bool {
    codex_entries(snapshot).any(|entry| mentions_thread(entry["terminal_title"].as_str()))
}

/// 以 daemon 已載入的 thread 更正快照裡 Codex 的 `agent_session`(`agents` 與 `panes` 兩處;ADR-0028):
/// - 標題恰好對到一個 thread:`agent_session` 改成它(herdr 在共用 daemon 下會報成別的 Pane 的 thread)。
/// - 標題有 ID 但歧義:拿掉 `agent_session`(未綁定,寧可不對應也不認錯)。
/// - 沒有證據:不動(以 `--no-daemon` 跑的 Pane 由 TUI 自己跑 hook,herdr 的值是對的)。
pub(crate) fn correct(snapshot: &mut Value, loaded: &[String]) {
    // 先看每個 Pane 對到哪個 thread;同一個 thread 被不只一個 Pane 宣稱(其中一個的標題是舊的或被抄走)時,
    // 兩邊都視為歧義:不能讓兩個 Pane 同時顯示同一段對話。
    let mut claims: HashMap<String, HashSet<String>> = HashMap::new();
    for entry in codex_entries(snapshot) {
        if let Resolution::Bound(thread) = resolution(entry["terminal_title"].as_str(), loaded) {
            claims
                .entry(thread)
                .or_default()
                .insert(entry["pane_id"].as_str().unwrap_or_default().to_owned());
        }
    }
    for key in ["agents", "panes"] {
        let Some(entries) = snapshot["snapshot"][key].as_array_mut() else {
            continue;
        };
        for entry in entries.iter_mut().filter(|entry| is_codex(entry)) {
            let resolved = match resolution(entry["terminal_title"].as_str(), loaded) {
                Resolution::Bound(thread) if claims.get(&thread).is_some_and(|panes| panes.len() > 1) => Resolution::Ambiguous,
                other => other,
            };
            match resolved {
                Resolution::Bound(thread) => {
                    entry["agent_session"] = json!({"source": SOURCE, "agent": entry["agent"], "kind": "id", "value": thread});
                }
                Resolution::Ambiguous => {
                    if let Some(entry) = entry.as_object_mut() {
                        entry.remove("agent_session");
                    }
                }
                Resolution::Unknown => {}
            }
        }
    }
}

/// 更正過的 `agent_session` 的 `source`(不是 herdr 回報的)。
const SOURCE: &str = "purrdr:pane-title";

fn is_codex(entry: &Value) -> bool {
    entry["agent"].as_str().and_then(AgentKind::from_herdr) == Some(AgentKind::Codex)
}

fn codex_entries(snapshot: &Value) -> impl Iterator<Item = &Value> {
    ["agents", "panes"]
        .into_iter()
        .filter_map(|key| snapshot["snapshot"][key].as_array())
        .flatten()
        .filter(|entry| is_codex(entry))
}

/// 標題裡所有「像 thread ID 的開頭」(小寫):`8-4-4-4-` 之後接至少 5 個十六進位字元(到 12 個為止)。
fn id_prefixes(title: &str) -> Vec<String> {
    let title = &title.to_ascii_lowercase();
    const GROUPS: [usize; 4] = [8, 4, 4, 4];
    let bytes = title.as_bytes();
    let mut found = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let mut at = start;
        let mut matched = true;
        for width in GROUPS {
            let group = bytes.get(at..at + width);
            if !group.is_some_and(|group| group.iter().all(u8::is_ascii_hexdigit)) || bytes.get(at + width) != Some(&b'-') {
                matched = false;
                break;
            }
            at += width + 1;
        }
        // 前一個字元不能也是十六進位字元或 `-`,避免從別的字串中間咬一段。
        let isolated = start == 0 || !(bytes[start - 1].is_ascii_hexdigit() || bytes[start - 1] == b'-');
        if matched && isolated {
            let tail = bytes[at..].iter().take(12).take_while(|byte| byte.is_ascii_hexdigit()).count();
            if at - start + tail >= MINIMUM_PREFIX {
                found.push(title[start..at + tail].to_owned());
                start = at + tail;
                continue;
            }
        }
        start += 1;
    }
    found
}

#[cfg(test)]
mod tests;
