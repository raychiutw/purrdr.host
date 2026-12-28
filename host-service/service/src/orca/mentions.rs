//! Orca 會不會把一則群組訊息當成在指名某個人;照 Orca 1.4.324 的 `bot-group-mentions.ts`。

const LONGEST_FENCE: usize = 20;
const COMPACT: &str = "/compact";

pub(super) fn is_addressed(text: &str, names: &[&str]) -> bool {
    let opening = text.trim_start();
    let is_command = opening
        .strip_prefix(COMPACT)
        .is_some_and(|rest| rest.chars().next().is_none_or(char::is_whitespace));
    // 指令後面的都是給指令的說明。
    if is_command {
        return false;
    }
    let prose = without_quoted(&without_indented_code(text));
    names.iter().any(|name| is_named(&prose, name))
}

fn is_named(prose: &str, name: &str) -> bool {
    prose.match_indices('@').any(|(at, _)| {
        let after = &prose[at + 1..];
        let is_same = after.get(..name.len()).is_some_and(|word| word.to_lowercase() == name.to_lowercase());
        is_same && starts_a_name(&prose[..at]) && ends_a_name(&after[name.len()..])
    })
}

fn starts_a_name(before: &str) -> bool {
    let word = before.rsplit(char::is_whitespace).next().unwrap_or_default();
    match word.chars().next_back() {
        None => true,
        Some('/' | '#') => follows_a_name(before),
        Some('=') => !word.contains(['/', '?', '#', '&']) || follows_a_name(before),
        Some(last) => !last.is_alphanumeric() && !"_.@".contains(last),
    }
}

/// `@Fern/@Rose`:緊接在另一個指名後面的不是網址。
fn follows_a_name(before: &str) -> bool {
    let word = before.rsplit(char::is_whitespace).next().unwrap_or_default();
    word.rfind('@').is_some_and(|at| starts_a_name(&before[..before.len() - word.len() + at]))
}

fn ends_a_name(rest: &str) -> bool {
    let mut rest = rest.chars();
    match rest.next() {
        None => true,
        Some('.') => rest.next().is_none_or(char::is_whitespace),
        Some(next) => next.is_whitespace() || ",:;!?)，、。：；！？）".contains(next) || is_east_asian(next),
    }
}

fn is_east_asian(character: char) -> bool {
    matches!(character, '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}')
}

/// 空行之後縮排四格以上的是程式碼;清單項目底下的與整則訊息的第一行不是。
fn without_indented_code(text: &str) -> String {
    let (mut is_in_paragraph, mut is_in_list) = (true, false);
    let mut shown = String::new();
    for line in text.split_inclusive('\n') {
        let spaces = line.chars().take_while(|character| *character == ' ').count();
        let is_indented = spaces >= 4 || line[spaces..].starts_with('\t');
        let is_code = !shown.trim().is_empty() && is_indented && !is_in_paragraph && !is_in_list;
        if line.trim().is_empty() {
            is_in_paragraph = false;
        } else if is_indented {
            is_in_paragraph = !is_code;
        } else {
            is_in_list = after_list_marker(&line[spaces..]).is_some() || (is_in_list && (is_in_paragraph || spaces > 0));
            is_in_paragraph = true;
        }
        if is_code {
            shown.push_str(&line.replace('@', " "))
        } else {
            shown.push_str(line)
        }
    }
    shown
}

fn after_list_marker(line: &str) -> Option<&str> {
    let digits = line.len() - line.trim_start_matches(|character: char| character.is_ascii_digit()).len();
    let rest = if digits > 0 {
        line[digits..].strip_prefix(['.', ')'])
    } else {
        line.strip_prefix(['-', '*', '+'])
    }?;
    rest.starts_with([' ', '\t']).then(|| rest.trim_start_matches([' ', '\t']))
}

/// 程式碼、引用、引號與檔案路徑換成空白。
fn without_quoted(text: &str) -> String {
    let mut shown = String::new();
    let mut at = 0;
    while let Some(next) = text[at..].chars().next() {
        let quoted = quoted_length(&text[..at], &text[at..]);
        let length = quoted.unwrap_or(next.len_utf8());
        if quoted.is_some() {
            shown.push(' ')
        } else {
            shown.push(next)
        }
        at += length;
    }
    shown
}

fn quoted_length(before: &str, rest: &str) -> Option<usize> {
    let line = rest.lines().next().unwrap_or_default();
    let line_before = before.rsplit('\n').next().unwrap_or_default();
    match rest.chars().next()? {
        '`' => code_length(before, line_before, rest, line),
        '~' if rest.starts_with("~~~") && opens_a_block(line_before) => Some(tilde_fence_length(rest, line)),
        '"' => line[1..].find('"').map(|end| end + 2),
        '“' => rest.find('”').map(|end| end + '”'.len_utf8()),
        '@' if is_path(&rest[1..]) => rest.find(char::is_whitespace).or(Some(rest.len())),
        _ if line_before.is_empty() && line.trim_start_matches([' ', '\t']).starts_with('>') => Some(line.len()),
        _ => None,
    }
}

fn code_length(before: &str, line_before: &str, rest: &str, line: &str) -> Option<usize> {
    let run = run_length(rest, '`');
    if run >= 3 {
        let fence = run.min(LONGEST_FENCE);
        let is_block = opens_a_block(line_before) && !line[run..].contains('`');
        let closed = is_block.then(|| closing_run(&rest[run..], |length| length >= fence)).flatten();
        if let Some(close) = closed {
            let close = run + close;
            let ticks = run_length(&rest[close..], '`');
            let ends_line = rest[close + ticks..].chars().next().is_none_or(char::is_whitespace);
            return Some(close + if ends_line { ticks } else { fence });
        }
        return Some(rest[3..].find("```").map_or(rest.len(), |end| end + 6));
    }
    if run == 2 && !before.ends_with('`') {
        let close = closing_run(&line[2..], |length| length == 2);
        return Some(close.map_or(2, |close| close + 4));
    }
    line[1..].find('`').map(|end| end + 2)
}

fn tilde_fence_length(rest: &str, line: &str) -> usize {
    let run = run_length(rest, '~');
    if let Some(end) = line[run..].find("~~~") {
        return run + end + 3;
    }
    let mut at = 0;
    for later in rest.split_inclusive('\n') {
        let indent = later.len() - later.trim_start_matches([' ', '\t']).len();
        if at > 0 && later[indent..].starts_with(&rest[..run]) {
            return at + indent + run;
        }
        at += later.len();
    }
    rest.len()
}

fn closing_run(text: &str, closes: impl Fn(usize) -> bool) -> Option<usize> {
    let mut at = 0;
    while let Some(next) = text[at..].find('`') {
        at += next;
        let run = run_length(&text[at..], '`');
        if closes(run) {
            return Some(at);
        }
        at += run;
    }
    None
}

fn opens_a_block(line_before: &str) -> bool {
    let mut rest = line_before.trim_start_matches([' ', '\t']);
    while let Some(after) = after_list_marker(rest) {
        rest = after;
    }
    rest.is_empty()
}

fn run_length(text: &str, character: char) -> usize {
    text.len() - text.trim_start_matches(character).len()
}

fn is_path(rest: &str) -> bool {
    let drive = rest.strip_prefix(|character: char| character.is_ascii_alphabetic());
    rest.starts_with(['/', '\\', '~']) || drive.is_some_and(|rest| rest.starts_with(":/") || rest.starts_with(":\\"))
}

#[cfg(test)]
mod tests {
    use super::is_addressed;

    /// 期望值由 Orca 1.4.324 自己的程式算出,見 `fixtures/orca-1.4.324/mentions.json`。
    #[test]
    fn a_message_addresses_whoever_orca_says_it_does() {
        let cases: serde_json::Value = serde_json::from_str(include_str!("../../../../fixtures/orca-1.4.324/mentions.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            assert_eq!(is_addressed(text, &["Fern", "Rose", "everyone"]), case["addressed"], "{text:?}");
        }
    }
}
