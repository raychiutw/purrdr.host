//! 讀完 herdr 保存的整段 scrollback,當 Pane 終端機重播的歷史(raychiutw/purrdr.host#408)。
//!
//! 只靠 herdr viewport 重畫的差異累積歷史([`terminal_model`](crate::terminal_model)),沒人開串流或兩次畫面更新之間
//! 捲過一整頁以上時會漏行。herdr 0.9.5 的 `pane.read source=recent` 只回最近一小段,更早的只能
//! `pane.scroll {offset_from_bottom}` 後 `pane.read source=visible format=ansi` 一頁一頁讀。
//!
//! 流程(見 [`ensure_history`]):
//! 1. 取原本的捲動位置與 scrollback 長度;model 的歷史已經夠長就不翻頁(歷史快取在 model,同一個 Pane 不重複翻頁)。
//! 2. 在獨立 task 裡(不隨呼叫端取消而中斷,所以一定還原)由上而下逐頁讀,每頁獨立解析成列,列的絕對位置由
//!    herdr 回報的 `max_offset_from_bottom − offset` 推出,靠位置拼接、去重。
//! 3. 結束(成功、失敗、逾時)一律把捲動位置還原成原值。
//! 4. 期間 herdr 送出的畫面是捲動後的 viewport:model 照吃(差異鏈才會一致)但不推算捲出去的列,串流也不外送給手機
//!    (閘門 [`HistoryPhase`]);還原後等 model 的畫面追上 herdr 的真實畫面才放行。
//! 5. 期間 scrollback 變長(有新輸出)就補讀尾端,仍在變就放棄,歷史維持 model 原本累積的。

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::grid::Row;
use alacritty_terminal::term::cell::Cell;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::herdr_client::HerdrClient;
use crate::terminal_model::{TerminalModels, history_limit, parse_page};

/// herdr 的捲動資訊(`pane.get` 的 `scroll`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollInfo {
    pub offset: usize,
    pub max: usize,
    pub viewport_rows: usize,
}

/// 讀 scrollback 用到的 herdr 操作。正式實作是 `HerdrClient`;測試用記憶體的假 Pane。
pub trait ScrollApi: Send + Sync {
    fn scroll_info(&self, pane: &str) -> impl Future<Output = Result<ScrollInfo, String>> + Send;
    /// `pane.scroll`:回捲動後(已夾進範圍)的資訊。
    fn scroll_to(&self, pane: &str, offset: usize) -> impl Future<Output = Result<ScrollInfo, String>> + Send;
    /// `pane.read source=visible`:`ansi` 為 true 時保留樣式。
    fn read_visible(&self, pane: &str, ansi: bool) -> impl Future<Output = Result<String, String>> + Send;
}

/// 為什麼沒有完整讀到 scrollback(歷史維持 model 原本累積的)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abandon {
    /// 沒有這個 target 的 model。
    NoModel,
    /// herdr 請求失敗(含不認得這個 id、不支援 `pane.scroll`)。
    Herdr(String),
    /// 一頁解析出來的列數或寬度與 model 對不上(例如 Pane 寬度變了)。
    PageMismatch,
    /// 翻頁期間 scrollback 一直變長,補讀追不上。
    OutputKeptArriving,
    /// 超過讀取期限。
    TimedOut,
    /// 讀取 task 被終止(主機服務關閉)。
    Aborted,
    /// 讀到一半缺列(herdr 回報的捲動範圍前後不一致)。
    Incomplete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
    /// model 的歷史已經跟 herdr 一樣長(或沒有歷史可讀),沒翻頁。
    Complete,
    /// 讀到並裝進 model 的歷史行數。
    Loaded(usize),
    Abandoned(Abandon),
}

/// 翻頁期間 scrollback 變長(有新輸出)的容忍次數,超過就放棄。
const MAX_GROWTHS: usize = 3;
/// 整次翻頁的期限(每個 herdr 請求另有自己的逾時)。
const READ_BUDGET: Duration = Duration::from_secs(20);
/// 還原後等 model 追上 herdr 畫面的比對次數與間隔;到了就放行(model 畫面最後仍會由 frame 差異鏈追上)。
const SETTLE_POLLS: usize = 40;
const SETTLE_INTERVAL: Duration = Duration::from_millis(25);

/// 重播前呼叫:model 的歷史不夠長時讀完 herdr 的 scrollback 補上。best-effort,失敗只回 `Abandoned`。
///
/// 實際工作在獨立 task 裡:呼叫端被取消(連線斷了)也會做完並把捲動位置還原。同一個 target 同時只有一個在進行,
/// 後來的等前一個做完再看 model 的歷史夠不夠長。
pub async fn ensure_history<A: ScrollApi + 'static>(api: Arc<A>, models: &TerminalModels, target: &str) -> HistoryOutcome {
    let (models, target) = (models.clone(), target.to_owned());
    match tokio::spawn(async move { run(api.as_ref(), &models, &target).await }).await {
        Ok(outcome) => outcome,
        Err(_) => HistoryOutcome::Abandoned(Abandon::Aborted),
    }
}

async fn run<A: ScrollApi>(api: &A, models: &TerminalModels, target: &str) -> HistoryOutcome {
    let lock = models.history_lock(target);
    let _single_flight = lock.lock().await;
    let Some(state) = models.history_state(target) else {
        return HistoryOutcome::Abandoned(Abandon::NoModel);
    };
    if state.alt_screen {
        return HistoryOutcome::Complete;
    }
    let info = match api.scroll_info(target).await {
        Ok(info) => info,
        Err(message) => return HistoryOutcome::Abandoned(Abandon::Herdr(message)),
    };
    let wanted = info.max.min(history_limit(state.columns));
    if wanted == 0 || state.history_len >= wanted || info.viewport_rows == 0 {
        return HistoryOutcome::Complete;
    }
    if !models.begin_history_read(target) {
        return HistoryOutcome::Abandoned(Abandon::NoModel);
    }
    let read = read_pages(api, target, state.columns).await;
    // 不論成功失敗都還原;還原失敗時歷史仍可用(只是桌面的捲動位置沒回去,下次翻頁再試)。
    let restored = api.scroll_to(target, info.offset).await;
    let outcome = match (&read, &restored) {
        (Ok(rows), _) => HistoryOutcome::Loaded(rows.len()),
        (Err(abandon), _) => HistoryOutcome::Abandoned(abandon.clone()),
    };
    models.finish_history_read(target, read.ok());
    if restored.is_ok() {
        settle(api, models, target).await;
    }
    models.end_history_read(target);
    outcome
}

/// 由上而下逐頁讀,回最新 `history_limit` 行的列(由舊到新)。
async fn read_pages<A: ScrollApi>(api: &A, target: &str, columns: usize) -> Result<Vec<Row<Cell>>, Abandon> {
    let started = Instant::now();
    let limit = history_limit(columns);
    let mut rows: BTreeMap<usize, Row<Cell>> = BTreeMap::new();
    let mut max = api.scroll_info(target).await.map_err(Abandon::Herdr)?.max;
    let mut growths = 0;
    let mut next = max.saturating_sub(limit);
    loop {
        while next < max && rows.contains_key(&next) {
            next += 1;
        }
        if next >= max {
            // 讀完了:最後確認 scrollback 沒有在讀的時候變長。
            let now = api.scroll_info(target).await.map_err(Abandon::Herdr)?.max;
            if now == max {
                break;
            }
            growths += 1;
            if growths > MAX_GROWTHS {
                return Err(Abandon::OutputKeptArriving);
            }
            max = now;
            next = next.max(max.saturating_sub(limit));
            continue;
        }
        if started.elapsed() > READ_BUDGET {
            return Err(Abandon::TimedOut);
        }
        let moved = api.scroll_to(target, max - next).await.map_err(Abandon::Herdr)?;
        if moved.max != max {
            growths += 1;
            if growths > MAX_GROWTHS {
                return Err(Abandon::OutputKeptArriving);
            }
            max = moved.max;
        }
        let text = api.read_visible(target, true).await.map_err(Abandon::Herdr)?;
        let page = parse_page(&text, columns, moved.viewport_rows).ok_or(Abandon::PageMismatch)?;
        // 這頁第一列的絕對位置(從最舊的一列算起)。
        let top = moved.max.saturating_sub(moved.offset);
        for (index, row) in page.into_iter().enumerate() {
            let position = top + index;
            if position < moved.max {
                rows.insert(position, row);
            }
        }
        // 這頁沒涵蓋到要讀的位置(herdr 的範圍在讀的時候變了):下一輪以新的範圍重算,變太多次就放棄。
        if !rows.contains_key(&next) {
            growths += 1;
            if growths > MAX_GROWTHS {
                return Err(Abandon::Incomplete);
            }
        }
    }
    let first = max.saturating_sub(limit);
    let history: Vec<Row<Cell>> = (first..max).filter_map(|position| rows.remove(&position)).collect();
    if history.len() != max - first {
        return Err(Abandon::Incomplete);
    }
    Ok(history)
}

/// 還原捲動位置後,等 model 的畫面追上 herdr 的真實畫面(還原產生的畫面更新是非同步到的)。
async fn settle<A: ScrollApi>(api: &A, models: &TerminalModels, target: &str) {
    for _ in 0..SETTLE_POLLS {
        let Ok(text) = api.read_visible(target, false).await else { return };
        let mut herdr: Vec<String> = text.replace("\r\n", "\n").split('\n').map(|row| row.trim_end().to_owned()).collect();
        while herdr.last().is_some_and(String::is_empty) {
            herdr.pop();
        }
        if models.screen_text(target).is_none_or(|model| model == herdr) {
            return;
        }
        tokio::time::sleep(SETTLE_INTERVAL).await;
    }
}

impl ScrollApi for HerdrClient {
    async fn scroll_info(&self, pane: &str) -> Result<ScrollInfo, String> {
        let result = self
            .request("pane.get", json!({"pane_id": pane}))
            .await
            .map_err(|failure| format!("{failure:?}"))?;
        scroll_info_of(&result)
    }

    async fn scroll_to(&self, pane: &str, offset: usize) -> Result<ScrollInfo, String> {
        let result = self
            .request("pane.scroll", json!({"pane_id": pane, "offset_from_bottom": offset}))
            .await
            .map_err(|failure| format!("{failure:?}"))?;
        scroll_info_of(&result)
    }

    async fn read_visible(&self, pane: &str, ansi: bool) -> Result<String, String> {
        let params = if ansi {
            json!({"pane_id": pane, "source": "visible", "format": "ansi", "strip_ansi": false})
        } else {
            json!({"pane_id": pane, "source": "visible", "format": "text"})
        };
        let result = self.request("pane.read", params).await.map_err(|failure| format!("{failure:?}"))?;
        result["read"]["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "pane.read returned no text".to_owned())
    }
}

/// `pane_info` 回應裡的 `pane.scroll`。
fn scroll_info_of(result: &Value) -> Result<ScrollInfo, String> {
    let scroll = &result["pane"]["scroll"];
    let number = |key: &str| scroll[key].as_u64().and_then(|value| usize::try_from(value).ok());
    match (number("offset_from_bottom"), number("max_offset_from_bottom"), number("viewport_rows")) {
        (Some(offset), Some(max), Some(viewport_rows)) => Ok(ScrollInfo { offset, max, viewport_rows }),
        _ => Err("pane info has no scroll".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::terminal_model::Fed;

    const COLUMNS: usize = 80;
    const VIEWPORT: usize = 12;
    const TARGET: &str = "w1:p1";

    fn row_text(number: usize) -> String {
        let mut text = format!("row {number:05} ");
        while text.len() < COLUMNS - 1 {
            text.push('x');
        }
        text
    }

    #[derive(Default)]
    struct PaneState {
        /// 目前全部的列(含目前畫面)。
        rows: Vec<usize>,
        offset: usize,
        /// 之後 `scroll_to` 第幾次呼叫(從 1 算)時先多出 n 行新輸出。
        output_on_scroll: Vec<(usize, usize)>,
        scroll_calls: usize,
        read_calls: usize,
        /// 第幾次 read_visible 呼叫失敗。
        fail_read_at: Option<usize>,
        /// 還原的那次 scroll_to 先不送畫面,等 `text` 讀了這麼多次才送(模擬 observer 的畫面晚到)。
        defer_restore_frame_reads: Option<usize>,
        pending_frame: bool,
        text_reads_since_restore: usize,
        /// 每個送進 model 的畫面的結果。
        fed: Vec<Fed>,
        scroll_log: Vec<usize>,
        gate_at_read: Option<(usize, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    }

    struct FakePane {
        state: Mutex<PaneState>,
        models: TerminalModels,
    }

    impl FakePane {
        fn new(models: &TerminalModels, total: usize) -> Arc<FakePane> {
            let pane = Arc::new(FakePane {
                state: Mutex::new(PaneState {
                    rows: (1..=total).collect(),
                    ..PaneState::default()
                }),
                models: models.clone(),
            });
            pane.push_frame(true);
            pane
        }

        fn max(state: &PaneState) -> usize {
            state.rows.len().saturating_sub(VIEWPORT)
        }

        fn visible(state: &PaneState) -> Vec<usize> {
            let end = state.rows.len() - state.offset;
            state.rows[end - VIEWPORT..end].to_vec()
        }

        /// 把目前 viewport 以游標定位整個重畫送進 model(herdr 的差異畫面這樣表達)。
        fn push_frame(&self, full: bool) {
            let mut state = self.state.lock().unwrap();
            let mut bytes = b"\x1b[?2026h\x1b[?25l".to_vec();
            for (row, number) in Self::visible(&state).iter().enumerate() {
                bytes.extend_from_slice(format!("\x1b[{};1H{}\x1b[K", row + 1, row_text(*number)).as_bytes());
            }
            bytes.extend_from_slice(format!("\x1b[{};1H\x1b[?25h\x1b[?2026l", VIEWPORT).as_bytes());
            let fed = self.models.feed(TARGET, COLUMNS, VIEWPORT, full, &bytes);
            state.fed.push(fed);
        }

        fn info(state: &PaneState) -> ScrollInfo {
            ScrollInfo {
                offset: state.offset,
                max: Self::max(state),
                viewport_rows: VIEWPORT,
            }
        }

        fn offset(&self) -> usize {
            self.state.lock().unwrap().offset
        }
    }

    impl ScrollApi for FakePane {
        async fn scroll_info(&self, _pane: &str) -> Result<ScrollInfo, String> {
            Ok(Self::info(&self.state.lock().unwrap()))
        }

        async fn scroll_to(&self, _pane: &str, offset: usize) -> Result<ScrollInfo, String> {
            let (info, defer) = {
                let mut state = self.state.lock().unwrap();
                state.scroll_calls += 1;
                let call = state.scroll_calls;
                if let Some(&(_, count)) = state.output_on_scroll.iter().find(|(at, _)| *at == call) {
                    let last = state.rows.last().copied().unwrap_or(0);
                    state.rows.extend(last + 1..=last + count);
                }
                state.offset = offset.min(Self::max(&state));
                let offset = state.offset;
                state.scroll_log.push(offset);
                let restoring = offset == 0 && state.defer_restore_frame_reads.is_some();
                if restoring {
                    state.pending_frame = true;
                    state.text_reads_since_restore = 0;
                }
                (Self::info(&state), restoring)
            };
            if !defer {
                self.push_frame(false);
            }
            Ok(info)
        }

        async fn read_visible(&self, _pane: &str, ansi: bool) -> Result<String, String> {
            let gate = {
                let mut state = self.state.lock().unwrap();
                if ansi {
                    state.read_calls += 1;
                    if state.fail_read_at == Some(state.read_calls) {
                        return Err("herdr 讀取失敗".into());
                    }
                    match &state.gate_at_read {
                        Some((at, ..)) if *at == state.read_calls => state.gate_at_read.take(),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            if let Some((_, reached, release)) = gate {
                reached.notify_one();
                release.notified().await;
            }
            let deliver = {
                let mut state = self.state.lock().unwrap();
                if !ansi && state.pending_frame {
                    state.text_reads_since_restore += 1;
                    if Some(state.text_reads_since_restore) > state.defer_restore_frame_reads {
                        state.pending_frame = false;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            let text = {
                let state = self.state.lock().unwrap();
                Self::visible(&state)
                    .iter()
                    .map(|number| row_text(*number).trim_end().to_owned())
                    .collect::<Vec<_>>()
                    .join("\r\n")
            };
            if deliver {
                self.push_frame(false);
            }
            Ok(text)
        }
    }

    /// 去掉跳脫序列後的非空文字行。
    fn text_lines(bytes: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(bytes);
        let mut result = String::new();
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            if character != '\u{1b}' {
                result.push(character);
                continue;
            }
            match characters.next() {
                Some('[') => {
                    for next in characters.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(next) = characters.next() {
                        if next == '\u{7}' || (next == '\u{1b}' && characters.next() == Some('\\')) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        result
            .replace("\r\n", "\n")
            .lines()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    }

    fn expected(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
        range.map(|number| row_text(number).trim_end().to_owned()).collect()
    }

    /// 沒人開過串流:model 只有目前畫面(最後 12 行)、沒有歷史。
    fn quiet_model(models: &TerminalModels, total: usize) {
        let mut bytes = Vec::new();
        for (row, number) in (total - VIEWPORT + 1..=total).enumerate() {
            bytes.extend_from_slice(format!("\x1b[{};1H{}\x1b[K", row + 1, row_text(number)).as_bytes());
        }
        models.feed(TARGET, COLUMNS, VIEWPORT, true, &bytes);
    }

    fn setup(total: usize) -> (TerminalModels, Arc<FakePane>) {
        let models = TerminalModels::default();
        let pane = FakePane::new(&models, total);
        // 假 Pane 建立時已送過一張完整畫面;重置歷史狀態讓「建立」那張不算在測試的畫面記錄裡。
        pane.state.lock().unwrap().fed.clear();
        (models, pane)
    }

    fn replayed(models: &TerminalModels) -> (Vec<String>, usize) {
        let replay = models.replay(TARGET).expect("有 model");
        (text_lines(&replay.bytes), replay.summary.history_lines)
    }

    #[tokio::test]
    async fn quiet_pane_without_stream_gets_the_full_scrollback() {
        let (models, pane) = setup(300);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(288));
        assert_eq!(history, 288);
        assert_eq!(lines, expected(1..=300));
    }

    #[tokio::test]
    async fn output_that_scrolled_more_than_a_page_between_frames_is_filled_in() {
        let (models, pane) = setup(300);
        // model 只看過最後一個畫面,且歷史有缺口(慢輸出累積了一段、之後一次捲過整頁以上)。
        quiet_model(&models, 100);
        for last in [101, 102, 103, 300] {
            let state = pane.state.lock().unwrap();
            let mut bytes = Vec::new();
            for (row, number) in (last - VIEWPORT + 1..=last).enumerate() {
                bytes.extend_from_slice(format!("\x1b[{};1H{}\x1b[K", row + 1, row_text(number)).as_bytes());
            }
            drop(state);
            models.feed(TARGET, COLUMNS, VIEWPORT, false, &bytes);
        }
        let (_, before) = replayed(&models);
        assert!(before < 288, "前提:model 的歷史有缺口,實際 {before}");

        ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(history, 288);
        assert_eq!(lines, expected(1..=300));
    }

    #[tokio::test]
    async fn history_is_capped_at_ten_thousand_lines() {
        let (models, pane) = setup(10_512);

        ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(history, 10_000);
        assert_eq!(lines, expected(501..=10_512));
    }

    #[tokio::test]
    async fn a_model_that_already_has_the_history_is_not_paged_again() {
        let (models, pane) = setup(300);
        ensure_history(pane.clone(), &models, TARGET).await;
        let calls = pane.state.lock().unwrap().scroll_log.len();

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Complete);
        assert_eq!(pane.state.lock().unwrap().scroll_log.len(), calls);
    }

    #[tokio::test]
    async fn scroll_position_is_restored_after_a_successful_read() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().offset = 7;

        ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(pane.offset(), 7);
        assert_eq!(pane.state.lock().unwrap().scroll_log.last(), Some(&7));
    }

    #[tokio::test]
    async fn scroll_position_is_restored_when_a_page_read_fails_and_history_is_left_alone() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().fail_read_at = Some(5);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert!(matches!(outcome, HistoryOutcome::Abandoned(_)), "{outcome:?}");
        assert_eq!(pane.offset(), 0);
        let (lines, history) = replayed(&models);
        assert_eq!(history, 0);
        assert_eq!(lines, expected(289..=300));
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test]
    async fn scroll_position_is_restored_when_the_caller_is_cancelled_mid_read() {
        let (models, pane) = setup(300);
        let reached = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        pane.state.lock().unwrap().gate_at_read = Some((3, reached.clone(), release.clone()));
        let mut caller = {
            let (pane, models) = (pane.clone(), models.clone());
            tokio::spawn(async move { ensure_history(pane, &models, TARGET).await })
        };
        tokio::select! {
            _ = reached.notified() => {}
            _ = &mut caller => panic!("讀取沒有進到翻頁中就結束了"),
        }
        assert_ne!(pane.offset(), 0, "前提:翻頁到一半,捲動位置已被改動");

        caller.abort();
        release.notify_one();
        // 讀取 task 持有鎖直到結束(含還原)。
        let _finished = models.history_lock(TARGET).lock_owned().await;

        assert_eq!(pane.offset(), 0);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test]
    async fn frames_during_the_read_are_held_and_the_model_ends_on_the_real_screen() {
        let (models, pane) = setup(300);

        ensure_history(pane.clone(), &models, TARGET).await;

        let fed = pane.state.lock().unwrap().fed.clone();
        assert!(fed.len() > 10, "前提:翻頁期間有畫面送進來:{}", fed.len());
        assert!(fed.iter().all(|fed| *fed == Fed::Hold), "翻頁期間的畫面一律不外送:{fed:?}");
        // 讀完之後畫面照常外送,model 的畫面是還原後的真實畫面。
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
        assert_eq!(models.screen_text(TARGET).unwrap(), expected(289..=300));
        assert_eq!(models.feed(TARGET, COLUMNS, VIEWPORT, false, b"\x1b[1;1Hx"), Fed::Forward);
    }

    #[tokio::test(start_paused = true)]
    async fn model_is_released_only_after_it_caught_up_with_the_restored_screen() {
        let (models, pane) = setup(300);
        // 還原產生的畫面晚三次比對才到:閘門要等到 model 追上才放行,且歷史不能被晚到的畫面誤算。
        pane.state.lock().unwrap().defer_restore_frame_reads = Some(3);

        ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(history, 288);
        assert_eq!(lines, expected(1..=300));
        assert_eq!(*pane.state.lock().unwrap().fed.last().unwrap(), Fed::Hold);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test]
    async fn output_arriving_during_the_read_is_picked_up_without_a_gap() {
        let (models, pane) = setup(300);
        // 第 4 次捲動時多出 5 行新輸出。
        pane.state.lock().unwrap().output_on_scroll = vec![(4, 5)];

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(293));
        assert_eq!(history, 293);
        assert_eq!(lines, expected(1..=305));
        assert_eq!(pane.offset(), 0);
    }

    #[tokio::test]
    async fn output_that_never_stops_abandons_the_read_and_restores() {
        let (models, pane) = setup(300);
        // 每次捲動都有新輸出:補讀追不上,放棄。
        pane.state.lock().unwrap().output_on_scroll = (1..=500).map(|call| (call, 3)).collect();

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert!(matches!(outcome, HistoryOutcome::Abandoned(_)), "{outcome:?}");
        assert_eq!(pane.offset(), 0);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test]
    async fn a_pane_without_scrollback_is_complete_without_touching_the_scroll_position() {
        let (models, pane) = setup(VIEWPORT);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Complete);
        assert!(pane.state.lock().unwrap().scroll_log.is_empty());
    }

    /// 真的 herdr 實測(預設不跑):`PURRDR_REAL_HERDR_SESSION=<測試用 session> PURRDR_REAL_HERDR_PANE=<pane id>` 指向
    /// 一個已經印過 `seq 1 N | sed s/^/L/` 的 Pane(自己開的測試 session,不要指到使用者的)。
    /// `cargo test -p purrdr-host-service --lib real_herdr -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "需要真的 herdr 測試 session"]
    async fn real_herdr_full_scrollback() {
        use crate::herdr_socket::{HerdrSocket, Platform, SocketEnvironment};

        let session = std::env::var("PURRDR_REAL_HERDR_SESSION").expect("PURRDR_REAL_HERDR_SESSION");
        let pane = std::env::var("PURRDR_REAL_HERDR_PANE").expect("PURRDR_REAL_HERDR_PANE");
        let socket = HerdrSocket::resolve(Platform::Unix, Some(&session), &SocketEnvironment::from_process()).unwrap();
        let client = Arc::new(HerdrClient::new(socket));
        let before = client.scroll_info(&pane).await.unwrap();
        println!("herdr scrollback:{before:?}");

        let models = TerminalModels::default();
        models.ensure(&pane, 80, before.viewport_rows);
        let mut observer = tokio::process::Command::new("herdr")
            .args(["--session", &session, "terminal", "session", "observe", &pane, "--cols", "80", "--rows"])
            .arg(before.viewport_rows.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = tokio::io::BufReader::new(observer.stdout.take().unwrap());
        let feeding = {
            let (models, pane) = (models.clone(), pane.clone());
            tokio::spawn(async move { crate::resident_models::relay(stdout, &models, &pane).await })
        };
        while models.screen_text(&pane).is_none_or(|rows| rows.is_empty()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let outcome = ensure_history(client.clone(), &models, &pane).await;

        let after = client.scroll_info(&pane).await.unwrap();
        let replay = models.replay(&pane).unwrap();
        let lines = text_lines(&replay.bytes);
        println!(
            "outcome:{outcome:?} 重播歷史:{} 行 捲動位置:{} -> {}",
            replay.summary.history_lines, before.offset, after.offset
        );
        assert_eq!(after.offset, before.offset, "捲動位置要還原");
        assert_eq!(replay.summary.history_lines, before.max.min(10_000));
        let numbers: Vec<usize> = lines.iter().filter_map(|line| line.strip_prefix('L')?.parse().ok()).collect();
        let breaks: Vec<(usize, usize, usize)> = numbers
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[1] != pair[0] + 1)
            .map(|(index, pair)| (index, pair[0], pair[1]))
            .collect();
        println!("編號不連續處(位置,前,後):{:?}", &breaks[..breaks.len().min(10)]);
        assert!(breaks.is_empty(), "編號要連續");
        println!("第一行 L{} 最後一行 L{} 共 {} 行編號", numbers[0], numbers[numbers.len() - 1], numbers.len());
        feeding.abort();
    }
}
