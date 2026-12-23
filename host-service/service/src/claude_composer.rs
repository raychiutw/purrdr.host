//! Claude Code 的輸入框(上下兩條 `─` 之間、第一行以 `❯` 起頭;草稿可以多行)。
//!
//! **認輸入框上下緣的規則只在這裡**(raychiutw/purrdr.host#465):即時預覽、建議提示詞、狀態列、權限模式推測、打字前檢查草稿
//! 與 `agent_stop` 共用。一律看去掉跳脫序列與前後空白的原始行,不可先去框線字元再判斷——上緣會嵌著對話名稱,
//! 去掉框線後只剩名稱,認不出是框線。
//!
//! 主機要打字進輸入框之前,靠它確認裡面沒有使用者的草稿(raychiutw/purrdr.host#428):佔位提示與建議是暗色字(SGR 2),
//! 要用帶 ANSI 的畫面分辨。`agent_stop` 也以同一個框定位狀態列。

use crate::screen_agents::is_prompt;

/// 輸入框的分隔線:至少 10 個 `─`／`━` 開頭、同樣的字元結尾(上緣可能嵌著 ultracode 或對話名稱)。
pub(crate) fn is_rule(line: &str) -> bool {
    line.chars().take_while(|character| matches!(character, '─' | '━')).count() >= 10 && line.ends_with(['─', '━'])
}

/// Claude 正在用的輸入列:`❯` 後接 NBSP(空的輸入列去掉尾端空白後只剩 `❯`);已送出的 prompt 是一般空白。
fn is_live_prompt(line: &str) -> bool {
    line == "❯" || line.starts_with("❯\u{a0}")
}

/// `above` 是不是輸入列 `prompt` 的上緣:分隔線;下面是正在用的輸入列時任何非空行都算
/// (對話名稱很長時框線只剩幾個字元,甚至整行都是名稱)。呼叫端另外要求下面有下緣分隔線。
pub(crate) fn is_top_edge(above: &str, prompt: &str) -> bool {
    is_rule(above) || (is_live_prompt(prompt) && !above.is_empty())
}

/// 最下面的輸入框的上下緣行號(`lines` 是去 ANSI、去前後空白的畫面)。
pub(crate) fn rows(lines: &[String]) -> Option<(usize, usize)> {
    (1..lines.len())
        .rev()
        .filter(|&prompt| is_prompt(&lines[prompt]) && is_top_edge(&lines[prompt - 1], &lines[prompt]))
        .find_map(|prompt| {
            let bottom = (prompt + 1..lines.len()).find(|&index| is_rule(&lines[index]))?;
            Some((prompt - 1, bottom))
        })
}

/// 輸入框裡使用者打的字(逐行、去掉暗色字與 `❯`);空的輸入框是空清單,讀不出輸入框是 `None`。
///
/// 下緣取畫面上**最後**一條分隔線:草稿裡有分隔線時寧可多算成內容(當成非空),不可漏看它後面的字。
pub(crate) fn content(styled_screen: &str) -> Option<Vec<String>> {
    let (plain, typed) = split_dim(styled_screen);
    let (top, _) = rows(&plain)?;
    let bottom = plain.iter().rposition(|line| is_rule(line))?;
    let mut content: Vec<String> = typed[top + 1..bottom].to_vec();
    if let Some(first) = content.first_mut() {
        *first = first.strip_prefix('❯').unwrap_or(first).trim().to_owned();
    }
    if content.iter().all(String::is_empty) {
        content.clear();
    }
    Some(content)
}

/// 同一個畫面的兩種逐行版本:全部的字,以及去掉暗色字的。跳脫序列都拿掉,每行去前後空白。
fn split_dim(screen: &str) -> (Vec<String>, Vec<String>) {
    let (mut plain, mut typed) = (String::new(), String::new());
    let mut dim = false;
    let mut characters = screen.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => {
                if characters.peek() != Some(&'[') {
                    continue;
                }
                characters.next();
                let mut parameters = String::new();
                for next in characters.by_ref() {
                    if ('@'..='~').contains(&next) {
                        if next == 'm' {
                            dim = dim_after(dim, &parameters);
                        }
                        break;
                    }
                    parameters.push(next);
                }
            }
            '\r' => {}
            '\n' => {
                plain.push('\n');
                typed.push('\n');
            }
            _ => {
                plain.push(character);
                if !dim {
                    typed.push(character);
                }
            }
        }
    }
    let lines = |text: &str| text.split('\n').map(|line| line.trim().to_owned()).collect();
    (lines(&plain), lines(&typed))
}

/// 套用一組 SGR 參數後是不是暗色。`38`／`48` 後面的顏色參數(其中的 `2`)不是暗色。
fn dim_after(mut dim: bool, parameters: &str) -> bool {
    let mut codes = parameters.split(';');
    while let Some(code) = codes.next() {
        match code {
            "" | "0" | "22" => dim = false,
            "2" => dim = true,
            "38" | "48" | "58" => {
                let skip = match codes.next() {
                    Some("5") => 1,
                    Some("2") => 3,
                    _ => 0,
                };
                codes.by_ref().take(skip).for_each(drop);
            }
            _ => {}
        }
    }
    dim
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(input: &str) -> String {
        let rule = "─".repeat(40);
        format!("{rule}\r\n{input}\r\n{rule}\r\n  ⏵⏵ auto mode on\r\n")
    }

    #[test]
    fn only_dim_text_counts_as_empty_and_colour_parameters_are_not_dim() {
        assert_eq!(content(&screen("❯\u{a0}\u{1b}[0m\u{1b}[2mTry \"x\"\u{1b}[0m")), Some(Vec::new()));
        assert_eq!(content(&screen("❯ \u{1b}[38;2;1;2;3mcolored\u{1b}[0m")), Some(vec!["colored".to_owned()]));
        assert_eq!(content(&screen("❯ \u{1b}[38;5;2mcolored")), Some(vec!["colored".to_owned()]));
        assert_eq!(content(&screen("❯ \u{1b}[2mghost\u{1b}[22m typed")), Some(vec!["typed".to_owned()]));
    }

    #[test]
    fn a_rule_inside_the_draft_does_not_hide_what_follows_it() {
        let draft = format!("❯\r\n{}\r\n  後面的字", "─".repeat(40));

        assert!(content(&screen(&draft)).is_some_and(|content| !content.is_empty()));
    }

    #[test]
    fn no_composer_is_unreadable() {
        assert_eq!(content("  Do you want to proceed?\n ❯ 1. Yes\n"), None);
    }

    /// 已送出的 prompt(`❯` 後是一般空白)上面沒有分隔線就不是輸入框,下面有再多分隔線也一樣。
    #[test]
    fn a_submitted_prompt_without_a_top_rule_is_not_the_composer() {
        let rule = "─".repeat(40);
        let lines: Vec<String> = ["⏺ 上一輪的回覆", "❯ 送出的 prompt", "回覆內容", rule.as_str()].map(str::to_owned).into();

        assert_eq!(rows(&lines), None);
    }
}
