//! Pane 終端機的 headless terminal model(raychiutw/purrdr.host#202)。
//!
//! 主機服務替每個開過終端機串流的 Pane 用 `alacritty_terminal` 維護一份畫面，吃 herdr `terminal.frame` 的 ANSI bytes，
//! 保留捲出畫面的最近 [`HISTORY_LINES`] 行(只存記憶體，不落地)。app 重連時以 `pane.terminal.replay` 取回:
//! [`TerminalModels::replay`] 把歷史、畫面、游標與輸入模式重組成一段 ANSI bytes，呼叫端再依 [`CHUNK_BYTES`] 分塊送出。
//!
//! herdr 的畫面更新是「整個 viewport 以游標定位重畫」的 cell 差異，不含換行，也不帶程式開的滑鼠與輸入模式
//! (fixtures/herdr-0.9.5/session-control)，所以 model 不能像 PTY 輸出那樣靠換行自然長出 scrollback:
//! [`TerminalModel::apply_frame`] 比對更新前後的畫面，偵測整個畫面往上捲了幾行，把捲出去的列補進歷史。
//! 兩個畫面更新之間捲過一整個畫面以上時，中間的行 herdr 根本沒送，歷史會有缺口(無法補回)。

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, MIN_COLUMNS, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

use crate::pane_terminal::{MAX_COLUMNS, MAX_ROWS};

/// 保留捲出畫面的行數上限，超過時丟棄最舊的。
pub const HISTORY_LINES: usize = 10_000;
/// 重播每個分塊的 bytes 上限。
pub const CHUNK_BYTES: usize = 64 * 1024;
/// 同時保留的 model 數量上限(各 Pane 最壞約 10,000 行 × 欄數個 cell);超過時丟棄最久沒收到畫面的。
const MAX_MODELS: usize = 16;

/// 一次重播:ANSI bytes 與結構化摘要。
pub struct Replay {
    pub bytes: Vec<u8>,
    pub summary: ReplaySummary,
}

/// 重播的結構化摘要(`pane.terminal.replay.end` 的內容)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaySummary {
    pub width: usize,
    pub height: usize,
    pub history_lines: usize,
    pub cursor_row: usize,
    pub cursor_column: usize,
    pub cursor_visible: bool,
    pub alt_screen: bool,
    pub mouse_mode: &'static str,
    pub mouse_encoding: &'static str,
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
    pub focus_reporting: bool,
    pub alternate_scroll: bool,
}

struct Size {
    columns: usize,
    lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// 一個 Pane 的 terminal model。
pub struct TerminalModel {
    term: Term<VoidListener>,
    parser: Processor,
    columns: usize,
    lines: usize,
}

impl TerminalModel {
    pub fn new(columns: usize, lines: usize) -> TerminalModel {
        let config = Config {
            scrolling_history: HISTORY_LINES,
            ..Config::default()
        };
        TerminalModel {
            term: Term::new(config, &Size { columns, lines }, VoidListener),
            parser: Processor::default(),
            columns,
            lines,
        }
    }

    /// 吃一則 herdr `terminal.frame`。格數超出範圍的忽略(herdr 的畫面格數不會超過 app 的上限)。
    pub fn apply_frame(&mut self, width: usize, height: usize, full: bool, bytes: &[u8]) {
        if !(MIN_COLUMNS..=MAX_COLUMNS as usize).contains(&width) || !(1..=MAX_ROWS as usize).contains(&height) {
            return;
        }
        let resized = width != self.columns || height != self.lines;
        if resized {
            self.term.resize(Size { columns: width, lines: height });
            self.columns = width;
            self.lines = height;
        }
        // alternate screen 沒有歷史;改尺寸時 herdr 會重畫，前後不能比。
        let before = (!resized && !self.term.mode().contains(TermMode::ALT_SCREEN)).then(|| self.screen_rows());
        let bytes = if full {
            Cow::Owned(full_frame_without_clear(bytes, height))
        } else {
            Cow::Borrowed(bytes)
        };
        self.parser.advance(&mut self.term, &bytes);
        self.parser.stop_sync(&mut self.term);
        if let Some(before) = before
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
        {
            self.keep_scrolled_off_rows(before);
        }
    }

    /// 目前的格數(欄、列)。
    pub fn size(&self) -> (usize, usize) {
        (self.columns, self.lines)
    }

    /// 格數夾進範圍內的新 model(登入 Shell,#208)。
    pub fn clamped(columns: usize, lines: usize) -> TerminalModel {
        TerminalModel::new(columns.clamp(MIN_COLUMNS, MAX_COLUMNS as usize), lines.clamp(1, MAX_ROWS as usize))
    }

    /// 吃 PTY 的原始輸出(登入 Shell,#208):換行自然把捲出畫面的行推進歷史，不需要比對畫面。
    pub fn feed_raw(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        self.parser.stop_sync(&mut self.term);
    }

    /// 改格數(登入 Shell 的 PTY 改尺寸時);超出範圍的夾進範圍內。
    pub fn resize(&mut self, columns: usize, lines: usize) {
        let columns = columns.clamp(MIN_COLUMNS, MAX_COLUMNS as usize);
        let lines = lines.clamp(1, MAX_ROWS as usize);
        if (columns, lines) != (self.columns, self.lines) {
            self.term.resize(Size { columns, lines });
            self.columns = columns;
            self.lines = lines;
        }
    }

    fn screen_rows(&self) -> Vec<Row<Cell>> {
        (0..self.lines).map(|line| self.term.grid()[Line(line as i32)].clone()).collect()
    }

    /// 更新後的畫面是更新前往上捲了 `k` 列(其餘列相同)時，把捲出去的 `k` 列補進歷史。
    fn keep_scrolled_off_rows(&mut self, before: Vec<Row<Cell>>) {
        let after = self.screen_rows();
        let Some(scrolled) = scrolled_rows(&before, &after) else { return };
        let grid = self.term.grid_mut();
        grid.scroll_up::<Color>(&(Line(0)..Line(after.len() as i32)), scrolled);
        // scroll_up 把更新後畫面最上面的列推進歷史、底部清空:歷史改成更新前捲出去的列，畫面還原成更新後的樣子。
        for (index, row) in before.into_iter().take(scrolled).enumerate() {
            grid[Line(index as i32 - scrolled as i32)] = row;
        }
        for (index, row) in after.into_iter().enumerate() {
            grid[Line(index as i32)] = row;
        }
    }

    /// 把歷史、畫面、輸入模式與游標重組成 ANSI bytes。
    pub fn replay(&self) -> Replay {
        let mode = *self.term.mode();
        let grid = self.term.grid();
        let history_lines = grid.history_size();
        let mut bytes = Vec::new();
        if mode.contains(TermMode::ALT_SCREEN) {
            bytes.extend_from_slice(b"\x1b[?1049h");
        }
        bytes.extend_from_slice(b"\x1b[0m");
        let mut pen = Pen::default();
        let last_line = self.lines as i32 - 1;
        for line in -(history_lines as i32)..=last_line {
            let row = &grid[Line(line)];
            write_row(&mut bytes, &mut pen, row, self.columns);
            if line != last_line && !is_wrapped(row, self.columns) {
                bytes.extend_from_slice(b"\r\n");
            }
        }
        bytes.extend_from_slice(b"\x1b[0m");
        let summary = self.summary(history_lines);
        write_modes(&mut bytes, mode);
        let cursor = grid.cursor.point;
        bytes.extend_from_slice(format!("\x1b[{};{}H", summary.cursor_row + 1, summary.cursor_column + 1).as_bytes());
        bytes.extend_from_slice(if summary.cursor_visible { b"\x1b[?25h" } else { b"\x1b[?25l" });
        debug_assert_eq!((cursor.line.0 as usize, cursor.column.0), (summary.cursor_row, summary.cursor_column));
        Replay { bytes, summary }
    }

    fn summary(&self, history_lines: usize) -> ReplaySummary {
        let mode = *self.term.mode();
        let cursor = self.term.grid().cursor.point;
        ReplaySummary {
            width: self.columns,
            height: self.lines,
            history_lines,
            cursor_row: cursor.line.0.max(0) as usize,
            cursor_column: cursor.column.0,
            cursor_visible: mode.contains(TermMode::SHOW_CURSOR),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            mouse_mode: if mode.contains(TermMode::MOUSE_MOTION) {
                "motion"
            } else if mode.contains(TermMode::MOUSE_DRAG) {
                "drag"
            } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
                "click"
            } else {
                "none"
            },
            mouse_encoding: if mode.contains(TermMode::SGR_MOUSE) {
                "sgr"
            } else if mode.contains(TermMode::UTF8_MOUSE) {
                "utf8"
            } else {
                "default"
            },
            application_cursor: mode.contains(TermMode::APP_CURSOR),
            application_keypad: mode.contains(TermMode::APP_KEYPAD),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        }
    }
}

/// 完整重繪開頭的 `ESC[2J`:alacritty 會把清掉的畫面推進歷史(重複一份目前畫面)，改成逐列清除。
fn full_frame_without_clear(bytes: &[u8], height: usize) -> Vec<u8> {
    const CLEAR_SCREEN: &[u8] = b"\x1b[2J";
    let Some(position) = bytes.windows(CLEAR_SCREEN.len()).position(|window| window == CLEAR_SCREEN) else {
        return bytes.to_vec();
    };
    let mut result = bytes[..position].to_vec();
    for row in 1..=height {
        result.extend_from_slice(format!("\x1b[{row};1H\x1b[2K").as_bytes());
    }
    result.extend_from_slice(b"\x1b[H");
    result.extend_from_slice(&bytes[position + CLEAR_SCREEN.len()..]);
    result
}

/// 一列的文字(只比字元，去掉尾端空白)。
fn row_text(row: &Row<Cell>) -> String {
    let text: String = (0..row.len())
        .map(|column| &row[Column(column)])
        .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
        .map(|cell| cell.c)
        .collect();
    text.trim_end().to_owned()
}

/// `after` 是 `before` 往上捲 k 列(1 ≤ k < 列數)時回 k。重疊的部分至少要有一列有字，免得清畫面被當成捲動。
fn scrolled_rows(before: &[Row<Cell>], after: &[Row<Cell>]) -> Option<usize> {
    let before: Vec<String> = before.iter().map(row_text).collect();
    let after: Vec<String> = after.iter().map(row_text).collect();
    if before == after {
        return None;
    }
    (1..before.len()).find(|&scrolled| before[scrolled..] == after[..before.len() - scrolled] && before[scrolled..].iter().any(|text| !text.is_empty()))
}

fn is_wrapped(row: &Row<Cell>, columns: usize) -> bool {
    columns > 0 && row[Column(columns - 1)].flags.contains(Flags::WRAPLINE)
}

/// 會輸出成 SGR 的樣式旗標。
const STYLE_FLAGS: Flags = Flags::INVERSE
    .union(Flags::BOLD)
    .union(Flags::ITALIC)
    .union(Flags::DIM)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);

/// 目前輸出到哪個 SGR 狀態(`ESC[0m` 之後的預設值)。
struct Pen {
    foreground: Color,
    background: Color,
    flags: Flags,
}

impl Default for Pen {
    fn default() -> Pen {
        Pen {
            foreground: Color::Named(NamedColor::Foreground),
            background: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
        }
    }
}

impl Pen {
    /// 換成 `cell` 的樣式;不同時輸出一段完整的 SGR(先歸零再設定)。
    fn switch_to(&mut self, cell: &Cell, bytes: &mut Vec<u8>) {
        let flags = cell.flags & STYLE_FLAGS;
        if self.foreground == cell.fg && self.background == cell.bg && self.flags == flags {
            return;
        }
        let mut codes = vec!["0".to_owned()];
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if flags.contains(flag) {
                codes.push(code.to_owned());
            }
        }
        if flags.contains(Flags::DOUBLE_UNDERLINE) {
            codes.push("21".to_owned());
        } else if flags.intersects(Flags::ALL_UNDERLINES) {
            codes.push("4".to_owned());
        }
        push_color(&mut codes, cell.fg, 30, 90, "38");
        push_color(&mut codes, cell.bg, 40, 100, "48");
        bytes.extend_from_slice(format!("\x1b[{}m", codes.join(";")).as_bytes());
        *self = Pen {
            foreground: cell.fg,
            background: cell.bg,
            flags,
        };
    }
}

fn push_color(codes: &mut Vec<String>, color: Color, normal_base: u32, bright_base: u32, extended: &str) {
    match color {
        Color::Spec(rgb) => codes.push(format!("{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b)),
        Color::Indexed(index) => match index {
            0..=7 => codes.push((normal_base + u32::from(index)).to_string()),
            8..=15 => codes.push((bright_base + u32::from(index) - 8).to_string()),
            _ => codes.push(format!("{extended};5;{index}")),
        },
        Color::Named(name) => {
            let index = match name {
                NamedColor::Black | NamedColor::DimBlack => 0,
                NamedColor::Red | NamedColor::DimRed => 1,
                NamedColor::Green | NamedColor::DimGreen => 2,
                NamedColor::Yellow | NamedColor::DimYellow => 3,
                NamedColor::Blue | NamedColor::DimBlue => 4,
                NamedColor::Magenta | NamedColor::DimMagenta => 5,
                NamedColor::Cyan | NamedColor::DimCyan => 6,
                NamedColor::White | NamedColor::DimWhite => 7,
                NamedColor::BrightBlack => 8,
                NamedColor::BrightRed => 9,
                NamedColor::BrightGreen => 10,
                NamedColor::BrightYellow => 11,
                NamedColor::BrightBlue => 12,
                NamedColor::BrightMagenta => 13,
                NamedColor::BrightCyan => 14,
                NamedColor::BrightWhite => 15,
                // 預設前景／背景與游標色:不輸出，由歸零的 SGR 回到預設。
                _ => return,
            };
            codes.push(if index < 8 { normal_base + index } else { bright_base + index - 8 }.to_string());
        }
    }
}

/// 一列的內容:去掉尾端沒有樣式的空白(換行折疊的列要寫滿)。
fn write_row(bytes: &mut Vec<u8>, pen: &mut Pen, row: &Row<Cell>, columns: usize) {
    let end = if is_wrapped(row, columns) {
        columns
    } else {
        (0..columns)
            .rev()
            .find(|&column| !is_blank(&row[Column(column)]))
            .map_or(0, |column| column + 1)
    };
    for column in 0..end {
        let cell = &row[Column(column)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        pen.switch_to(cell, bytes);
        let mut buffer = [0u8; 4];
        let character = if cell.c == '\0' { ' ' } else { cell.c };
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        for extra in cell.zerowidth().into_iter().flatten() {
            bytes.extend_from_slice(extra.encode_utf8(&mut buffer).as_bytes());
        }
    }
}

fn is_blank(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\0')
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell.flags.intersects(Flags::INVERSE | Flags::STRIKEOUT | Flags::ALL_UNDERLINES)
}

/// 輸入模式(DECSET／DECPAM):內容寫完後才設，免得影響上面的輸出。
fn write_modes(bytes: &mut Vec<u8>, mode: TermMode) {
    let decset = |bytes: &mut Vec<u8>, number: u32, enabled: bool| {
        if enabled {
            bytes.extend_from_slice(format!("\x1b[?{number}h").as_bytes());
        }
    };
    decset(bytes, 1, mode.contains(TermMode::APP_CURSOR));
    if mode.contains(TermMode::APP_KEYPAD) {
        bytes.extend_from_slice(b"\x1b=");
    }
    decset(bytes, 1000, mode.contains(TermMode::MOUSE_REPORT_CLICK));
    decset(bytes, 1002, mode.contains(TermMode::MOUSE_DRAG));
    decset(bytes, 1003, mode.contains(TermMode::MOUSE_MOTION));
    decset(bytes, 1004, mode.contains(TermMode::FOCUS_IN_OUT));
    decset(bytes, 1005, mode.contains(TermMode::UTF8_MOUSE));
    decset(bytes, 1006, mode.contains(TermMode::SGR_MOUSE));
    decset(bytes, 1007, mode.contains(TermMode::ALTERNATE_SCROLL));
    decset(bytes, 2004, mode.contains(TermMode::BRACKETED_PASTE));
    if !mode.contains(TermMode::LINE_WRAP) {
        bytes.extend_from_slice(b"\x1b[?7l");
    }
}

/// 全主機共用的 model 登錄處，以開終端機時的 target 為 key。
///
/// model 在第一則畫面更新到達時建立，跟著 Pane 活著(app 斷線也保留);herdr 回報終端機結束時釋放。
#[derive(Clone, Default)]
pub struct TerminalModels {
    inner: Arc<Mutex<Models>>,
}

#[derive(Default)]
struct Models {
    entries: HashMap<String, Entry>,
    /// 單調遞增，標記哪個 model 最近收過畫面。
    clock: u64,
}

struct Entry {
    model: TerminalModel,
    touched: u64,
}

impl TerminalModels {
    /// `target` 收到一則畫面更新;沒有 model 時以這則的格數建立。
    pub fn feed(&self, target: &str, width: usize, height: usize, full: bool, bytes: &[u8]) {
        let mut models = self.lock();
        models.clock += 1;
        let touched = models.clock;
        if !models.entries.contains_key(target) {
            if models.entries.len() >= MAX_MODELS
                && let Some(oldest) = models.entries.iter().min_by_key(|(_, entry)| entry.touched).map(|(target, _)| target.clone())
            {
                models.entries.remove(&oldest);
            }
            models.entries.insert(
                target.to_owned(),
                Entry {
                    model: TerminalModel::new(width.clamp(MIN_COLUMNS, MAX_COLUMNS as usize), height.clamp(1, MAX_ROWS as usize)),
                    touched,
                },
            );
        }
        let entry = models.entries.get_mut(target).expect("剛建立或原本就有");
        entry.touched = touched;
        entry.model.apply_frame(width, height, full, bytes);
    }

    /// 釋放 `target` 的 model(Pane 已關閉)。
    pub fn release(&self, target: &str) {
        self.lock().entries.remove(target);
    }

    /// 重組 `target` 的重播;沒有 model 時 None。
    pub fn replay(&self, target: &str) -> Option<Replay> {
        self.lock().entries.get(target).map(|entry| entry.model.replay())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Models> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
