//! 即時預覽與建議提示詞由主機判讀(raychiutw/purrdr.host#347、purrdr.ios spec #1401、ADR-0024 延伸到終端機畫面)。
//!
//! 規則搬自 app 的 `LivePreview`(從工作中的 Pane 畫面取 Agent 正在寫的散文)與 `PromptSuggestion`(Claude Code 輸入列裡
//! 灰色的下一句),app 不再讀畫面文字:`pane.screen_state` 回已判讀的結果。
//!
//! - **即時預覽**:所有 Agent 共用同一套規則(拿不準就沒有:錯的預覽會被當成 Agent 的回答)。畫面沒有散文是 `none`。
//! - **建議提示詞**:只有 Claude Code(其他 Agent 是 `unsupported`);要含 ANSI 的畫面(建議只能從 SGR 2 dim 認出來)。
//!   畫面上有輸入列、但輸入框不完整(找不到下緣分隔線)或有認不得的跳脫序列時是 `unknown` 並記診斷(只有類別、Agent 與版本,
//!   不含畫面內容);沒有輸入列、使用者打了字、剛開 session 的 `Try "…"` 範例都是 `none`。
//! - 同一次請求最多讀一次畫面:要建議時讀 ANSI,即時預覽用去掉跳脫序列的同一份。
//!
//! 純函式 [`live_preview`]、[`suggestion`] 不讀檔、不連 herdr;共用案例在 `protocol/screen-preview-cases.json`。

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::agent_kind::AgentKind;
use crate::claude_transcript::strip_ansi;
use crate::connection::{error, herdr_error};
use crate::conversation;
use crate::herdr_client::HerdrClient;
use crate::herdr_state::{HerdrState, SNAPSHOT_METHOD};
use crate::http::blocking;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::pane_terminal;
use crate::protocol::{ErrorCode, PaneScreenState, PaneScreenStateResult, ScreenReading, ScreenReadingState, ScreenStateItem, ServerMessage};
use crate::transcript::{self, AgentSessionInfo, TranscriptEnvironment};

/// 預覽最少字數(錯的預覽比沒有更糟)。
const MINIMUM_LENGTH: usize = 20;
/// 從錨點往上最多收幾行。
const MAXIMUM_LINES: usize = 8;
/// 讀 Pane 畫面的行數(同 app 以前的 `pane.read`)。
const SCREEN_LINES: i64 = 40;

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

/// 從 working 的 Pane 可見畫面(純文字,含不含 ANSI 都行)取 Agent 正在寫的散文;沒有真正的散文時是 `none`。
pub fn live_preview(screen: &str) -> ScreenReading {
    text_or_none(extract_preview(screen))
}

fn extract_preview(screen: &str) -> Option<String> {
    let lines: Vec<String> = screen.split('\n').map(clean).collect();
    let lines = drop_bottom_chrome(lines);
    let anchor = anchor_index(&lines);
    if is_codex_tool_turn(&lines[..anchor]) {
        return None;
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
            return None;
        }
        if is_chrome(line) {
            continue;
        }
        collected.push(line);
    }
    if collected.is_empty() {
        return None;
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
    (text.chars().count() >= MINIMUM_LENGTH).then_some(text)
}

const BORDERS: &str = "│┃|╭╮╰╯─┌┐└┘├┤ \t";

/// 去 `\r` 與跳脫序列;只修剪兩端框線,內部 `│┃` 換成 `|`。
fn clean(raw: &str) -> String {
    let stripped = strip_ansi(&raw.replace('\r', ""));
    let trimmed = stripped.trim_matches(|character: char| BORDERS.contains(character));
    trimmed.replace(['│', '┃'], "|")
}

/// Codex 的「Queued follow-up inputs」面板到結尾、含「← for agents」的輸入框頁尾以下全部不要。
fn drop_bottom_chrome(mut lines: Vec<String>) -> Vec<String> {
    if let Some(queued) = lines.iter().position(|line| line.contains("Queued follow-up inputs")) {
        lines.truncate(queued);
        return lines;
    }
    if let Some(footer) = lines.iter().rposition(|line| line.contains("← for agents")) {
        // 頁尾屬於輸入框:從輸入框上緣(往上最近的分隔線)起都不要。
        let top = lines[..footer].iter().rposition(|line| is_separator(line)).unwrap_or(footer);
        lines.truncate(top);
    }
    lines
}

/// 依序找最後一個:spinner 行、狀態行、不含 `…` 的類 spinner 行、以 `❯`／`›` 開頭的輸入框;都沒有時是畫面結尾。
fn anchor_index(lines: &[String]) -> usize {
    if let Some(index) = lines.iter().rposition(|line| is_spinner_like(line) && line.contains('…')) {
        return index;
    }
    if let Some(index) = lines.iter().rposition(|line| is_status_line(line)) {
        return index;
    }
    if let Some(index) = lines.iter().rposition(|line| is_spinner_like(line)) {
        return index;
    }
    if let Some(index) = lines.iter().rposition(|line| line.starts_with('❯') || line.starts_with('›')) {
        return index;
    }
    lines.len()
}

const SPINNER_MARKS: &str = "✳✽✻✢✶✷✸✹✺⚹∗·";

/// 首字是 spinner 記號(或 U+2801–U+28FF 點字),接空白與字母。
fn is_spinner_like(line: &str) -> bool {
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
fn is_codex_tool_turn(lines: &[String]) -> bool {
    let Some(bullet) = lines.iter().rev().find(|line| line.starts_with("• ")) else {
        return false;
    };
    let body = &bullet["• ".len()..];
    ["Ran", "Running", "Viewed Image", "Explored", "Searched"]
        .iter()
        .any(|tool| body.starts_with(tool))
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
    if agent != Some(AgentKind::Claude) {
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
        .position(|line| line.as_ref().is_some_and(|cells| is_input_border(cells)))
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

/// 輸入框的上下緣:整行(去掉兩端空白)只有 `─`。
fn is_input_border(cells: &[Cell]) -> bool {
    let text = visible(cells);
    let text = text.trim();
    !text.is_empty() && text.chars().all(|character| character == '─')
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
            let mut characters = rest.char_indices().peekable();
            while let Some((offset, character)) = characters.next() {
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
        ScreenStateItem::Unrecognized => "unrecognized",
    }
}

/// 共用案例(`protocol/screen-preview-cases.json`)比對用:`kind` 是 `live_preview` 或 `suggestion`,`agent` 是 herdr 的 Agent 名稱;
/// 回主機會送給裝置的判讀結果。`suggestion` 的畫面是含 ANSI 的原文。
pub fn describe(kind: &str, agent: &str, screen: &str) -> Value {
    let reading = match kind {
        "live_preview" => live_preview(screen),
        "suggestion" => suggestion(AgentKind::from_herdr(agent), screen),
        other => panic!("unknown kind {other}"),
    };
    let mut value = json!({"state": reading.state});
    if let Some(text) = reading.text {
        value["text"] = json!(text);
    }
    value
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
    let entry = snapshot["snapshot"]["agents"]
        .as_array()
        .and_then(|agents| agents.iter().find(|agent| agent["pane_id"] == request.pane_id.as_str()));
    let kind = entry.and_then(|entry| entry["agent"].as_str()).and_then(AgentKind::from_herdr);

    let wanted: HashSet<ScreenStateItem> = request.want.iter().copied().filter(|item| *item != ScreenStateItem::Unrecognized).collect();
    let wants_preview = wanted.contains(&ScreenStateItem::LivePreview);
    let wants_suggestion = wanted.contains(&ScreenStateItem::Suggestion);
    let reads_suggestion = wants_suggestion && kind == Some(AgentKind::Claude);

    let mut result = PaneScreenStateResult {
        request_id: request.request_id.clone(),
        agent: kind.map(|kind| kind.herdr_name().to_owned()),
        agent_version: None,
        live_preview: None,
        suggestion: None,
    };
    if wants_suggestion && !reads_suggestion {
        result.suggestion = Some(reading(ScreenReadingState::Unsupported));
    }
    if wants_preview || reads_suggestion {
        let params = if reads_suggestion {
            json!({"pane_id": request.pane_id, "source": "visible", "format": "ansi", "strip_ansi": false, "lines": SCREEN_LINES})
        } else {
            json!({"pane_id": request.pane_id, "source": "visible", "format": "text", "lines": SCREEN_LINES})
        };
        let screen = match herdr.request("pane.read", params).await {
            Ok(response) => match response["read"]["text"].as_str() {
                Some(text) => text.to_owned(),
                None => return error(Some(request.request_id), ErrorCode::HerdrError, "herdr pane.read returned no text"),
            },
            Err(failure) => return herdr_error(request.request_id, "pane.read", failure),
        };
        if wants_preview {
            result.live_preview = Some(live_preview(&screen));
        }
        if reads_suggestion {
            result.suggestion = Some(suggestion(kind, &screen));
        }
    }

    if result.suggestion.as_ref().is_some_and(|reading| reading.state == ScreenReadingState::Unknown) {
        let version = agent_version(environment, entry, kind).await;
        note_unknown(
            Interpretation::ScreenReading {
                agent: kind.map_or("other", AgentKind::herdr_name),
                item: item_name(ScreenStateItem::Suggestion),
            },
            version.as_deref(),
        );
        result.agent_version = version;
    }
    ServerMessage::PaneScreenStateResult(result)
}

/// 對話紀錄記載的 Agent 版本(只在要記診斷時才查);查不到是 `None`。
async fn agent_version(environment: &TranscriptEnvironment, entry: Option<&Value>, kind: Option<AgentKind>) -> Option<String> {
    let entry = entry?;
    let kind = kind?;
    let session = AgentSessionInfo {
        agent: entry["agent"].as_str()?.to_owned(),
        cwd: entry["cwd"].as_str().unwrap_or_default().to_owned(),
        kind: entry["agent_session"]["kind"].as_str().unwrap_or("id").to_owned(),
        value: entry["agent_session"]["value"].as_str()?.to_owned(),
    };
    let environment = environment.clone();
    blocking(move || {
        let path = transcript::locate(&environment, &session).ok()?;
        conversation::facts_of(&path, kind).ok()?.agent_version().map(str::to_owned)
    })
    .await
}
