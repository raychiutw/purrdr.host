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

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::grid::Row;
use alacritty_terminal::term::cell::Cell;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::herdr_client::{HerdrClient, HerdrFailure};
use crate::terminal_model::{TerminalModels, history_limit, parse_page, row_text};

/// herdr 的捲動資訊(`pane.get` 的 `scroll`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollInfo {
    pub offset: usize,
    pub max: usize,
    pub viewport_rows: usize,
}

/// herdr 請求失敗。`permanent` 為真表示重試也不會好(herdr 不認得這個 method 或 id、回應格式不對);
/// 連不上、逾時這類是暫時的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollFailure {
    pub message: String,
    pub permanent: bool,
}

impl ScrollFailure {
    pub fn transient(message: impl Into<String>) -> ScrollFailure {
        ScrollFailure {
            message: message.into(),
            permanent: false,
        }
    }

    pub fn permanent(message: impl Into<String>) -> ScrollFailure {
        ScrollFailure {
            message: message.into(),
            permanent: true,
        }
    }
}

impl From<&str> for ScrollFailure {
    fn from(message: &str) -> ScrollFailure {
        ScrollFailure::transient(message)
    }
}

impl From<&HerdrFailure> for ScrollFailure {
    fn from(failure: &HerdrFailure) -> ScrollFailure {
        // 連不上、逾時(herdr 沒在跑或忙碌)重試可能就好;herdr 回錯誤或回應格式不對(不支援、不認得這個 id)不會自己好。
        let message = format!("{failure:?}");
        match failure {
            HerdrFailure::Unavailable(_) => ScrollFailure::transient(message),
            HerdrFailure::Herdr { .. } | HerdrFailure::UnexpectedResponse(_) => ScrollFailure::permanent(message),
        }
    }
}

/// 讀 scrollback 用到的 herdr 操作。正式實作是 `HerdrClient`;測試用記憶體的假 Pane。
pub trait ScrollApi: Send + Sync {
    fn scroll_info(&self, pane: &str) -> impl Future<Output = Result<ScrollInfo, ScrollFailure>> + Send;
    /// `pane.scroll`:回捲動後(已夾進範圍)的資訊。
    fn scroll_to(&self, pane: &str, offset: usize) -> impl Future<Output = Result<ScrollInfo, ScrollFailure>> + Send;
    /// `pane.read source=visible`:`ansi` 為 true 時保留樣式。
    fn read_visible(&self, pane: &str, ansi: bool) -> impl Future<Output = Result<String, ScrollFailure>> + Send;
}

/// 為什麼沒有完整讀到 scrollback(歷史維持 model 原本累積的)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abandon {
    /// 沒有這個 target 的 model。
    NoModel,
    /// herdr 請求失敗(含不認得這個 id、不支援 `pane.scroll`)。
    Herdr(ScrollFailure),
    /// 一頁解析出來的列數或寬度與 model 對不上(例如 Pane 寬度變了)。
    PageMismatch,
    /// 翻頁期間 scrollback 一直變長,補讀追不上。
    OutputKeptArriving,
    /// 超過讀取期限。
    TimedOut,
    /// 讀取 task 被終止(主機服務關閉)。
    Aborted,
    /// 翻頁期間這個 Pane 被改了欄寬(例如另一支手機 resize),讀到的列對不上。
    Resized,
    /// 上次失敗不久,暫時不再嘗試。
    BackingOff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
    /// model 的歷史已經跟 herdr 一樣長(或沒有歷史可讀),沒翻頁。
    Complete,
    /// 讀到並裝進 model 的歷史行數。
    Loaded(usize),
    Abandoned(Abandon),
}

/// 一次讀取中,因為有新輸出(列的位置偏移、`max` 變大)而整個重來的容忍次數,超過就放棄。
const MAX_RESTARTS: usize = 3;
/// 還原捲動位置之後 `max` 又變大(還原前後有列捲出去)時,補讀的輪數上限。
const MAX_ROUNDS: usize = 3;
/// 相鄰兩頁重疊的列數:靠重疊列的內容比對確認頁界沒有因新輸出而偏移。
const OVERLAP: usize = 2;
/// 整次翻頁的期限(每個 herdr 請求另有自己的逾時)。
const READ_BUDGET: Duration = Duration::from_secs(20);
/// 還原後等 model 追上 herdr 畫面的比對次數與間隔;到了就放行(model 畫面最後仍會由 frame 差異鏈追上)。
const SETTLE_POLLS: usize = 40;
const SETTLE_INTERVAL: Duration = Duration::from_millis(25);
/// 還原捲動位置失敗時的嘗試次數與間隔。
const RESTORE_TRIES: usize = 3;
const RESTORE_RETRY_DELAY: Duration = Duration::from_millis(50);
/// 失敗後多久不再嘗試:herdr 不支援或頁面解析對不上這類不會自己好的失敗久一點,翻頁逾時這類可能是一時忙碌的短一點。
const PERMANENT_BACKOFF: Duration = Duration::from_secs(300);
const TRANSIENT_BACKOFF: Duration = Duration::from_secs(30);
const SHORT_BACKOFF: Duration = Duration::from_secs(10);

/// 失敗後的退避。只有確定不會自己好的(herdr 不認得 method 或 id、回應格式不對、頁面連續兩次對不上)才久;
/// 連不上、逾時、翻頁期間被 resize、輸出追不上、讀取 task 異常結束都短。
fn backoff_of(abandon: &Abandon, mismatches: u32) -> Option<Duration> {
    match abandon {
        Abandon::Herdr(failure) if failure.permanent => Some(PERMANENT_BACKOFF),
        Abandon::PageMismatch if mismatches >= 2 => Some(PERMANENT_BACKOFF),
        Abandon::Herdr(_) | Abandon::PageMismatch | Abandon::Resized | Abandon::OutputKeptArriving | Abandon::TimedOut => Some(TRANSIENT_BACKOFF),
        Abandon::Aborted => Some(SHORT_BACKOFF),
        Abandon::NoModel | Abandon::BackingOff => None,
    }
}

/// 重播前呼叫:model 的歷史不夠長時讀完 herdr 的 scrollback 補上。best-effort,失敗只回 `Abandoned`。
///
/// 實際工作在獨立 task 裡:呼叫端被取消(連線斷了)也會做完並把捲動位置還原。同一個 target 同時只有一個在進行,
/// 後來的等前一個做完再看 model 的歷史夠不夠長。失敗後一段時間內不再嘗試(`BackingOff`)。
pub async fn ensure_history<A: ScrollApi + 'static>(api: Arc<A>, models: &TerminalModels, target: &str) -> HistoryOutcome {
    let (models, target) = (models.clone(), target.to_owned());
    let (models_for_backoff, target_for_backoff) = (models.clone(), target.clone());
    match tokio::spawn(run(api, models, target)).await {
        Ok(outcome) => outcome,
        Err(_) => {
            // 讀取 task panic 或被終止:短暫不再嘗試,免得每次重連都再撞一次。
            let target = target_for_backoff;
            models_for_backoff.back_off_history(&target, SHORT_BACKOFF);
            HistoryOutcome::Abandoned(Abandon::Aborted)
        }
    }
}

/// 翻頁期間持有:不論正常結束、panic 或 task 被終止都會(盡力)還原捲動位置、放行串流的畫面、放開單一讀取鎖。
/// 正常結束時由 `run` 自己做完這些並設 `finished`。
struct ReadGuard<A: ScrollApi + 'static> {
    api: Arc<A>,
    models: TerminalModels,
    target: String,
    offset: usize,
    needs_restore: bool,
    finished: bool,
    lock: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl<A: ScrollApi + 'static> Drop for ReadGuard<A> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let lock = self.lock.take();
        let (api, models, target) = (self.api.clone(), self.models.clone(), self.target.clone());
        let (offset, needs_restore) = (self.offset, self.needs_restore);
        // 在 task 被終止或 panic 展開時也要做完收尾:鎖交給收尾 task,做完才放開(不會有第二個翻頁同時進行)。
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let _lock = lock;
                    if needs_restore {
                        restore(api.as_ref(), &target, offset).await;
                    }
                    settle(api.as_ref(), &models, &target).await;
                    models.end_history_read(&target);
                });
            }
            Err(_) => models.end_history_read(&target),
        }
    }
}

async fn run<A: ScrollApi + 'static>(api: Arc<A>, models: TerminalModels, target: String) -> HistoryOutcome {
    let lock = models.history_lock(&target).lock_owned().await;
    let Some(state) = models.history_state(&target) else {
        return HistoryOutcome::Abandoned(Abandon::NoModel);
    };
    if state.alt_screen {
        return HistoryOutcome::Complete;
    }
    if models.history_backing_off(&target) {
        return HistoryOutcome::Abandoned(Abandon::BackingOff);
    }
    let info = match api.scroll_info(&target).await {
        Ok(info) => info,
        Err(failure) => return fail(&models, &target, Abandon::Herdr(failure)),
    };
    let wanted = info.max.min(history_limit(state.columns));
    if wanted == 0 || state.history_len >= wanted || info.viewport_rows == 0 {
        return HistoryOutcome::Complete;
    }
    if !models.begin_history_read(&target) {
        return HistoryOutcome::Abandoned(Abandon::NoModel);
    }
    let mut guard = ReadGuard {
        api: api.clone(),
        models: models.clone(),
        target: target.clone(),
        offset: info.offset,
        needs_restore: false,
        finished: false,
        lock: Some(lock),
    };
    let started = Instant::now();
    let mut progress = Progress::default();
    let mut rounds = 0;
    let (result, restored) = loop {
        rounds += 1;
        guard.needs_restore = true;
        let read = read_pages(api.as_ref(), &target, state.columns, started, &mut progress).await;
        // 不論成功失敗都還原;還原失敗時歷史仍可用(只是桌面的捲動位置沒回去)。
        let restored = restore(api.as_ref(), &target, info.offset).await;
        guard.needs_restore = !restored;
        if let Err(abandon) = read {
            break (Err(abandon), restored);
        }
        if !restored {
            break (Ok(progress.history(state.columns)), restored);
        }
        // 還原的當下才捲出去的列:最後一次檢查之後 `max` 變大就補讀尾端(已讀到的列位置不變,不必重讀)。
        // 一直有新輸出時補讀幾輪就收手:接縫處最多缺幾列,仍比整段歷史都沒有好。
        match api.scroll_info(&target).await {
            Ok(now) if now.max == progress.max || rounds >= MAX_ROUNDS => break (Ok(progress.history(state.columns)), restored),
            Ok(_) => {}
            Err(failure) => break (Err(Abandon::Herdr(failure)), restored),
        }
    };
    let (rows, abandon) = match result {
        Ok(rows) => (Some(rows), None),
        Err(abandon) => (None, Some(abandon)),
    };
    let loaded = rows.as_ref().map_or(0, Vec::len);
    let installed = models.finish_history_read(&target, state.columns, rows);
    if restored {
        settle(api.as_ref(), &models, &target).await;
    }
    guard.finished = true;
    models.end_history_read(&target);
    match (abandon, installed) {
        (Some(abandon), _) => fail(&models, &target, abandon),
        (None, true) => {
            models.clear_history_backoff(&target);
            HistoryOutcome::Loaded(loaded)
        }
        (None, false) => fail(&models, &target, Abandon::Resized),
    }
}

fn fail(models: &TerminalModels, target: &str, abandon: Abandon) -> HistoryOutcome {
    let mismatches = if abandon == Abandon::PageMismatch {
        models.note_history_mismatch(target)
    } else {
        0
    };
    if let Some(delay) = backoff_of(&abandon, mismatches) {
        models.back_off_history(target, delay);
    }
    HistoryOutcome::Abandoned(abandon)
}

/// 還原捲動位置,失敗重試(有上限);最後仍失敗就記一行診斷(只有結果,不含內容)。
async fn restore<A: ScrollApi>(api: &A, target: &str, offset: usize) -> bool {
    for attempt in 1..=RESTORE_TRIES {
        if api.scroll_to(target, offset).await.is_ok() {
            return true;
        }
        if attempt < RESTORE_TRIES {
            tokio::time::sleep(RESTORE_RETRY_DELAY).await;
        }
    }
    eprintln!("scrollback: 還原 Pane 捲動位置失敗(試了 {RESTORE_TRIES} 次),桌面上的 Pane 可能停在捲動後的位置");
    false
}

enum Page {
    Rows(Vec<Row<Cell>>),
    /// scrollback 長度變了(新輸出或被清掉),附新的長度:位置要重算。
    Moved(usize),
    /// 捲動位置沒到要的地方(範圍夾住了)。
    Shifted,
}

/// 讀 `top` 開頭的一頁(`max` 是目前認定的 scrollback 長度)。
async fn read_page<A: ScrollApi>(api: &A, target: &str, columns: usize, max: usize, top: usize) -> Result<Page, Abandon> {
    let offset = max - top;
    let moved = api.scroll_to(target, offset).await.map_err(Abandon::Herdr)?;
    if moved.max != max {
        return Ok(Page::Moved(moved.max));
    }
    if moved.offset != offset {
        return Ok(Page::Shifted);
    }
    let text = api.read_visible(target, true).await.map_err(Abandon::Herdr)?;
    parse_page(&text, columns, moved.viewport_rows).map(Page::Rows).ok_or(Abandon::PageMismatch)
}

fn same_text(left: &Row<Cell>, right: &Row<Cell>) -> bool {
    row_text(left) == row_text(right)
}

/// 翻頁讀到哪了。`rows` 是從最舊的 `first` 位置起連續的列;只有新輸出讓 scrollback 變長時位置不變,補讀尾端即可。
#[derive(Default)]
struct Progress {
    first: usize,
    max: usize,
    rows: Vec<Row<Cell>>,
    /// 因為內容對不上(新輸出把最舊的列擠掉、讀取之間偏移)而整個重來的次數。
    restarts: usize,
}

impl Progress {
    /// 讀到的列裡最新的 `history_limit` 行(由舊到新)。
    fn history(&mut self, columns: usize) -> Vec<Row<Cell>> {
        let limit = history_limit(columns);
        let excess = self.rows.len().saturating_sub(limit);
        self.rows.drain(..excess);
        self.first += excess;
        self.rows.clone()
    }
}

/// 由上而下逐頁讀(接續 `progress` 已讀到的),讀完時 `progress.rows` 涵蓋 `first..max`。
///
/// 每頁以 `pane.scroll` 加 `pane.read` 取得。scrollback 只是變長時,已讀到的列位置不變;但新輸出在 scrollback 已滿時把最舊的列
/// 擠掉(`max` 不變)、或兩個請求之間有輸出,頁界會偏移,光看數量看不出來,所以:相鄰兩頁重疊 [`OVERLAP`] 列、讀完後再讀一次
/// 第一頁,**用內容比對**頁界(限制:重疊的列全是空白、或內容完全相同(進度條)時比對不出偏移,最多錯位這幾列相同的內容,
/// 不影響其餘列;最舊的列被擠掉則另由重讀第一頁抓);對不上就整個重來(有次數上限,超過放棄)。
async fn read_pages<A: ScrollApi>(api: &A, target: &str, columns: usize, started: Instant, progress: &mut Progress) -> Result<(), Abandon> {
    let limit = history_limit(columns);
    'attempt: loop {
        if progress.restarts > MAX_RESTARTS {
            return Err(Abandon::OutputKeptArriving);
        }
        let info = api.scroll_info(target).await.map_err(Abandon::Herdr)?;
        if progress.rows.is_empty() || info.max < progress.max {
            progress.rows.clear();
            progress.first = info.max.saturating_sub(limit);
        }
        progress.max = info.max;
        let step = info.viewport_rows.saturating_sub(OVERLAP).max(1);
        // 接續已讀到的位置,往前多讀 OVERLAP 列用來比對。
        let mut top = (progress.first + progress.rows.len()).saturating_sub(OVERLAP).max(progress.first);
        while progress.first + progress.rows.len() < progress.max {
            if started.elapsed() > READ_BUDGET {
                return Err(Abandon::TimedOut);
            }
            let page = match read_page(api, target, columns, progress.max, top).await? {
                Page::Rows(page) => page,
                Page::Moved(max) if max >= progress.max => {
                    // 只是變長:位置不變,以新的長度繼續。
                    progress.max = max;
                    continue;
                }
                Page::Moved(_) | Page::Shifted => {
                    progress.restarts += 1;
                    progress.rows.clear();
                    continue 'attempt;
                }
            };
            // 重疊的列內容要和已讀到的一樣,否則這頁偏移了。
            let first = progress.first;
            for (index, row) in page.iter().enumerate().take(OVERLAP) {
                if let Some(known) = (top + index).checked_sub(first).and_then(|at| progress.rows.get(at))
                    && !same_text(known, row)
                {
                    progress.restarts += 1;
                    progress.rows.clear();
                    continue 'attempt;
                }
            }
            for (index, row) in page.into_iter().enumerate() {
                let position = top + index;
                if position < progress.max && position - first == progress.rows.len() {
                    progress.rows.push(row);
                }
            }
            top += step;
        }
        // 讀完後再讀一次第一頁:scrollback 已滿時新輸出擠掉最舊的列,`max` 不變,只有內容看得出來。
        let again = match read_page(api, target, columns, progress.max, progress.first).await? {
            Page::Rows(page) => Some(page),
            Page::Moved(max) if max >= progress.max => None,
            Page::Moved(_) | Page::Shifted => {
                progress.restarts += 1;
                progress.rows.clear();
                continue 'attempt;
            }
        };
        match again {
            Some(page) if page.iter().zip(&progress.rows).any(|(now, before)| !same_text(now, before)) => {
                progress.restarts += 1;
                progress.rows.clear();
                continue 'attempt;
            }
            // 重讀時又變長了:新長度的尾端下一輪補讀。
            None => continue 'attempt,
            Some(_) => return Ok(()),
        }
    }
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
    async fn scroll_info(&self, pane: &str) -> Result<ScrollInfo, ScrollFailure> {
        let result = self
            .request("pane.get", json!({"pane_id": pane}))
            .await
            .map_err(|failure| ScrollFailure::from(&failure))?;
        scroll_info_of(&result)
    }

    async fn scroll_to(&self, pane: &str, offset: usize) -> Result<ScrollInfo, ScrollFailure> {
        let result = self
            .request("pane.scroll", json!({"pane_id": pane, "offset_from_bottom": offset}))
            .await
            .map_err(|failure| ScrollFailure::from(&failure))?;
        scroll_info_of(&result)
    }

    async fn read_visible(&self, pane: &str, ansi: bool) -> Result<String, ScrollFailure> {
        let params = if ansi {
            json!({"pane_id": pane, "source": "visible", "format": "ansi", "strip_ansi": false})
        } else {
            json!({"pane_id": pane, "source": "visible", "format": "text"})
        };
        let result = self.request("pane.read", params).await.map_err(|failure| ScrollFailure::from(&failure))?;
        result["read"]["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ScrollFailure::permanent("pane.read returned no text"))
    }
}

/// `pane_info` 回應裡的 `pane.scroll`。
fn scroll_info_of(result: &Value) -> Result<ScrollInfo, ScrollFailure> {
    let scroll = &result["pane"]["scroll"];
    let number = |key: &str| scroll[key].as_u64().and_then(|value| usize::try_from(value).ok());
    match (number("offset_from_bottom"), number("max_offset_from_bottom"), number("viewport_rows")) {
        (Some(offset), Some(max), Some(viewport_rows)) => Ok(ScrollInfo { offset, max, viewport_rows }),
        _ => Err(ScrollFailure::permanent("pane info has no scroll")),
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
        /// scrollback 已滿:最多保留這麼多列歷史(超過時最舊的被擠掉,`max` 不變)。
        cap_max: Option<usize>,
        /// 第幾次 `read_visible`(ansi)呼叫前多出 n 行新輸出(捲動與讀取之間)。
        output_on_read: Vec<(usize, usize)>,
        /// 第一次還原(offset 0)的 `scroll_to` 前多出的行數。
        output_on_restore: usize,
        restore_output_done: bool,
        /// 第幾次 ansi 讀取時 panic。
        panic_at_read: Option<usize>,
        /// 第幾次 ansi 讀取時,另一支手機把 Pane 改成 100 欄。
        resize_at_read: Option<usize>,
        /// 目前 Pane 的欄寬(畫面更新用)。
        width: usize,
        /// 讀頁回傳列數錯誤的頁(讓解析失敗)。
        bad_pages: bool,
        /// offset 0 的 `scroll_to`(還原)還要失敗幾次。
        restore_failures: usize,
        restore_attempts: usize,
        /// 設了就讓 `scroll_info` 失敗(模擬 herdr 連不上或不支援)。
        info_error: Option<ScrollFailure>,
    }

    struct FakePane {
        state: Mutex<PaneState>,
        models: TerminalModels,
    }

    impl FakePane {
        fn new(models: &TerminalModels, total: usize) -> Arc<FakePane> {
            let pane = Arc::new(FakePane {
                state: Mutex::new(PaneState {
                    width: COLUMNS,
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

        fn append(state: &mut PaneState, count: usize) {
            let last = state.rows.last().copied().unwrap_or(0);
            state.rows.extend(last + 1..=last + count);
            if let Some(cap) = state.cap_max {
                let keep = cap + VIEWPORT;
                if state.rows.len() > keep {
                    let excess = state.rows.len() - keep;
                    state.rows.drain(..excess);
                }
            }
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
            let fed = self.models.feed(TARGET, state.width, VIEWPORT, full, &bytes);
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
        async fn scroll_info(&self, _pane: &str) -> Result<ScrollInfo, ScrollFailure> {
            let state = self.state.lock().unwrap();
            if let Some(failure) = &state.info_error {
                return Err(failure.clone());
            }
            Ok(Self::info(&state))
        }

        async fn scroll_to(&self, _pane: &str, offset: usize) -> Result<ScrollInfo, ScrollFailure> {
            let (info, defer) = {
                let mut state = self.state.lock().unwrap();
                state.scroll_calls += 1;
                let call = state.scroll_calls;
                if offset == 0 {
                    state.restore_attempts += 1;
                    if state.restore_failures > 0 {
                        state.restore_failures -= 1;
                        return Err("herdr 還原失敗".into());
                    }
                    if state.output_on_restore > 0 && !state.restore_output_done {
                        state.restore_output_done = true;
                        let count = state.output_on_restore;
                        Self::append(&mut state, count);
                    }
                }
                if let Some(&(_, count)) = state.output_on_scroll.iter().find(|(at, _)| *at == call) {
                    Self::append(&mut state, count);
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

        async fn read_visible(&self, _pane: &str, ansi: bool) -> Result<String, ScrollFailure> {
            let gate = {
                let mut state = self.state.lock().unwrap();
                if ansi {
                    state.read_calls += 1;
                    if state.fail_read_at == Some(state.read_calls) {
                        return Err("herdr 讀取失敗".into());
                    }
                    if state.panic_at_read == Some(state.read_calls) {
                        drop(state);
                        panic!("測試:讀取中 panic");
                    }
                    let call = state.read_calls;
                    if let Some(&(_, count)) = state.output_on_read.iter().find(|(at, _)| *at == call) {
                        Self::append(&mut state, count);
                    }
                    if state.resize_at_read == Some(call) {
                        state.width = 100;
                        drop(state);
                        self.push_frame(true);
                        state = self.state.lock().unwrap();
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
                let mut lines: Vec<String> = Self::visible(&state).iter().map(|number| row_text(*number).trim_end().to_owned()).collect();
                if ansi && state.bad_pages {
                    lines.extend(std::iter::repeat_n("extra".to_owned(), VIEWPORT));
                }
                lines.join("\r\n")
            };
            if deliver {
                self.push_frame(false);
            }
            Ok(text)
        }
    }

    /// 去掉跳脫序列後的非空文字行。
    pub(super) fn text_lines(bytes: &[u8]) -> Vec<String> {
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
    async fn output_that_keeps_evicting_rows_abandons_the_read_and_restores() {
        let (models, pane) = full_pane(300);
        // scrollback 已滿又每次捲動都有新輸出:頁界一直偏移,重來幾次追不上就放棄。
        pane.state.lock().unwrap().output_on_scroll = (1..=5000).map(|call| (call, 3)).collect();

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Abandoned(Abandon::OutputKeptArriving));
        assert_eq!(pane.offset(), 0);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test]
    async fn steady_output_that_only_grows_the_scrollback_never_forces_a_restart() {
        let (models, pane) = setup(300);
        // 每次捲動都多 3 行、持續 500 次;scrollback 沒滿,已讀到的列位置不變,只要補讀尾端。
        pane.state.lock().unwrap().output_on_scroll = (1..=500).map(|call| (call, 3)).collect();

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let total = pane.state.lock().unwrap().rows.len();
        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(total - VIEWPORT));
        assert_eq!(history, total - VIEWPORT);
        assert_eq!(lines, expected(1..=total));
    }

    #[tokio::test]
    async fn a_pane_without_scrollback_is_complete_without_touching_the_scroll_position() {
        let (models, pane) = setup(VIEWPORT);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Complete);
        assert!(pane.state.lock().unwrap().scroll_log.is_empty());
    }

    /// scrollback 已滿的 Pane:新輸出不讓 `max` 變大,只把最舊的列擠掉。
    fn full_pane(total: usize) -> (TerminalModels, Arc<FakePane>) {
        let (models, pane) = setup(total);
        pane.state.lock().unwrap().cap_max = Some(total - VIEWPORT);
        (models, pane)
    }

    #[tokio::test]
    async fn output_while_the_scrollback_is_full_shifts_rows_and_the_read_starts_over() {
        let (models, pane) = full_pane(300);
        // 第 4 次捲動前多出 5 行:最舊的 5 列被擠掉,`max` 不變,但整批列的絕對位置都偏了 5。
        pane.state.lock().unwrap().output_on_scroll = vec![(4, 5)];

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(288));
        assert_eq!(history, 288);
        assert_eq!(lines, expected(6..=305), "歷史必須是連續的最新 288 列,不能有重複或缺列");
        assert_eq!(pane.offset(), 0);
    }

    #[tokio::test]
    async fn output_between_the_scroll_and_the_read_is_detected_by_the_page_content() {
        let (models, pane) = full_pane(300);
        // 第 4 次讀頁前多出 5 行(捲動之後、讀取之前):這頁讀到的是偏移後的內容。
        pane.state.lock().unwrap().output_on_read = vec![(4, 5)];

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(288));
        assert_eq!(history, 288);
        assert_eq!(lines, expected(6..=305));
    }

    #[tokio::test]
    async fn rows_that_scrolled_off_between_the_last_check_and_the_restore_are_read_again() {
        let (models, pane) = setup(300);
        // 還原捲動位置的那一刻多出 5 行新輸出(最後一次檢查之後):還原後再查一次 `max`,變大就補讀。
        pane.state.lock().unwrap().output_on_restore = 5;

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(outcome, HistoryOutcome::Loaded(293));
        assert_eq!(history, 293);
        assert_eq!(lines, expected(1..=305));
        assert_eq!(pane.offset(), 0);
    }

    #[tokio::test]
    async fn a_shifted_page_is_caught_by_the_overlap_before_reading_the_rest() {
        let (models, pane) = full_pane(2000);
        pane.state.lock().unwrap().output_on_read = vec![(4, 5)];

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Loaded(1988));
        // 第 4 頁就發現偏移而重來,不是等整輪(約 200 頁)讀完才靠最後的比對發現。
        let reads = pane.state.lock().unwrap().read_calls;
        assert!(reads < 300, "實際讀了 {reads} 頁");
    }

    #[tokio::test]
    async fn rows_pushed_out_after_the_last_page_are_caught_by_rereading_the_first_page() {
        let (models, pane) = full_pane(300);
        // 29 頁讀完、第 30 次讀取(重讀第一頁)前多出 5 行:只有內容比對看得出最舊的列被擠掉了。
        pane.state.lock().unwrap().output_on_read = vec![(30, 5)];

        ensure_history(pane.clone(), &models, TARGET).await;

        let (lines, history) = replayed(&models);
        assert_eq!(history, 288);
        assert_eq!(lines, expected(6..=305));
    }

    #[tokio::test(start_paused = true)]
    async fn a_herdr_that_is_unreachable_or_times_out_is_retried_after_a_short_backoff() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().info_error = Some(ScrollFailure::transient("herdr 逾時"));
        let first = ensure_history(pane.clone(), &models, TARGET).await;
        assert!(matches!(first, HistoryOutcome::Abandoned(Abandon::Herdr(_))), "{first:?}");
        pane.state.lock().unwrap().info_error = None;
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::BackingOff)
        );

        tokio::time::advance(Duration::from_secs(31)).await;

        assert_eq!(ensure_history(pane.clone(), &models, TARGET).await, HistoryOutcome::Loaded(288));
    }

    #[tokio::test(start_paused = true)]
    async fn a_herdr_that_cannot_do_this_backs_off_for_a_long_time() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().info_error = Some(ScrollFailure::permanent("unknown variant `pane.scroll`"));
        ensure_history(pane.clone(), &models, TARGET).await;
        pane.state.lock().unwrap().info_error = None;

        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::BackingOff)
        );
        tokio::time::advance(Duration::from_secs(300)).await;

        assert_eq!(ensure_history(pane.clone(), &models, TARGET).await, HistoryOutcome::Loaded(288));
    }

    #[tokio::test(start_paused = true)]
    async fn a_resize_during_the_read_is_retried_after_a_short_backoff() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().resize_at_read = Some(3);
        assert_eq!(ensure_history(pane.clone(), &models, TARGET).await, HistoryOutcome::Abandoned(Abandon::Resized));

        tokio::time::advance(Duration::from_secs(31)).await;

        assert!(!matches!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::BackingOff)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn pages_that_keep_not_parsing_back_off_longer_each_time_and_a_success_resets_it() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().bad_pages = true;
        // 第一次對不上:可能只是一時,30 秒後再試。
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::PageMismatch)
        );
        tokio::time::advance(Duration::from_secs(31)).await;
        // 連續第二次:確定對不上,退避 5 分鐘。
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::PageMismatch)
        );
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::BackingOff)
        );
        tokio::time::advance(Duration::from_secs(300)).await;
        pane.state.lock().unwrap().bad_pages = false;
        assert_eq!(ensure_history(pane.clone(), &models, TARGET).await, HistoryOutcome::Loaded(288));

        // 成功後清掉:之後又對不上,仍從 30 秒開始。
        {
            let mut state = pane.state.lock().unwrap();
            FakePane::append(&mut state, 20);
            state.bad_pages = true;
        }
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::PageMismatch)
        );
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::PageMismatch)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_read_backs_off_briefly() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().panic_at_read = Some(3);
        assert_eq!(ensure_history(pane.clone(), &models, TARGET).await, HistoryOutcome::Abandoned(Abandon::Aborted));
        wait_until_idle(&models).await;

        assert_eq!(
            ensure_history(pane.clone(), &models, TARGET).await,
            HistoryOutcome::Abandoned(Abandon::BackingOff)
        );
    }

    async fn wait_until_idle(models: &TerminalModels) {
        for _ in 0..400 {
            if models.history_phase(TARGET) == crate::terminal_model::HistoryPhase::Idle {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_panic_during_the_read_still_releases_the_gate_and_restores_the_scroll_position() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().offset = 4;
        pane.state.lock().unwrap().panic_at_read = Some(3);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;
        wait_until_idle(&models).await;

        assert_eq!(outcome, HistoryOutcome::Abandoned(Abandon::Aborted));
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle, "閘門不能卡住");
        assert_eq!(pane.offset(), 4, "捲動位置要還原");
        assert_eq!(models.feed(TARGET, COLUMNS, VIEWPORT, false, b"\x1b[1;1Hx"), Fed::Forward);
    }

    #[tokio::test]
    async fn a_pane_resized_during_the_read_discards_the_history() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().resize_at_read = Some(3);

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(outcome, HistoryOutcome::Abandoned(Abandon::Resized));
        assert_eq!(models.replay(TARGET).unwrap().summary.history_lines, 0);
        assert_eq!(models.replay(TARGET).unwrap().summary.width, 100);
    }

    #[tokio::test(start_paused = true)]
    async fn a_permanent_failure_backs_off_instead_of_paging_on_every_reconnect() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().bad_pages = true;
        let first = ensure_history(pane.clone(), &models, TARGET).await;
        assert_eq!(first, HistoryOutcome::Abandoned(Abandon::PageMismatch));
        let calls = pane.state.lock().unwrap().scroll_calls;
        pane.state.lock().unwrap().bad_pages = false;

        let second = ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(second, HistoryOutcome::Abandoned(Abandon::BackingOff));
        assert_eq!(pane.state.lock().unwrap().scroll_calls, calls, "退避期間不翻頁");

        tokio::time::advance(Duration::from_secs(600)).await;
        let third = ensure_history(pane.clone(), &models, TARGET).await;
        assert_eq!(third, HistoryOutcome::Loaded(288));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_restore_is_retried() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().restore_failures = 2;

        ensure_history(pane.clone(), &models, TARGET).await;

        assert_eq!(pane.offset(), 0);
        assert_eq!(pane.state.lock().unwrap().restore_attempts, 3);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn a_restore_that_never_succeeds_gives_up_after_a_bounded_number_of_tries() {
        let (models, pane) = setup(300);
        pane.state.lock().unwrap().restore_failures = usize::MAX;

        let outcome = ensure_history(pane.clone(), &models, TARGET).await;

        assert!(matches!(outcome, HistoryOutcome::Loaded(_)), "{outcome:?}");
        assert_eq!(pane.state.lock().unwrap().restore_attempts, 3);
        assert_eq!(models.history_phase(TARGET), crate::terminal_model::HistoryPhase::Idle);
    }
}

#[cfg(test)]
#[path = "scrollback_real_herdr_tests.rs"]
mod real_herdr_tests;
