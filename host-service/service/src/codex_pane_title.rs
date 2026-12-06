//! Pane 標題對應(raychiutw/purrdr.host#228、ADR-0028):以 Codex 寫在 Pane 終端機標題裡的 thread ID 前綴,
//! 判斷這個 Pane 是共用 daemon 裡哪一段 thread。對不上或有歧義就是未綁定,絕不猜。

/// 標題裡的 thread ID 至少要有這麼長(`8-4-4-4-` 加第五組的前 5 個字元)才拿來比對;更短的前綴太容易撞到別的 thread。
pub(crate) const MINIMUM_PREFIX: usize = 29;

/// 這個標題對到 `loaded`(daemon 已載入的 thread ID)裡的哪一個:恰好一個才回,零個或多個都是未綁定。
/// 標題裡的 ID 可能被 Codex 截斷成前綴,也可能夾在其他標題項目之間;標題裡出現兩個不同的 ID 也是未綁定。
pub(crate) fn resolve(title: Option<&str>, loaded: &[String]) -> Option<String> {
    let mut prefixes = id_prefixes(&title?.to_ascii_lowercase());
    prefixes.sort();
    prefixes.dedup();
    let [prefix] = prefixes.as_slice() else {
        return None;
    };
    let mut matching = loaded.iter().filter(|id| id.to_ascii_lowercase().starts_with(prefix.as_str()));
    match (matching.next(), matching.next()) {
        (Some(only), None) => Some(only.clone()),
        _ => None,
    }
}

/// 標題裡所有「像 thread ID 的開頭」:`8-4-4-4-` 之後接至少 5 個十六進位字元(到 12 個為止)。
fn id_prefixes(title: &str) -> Vec<String> {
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
