//! Pane 終端機的 headless terminal model(raychiutw/purrdr.host#202)。
//!
//! 主機服務替每個 Pane 用 `alacritty_terminal` 維護一份畫面(沒有人開終端機串流時由常駐觀察者餵入，見 `resident_models`),
//! 吃 herdr `terminal.frame` 的 ANSI bytes，保留捲出畫面的最近 [`HISTORY_LINES`] 行(寬的 Pane 依 [`history_limit`] 縮小;
//! 只存記憶體，不落地)。app 重連時以 `pane.terminal.replay` 取回:
//! [`TerminalModels::replay`] 把歷史、畫面、游標與輸入模式重組成一段 ANSI bytes，呼叫端再依 [`CHUNK_BYTES`] 分塊送出。
//!
//! herdr 的畫面更新是「整個 viewport 以游標定位重畫」的 cell 差異，不含換行，也不帶程式開的滑鼠與輸入模式
//! (fixtures/herdr-0.9.5/session-control)，所以 model 不能像 PTY 輸出那樣靠換行自然長出 scrollback:
//! [`TerminalModel::apply_frame`] 比對更新前後的畫面，偵測整個畫面往上捲了幾行，把捲出去的列補進歷史。
//! 兩個畫面更新之間捲過一整個畫面以上時，中間的行 herdr 根本沒送，歷史會有缺口(無法補回)。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, MIN_COLUMNS, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

use crate::pane_terminal::{MAX_COLUMNS, MAX_ROWS};

/// 保留捲出畫面的行數上限，超過時丟棄最舊的(寬的 Pane 另受 [`MODEL_BYTES`] 限制，見 [`history_limit`])。
pub const HISTORY_LINES: usize = 10_000;
/// 重播每個分塊的 bytes 上限。
pub const CHUNK_BYTES: usize = 64 * 1024;
/// 同時保留的 model 數量上限;滿了拒絕新增，不淘汰既有的。
pub const MAX_MODELS: usize = 16;
/// 每個 model 歷史的記憶體預算(行數 × 欄數 × cell 大小):16 份最多約 320 MiB。
const MODEL_BYTES: usize = 20 * 1024 * 1024;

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
    /// Kitty 鍵盤協定目前的旗標(#209);herdr 的畫面不帶這個序列，Pane 終端機一律 0。
    pub kitty_keyboard_flags: u8,
}

/// 程式設定的輸入模式(#209):app 依它決定按鍵要送哪種 bytes。登入 Shell 有任何一項變了就推給 app。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputModes {
    pub application_cursor: bool,
    pub application_keypad: bool,
    /// Kitty 鍵盤協定(progressive enhancement)的旗標:1 disambiguate、2 event types、4 alternate keys、
    /// 8 all keys as escape、16 associated text;0 是沒開。
    pub kitty_keyboard_flags: u8,
    pub bracketed_paste: bool,
    pub mouse_mode: &'static str,
    pub mouse_encoding: &'static str,
    pub focus_reporting: bool,
    pub alternate_scroll: bool,
    pub alt_screen: bool,
}

impl InputModes {
    fn of(mode: TermMode) -> InputModes {
        InputModes {
            application_cursor: mode.contains(TermMode::APP_CURSOR),
            application_keypad: mode.contains(TermMode::APP_KEYPAD),
            kitty_keyboard_flags: kitty_keyboard_flags(mode),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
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
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }
}

/// `TermMode` 裡的 Kitty 鍵盤旗標換回協定的位元值。
fn kitty_keyboard_flags(mode: TermMode) -> u8 {
    [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .into_iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .map(|(_, bit)| bit)
    .sum()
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
        TerminalModel {
            term: Term::new(history_config(columns), &Size { columns, lines }, VoidListener),
            parser: Processor::default(),
            columns,
            lines,
        }
    }

    /// 吃一則 herdr `terminal.frame`。格數超出範圍的忽略(herdr 的畫面格數不會超過 app 的上限)。
    #[cfg(test)]
    pub fn apply_frame(&mut self, width: usize, height: usize, full: bool, bytes: &[u8]) {
        self.apply_frame_detecting(width, height, full, bytes, true);
    }

    /// 同 [`apply_frame`](Self::apply_frame),`detect_history` 為 false 時只更新畫面、不從畫面位移推捲出去的列。
    /// 歷史翻頁期間(herdr 的畫面是捲動後的 viewport)用它,頁與頁之間的位移才不會被誤判成新輸出(#408)。
    pub fn apply_frame_detecting(&mut self, width: usize, height: usize, full: bool, bytes: &[u8], detect_history: bool) {
        if !(MIN_COLUMNS..=MAX_COLUMNS as usize).contains(&width) || !(1..=MAX_ROWS as usize).contains(&height) {
            return;
        }
        let resized = width != self.columns || height != self.lines;
        if resized {
            self.set_size(width, height);
        }
        // alternate screen 沒有歷史;改尺寸時 herdr 會重畫，前後不能比。
        let before = (detect_history && !resized && !self.term.mode().contains(TermMode::ALT_SCREEN)).then(|| self.screen_rows());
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
            self.set_size(columns, lines);
        }
    }

    /// 改格數，歷史上限跟著欄數調整(變寬時丟掉超出預算的最舊行)。
    fn set_size(&mut self, columns: usize, lines: usize) {
        self.term.resize(Size { columns, lines });
        self.term.set_options(history_config(columns));
        self.columns = columns;
        self.lines = lines;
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

    /// 目前保留的歷史行數。
    pub fn history_len(&self) -> usize {
        self.term.grid().history_size()
    }

    /// 是否在 alternate screen(沒有歷史)。
    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// 畫面每列的文字(去尾端空白,去掉尾端的空列),給歷史翻頁後確認 model 追上 herdr 的畫面用。
    pub fn screen_text(&self) -> Vec<String> {
        let mut rows: Vec<String> = self.screen_rows().iter().map(row_text).collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    pub fn styled_text(&self) -> String {
        let (mut bytes, mut pen) = (Vec::new(), Pen::default());
        for line in 0..self.lines {
            write_row(&mut bytes, &mut pen, &self.term.grid()[Line(line as i32)], self.columns);
            bytes.extend_from_slice(b"\r\n");
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// 目前畫面(不含歷史)重畫成一則完整畫面更新的 bytes:逐列清除再寫入、輸入模式與游標。
    /// 歷史讀取期間被擋下的差異畫面,手機接不上時用它重新同步(#408)。
    pub fn screen_frame(&self) -> (usize, usize, Vec<u8>) {
        let mode = *self.term.mode();
        let grid = self.term.grid();
        let mut bytes = b"\x1b[0m".to_vec();
        let mut pen = Pen::default();
        for line in 0..self.lines {
            bytes.extend_from_slice(format!("\x1b[{};1H\x1b[2K", line + 1).as_bytes());
            write_row(&mut bytes, &mut pen, &grid[Line(line as i32)], self.columns);
        }
        bytes.extend_from_slice(b"\x1b[0m");
        write_modes(&mut bytes, mode);
        let cursor = grid.cursor.point;
        bytes.extend_from_slice(format!("\x1b[{};{}H", cursor.line.0.max(0) + 1, cursor.column.0 + 1).as_bytes());
        bytes.extend_from_slice(if mode.contains(TermMode::SHOW_CURSOR) { b"\x1b[?25h" } else { b"\x1b[?25l" });
        (self.columns, self.lines, bytes)
    }

    /// 以 herdr 完整讀回的 scrollback 取代歷史(由舊到新;超過上限只留最新的),畫面不動(#408)。alternate screen 時不做。
    pub fn install_history(&mut self, mut rows: Vec<Row<Cell>>) {
        if self.is_alt_screen() {
            return;
        }
        let limit = history_limit(self.columns);
        if rows.len() > limit {
            rows.drain(..rows.len() - limit);
        }
        let screen = self.screen_rows();
        let grid = self.term.grid_mut();
        grid.clear_history();
        let total = rows.len();
        if total == 0 {
            return;
        }
        // scroll_up 一次最多推一個畫面高;分批推,每批把畫面最上面的列推進歷史再改寫成要的內容。
        let mut pushed = 0;
        while pushed < total {
            let batch = (total - pushed).min(self.lines);
            grid.scroll_up::<Color>(&(Line(0)..Line(self.lines as i32)), batch);
            pushed += batch;
        }
        for (index, row) in rows.into_iter().enumerate() {
            grid[Line(index as i32 - total as i32)] = row;
        }
        for (index, row) in screen.into_iter().enumerate() {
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

    /// 目前的輸入模式。
    pub fn input_modes(&self) -> InputModes {
        InputModes::of(*self.term.mode())
    }

    fn summary(&self, history_lines: usize) -> ReplaySummary {
        let mode = *self.term.mode();
        let modes = InputModes::of(mode);
        let cursor = self.term.grid().cursor.point;
        ReplaySummary {
            width: self.columns,
            height: self.lines,
            history_lines,
            cursor_row: cursor.line.0.max(0) as usize,
            cursor_column: cursor.column.0,
            cursor_visible: mode.contains(TermMode::SHOW_CURSOR),
            alt_screen: modes.alt_screen,
            mouse_mode: modes.mouse_mode,
            mouse_encoding: modes.mouse_encoding,
            application_cursor: modes.application_cursor,
            application_keypad: modes.application_keypad,
            bracketed_paste: modes.bracketed_paste,
            focus_reporting: modes.focus_reporting,
            alternate_scroll: modes.alternate_scroll,
            kitty_keyboard_flags: modes.kitty_keyboard_flags,
        }
    }
}

/// 把 `pane.read visible ansi` 的一頁(列以 CRLF 分隔)解析成剛好 `lines` 列、`columns` 欄的畫面列。
/// 列數超過、或有列比欄數寬而折行(會讓列對不上位置)時回 None;列數不足(尾端空列被省略)補空白列。
pub fn parse_page(text: &str, columns: usize, lines: usize) -> Option<Vec<Row<Cell>>> {
    let columns = columns.clamp(MIN_COLUMNS, MAX_COLUMNS as usize);
    if lines == 0 || lines > MAX_ROWS as usize {
        return None;
    }
    let rows: Vec<&str> = text.split("\r\n").flat_map(|part| part.split('\n')).collect();
    // 結尾的換行不算多一列。
    let rows = match rows.last() {
        Some(last) if last.is_empty() && rows.len() > lines => &rows[..rows.len() - 1],
        _ => &rows[..],
    };
    if rows.len() > lines {
        return None;
    }
    let mut term: Term<VoidListener> = Term::new(
        Config {
            scrolling_history: lines,
            ..Config::default()
        },
        &Size { columns, lines },
        VoidListener,
    );
    let mut parser: Processor = Processor::default();
    let mut bytes = b"\x1b[0m\x1b[H".to_vec();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            bytes.extend_from_slice(b"\x1b[0m\r\n");
        }
        bytes.extend_from_slice(row.as_bytes());
    }
    parser.advance(&mut term, &bytes);
    parser.stop_sync(&mut term);
    if term.grid().history_size() > 0 {
        return None;
    }
    Some((0..lines).map(|line| term.grid()[Line(line as i32)].clone()).collect())
}

fn history_config(columns: usize) -> Config {
    Config {
        scrolling_history: history_limit(columns),
        // 解析程式設定的 Kitty 鍵盤旗標(#209);沒開時 alacritty 會忽略 CSI > u 等序列。
        kitty_keyboard: true,
        ..Config::default()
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
pub(crate) fn row_text(row: &Row<Cell>) -> String {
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
    // Kitty 鍵盤旗標以 push 還原(alternate screen 已在開頭切過去，推進的是目前畫面的堆疊)。
    let kitty = kitty_keyboard_flags(mode);
    if kitty != 0 {
        bytes.extend_from_slice(format!("\x1b[>{kitty}u").as_bytes());
    }
}

/// 全主機共用的 model 登錄處，以 Pane id(或開終端機時的 terminal id)為 key。
///
/// model 有兩個來源(ADR-0025):常駐觀察者(`resident_models`,每個 Pane 一條唯讀 `observe`)在 Pane 出現時以
/// [`ensure`](Self::ensure) 建立、以 [`feed_resident`](Self::feed_resident) 餵畫面;app 開的終端機串流以
/// [`feed`](Self::feed) 餵畫面。同時最多 [`MAX_MODELS`] 份，滿了**拒絕新增、不淘汰**(淘汰會讓常駐 model 來回重建)。
#[derive(Clone)]
pub struct TerminalModels {
    inner: Arc<Mutex<Models>>,
    /// 每次歷史讀取結束(放行畫面)遞增;被擋下畫面的串流據此補送完整畫面。
    history_ended: Arc<tokio::sync::watch::Sender<u64>>,
}

impl Default for TerminalModels {
    fn default() -> TerminalModels {
        TerminalModels {
            inner: Arc::default(),
            history_ended: Arc::new(tokio::sync::watch::channel(0).0),
        }
    }
}

#[derive(Default)]
struct Models {
    entries: HashMap<String, TerminalModel>,
    /// 各 target 開著的終端機串流數。
    streams: HashMap<String, usize>,
    /// 串流剛結束的 target:model 是串流的畫面，常駐觀察者的差異更新對不上，要等它的完整重繪。
    resync: HashSet<String>,
    /// 正在讀完整 scrollback(或讀完等 model 追上)的 target(#408);沒列在這裡就是 [`HistoryPhase::Idle`]。
    history: HashMap<String, HistoryPhase>,
    /// 每個 target 同時只讓一個歷史讀取進行。
    history_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// 歷史讀取失敗後到什麼時候之前不再重試(避免每次重連都翻頁到逾時)。
    history_backoff: HashMap<String, tokio::time::Instant>,
    /// 連續幾次頁面解析對不上(成功一次就清掉)。
    history_mismatches: HashMap<String, u32>,
}

/// 一個 Pane 的歷史讀取階段(#408)。非 `Idle` 時 herdr 的畫面是捲動後的 viewport:model 照吃(差異鏈才會一致)但不推算捲出去的列,
/// 串流也不外送給手機。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPhase {
    Idle,
    /// 翻頁中。
    Reading,
    /// 已還原捲動位置,等 model 吃完還原產生的畫面。
    Settling,
}

/// 串流的一則畫面餵進 model 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    /// 已進 model,照常外送。
    Forward,
    /// 已進 model,但歷史讀取中:不外送給手機。
    Hold,
    /// 沒有 model(已滿)。
    NoModel,
}

/// 歷史讀取前 model 的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryState {
    pub columns: usize,
    pub lines: usize,
    pub history_len: usize,
    pub alt_screen: bool,
}

/// 常駐觀察者的一則畫面餵進 model 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidentFeed {
    /// 已套用。
    Applied,
    /// 有終端機串流開著，以串流的畫面為準，這則丟棄。
    Streaming,
    /// 串流剛結束或格數與 model 不同的差異更新:model 不是這條觀察者上一則畫面的狀態，要等完整重繪才能套用
    /// (herdr 只在觀察者開始時送完整重繪，所以呼叫端要重開觀察者)。
    NeedsFullFrame,
    /// 沒有這個 target 的 model(已釋放或沒建起來)。
    Missing,
}

/// 開著的終端機串流;drop 時結束，常駐觀察者的畫面恢復餵入。
pub struct StreamGuard {
    inner: Arc<Mutex<Models>>,
    target: String,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut models = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = models.streams.get_mut(&self.target) {
            *count -= 1;
            if *count == 0 {
                models.streams.remove(&self.target);
                models.resync.insert(self.target.clone());
            }
        }
    }
}

impl TerminalModels {
    /// 串流 `target` 收到一則畫面更新;沒有 model 時以這則的格數建立。已滿 [`MAX_MODELS`] 份時不建立、回 [`Fed::NoModel`]。
    pub fn feed(&self, target: &str, width: usize, height: usize, full: bool, bytes: &[u8]) -> Fed {
        let mut models = self.lock();
        if !models.create(target, width, height) {
            return Fed::NoModel;
        }
        let reading = models.history.get(target).is_some_and(|phase| *phase != HistoryPhase::Idle);
        models
            .entries
            .get_mut(target)
            .expect("剛建立或原本就有")
            .apply_frame_detecting(width, height, full, bytes, !reading);
        if reading { Fed::Hold } else { Fed::Forward }
    }

    /// 確保 `target` 有 model(常駐觀察者在 Pane 出現時呼叫);已有的保留內容。已滿時不建立、回 false。
    pub fn ensure(&self, target: &str, width: usize, height: usize) -> bool {
        self.lock().create(target, width, height)
    }

    /// 常駐觀察者的一則畫面更新:串流開著時丟棄;格數不符的差異更新等完整重繪。不會建立 model。
    pub fn feed_resident(&self, target: &str, width: usize, height: usize, full: bool, bytes: &[u8]) -> ResidentFeed {
        let mut models = self.lock();
        if models.streams.contains_key(target) {
            return ResidentFeed::Streaming;
        }
        let Models { entries, resync, history, .. } = &mut *models;
        let Some(model) = entries.get_mut(target) else {
            return ResidentFeed::Missing;
        };
        if !full && (model.size() != (width, height) || resync.contains(target)) {
            return ResidentFeed::NeedsFullFrame;
        }
        resync.remove(target);
        let reading = history.get(target).is_some_and(|phase| *phase != HistoryPhase::Idle);
        model.apply_frame_detecting(width, height, full, bytes, !reading);
        ResidentFeed::Applied
    }

    /// 開始一條 `target` 的終端機串流;回傳的 guard 活著的期間常駐觀察者的畫面不餵入。
    pub fn attach_stream(&self, target: &str) -> StreamGuard {
        *self.lock().streams.entry(target.to_owned()).or_default() += 1;
        StreamGuard {
            inner: self.inner.clone(),
            target: target.to_owned(),
        }
    }

    /// 目前保留的 model 數。
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 釋放 `target` 的 model(Pane 已關閉)。
    pub fn release(&self, target: &str) {
        let mut models = self.lock();
        models.entries.remove(target);
        models.resync.remove(target);
        models.history.remove(target);
        models.history_backoff.remove(target);
        models.history_mismatches.remove(target);
    }

    /// 釋放所有不在 `live`(snapshot 裡的 pane id 與 terminal id)的 model,但還有終端機串流開著的先留著
    /// (剛開的 Pane 可能還沒進 snapshot;串流結束後下一次對帳再收)。Pane 關閉時,用 terminal id 開的串流、
    /// 排不上常駐觀察者的 Pane 的串流所建的 model 沒有別人會釋放,不收會一直佔著 [`MAX_MODELS`] 個名額之一(#202)。
    pub fn release_missing(&self, live: &HashSet<String>) {
        let mut models = self.lock();
        let Models {
            entries,
            streams,
            resync,
            history,
            history_locks,
            history_backoff,
            history_mismatches,
        } = &mut *models;
        entries.retain(|target, _| live.contains(target) || streams.contains_key(target));
        resync.retain(|target| entries.contains_key(target));
        history.retain(|target, _| entries.contains_key(target));
        // 讀取還在進行(鎖被持有)時不收鎖:收了之後同一個 target 會有第二個讀取同時進行。
        history_locks.retain(|target, lock| entries.contains_key(target) || Arc::strong_count(lock) > 1);
        history_backoff.retain(|target, _| entries.contains_key(target));
        history_mismatches.retain(|target, _| entries.contains_key(target));
    }

    /// 重組 `target` 的重播;沒有 model 時 None。
    pub fn replay(&self, target: &str) -> Option<Replay> {
        self.lock().entries.get(target).map(TerminalModel::replay)
    }

    /// `target` 的歷史讀取前狀態;沒有 model 時 None。
    pub fn history_state(&self, target: &str) -> Option<HistoryState> {
        self.lock().entries.get(target).map(|model| {
            let (columns, lines) = model.size();
            HistoryState {
                columns,
                lines,
                history_len: model.history_len(),
                alt_screen: model.is_alt_screen(),
            }
        })
    }

    /// 這個 target 的歷史讀取鎖(同時只讓一個讀取進行)。
    pub fn history_lock(&self, target: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.lock().history_locks.entry(target.to_owned()).or_default().clone()
    }

    /// 沒有歷史讀取在進行(畫面照常外送)。
    pub fn history_is_idle(&self, target: &str) -> bool {
        !self.lock().history.contains_key(target)
    }

    #[cfg(test)]
    pub fn history_phase(&self, target: &str) -> HistoryPhase {
        self.lock().history.get(target).copied().unwrap_or(HistoryPhase::Idle)
    }

    /// 進入翻頁階段;沒有 model 時回 false。
    pub fn begin_history_read(&self, target: &str) -> bool {
        let mut models = self.lock();
        if !models.entries.contains_key(target) {
            return false;
        }
        models.history.insert(target.to_owned(), HistoryPhase::Reading);
        true
    }

    /// 翻頁結束(捲動位置已還原):有讀到完整歷史、且 model 的欄寬仍是讀取時的 `columns`(翻頁期間可能被另一支手機
    /// resize,欄寬不同的列裝進去會錯位)就裝進 model,並進入等 model 追上畫面的階段。回傳歷史是否裝進去。
    pub fn finish_history_read(&self, target: &str, columns: usize, rows: Option<Vec<Row<Cell>>>) -> bool {
        let mut models = self.lock();
        let mut installed = false;
        if let (Some(rows), Some(model)) = (rows, models.entries.get_mut(target))
            && model.size().0 == columns
        {
            model.install_history(rows);
            installed = true;
        }
        if models.entries.contains_key(target) {
            models.history.insert(target.to_owned(), HistoryPhase::Settling);
        } else {
            models.history.remove(target);
        }
        installed
    }

    /// 回到一般狀態:frame 照常推算歷史、外送;並通知被擋下畫面的串流補送完整畫面。
    pub fn end_history_read(&self, target: &str) {
        self.lock().history.remove(target);
        self.history_ended.send_modify(|epoch| *epoch += 1);
    }

    /// 歷史讀取結束的通知(見 [`end_history_read`](Self::end_history_read))。
    pub fn subscribe_history_end(&self) -> tokio::sync::watch::Receiver<u64> {
        self.history_ended.subscribe()
    }

    /// 目前畫面重畫成完整畫面更新(寬、高、bytes);沒有 model 時 None。
    pub fn screen_frame(&self, target: &str) -> Option<(usize, usize, Vec<u8>)> {
        self.lock().entries.get(target).map(TerminalModel::screen_frame)
    }

    /// 這個 target 的歷史讀取還在退避中(上次失敗不久)。
    pub fn history_backing_off(&self, target: &str) -> bool {
        self.lock()
            .history_backoff
            .get(target)
            .is_some_and(|until| tokio::time::Instant::now() < *until)
    }

    /// 頁面解析對不上:回連續第幾次。
    pub fn note_history_mismatch(&self, target: &str) -> u32 {
        let mut models = self.lock();
        let count = models.history_mismatches.entry(target.to_owned()).or_default();
        *count += 1;
        *count
    }

    /// 歷史讀取成功:清掉退避與連續失敗次數。
    pub fn clear_history_backoff(&self, target: &str) {
        let mut models = self.lock();
        models.history_backoff.remove(target);
        models.history_mismatches.remove(target);
    }

    /// 歷史讀取失敗:`delay` 之內不再嘗試。
    pub fn back_off_history(&self, target: &str, delay: std::time::Duration) {
        self.lock().history_backoff.insert(target.to_owned(), tokio::time::Instant::now() + delay);
    }

    /// model 目前的畫面文字(見 [`TerminalModel::screen_text`])。
    pub fn screen_text(&self, target: &str) -> Option<Vec<String>> {
        self.lock().entries.get(target).map(TerminalModel::screen_text)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Models> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Models {
    /// 沒有 `target` 的 model 時以夾進範圍的格數建立;已滿時回 false。
    fn create(&mut self, target: &str, width: usize, height: usize) -> bool {
        if self.entries.contains_key(target) {
            return true;
        }
        if self.entries.len() >= MAX_MODELS {
            return false;
        }
        self.entries.insert(target.to_owned(), TerminalModel::clamped(width, height));
        true
    }
}

/// `columns` 欄時保留的歷史行數:最多 [`HISTORY_LINES`],且「行數 × 欄數 × cell 大小」不超過 [`MODEL_BYTES`]。
pub fn history_limit(columns: usize) -> usize {
    HISTORY_LINES.min(MODEL_BYTES / (columns.max(1) * std::mem::size_of::<Cell>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(text: &str) -> Vec<u8> {
        format!("\x1b[1;1H{text}").into_bytes()
    }

    fn filled(models: &TerminalModels, count: usize) {
        for index in 0..count {
            assert!(models.ensure(&format!("p_{index}"), 80, 24), "第 {index} 個應建得起來");
        }
    }

    #[tokio::test]
    async fn the_history_lock_outlives_release_missing_while_a_read_is_in_progress() {
        let models = TerminalModels::default();
        models.ensure("p_1", 80, 4);
        let lock = models.history_lock("p_1");
        let _held = lock.clone().lock_owned().await;

        // Pane 已不在 snapshot(model 被收掉):讀取還沒結束,鎖不能收,否則同一個 target 會同時有兩個讀取。
        models.release_missing(&HashSet::new());

        assert!(Arc::ptr_eq(&lock, &models.history_lock("p_1")));
    }

    #[test]
    fn resident_model_exists_before_any_frame_and_replays_empty() {
        let models = TerminalModels::default();
        assert!(models.ensure("p_1", 80, 24));
        let replay = models.replay("p_1").expect("常駐 model 在第一則畫面前就存在");
        assert_eq!(replay.summary.history_lines, 0);
        assert_eq!((replay.summary.width, replay.summary.height), (80, 24));
    }

    #[test]
    fn seventeenth_model_is_refused_and_existing_ones_are_kept() {
        let models = TerminalModels::default();
        filled(&models, 16);
        assert!(!models.ensure("p_16", 80, 24), "超過 16 個拒絕新增");
        assert_eq!(models.feed("p_16", 80, 24, true, &frame("x")), Fed::NoModel, "串流也不能擠掉既有的");
        assert_eq!(models.len(), 16);
        assert!(models.replay("p_16").is_none());
        assert!((0..16).all(|index| models.replay(&format!("p_{index}")).is_some()));
    }

    #[test]
    fn releasing_a_model_frees_its_slot() {
        let models = TerminalModels::default();
        filled(&models, 16);
        models.release("p_3");
        assert_eq!(models.len(), 15);
        assert!(models.replay("p_3").is_none());
        assert!(models.ensure("p_new", 80, 24));
        assert_eq!(models.len(), 16);
    }

    #[test]
    fn ensure_is_idempotent_and_keeps_existing_content() {
        let models = TerminalModels::default();
        assert!(models.ensure("p_1", 80, 24));
        models.feed("p_1", 80, 24, true, &frame("hello"));
        assert!(models.ensure("p_1", 80, 24));
        let text = String::from_utf8_lossy(&models.replay("p_1").unwrap().bytes).into_owned();
        assert!(text.contains("hello"));
        assert_eq!(models.len(), 1);
    }

    #[test]
    fn history_is_capped_by_the_per_pane_memory_budget() {
        // 500 欄時 10,000 行遠超過 20 MiB:歷史上限要依欄數縮小。
        let limit = history_limit(500);
        assert!(limit < HISTORY_LINES);
        assert!(limit * 500 * std::mem::size_of::<Cell>() <= MODEL_BYTES);
        let mut model = TerminalModel::new(500, 5);
        for _ in 0..HISTORY_LINES {
            model.feed_raw(b"x\r\n");
        }
        let history = model.replay().summary.history_lines;
        assert_eq!(history, limit);
    }

    #[test]
    fn narrow_panes_keep_the_full_ten_thousand_lines() {
        assert_eq!(history_limit(80), HISTORY_LINES);
        let mut model = TerminalModel::new(80, 5);
        for _ in 0..HISTORY_LINES + 50 {
            model.feed_raw(b"x\r\n");
        }
        assert_eq!(model.replay().summary.history_lines, HISTORY_LINES);
    }

    #[test]
    fn resize_to_wider_shrinks_history_to_the_budget() {
        let mut model = TerminalModel::new(80, 5);
        for _ in 0..HISTORY_LINES + 10 {
            model.feed_raw(b"x\r\n");
        }
        assert_eq!(model.replay().summary.history_lines, HISTORY_LINES);
        model.apply_frame(500, 5, true, b"\x1b[1;1Hy");
        let history = model.replay().summary.history_lines;
        assert!(history < HISTORY_LINES && history <= history_limit(500), "變寬後歷史 {history} 行應縮到預算內");
    }

    #[test]
    fn resident_feed_is_ignored_while_a_stream_is_attached() {
        let models = TerminalModels::default();
        assert!(models.ensure("p_1", 80, 24));
        let guard = models.attach_stream("p_1");
        let second = models.attach_stream("p_1");
        assert_eq!(models.feed_resident("p_1", 80, 24, true, &frame("resident")), ResidentFeed::Streaming);
        assert_eq!(models.feed("p_1", 80, 24, true, &frame("stream")), crate::terminal_model::Fed::Forward);
        drop(guard);
        assert_eq!(
            models.feed_resident("p_1", 80, 24, true, &frame("resident")),
            ResidentFeed::Streaming,
            "還有一條串流開著"
        );
        drop(second);
        assert_eq!(models.feed_resident("p_1", 80, 24, true, &frame("again")), ResidentFeed::Applied);
        let text = String::from_utf8_lossy(&models.replay("p_1").unwrap().bytes).into_owned();
        assert!(text.contains("again") && !text.contains("resident"));
    }

    #[test]
    fn resident_diff_with_a_different_size_waits_for_a_full_frame() {
        let models = TerminalModels::default();
        models.feed("p_1", 100, 30, true, &frame("stream"));
        assert_eq!(models.feed_resident("p_1", 80, 24, false, &frame("diff")), ResidentFeed::NeedsFullFrame);
        assert_eq!(models.replay("p_1").unwrap().summary.width, 100);
        assert_eq!(models.feed_resident("p_1", 80, 24, true, &frame("full")), ResidentFeed::Applied);
        assert_eq!(models.replay("p_1").unwrap().summary.width, 80);
    }

    #[test]
    fn resident_diff_after_a_stream_ends_waits_for_a_full_frame_even_at_the_same_size() {
        let models = TerminalModels::default();
        assert!(models.ensure("p_1", 80, 24));
        drop(models.attach_stream("p_1"));
        assert_eq!(models.feed_resident("p_1", 80, 24, false, &frame("diff")), ResidentFeed::NeedsFullFrame);
        assert_eq!(models.feed_resident("p_1", 80, 24, true, &frame("full")), ResidentFeed::Applied);
        assert_eq!(models.feed_resident("p_1", 80, 24, false, &frame("next")), ResidentFeed::Applied);
    }

    #[test]
    fn kitty_keyboard_flags_follow_push_pop_and_the_alternate_screen() {
        let mut model = TerminalModel::new(80, 24);
        assert_eq!(model.input_modes().kitty_keyboard_flags, 0);
        model.feed_raw(b"\x1b[>1u");
        assert_eq!(model.input_modes().kitty_keyboard_flags, 1);
        // alternate screen 有自己的堆疊:進去時是 0,push 後是 31,離開後回主畫面的 1。
        model.feed_raw(b"\x1b[?1049h");
        assert_eq!((model.input_modes().kitty_keyboard_flags, model.input_modes().alt_screen), (0, true));
        model.feed_raw(b"\x1b[>31u");
        assert_eq!(model.input_modes().kitty_keyboard_flags, 31);
        model.feed_raw(b"\x1b[?1049l");
        assert_eq!(model.input_modes().kitty_keyboard_flags, 1);
        model.feed_raw(b"\x1b[<u");
        assert_eq!(model.input_modes().kitty_keyboard_flags, 0);
    }

    #[test]
    fn replay_restores_kitty_keyboard_flags_into_a_fresh_terminal() {
        let mut model = TerminalModel::new(80, 24);
        model.feed_raw(b"hi\x1b[?1h\x1b[>5u");
        let replay = model.replay();
        assert_eq!(replay.summary.kitty_keyboard_flags, 5);

        let mut restored = TerminalModel::new(80, 24);
        restored.feed_raw(&replay.bytes);
        assert_eq!(restored.input_modes(), model.input_modes());
    }

    #[test]
    fn resident_frames_during_a_history_read_update_the_screen_without_guessing_history() {
        let models = TerminalModels::default();
        models.ensure("p_1", 80, 4);
        let screen = |first: usize| -> Vec<u8> {
            (0..4)
                .flat_map(|row| format!("\x1b[{};1Hline {}\x1b[K", row + 1, first + row).into_bytes())
                .collect()
        };
        models.feed_resident("p_1", 80, 4, true, &screen(1));
        models.begin_history_read("p_1");

        // 畫面往上捲了一列:一般情況會推算出一行歷史,翻頁期間不推算,但畫面照更新。
        models.feed_resident("p_1", 80, 4, false, &screen(2));

        assert_eq!(models.replay("p_1").unwrap().summary.history_lines, 0);
        assert_eq!(models.screen_text("p_1").unwrap(), ["line 2", "line 3", "line 4", "line 5"]);
        assert_eq!(models.history_phase("p_1"), HistoryPhase::Reading);
        models.end_history_read("p_1");
        models.feed_resident("p_1", 80, 4, false, &screen(3));
        assert_eq!(models.replay("p_1").unwrap().summary.history_lines, 1);
    }

    #[test]
    fn resident_feed_never_creates_a_model() {
        let models = TerminalModels::default();
        assert_eq!(models.feed_resident("p_1", 80, 24, true, &frame("x")), ResidentFeed::Missing);
        assert!(models.is_empty());
    }
}
