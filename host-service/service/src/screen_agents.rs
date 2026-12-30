//! 背景 agents 窗格與狀態列警告由主機判讀(raychiutw/purrdr.host#348、purrdr.ios spec #1401、ADR-0024 延伸到終端機畫面)。
//!
//! 規則搬自 app 的 `AgentsPane`(行為規格 §4.8)與 `ClaudeStatusBar`(#931),app 不再讀畫面文字:`pane.screen_state` 的
//! `agents_pane`、`status_bar` 項目回已判讀的結構。Agent 的差異只寫在 [`crate::agent_kind::AgentKind::screen_read`]
//! 那張表(這裡的函式不 match 種類):表裡沒有這項的 Agent 一律是 `unsupported`。
//!
//! - **背景 agents 窗格**:最後一個 `⏺ main`(或 `● main`)標頭之後的列,`<記號> <種類>  <任務>  <經過時間> · ↓ <tokens> tokens`。
//!   標頭之後第一個非空行不是列、或行首是認得的列記號卻湊不成一列(欄位改版),整份是 `unknown`,不給半套清單
//!   (列數與 token 會對不上);列之後遇到不是列也不是 `↓ N more` 的行,窗格就在那裡結束。
//!   只在等自己開的背景工作的那一列寫的是 `<記號> <種類>  waiting on 1 shell · <任務> · since 3:49 AM`(2.1.358,#578),沒有經過時間與 tokens。
//! - **狀態列**:輸入框(上分隔線、`❯` 輸入列、下分隔線)下方、背景 agents 窗格標頭之前的各行;只有 Claude 內建的
//!   `? for shortcuts` 不算。湊不出完整輸入框(畫面截斷、輸入超過一行)是正常狀態,回 `none`、不記診斷。
//!   警告種類:`limit`(limit reached／exceeded)、`warning`(⚠ 或 warning 字樣)。
//!
//! - **底部列數**(`bottom_rows` 與 `screen_rows`,#406):found 且框線以下全是狀態列、bypass 提示、背景 agents 窗格或空白列時,
//!   一併回「輸入框下分隔線的下一列到畫面最後一列」共幾列,與判讀當下畫面總列數(app 只在它等於手機終端機列數時才套用);
//!   框線以下有互動內容(slash 選單、編號選項、操作提示、窗格裡的其他文字)就不給這兩欄;框線以下還有分隔線或輸入列
//!   (選到舊的輸入框)整個回 `none`。
//!
//! 純函式不讀檔、不連 herdr;共用案例在 `protocol/screen-agents-status-cases.json`。

use crate::claude_composer::{is_rule, is_top_edge};
use crate::claude_transcript::strip_ansi;
use crate::protocol::{AgentsPaneReading, AgentsPaneRow, AgentsPaneRowState, StatusBarReading, StatusBarWarning, StatusBarWarningKind, StructuredReadingState};

/// 窗格列開頭的記號與狀態(畫面上的符號,對照 app 的 `AgentsPane.state(ofMarker:)`)。
const ROW_MARKERS: [(&str, AgentsPaneRowState); 3] = [
    ("◯○", AgentsPaneRowState::Running),
    ("⏺●◉✓✔", AgentsPaneRowState::Completed),
    ("✗✘×", AgentsPaneRowState::Failed),
];

/// 窗格標頭(整行)。
const PANE_HEADERS: [&str; 2] = ["⏺ main", "● main"];

/// 狀態列的警告字樣(小寫比對),依序第一個符合的決定種類;`⚠` 符號另算 warning。
const WARNING_PHRASES: [(&str, StatusBarWarningKind); 3] = [
    ("limit reached", StatusBarWarningKind::Limit),
    ("limit exceeded", StatusBarWarningKind::Limit),
    ("warning", StatusBarWarningKind::Warning),
];
const WARNING_SYMBOL: char = '⚠';

/// 停掉的背景子代理列,經過時間前的字樣。
const STOPPED_PREFIX: &str = "stopped · ";

/// 自己這一輪做完、在等自己開的背景工作的列,任務前的字樣(2.1.358,#578)。
const WAITING_PREFIX: &str = "waiting on ";

/// 摘要分段的分隔字元。
const SUMMARY_SEPARATORS: [char; 4] = ['·', '│', '|', '•'];

/// Claude 內建的提示,不是自訂狀態列。
const SHORTCUTS_HINT: &str = "? for shortcuts";

/// 沒有內容的判讀(none、unknown、unsupported);found 一定走 [`found_agents_pane`],所以 found 必有 rows。
fn agents_pane_reading(state: StructuredReadingState) -> AgentsPaneReading {
    debug_assert!(state != StructuredReadingState::Found);
    AgentsPaneReading {
        state,
        rows: None,
        hidden_count: None,
    }
}

/// 沒有內容的判讀;found 一定走 [`found_status_bar`],所以 found 必有 lines 與 summary。
fn status_bar_reading(state: StructuredReadingState) -> StatusBarReading {
    debug_assert!(state != StructuredReadingState::Found);
    StatusBarReading {
        state,
        lines: None,
        summary: None,
        warning: None,
        bottom_rows: None,
        screen_rows: None,
        whole_screen: None,
    }
}

fn found_agents_pane(rows: Vec<AgentsPaneRow>, hidden_count: Option<i64>) -> AgentsPaneReading {
    AgentsPaneReading {
        state: StructuredReadingState::Found,
        rows: Some(rows),
        hidden_count,
    }
}

fn found_status_bar(lines: Vec<String>, warning: Option<StatusBarWarning>) -> StatusBarReading {
    StatusBarReading {
        state: StructuredReadingState::Found,
        summary: Some(summary(&lines)),
        lines: Some(lines),
        warning,
        bottom_rows: None,
        screen_rows: None,
        whole_screen: None,
    }
}

/// 這個 Agent 沒有背景 agents 窗格(由 `ScreenReadProfile` 決定,呼叫端判斷)。
pub fn unsupported_agents_pane() -> AgentsPaneReading {
    agents_pane_reading(StructuredReadingState::Unsupported)
}

/// 這個 Agent 沒有狀態列判讀(由 `ScreenReadProfile` 決定,呼叫端判斷)。
pub fn unsupported_status_bar() -> StatusBarReading {
    status_bar_reading(StructuredReadingState::Unsupported)
}

/// 去跳脫序列與 `\r`,逐行去掉前後空白與 NUL(SwiftTerm 的空格子在畫面文字裡是 NUL,herdr 若回它也一樣)。
pub(crate) fn clean_lines(screen: &str) -> Vec<String> {
    indented_lines(screen)
        .iter()
        .map(|line| line.trim_start_matches(is_padding).to_owned())
        .collect()
}

/// 同 [`clean_lines`],但保留左側縮排:認輸入框(`claude_composer::rows`)要靠它分辨頂格的輸入列。
pub(crate) fn indented_lines(screen: &str) -> Vec<String> {
    strip_ansi(&screen.replace('\r', ""))
        .split('\n')
        .map(|line| line.trim_end_matches(is_padding).to_owned())
        .collect()
}

fn is_padding(character: char) -> bool {
    character.is_whitespace() || character == '\0'
}

pub(crate) fn is_pane_header(line: &str) -> bool {
    PANE_HEADERS.contains(&line)
}

// MARK: - 背景 agents 窗格

/// 判讀背景 agents 窗格(純解析,Agent 有沒有這項由呼叫端依 `ScreenReadProfile` 判斷)。畫面是 `pane.read` 的可見畫面(含不含 ANSI 都行)。
///
/// 標頭之後:列與 `↓ N more` 收進結果;遇到不是這兩者的行,窗格就在那裡結束(後面是別的畫面內容,例如權限對話框、提示列)。
/// 只有「應該是列卻看不懂」才是 `unknown`:標頭後第一個非空行不是列,或行首是認得的列記號卻湊不成一列。
pub fn agents_pane(screen: &str) -> AgentsPaneReading {
    let lines = clean_lines(screen);
    let Some(header) = lines.iter().rposition(|line| is_pane_header(line)) else {
        return agents_pane_reading(StructuredReadingState::None);
    };
    let mut rows = Vec::new();
    let mut hidden_count = None;
    for line in lines[header + 1..].iter().filter(|line| !line.is_empty()) {
        if let Some(hidden) = hidden_rows(line) {
            hidden_count = Some(hidden);
        } else if let Some(row) = pane_row(line) {
            rows.push(row);
        } else if rows.is_empty() && hidden_count.is_none() || looks_like_row(line) {
            return agents_pane_reading(StructuredReadingState::Unknown);
        } else {
            break;
        }
    }
    found_agents_pane(rows, hidden_count)
}

/// 行首是認得的列記號或 `↓`:是列(或折疊列)的樣子,湊不成就是看不懂。
fn looks_like_row(line: &str) -> bool {
    line.chars()
        .next()
        .is_some_and(|marker| marker == '↓' || ROW_MARKERS.iter().any(|(markers, _)| markers.contains(marker)))
}

/// `↓ N more`:折疊起來的列數。
fn hidden_rows(line: &str) -> Option<i64> {
    let rest = line.strip_prefix('↓')?.trim_start();
    let digits_end = rest.find(|character: char| !character.is_ascii_digit()).unwrap_or(rest.len());
    let (digits, after) = rest.split_at(digits_end);
    let after_gap = after.trim_start();
    // 數字與 more 之間至少一個空白。
    (after_gap.len() < after.len() && after_gap == "more").then(|| digits.parse().ok()).flatten()
}

/// `<記號> <種類>  <任務>  <經過時間> · ↓ <tokens> tokens`。
fn pane_row(line: &str) -> Option<AgentsPaneRow> {
    let marker = line.chars().next()?;
    let state = ROW_MARKERS.iter().find(|(markers, _)| markers.contains(marker)).map(|(_, state)| *state)?;
    let after_marker = &line[marker.len_utf8()..];
    let after_gap = after_marker.trim_start();
    if after_gap.len() == after_marker.len() {
        return None;
    }
    let kind_end = after_gap.find(char::is_whitespace)?;
    let (kind, body) = after_gap.split_at(kind_end);
    // 種類與任務之間至少兩個空白。
    let task_and_elapsed = body.trim_start();
    if body.len() - task_and_elapsed.len() < 2 {
        return None;
    }
    if let Some((waiting_on, task)) = waiting(task_and_elapsed) {
        return Some(AgentsPaneRow {
            state,
            kind: kind.to_owned(),
            task: task.to_owned(),
            elapsed_seconds: 0,
            waiting_on: Some(waiting_on.to_owned()),
            tokens: None,
        });
    }
    let (before_dot, tokens_text) = split_tokens(without_queued(task_and_elapsed))?;
    let (task, elapsed_seconds, stopped) = split_task_and_elapsed(before_dot)?;
    Some(AgentsPaneRow {
        // 停掉的子代理記號仍是 ◯,只在經過時間前多 `stopped · `(2.1.355,#429):不算執行中。
        state: if stopped { AgentsPaneRowState::Failed } else { state },
        kind: kind.to_owned(),
        task: task.to_owned(),
        elapsed_seconds,
        waiting_on: None,
        tokens: parse_tokens(tokens_text),
    })
}

/// `waiting on 1 shell, 1 monitor · <任務> · since 3:49 AM` → 等什麼與任務。放不下時結尾被截成 `…`,可能連任務都看不到;一般的列以 tokens 結尾,不會是這種。
fn waiting(text: &str) -> Option<(&str, &str)> {
    let text = without_queued(text);
    let rest = text.strip_prefix(WAITING_PREFIX)?;
    if split_tokens(text).is_some() {
        return None;
    }
    let Some((waiting_on, rest)) = rest.split_once(" · ") else {
        let shown = rest.strip_suffix('…')?;
        let (known, last) = shown.rsplit_once(", ").map_or((None, shown), |(known, last)| (Some(known), last));
        let after_count = last.trim_start_matches(|character: char| character.is_ascii_digit());
        let is_cut_count = after_count.len() < last.len() && (after_count.is_empty() || after_count.starts_with(' '));
        let can_be_read = (last.is_empty() || is_cut_count) && known.is_none_or(are_counted);
        return can_be_read.then_some((rest, ""));
    };
    if !are_counted(waiting_on) {
        return None;
    }
    let task = match rest.rsplit_once(" · ") {
        Some((task, since)) if since.starts_with("since ") => task,
        Some((task, since)) if since.strip_suffix('…').is_some_and(|start| "since ".starts_with(start)) => task,
        _ if rest.ends_with('…') => rest,
        _ => return None,
    };
    Some((waiting_on, task))
}

/// `1 shell, 2 monitors`。
fn are_counted(waiting_on: &str) -> bool {
    waiting_on.split(", ").all(|part| {
        let (count, unit) = part.split_once(' ').unwrap_or_default();
        !count.is_empty() && count.chars().all(|character| character.is_ascii_digit()) && !unit.is_empty()
    })
}

/// 去掉結尾的 `· 1 queued`(還沒交給它的訊息)。
fn without_queued(text: &str) -> &str {
    match text.rsplit_once(" · ") {
        Some((row, queued)) if queued.strip_suffix(" queued").is_some_and(|count| count.parse::<u32>().is_ok()) => row,
        _ => text,
    }
}

/// 切掉結尾的 `· ↓ <數字> tokens`:回傳前面的部分與數字文字。
fn split_tokens(text: &str) -> Option<(&str, &str)> {
    let without_unit = text.strip_suffix("tokens").or_else(|| text.strip_suffix("token"))?.trim_end();
    let number_start = without_unit
        .rfind(|character: char| !(character.is_ascii_digit() || ".,kKmM".contains(character)))
        .map_or(0, |index| index + without_unit[index..].chars().next().map_or(1, char::len_utf8));
    let (before_number, number) = without_unit.split_at(number_start);
    let before_arrow = before_number.trim_end().strip_suffix('↓')?.trim_end();
    let before_dot = before_arrow.strip_suffix('·')?.trim_end();
    is_token_number(number).then_some((before_dot, number))
}

/// `[\d.,]+[kKmM]?`。
fn is_token_number(text: &str) -> bool {
    let body = text.strip_suffix(['k', 'K', 'm', 'M']).unwrap_or(text);
    !body.is_empty() && body.chars().all(|character| character.is_ascii_digit() || character == '.' || character == ',')
}

/// `980`、`1,234`、`156.7k`、`1.2M` → 整數;數字看不懂是 `None`。
fn parse_tokens(text: &str) -> Option<i64> {
    let lowered = text.to_lowercase().replace(',', "");
    let (number, multiplier) = match lowered.strip_suffix('k') {
        Some(number) => (number, 1_000.0),
        None => match lowered.strip_suffix('m') {
            Some(number) => (number, 1_000_000.0),
            None => (lowered.as_str(), 1.0),
        },
    };
    let value: f64 = number.parse().ok()?;
    Some((value * multiplier).round() as i64)
}

/// 任務與經過時間:最後一組(至少兩個空白隔開;任務被截成 `…` 時只有一個)能整段讀成經過時間的,在它左邊的是任務;
/// 從左往右找第一組,任務裡出現兩個空白或 `5m` 這種字樣時也對(同 app 的惰性比對)。
fn split_task_and_elapsed(text: &str) -> Option<(&str, i64, bool)> {
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find(char::is_whitespace) {
        let run_start = search_from + offset;
        let rest = &text[run_start..];
        let after_run = rest.trim_start();
        let run_end = text.len() - after_run.len();
        search_from = run_end;
        let is_cut = text[..run_start].ends_with('…');
        if run_end - run_start < 2 && !is_cut || run_start == 0 {
            continue;
        }
        let (elapsed, stopped) = after_run.strip_prefix(STOPPED_PREFIX).map_or((after_run, false), |elapsed| (elapsed, true));
        if let Some(seconds) = elapsed_seconds(elapsed) {
            return Some((&text[..run_start], seconds, stopped));
        }
    }
    None
}

/// `(<n>h )?(<n>m )?<n>s` 整段 → 秒。
fn elapsed_seconds(text: &str) -> Option<i64> {
    let mut rest = text;
    let mut total: i64 = 0;
    for (unit, seconds) in [('h', 3600), ('m', 60)] {
        if let Some((count, after)) = number_with_unit(rest, unit) {
            total = total.saturating_add(count.saturating_mul(seconds));
            rest = after.trim_start();
        }
    }
    let (count, after) = number_with_unit(rest, 's')?;
    after.is_empty().then(|| total.saturating_add(count))
}

fn number_with_unit(text: &str, unit: char) -> Option<(i64, &str)> {
    let digits_end = text.find(|character: char| !character.is_ascii_digit()).unwrap_or(text.len());
    let (digits, after) = text.split_at(digits_end);
    let after = after.strip_prefix(unit)?;
    Some((digits.parse().ok()?, after))
}

// MARK: - 狀態列

/// 判讀輸入框下方的狀態列與警告(純解析,Agent 有沒有這項由呼叫端依 `ScreenReadProfile` 判斷)。
///
/// 找不到完整輸入框(畫面截斷、輸入超過一行)是正常狀態,回 `none`:狀態列本來就只在完整輸入框下面,
/// 不是 Agent 改版,所以不記 unknown 診斷。
pub fn status_bar(screen: &str) -> StatusBarReading {
    let rows = clean_lines(screen);
    let Some(bottom_rule) = input_box_bottom_rule(&indented_lines(screen)) else {
        return status_bar_reading(StructuredReadingState::None);
    };
    // 背景 agents 窗格接在狀態列下面(真實錄製):從標頭起不是狀態列。
    let below = &rows[bottom_rule + 1..];
    let below = below.iter().position(|line| is_pane_header(line)).map_or(below, |header| &below[..header]);
    let lines: Vec<String> = below.iter().filter(|line| !line.is_empty()).cloned().collect();
    if lines.iter().all(|line| line.to_lowercase() == SHORTCUTS_HINT) {
        return status_bar_reading(StructuredReadingState::None);
    }
    let warning = lines
        .iter()
        .find_map(|line| warning_kind(line).map(|kind| StatusBarWarning { kind, text: line.clone() }));
    let rows_below_box = &rows[bottom_rule + 1..];
    let hidable = rows_below_box.iter().all(|line| !is_rule(line) && !line.starts_with('❯'));
    if !hidable {
        // 框線以下還有分隔線或輸入列:選到的是舊的輸入框(目前的輸入框被截斷或有兩行),這份判讀整個不可信。
        return status_bar_reading(StructuredReadingState::None);
    }
    let reading = found_status_bar(lines, warning);
    if !is_hidable_region(rows_below_box) {
        return reading;
    }
    let screen_rows = screen_row_count(screen);
    StatusBarReading {
        bottom_rows: Some((screen_rows - 1 - bottom_rule) as i64),
        screen_rows: Some(screen_rows as i64),
        ..reading
    }
}

/// 畫面的總列數:每列以換行結尾,結尾換行只是最後一列的結束,不是多一列;沒有結尾換行時最後一個元素本身就是一列
/// (即使整列是空白)。與 `clean_lines` 切出來的元素一一對應。
fn screen_row_count(screen: &str) -> usize {
    let text = screen.replace('\r', "");
    let pieces = text.split('\n').count();
    if text.ends_with('\n') { pieces - 1 } else { pieces }
}

/// 框線以下的列是不是全部落在「可以整段隱藏」的範圍:空白、狀態列、bypass 提示、背景 agents 窗格。
/// 出現 slash 指令選單、編號選項、操作提示(對話框殘留)或窗格裡的其他文字,就不是——寧可不隱藏,也不藏掉互動內容。
fn is_hidable_region(rows_below_box: &[String]) -> bool {
    let header = rows_below_box.iter().position(|line| is_pane_header(line));
    let status_rows = header.map_or(rows_below_box, |index| &rows_below_box[..index]);
    if status_rows.iter().any(|line| is_interactive_line(line)) {
        return false;
    }
    header.is_none_or(|index| rows_below_box[index + 1..].iter().all(|line| line.is_empty() || is_pane_row(line)))
}

/// 互動內容的特徵:`/指令` 選單項、`1.` 編號選項、`Esc to`／`Enter to`／`↑/↓` 這類操作提示。
fn is_interactive_line(line: &str) -> bool {
    let lowered = line.to_lowercase();
    let numbered = line.chars().take_while(char::is_ascii_digit).count();
    (line.starts_with('/') && line.chars().nth(1).is_some_and(char::is_alphabetic))
        || (numbered > 0 && line[numbered..].starts_with(". "))
        || lowered.contains("esc to ")
        || lowered.contains("enter to ")
        || line.contains("↑/↓")
}

/// 窗格裡允許的列:agent 列(開頭是列記號)與 `↓ N more`。
fn is_pane_row(line: &str) -> bool {
    line.chars()
        .next()
        .is_some_and(|first| ROW_MARKERS.iter().any(|(markers, _)| markers.contains(first)))
        || (line.starts_with('↓') && line.ends_with("more"))
}

/// 最後一個完整輸入框(分隔線、輸入列、分隔線)的下分隔線位置。
fn input_box_bottom_rule(rows: &[String]) -> Option<usize> {
    (2..rows.len())
        .rev()
        .find(|&index| is_rule(&rows[index]) && is_prompt(&rows[index - 1]) && is_top_edge(&rows[index - 2], &rows[index - 1]))
}

/// 輸入列:`❯` 開頭;`❯ 1. Yes` 這種編號選項是對話框。
pub(crate) fn is_prompt(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('❯') else {
        return false;
    };
    let rest = rest.trim();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    !(digits > 0 && rest[digits..].starts_with('.'))
}

/// 這一行警告的種類;不是警告是 `None`。
fn warning_kind(line: &str) -> Option<StatusBarWarningKind> {
    let lowered = line.to_lowercase();
    WARNING_PHRASES
        .iter()
        .find(|(phrase, _)| lowered.contains(phrase))
        .map(|(_, kind)| *kind)
        .or_else(|| line.contains(WARNING_SYMBOL).then_some(StatusBarWarningKind::Warning))
}

/// 收起時的一行:含百分比、不是警告的片段(用量與 Context),用 ` · ` 接起來;一個都沒有時是第一行。
fn summary(lines: &[String]) -> String {
    let picked: Vec<&str> = lines
        .iter()
        .flat_map(|line| line.split(SUMMARY_SEPARATORS))
        .map(str::trim)
        .filter(|segment| has_percentage(segment) && warning_kind(segment).is_none())
        .collect();
    if picked.is_empty() {
        lines.first().cloned().unwrap_or_default()
    } else {
        picked.join(" · ")
    }
}

/// `\d+\s*%`。
fn has_percentage(text: &str) -> bool {
    text.char_indices()
        .filter(|(_, character)| *character == '%')
        .any(|(index, _)| text[..index].trim_end().chars().next_back().is_some_and(|character| character.is_ascii_digit()))
}
