//! 模型的顯示名稱由主機排出(raychiutw/purrdr.host#349、purrdr.ios spec #1401):有模型 id 的地方
//! (`agent.controls` 的 model、委派片段的 `modelDisplay`)一律帶,**只在這個函式產生**,app 不再判斷 `claude-` 前綴或格式化 id
//! (取代 app 的 `TranscriptMetadata.displayName(ofModel:)` 與 `DelegationText` 的前綴判斷)。
//!
//! 規則照 app:去掉 `provider/` 前綴與 `[…]` 尾碼;`claude-` 開頭排成「家族 版本」(`claude-opus-4-1-20250805` → Opus 4.1、
//! 舊式 `claude-3-5-sonnet-20241022` → Sonnet 3.5);認不得的(非 Claude、格式不符)原樣。
//! 主機的模型目錄(`protocol/model-catalog.json`、Claude Code 的快取)沒有顯示名稱欄位,所以沒有「依目錄查名稱」那一層。
//! 共用案例在 `protocol/model-display-cases.json`。

const CLAUDE_PREFIX: &str = "claude-";
/// 版本號每一段最多幾位(更長的是日期尾碼,不算版本)。
const VERSION_SEGMENT_MAXIMUM: usize = 2;

/// 模型的顯示名稱。
pub fn display_name(model: &str) -> String {
    let unprefixed = model.rsplit_once('/').map_or(model, |(_, name)| name);
    let id = unprefixed.split_once('[').map_or(unprefixed, |(head, _)| head);
    let tokens: Vec<&str> = id.split('-').filter(|token| !token.is_empty()).collect();
    if !id.starts_with(CLAUDE_PREFIX) || tokens.len() < 2 {
        return unprefixed.to_owned();
    }
    let is_version = |token: &str| token.chars().count() <= VERSION_SEGMENT_MAXIMUM && token.chars().all(char::is_numeric);
    let versions = |from: usize| tokens[from..].iter().take_while(|token| is_version(token)).copied().collect::<Vec<_>>();
    let (family, version) = if is_version(tokens[1]) {
        let version = versions(1);
        match tokens.get(1 + version.len()) {
            Some(name) => (*name, version),
            None => return model.to_owned(),
        }
    } else {
        (tokens[1], versions(2))
    };
    if !family.chars().all(char::is_alphabetic) {
        return model.to_owned();
    }
    let mut letters = family.chars();
    let title: String = letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect();
    if version.is_empty() {
        title
    } else {
        format!("{title} {}", version.join("."))
    }
}
