//! 即時預覽與建議提示詞由主機判讀(raychiutw/purrdr.host#347、purrdr.ios spec #1401、ADR-0024 延伸到終端機畫面)。
//!
//! 規則搬自 app 的 `LivePreview`(從工作中的 Pane 畫面取 Agent 正在寫的散文)與 `PromptSuggestion`(Claude Code 輸入列裡
//! 灰色的下一句),app 不再讀畫面文字:`pane.screen_state` 回已判讀的結果。
//!
//! - **即時預覽**:通用規則加 Agent 專屬規則(寫在 [`AgentKind::screen_read`] 那張表,這裡不 match 種類)。錯的預覽會被當成
//!   Agent 的回答,所以:畫面沒有散文、不足 20 字、預覽已是最後一則 Agent 回覆的一部分(去重,主機同時有畫面與對話紀錄)是 `none`;
//!   畫面有內容卻找不到任何錨點(spinner、狀態行、輸入框),拿不準預覽從哪裡算起,是 `unknown` 並記診斷。
//! - **建議提示詞**:表裡 `suggestion` 為真的 Agent(Claude Code)才讀,其他是 `unsupported`;要含 ANSI 的畫面(建議只能從 SGR 2 dim 認出來)。
//!   畫面上有輸入列、但輸入框不完整(找不到下緣分隔線)或有認不得的跳脫序列時是 `unknown` 並記診斷(只有類別、Agent 與版本,
//!   不含畫面內容);沒有輸入列、使用者打了字、剛開 session 的 `Try "…"` 範例都是 `none`。
//! - 同一次請求最多讀一次畫面:要建議時讀 ANSI,即時預覽用去掉跳脫序列的同一份。要狀態列時讀整個畫面(它的位置要用畫面總列數),其他項目仍只看最後 40 列。
//!
//! 純函式 [`live_preview`]、[`suggestion`] 不讀檔、不連 herdr;共用案例在 `protocol/screen-preview-cases.json`。

use std::collections::HashSet;

use serde_json::{Value, json};

use unicode_normalization::UnicodeNormalization;

use crate::agent_kind::{AgentKind, PreviewRules, ScreenReadProfile};
use crate::claude_composer;
use crate::claude_transcript::strip_ansi;
use crate::connection::{error, herdr_error};
use crate::conversation;
use crate::herdr_client::HerdrClient;
use crate::herdr_snapshot::HerdrPane;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::http::blocking;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::pane_terminal;
use crate::protocol::{
    ErrorCode, PaneScreenState, PaneScreenStateResult, ScreenReading, ScreenReadingState, ScreenStateItem, ServerMessage, StructuredReadingState,
};
use crate::screen_agents;
use crate::transcript::{self, AgentSessionInfo, TranscriptEnvironment};

/// 預覽最少字數(錯的預覽比沒有更糟)。
const MINIMUM_LENGTH: usize = 20;
/// 從錨點往上最多收幾行。
const MAXIMUM_LINES: usize = 8;
/// 讀 Pane 畫面的行數(同 app 以前的 `pane.read`)。
const SCREEN_LINES: usize = 40;

fn reading(state: ScreenReadingState) -> ScreenReading {
    ScreenReading { state, text: None }
}

fn text_or_none(text: Option<String>) -> ScreenReading {
    match text {
        Some(text) => ScreenReading {
            state: ScreenReadingState::Text,
            text: Some(text),
        },
        None => reading(ScreenReadingState::None),
    }
}

// MARK: - 即時預覽

pub(crate) fn profile_of(agent: Option<AgentKind>) -> ScreenReadProfile {
    agent.map_or(ScreenReadProfile::GENERIC, AgentKind::screen_read)
}

/// 從 working 的 Pane 可見畫面(純文字,含不含 ANSI 都行)取 Agent 正在寫的散文。
/// `last_reply` 是對話紀錄裡最後一則 Agent 回覆的文字:預覽已是它的一部分時是 `none`(已經寫進對話了)。
pub fn live_preview(rules: &PreviewRules, screen: &str, last_reply: Option<&str>) -> ScreenReading {
    match extract_preview(rules, screen) {
        Extraction::Text(text) if last_reply.is_some_and(|reply| is_written(&text, reply)) => reading(ScreenReadingState::None),
        Extraction::Text(text) => text_or_none(Some(text)),
        Extraction::None => reading(ScreenReadingState::None),
        Extraction::Unknown => reading(ScreenReadingState::Unknown),
    }
}

enum Extraction {
    Text(String),
    None,
    Unknown,
}

fn extract_preview(rules: &PreviewRules, screen: &str) -> Extraction {
    // 輸入框以原始行辨識、整塊(含下面的頁尾與背景 agents 窗格)排除後才清理:上緣可能帶著對話名稱。
    let mut raw: Vec<String> = screen.split('\n').map(unescaped).collect();
    let input_box = claude_composer::rows(&raw);
    if let Some((top, _)) = input_box {
        raw.truncate(top);
    }
    let lines: Vec<String> = raw.iter().map(|line| clean(line)).collect();
    let lines = drop_bottom_chrome(rules, &raw, lines);
    let anchor = anchor_index(&lines, input_box.is_some());
    if input_box.is_none() && anchor == lines.len() && lines.iter().any(|line| !line.is_empty()) {
        // 沒有 spinner、狀態行或輸入框:不知道散文在哪裡結束,不猜。
        return Extraction::Unknown;
    }
    if is_codex_tool_turn(rules, &lines[..anchor]) {
        return Extraction::None;
    }

    let mut collected: Vec<&str> = Vec::new();
    let mut index = anchor;
    while index > 0 && collected.len() < MAXIMUM_LINES {
        index -= 1;
        let line = lines[index].as_str();
        if line.is_empty() {
            if collected.is_empty() {
                continue;
            }
            break;
        }
        if let Some(first) = line.chars().next()
            && (first == '❯' || first == '›')
            && line.chars().skip(1).any(|character| !character.is_whitespace())
        {
            // 使用者打的 prompt:散文到此為止。
            break;
        }
        if line.starts_with('⎿') {
            return Extraction::None;
        }
        if is_chrome(line) {
            continue;
        }
        collected.push(line);
    }
    if collected.is_empty() {
        return Extraction::None;
    }
    collected.reverse();
    let mut text = collected.join(" ");
    // Claude 的散文以 ⏺／●(⏵)開頭,Codex 以「• 」開頭,一併去掉。
    for marker in ["⏺", "●", "⏵", "•"] {
        if let Some(rest) = text.strip_prefix(marker) {
            text = rest.trim_matches(|character: char| character == ' ' || character == '\t').to_owned();
            break;
        }
    }
    if text.chars().count() >= MINIMUM_LENGTH {
        Extraction::Text(text)
    } else {
        Extraction::None
    }
}

/// 預覽是否已是 `reply` 的一部分。畫面會換行、全形標點可能變半形,清單符號與表格框線也和原文不同,
/// 所以忽略空白、相容字元(NFKC)、markdown 記號、項目符號與框線比對。
pub fn is_written(preview: &str, reply: &str) -> bool {
    let needle = comparable(preview);
    !needle.is_empty() && comparable(reply).contains(&needle)
}

fn comparable(text: &str) -> String {
    text.nfkc().filter(|character| !is_ignored_in_comparison(*character)).collect()
}

fn is_ignored_in_comparison(character: char) -> bool {
    character.is_whitespace() || "*_`#>~|-+:•◦▪‣".contains(character) || ('\u{2500}'..='\u{257F}').contains(&character)
}

const BORDERS: &str = "│┃|╭╮╰╯─┌┐└┘├┤ \t";

/// 看起來是空白的字元(含 NBSP、零寬空白、NUL)。
fn is_blank(character: char) -> bool {
    character.is_whitespace() || matches!(character, '\0' | '\u{200B}' | '\u{FEFF}')
}

/// 去 `\r`、跳脫序列與尾端空白;框線與左側縮排原樣保留(認輸入框要靠縮排)。
fn unescaped(line: &str) -> String {
    strip_ansi(&line.replace('\r', "")).trim_end_matches(is_blank).to_owned()
}

/// 只修剪兩端框線與空白,內部 `│┃` 換成 `|`。
fn clean(line: &str) -> String {
    let trimmed = line.trim_matches(|character: char| is_blank(character) || BORDERS.contains(character));
    trimmed.replace(['│', '┃'], "|")
}

/// Codex 的「Queued follow-up inputs」面板到結尾、含「← for agents」的輸入框頁尾以下全部不要。
/// `raw` 是清理前的同一批行(框線要看原始行)。
fn drop_bottom_chrome(rules: &PreviewRules, raw: &[String], mut lines: Vec<String>) -> Vec<String> {
    if let Some(marker) = rules.queued_panel_marker
        && let Some(queued) = lines.iter().position(|line| line.contains(marker))
    {
        lines.truncate(queued);
        return lines;
    }
    if let Some(marker) = rules.footer_marker
        && let Some(footer) = lines.iter().rposition(|line| line.contains(marker))
    {
        // 頁尾屬於輸入框:有上緣分隔線(緊接著輸入列)時從那裡起都不要;散文裡的水平線不算。
        let top = (0..footer)
            .rev()
            .find(|&index| claude_composer::is_rule(&raw[index]) && raw[index + 1].starts_with(['›', '❯']))
            .unwrap_or(footer);
        lines.truncate(top);
    }
    lines
}

/// 依序找最後一個:spinner 行、狀態行、不含 `…` 的類 spinner 行、以 `❯`／`›` 開頭的輸入框;都沒有時是畫面結尾。
/// 輸入框已經排除時(`boxed`),剩下的 `❯` 是更早送出的 prompt,不當錨點。
fn anchor_index(lines: &[String], boxed: bool) -> usize {
    if let Some(index) = lines.iter().rposition(|line| is_spinner_like(line) && line.contains('…')) {
        return index;
    }
    if let Some(index) = lines.iter().rposition(|line| is_status_line(line)) {
        return index;
    }
    if let Some(index) = lines.iter().rposition(|line| is_spinner_like(line)) {
        return index;
    }
    if !boxed && let Some(index) = lines.iter().rposition(|line| line.starts_with('❯') || line.starts_with('›')) {
        return index;
    }
    lines.len()
}

const SPINNER_MARKS: &str = "✳✽✻✢✶✷✸✹✺⚹∗·";

/// 首字是 spinner 記號(或 U+2801–U+28FF 點字),接空白與字母。
pub(crate) fn is_spinner_like(line: &str) -> bool {
    let mut characters = line.chars();
    if line.chars().count() < 3 {
        return false;
    }
    let Some(first) = characters.next() else { return false };
    let is_mark = SPINNER_MARKS.contains(first) || ('\u{2801}'..='\u{28FF}').contains(&first);
    if !is_mark {
        return false;
    }
    match characters.next() {
        Some(space) if space.is_whitespace() => characters.find(|character| !character.is_whitespace()).is_some_and(char::is_alphabetic),
        _ => false,
    }
}

fn is_status_line(line: &str) -> bool {
    if is_agents_pane_line(line) || line.contains("for agents") {
        return false;
    }
    line.contains("esc to interrupt") || line.contains("tokens)") || line.contains("token · ") || (line.contains("↓ ") && line.contains("token"))
}

/// Codex:錨點前最後一個 `• ` 行是工具(Ran、Running、Viewed Image、Explored、Searched)→ 這一輪在跑工具,不是在寫散文。
fn is_codex_tool_turn(rules: &PreviewRules, lines: &[String]) -> bool {
    let Some(bullet) = lines.iter().rev().find(|line| line.starts_with("• ")) else {
        return false;
    };
    let body = &bullet["• ".len()..];
    rules.tool_turn_prefixes.iter().any(|tool| body.starts_with(tool))
}

/// 介面的符號標記,出現在哪裡都算。
const CHROME_MARKS: [&str; 2] = ["◉", "⏸"];
/// 介面列的關鍵字(小寫比對):只在行首或 `·` 分隔的狀態列裡才算,散文提到不算。
const CHROME_PHRASES: [&str; 10] = [
    "manual mode",
    "for agents",
    "/effort",
    "esc to",
    "ctrl+",
    "resume this session",
    "? for shortcuts",
    "restart to update",
    "auto-update",
    "ctx:",
];

fn is_chrome(line: &str) -> bool {
    if let Some(first) = line.chars().next()
        && "❯›>".contains(first)
    {
        return true;
    }
    if is_agents_pane_line(line) || is_spinner_like(line) || is_separator(line) {
        return true;
    }
    if line
        .chars()
        .all(|character| ('\u{2800}'..='\u{28FF}').contains(&character) || ('\u{2580}'..='\u{259F}').contains(&character) || character == ' ')
    {
        return true;
    }
    if CHROME_MARKS.iter().any(|mark| line.contains(mark)) {
        return true;
    }
    if is_chrome_phrase_line(&line.to_lowercase()) {
        return true;
    }
    line.contains('@') && line.chars().filter(|character| *character == '|').count() >= 3
}

/// 以關鍵字開頭(前導的 ✔ ⏵ 等記號不算),或是含關鍵字、以 ` · ` 分隔的狀態列。
fn is_chrome_phrase_line(lowercased: &str) -> bool {
    let body = lowercased.trim_start_matches(|character: char| !character.is_alphabetic() && !character.is_numeric() && !"?/".contains(character));
    if CHROME_PHRASES.iter().any(|phrase| body.starts_with(phrase)) {
        return true;
    }
    lowercased.contains(" · ") && CHROME_PHRASES.iter().any(|phrase| lowercased.contains(phrase))
}

fn is_separator(line: &str) -> bool {
    !line.is_empty() && line.chars().all(|character| "-─=".contains(character))
}

/// Claude 背景 agents 窗格的標頭與列。
fn is_agents_pane_line(line: &str) -> bool {
    if line.starts_with("⏺ main") || line.starts_with("● main") {
        return true;
    }
    let Some(first) = line.chars().next() else { return false };
    "◯○".contains(first) || (line.starts_with("↓ ") && line.ends_with("more"))
}

// MARK: - 建議提示詞

/// 輸入列的開頭:`❯` + NBSP。已送出的 prompt 是 `❯` + 一般空白,不會被誤認。
const INPUT_PREFIX: &str = "❯\u{00A0}";

/// 一個可見字元與它是否 dim。
#[derive(Clone, Copy)]
struct Cell {
    character: char,
    dim: bool,
}

/// 從含 ANSI 的畫面找 Claude Code 的建議提示詞(判斷依據取自真實錄製 Claude Code 2.1.326):
///
/// - 輸入框在上下兩條 `─` 分隔線之間,第一行以 `❯` + NBSP 開頭;`❯` 前面的跳脫序列(SGR、游標)不影響辨識。
/// - 建議整段是 SGR 2(dim);使用者打的字沒有 dim,只要有一個非 dim 的可見字元就不是建議。
/// - 太長換行時,後續行接在輸入框裡(到下緣分隔線為止),同樣要整段 dim,以一個空白接起來。
///   找不到下緣分隔線(畫面不完整)或輸入框裡有認不得的跳脫序列時是 `unknown`——寧可沒有,也不給半句。
/// - session 剛開時輸入列的 dim 範例一律是 `Try "…"`,排除;2.1.326 之前可能出現的 `<signal type="empty" />` 裸標籤,排除。
pub fn suggestion(agent: Option<AgentKind>, ansi_screen: &str) -> ScreenReading {
    if !profile_of(agent).suggestion {
        return reading(ScreenReadingState::Unsupported);
    }
    let lines: Vec<Option<Vec<Cell>>> = ansi_screen.replace('\r', "").split('\n').map(cells).collect();
    let Some(index) = lines
        .iter()
        .rposition(|line| line.as_ref().is_some_and(|cells| visible(cells).starts_with(INPUT_PREFIX)))
    else {
        return reading(ScreenReadingState::None);
    };
    let Some(bottom) = lines[index + 1..]
        .iter()
        .position(|line| line.as_ref().is_some_and(|cells| claude_composer::is_rule(visible(cells).trim())))
        .map(|offset| index + 1 + offset)
    else {
        return reading(ScreenReadingState::Unknown);
    };
    let mut parts: Vec<String> = Vec::new();
    for (offset, line) in lines[index..bottom].iter().enumerate() {
        let Some(cells) = line else {
            return reading(ScreenReadingState::Unknown);
        };
        let mut cells = cells.as_slice();
        if offset == 0 {
            cells = &cells[INPUT_PREFIX.chars().count()..];
        }
        if !cells.iter().all(|cell| cell.character.is_whitespace() || cell.dim) {
            return reading(ScreenReadingState::None);
        }
        let text = visible(cells).trim().to_owned();
        if !text.is_empty() {
            parts.push(text);
        }
    }
    let text = parts.join(" ");
    if text.is_empty() || is_session_start_example(&text) || is_bare_tag(&text) {
        return reading(ScreenReadingState::None);
    }
    ScreenReading {
        state: ScreenReadingState::Text,
        text: Some(text),
    }
}

/// session 剛開時的範例:`Try "…"`(整段被引號包住)。
fn is_session_start_example(text: &str) -> bool {
    text.starts_with("Try \"") && text.ends_with('"')
}

/// 整段只是一個自我結束的標籤(`<signal type="empty" />`);文字中間提到標籤的不算。
fn is_bare_tag(text: &str) -> bool {
    let Some(body) = text.strip_prefix('<').and_then(|rest| rest.strip_suffix("/>")) else {
        return false;
    };
    let mut characters = body.chars();
    characters.next().is_some_and(|first| first.is_ascii_alphabetic()) && !characters.any(|character| character == '<' || character == '>')
}

fn visible(cells: &[Cell]) -> String {
    cells.iter().map(|cell| cell.character).collect()
}

/// 一行的可見字元與 dim 狀態(每行從非 dim 開始);有認不得的(不完整的)跳脫序列回 `None`。
fn cells(line: &str) -> Option<Vec<Cell>> {
    let mut cells = Vec::new();
    let mut dim = false;
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        if first != '\u{1B}' {
            cells.push(Cell { character: first, dim });
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let (parameters, remainder) = escape(rest)?;
        rest = remainder;
        if let Some(parameters) = parameters {
            dim = apply_sgr(parameters, dim);
        }
    }
    Some(cells)
}

/// 一個跳脫序列:SGR(`ESC [ … m`)回傳參數,其他(CSI、OSC、單字元跳脫)回傳 `None` 參數;不完整時整個回 `None`。
fn escape(text: &str) -> Option<(Option<&str>, &str)> {
    let rest = &text['\u{1B}'.len_utf8()..];
    let introducer = rest.chars().next()?;
    let rest = &rest[introducer.len_utf8()..];
    match introducer {
        '[' => {
            // 參數、中間位元組後接一個 0x40–0x7E 的結尾字元。
            for (offset, character) in rest.char_indices() {
                if ('\u{40}'..='\u{7E}').contains(&character) {
                    let remainder = &rest[offset + character.len_utf8()..];
                    return Some(((character == 'm').then_some(&rest[..offset]), remainder));
                }
            }
            None
        }
        ']' => {
            // OSC(例如 OSC 8 超連結):到 BEL 或 ST(`ESC \`)為止。
            for (offset, character) in rest.char_indices() {
                if character == '\u{07}' {
                    return Some((None, &rest[offset + 1..]));
                }
                if character == '\u{1B}' && rest[offset + 1..].starts_with('\\') {
                    return Some((None, &rest[offset + 2..]));
                }
            }
            None
        }
        _ => Some((None, rest)),
    }
}

/// 套用 SGR 參數,只追蹤 dim:`0`／空 重設、`2` 開、`22` 關。
/// - `38`／`48`／`58` 的分號延伸色(`;5;n`、`;2;r;g;b`)跳過後面的參數。
/// - 冒號子參數(`4:3`、`38:2::r:g:b`)整組是一個屬性,只看第一段,不吃掉後面的參數。
/// - `<=>?` 開頭(私有,不是 SGR)與不是整數的參數忽略,不當成重設。
fn apply_sgr(parameters: &str, dim: bool) -> bool {
    if parameters.starts_with(['<', '=', '>', '?']) {
        return dim;
    }
    let mut dim = dim;
    let fields: Vec<&str> = parameters.split(';').collect();
    let mut index = 0;
    while index < fields.len() {
        let field = fields[index];
        index += 1;
        let is_compound = field.contains(':');
        let head = if is_compound { field.split(':').next().unwrap_or("") } else { field };
        let code = if head.is_empty() {
            0
        } else if let Ok(code) = head.parse::<i64>() {
            code
        } else {
            continue;
        };
        match code {
            0 | 22 => dim = false,
            2 => dim = true,
            38 | 48 | 58 if !is_compound && index < fields.len() => match fields[index] {
                "5" => index += 2,
                "2" => index += 4,
                _ => {}
            },
            _ => {}
        }
    }
    dim
}

// MARK: - 共用案例與請求處理

fn item_name(item: ScreenStateItem) -> &'static str {
    match item {
        ScreenStateItem::LivePreview => "live preview",
        ScreenStateItem::Suggestion => "suggestion",
        ScreenStateItem::AgentsPane => "agents pane",
        ScreenStateItem::StatusBar => "status bar",
        ScreenStateItem::Unrecognized => "unrecognized",
    }
}

/// 共用案例(`protocol/screen-preview-cases.json`)比對用:判讀 `item`(即時預覽或建議)並回主機會送給裝置的結果。
/// 建議的畫面是含 ANSI 的原文;`last_reply` 是即時預覽去重用的最後一則 Agent 回覆。
pub fn describe(item: ScreenStateItem, agent: Option<AgentKind>, screen: &str, last_reply: Option<&str>) -> Value {
    let reading = match item {
        ScreenStateItem::LivePreview => live_preview(&profile_of(agent).preview, screen, last_reply),
        ScreenStateItem::Suggestion => suggestion(agent, screen),
        ScreenStateItem::AgentsPane if !profile_of(agent).agents_pane => return json!(screen_agents::unsupported_agents_pane()),
        ScreenStateItem::AgentsPane => return json!(screen_agents::agents_pane(screen)),
        ScreenStateItem::StatusBar if !profile_of(agent).status_bar => return json!(screen_agents::unsupported_status_bar()),
        ScreenStateItem::StatusBar => return json!(screen_agents::status_bar(screen)),
        ScreenStateItem::Unrecognized => panic!("unrecognized item"),
    };
    let mut value = json!({"state": reading.state});
    if let Some(text) = reading.text {
        value["text"] = json!(text);
    }
    value
}

/// 找預覽去重要比對的最後一則 Agent 回覆時,往回看幾則訊息。
const REPLY_LOOKBACK_MESSAGES: usize = 20;

/// 最後一則有文字的 Agent 回覆(非 sidechain)的文字,多段文字以換行接起來;`messages` 是對話頁的訊息(每則是 JSON 文字)。
pub fn latest_reply_text(messages: &[String]) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        let message: Value = serde_json::from_str(message).ok()?;
        if message["role"] != "assistant" || message["isSidechain"].as_bool().unwrap_or(false) {
            return None;
        }
        let texts: Vec<&str> = message["parts"]
            .as_array()?
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n"))
    })
}

/// 對話紀錄裡最後一則 Agent 回覆的文字(預覽去重用);找不到對話紀錄或沒有回覆是 `None`。
async fn last_reply(environment: &TranscriptEnvironment, session: AgentSessionInfo, kind: AgentKind) -> Option<String> {
    let environment = environment.clone();
    blocking(move || {
        let path = transcript::locate(&environment, &session).ok()?;
        let (page, _) = conversation::snapshot(&path, kind, REPLY_LOOKBACK_MESSAGES, None).ok()?;
        latest_reply_text(&page.messages)
    })
    .await
}

/// 對話紀錄記載的 Agent 版本(只在要記診斷時才查);查不到是 `None`。
async fn agent_version(environment: &TranscriptEnvironment, session: AgentSessionInfo, kind: AgentKind) -> Option<String> {
    let environment = environment.clone();
    blocking(move || {
        let path = transcript::locate(&environment, &session).ok()?;
        conversation::facts_of(&path, kind).ok()?.agent_version().map(str::to_owned)
    })
    .await
}

/// 畫面最下面 `rows` 列。
fn last_rows(screen: &str, rows: usize) -> &str {
    let content = screen.strip_suffix('\n').unwrap_or(screen);
    content
        .rmatch_indices('\n')
        .nth(rows - 1)
        .map_or(screen, |(line_end, _)| &screen[line_end + 1..])
}

/// `pane.screen_state`:讀一次畫面,判讀要的項目。
pub(crate) async fn handle(herdr: &HerdrClient, state: &HerdrState, environment: &TranscriptEnvironment, request: PaneScreenState) -> ServerMessage {
    if !pane_terminal::is_valid_target(&request.pane_id) {
        return error(Some(request.request_id), ErrorCode::InvalidMessage, "invalid pane_id");
    }
    let snapshot = match state.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(failure) => return herdr_error(request.request_id, SNAPSHOT_METHOD, failure),
    };
    let entry = snapshot.agent(&request.pane_id);
    let kind = entry.and_then(|entry| entry.agent.as_deref()).and_then(AgentKind::from_herdr);
    let profile = profile_of(kind);
    let session = entry.and_then(HerdrPane::session_info);

    let wanted: HashSet<ScreenStateItem> = request.want.iter().copied().filter(|item| *item != ScreenStateItem::Unrecognized).collect();
    let wants_preview = wanted.contains(&ScreenStateItem::LivePreview);
    let wants_suggestion = wanted.contains(&ScreenStateItem::Suggestion);
    let reads_suggestion = wants_suggestion && profile.suggestion;
    let wants_agents_pane = wanted.contains(&ScreenStateItem::AgentsPane);
    let wants_status_bar = wanted.contains(&ScreenStateItem::StatusBar);

    let mut result = PaneScreenStateResult {
        request_id: request.request_id.clone(),
        agent: kind.map(|kind| kind.herdr_name().to_owned()),
        agent_version: None,
        live_preview: None,
        suggestion: None,
        agents_pane: None,
        status_bar: None,
    };
    if wants_suggestion && !reads_suggestion {
        result.suggestion = Some(reading(ScreenReadingState::Unsupported));
    }
    // 這個 Agent 沒有的項目(依 profile)不讀畫面,直接回 unsupported;判讀函式只做解析。
    let reads_agents_pane = wants_agents_pane && profile.agents_pane;
    let reads_status_bar = wants_status_bar && profile.status_bar;
    if wants_agents_pane && !reads_agents_pane {
        result.agents_pane = Some(screen_agents::unsupported_agents_pane());
    }
    if wants_status_bar && !reads_status_bar {
        result.status_bar = Some(screen_agents::unsupported_status_bar());
    }
    if wants_preview || reads_suggestion || reads_agents_pane || reads_status_bar {
        let mut params = if reads_suggestion {
            json!({"pane_id": request.pane_id, "source": "visible", "format": "ansi", "strip_ansi": false})
        } else {
            json!({"pane_id": request.pane_id, "source": "visible", "format": "text"})
        };
        if !reads_status_bar {
            params["lines"] = json!(SCREEN_LINES);
        }
        let (whole, truncated) = match herdr.request("pane.read", params).await {
            Ok(response) => match response["read"]["text"].as_str() {
                Some(text) => (text.to_owned(), response["read"]["truncated"] == true),
                None => return error(Some(request.request_id), ErrorCode::HerdrError, "herdr pane.read returned no text"),
            },
            Err(failure) => return herdr_error(request.request_id, "pane.read", failure),
        };
        let screen = last_rows(&whole, SCREEN_LINES);
        if wants_preview {
            let mut preview = live_preview(&profile.preview, screen, None);
            // 預覽已是最後一則 Agent 回覆的一部分(已寫進對話紀錄)就不再顯示。
            if preview.state == ScreenReadingState::Text
                && let (Some(session), Some(kind)) = (session.clone(), kind)
                && let Some(reply) = last_reply(environment, session, kind).await
            {
                preview = live_preview(&profile.preview, screen, Some(&reply));
            }
            result.live_preview = Some(preview);
        }
        if reads_suggestion {
            result.suggestion = Some(suggestion(kind, screen));
        }
        if reads_agents_pane {
            result.agents_pane = Some(screen_agents::agents_pane(screen));
        }
        if reads_status_bar {
            let mut bar = screen_agents::status_bar(&whole);
            if truncated {
                (bar.bottom_rows, bar.screen_rows) = (None, None);
            }
            bar.whole_screen = bar.screen_rows.map(|_| true);
            result.status_bar = Some(bar);
        }
    }

    let unknown_items: Vec<ScreenStateItem> = [
        (
            ScreenStateItem::LivePreview,
            result.live_preview.as_ref().map(|reading| reading.state == ScreenReadingState::Unknown),
        ),
        (
            ScreenStateItem::Suggestion,
            result.suggestion.as_ref().map(|reading| reading.state == ScreenReadingState::Unknown),
        ),
        (
            ScreenStateItem::AgentsPane,
            result.agents_pane.as_ref().map(|reading| reading.state == StructuredReadingState::Unknown),
        ),
        (
            ScreenStateItem::StatusBar,
            result.status_bar.as_ref().map(|reading| reading.state == StructuredReadingState::Unknown),
        ),
    ]
    .into_iter()
    .filter(|(_, unknown)| *unknown == Some(true))
    .map(|(item, _)| item)
    .collect();
    if !unknown_items.is_empty() {
        let version = match (session, kind) {
            (Some(session), Some(kind)) => agent_version(environment, session, kind).await,
            _ => None,
        };
        for item in unknown_items {
            note_unknown(
                Interpretation::ScreenReading {
                    agent: kind.map_or("other", AgentKind::herdr_name),
                    item: item_name(item),
                },
                version.as_deref(),
            );
        }
        result.agent_version = version;
    }
    ServerMessage::PaneScreenStateResult(result)
}
