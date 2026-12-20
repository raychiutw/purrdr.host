//! 背景工作的完成訊號(#354):主機服務有一批「事件進來、背景做完才有外部可見的結果」的工作
//! (觀察者處理狀態事件與定時檢查、送推播、做完一輪查用量、登入 Shell 的輸出與後代程序記錄、連線結束),
//! 做不做、做完沒有原本外面看不到,測試只好 sleep 猜。這裡是**唯一**的機制:每個服務一個 [`WorkSignal`],
//! 各模組在工作開始時 [`WorkSignal::begin`] 拿一個 [`Work`],正常做完呼叫 [`Work::finish`];一次性的完成點用 [`WorkSignal::mark`]。
//!
//! - **種類是列舉**([`WorkKind`]):編譯期防打錯;每種自己計「進行中」與「正常完成」,所以一種工作卡住(例如 herdr 掛住的定期檢查)
//!   不會拖住無關的等待。[`WorkKind::scope`] 列出一種工作派出去的子工作種類,`settled` 只看這個範圍。
//! - **完成與中止分開**:guard 預設在 drop 時記「中止」(任務被取消、panic、提早 return 沒走到 `finish`);只有 `finish()` 記「完成」。
//!   `reached`／`settled` 只數完成,中止另外記(`aborted`,出現在逾時的 panic 訊息裡)。
//! - **等待有期限**:`reached`／`settled` 最多等 [`WAIT_LIMIT`](120 秒,卡死保險,用真實時間,暫停時鐘的 runtime 也不會誤判),
//!   逾時 panic 並附種類與目前計數,不等 CI 的 timeout 才發現。
//!
//! 成本(正式程式也有):每個工作開始與結束各一次不爭用的 `Mutex` 更新;**只有在有人等待時**才多一次 `watch` 通知(沒有訂閱者時只是讀一個原子計數),
//! 所以登入 Shell 每個輸出分塊的成本是兩次 `Mutex` 與一次原子讀取。不放在 `cfg(test)` 後面:整合測試編的是正常的 library。
//!
//! 用法:先記下 `finished(kind)` 當基準,觸發之後 `settled(kind, 基準 + 預期次數)`,再斷言「沒有送出」。
//! 前提:要被等的子工作(`spawn`、`spawn_blocking`)必須**在派出前**由父工作 `begin`、再把 guard 搬進去,這樣父工作結束到子工作開始之間不會誤判為閒置。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

/// 一次等待的上限(卡死保險)。
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);

/// 背景工作的種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkKind {
    /// 觀察者處理一個 herdr 狀態事件(含訂閱成功的那一筆)。
    Event,
    /// 觀察者一輪定時檢查(卡住、仍在等你)。
    Check,
    /// 觀察者一輪 shell Pane 前景程序檢查。
    ShellCheck,
    /// 一則 Agent 狀態推播的送出。
    Push,
    /// 做完一輪的用量查詢。
    UsageRound,
    /// 用量通知的背景送出。
    UsageNotification,
    /// 登入 Shell 處理完一個輸出分塊。
    ShellOutput,
    /// 登入 Shell 記後代程序的一輪。
    ShellTrack,
    /// 一條 app 連線結束(`mark`)。
    ConnectionClosed,
}

impl WorkKind {
    /// 這種工作與它派出去的子工作:`settled` 要這些都沒有進行中的才算。
    pub fn scope(self) -> &'static [WorkKind] {
        use WorkKind::*;
        match self {
            Event => &[Event, Push, UsageRound, UsageNotification],
            Check | ShellCheck => &[Check, ShellCheck, Push],
            UsageRound => &[UsageRound, UsageNotification],
            Push => &[Push],
            UsageNotification => &[UsageNotification],
            ShellOutput => &[ShellOutput],
            ShellTrack => &[ShellTrack],
            ConnectionClosed => &[ConnectionClosed],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    in_flight: BTreeMap<WorkKind, usize>,
    finished: BTreeMap<WorkKind, u64>,
    aborted: BTreeMap<WorkKind, u64>,
}

impl State {
    fn finished(&self, kind: WorkKind) -> u64 {
        self.finished.get(&kind).copied().unwrap_or(0)
    }

    fn in_flight_in(&self, kinds: &[WorkKind]) -> usize {
        kinds.iter().map(|kind| self.in_flight.get(kind).copied().unwrap_or(0)).sum()
    }
}

#[derive(Debug)]
struct Inner {
    state: Mutex<State>,
    /// 只有有人等待時才遞增(並喚醒);沒有訂閱者時不做任何通知。
    version: watch::Sender<u64>,
}

/// 一個主機服務共用的完成訊號;`clone` 共用同一份。
#[derive(Debug, Clone)]
pub struct WorkSignal {
    inner: Arc<Inner>,
}

impl Default for WorkSignal {
    fn default() -> Self {
        WorkSignal {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                version: watch::channel(0).0,
            }),
        }
    }
}

/// 進行中的一份工作。**正常做完要呼叫 [`Work::finish`]**;沒呼叫就 drop(取消、panic、提早 return)算中止。
#[must_use = "guard 要一直拿到工作做完,再呼叫 finish()"]
#[derive(Debug)]
pub struct Work {
    signal: WorkSignal,
    kind: WorkKind,
    done: bool,
}

impl WorkSignal {
    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if self.inner.version.receiver_count() > 0 {
            self.inner.version.send_modify(|version| *version += 1);
        }
    }

    fn snapshot(&self) -> State {
        self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// 開始一份 `kind` 的工作。
    pub fn begin(&self, kind: WorkKind) -> Work {
        self.update(|state| *state.in_flight.entry(kind).or_default() += 1);
        Work {
            signal: self.clone(),
            kind,
            done: false,
        }
    }

    /// 記一筆 `kind` 的完成,不佔進行中(一次性的完成點,例如一條連線結束了)。
    pub fn mark(&self, kind: WorkKind) {
        self.update(|state| *state.finished.entry(kind).or_default() += 1);
    }

    /// `kind` 累計正常完成幾次。
    pub fn finished(&self, kind: WorkKind) -> u64 {
        self.snapshot().finished(kind)
    }

    /// `kind` 累計中止幾次(沒走到 `finish` 就結束)。
    pub fn aborted(&self, kind: WorkKind) -> u64 {
        self.snapshot().aborted.get(&kind).copied().unwrap_or(0)
    }

    /// `kind` 現在進行中的數量。
    pub fn in_flight(&self, kind: WorkKind) -> usize {
        self.snapshot().in_flight_in(&[kind])
    }

    /// 等 `kind` 累計正常完成至少 `at_least` 次。逾時([`WAIT_LIMIT`])panic。
    pub async fn reached(&self, kind: WorkKind, at_least: u64) {
        self.wait(kind, at_least, false).await;
    }

    /// 等 `kind` 累計正常完成至少 `at_least` 次、**而且** `kind.scope()` 裡沒有進行中的工作(含它派出去的子工作)。逾時 panic。
    pub async fn settled(&self, kind: WorkKind, at_least: u64) {
        self.wait(kind, at_least, true).await;
    }

    /// 等 `kind.scope()` 裡沒有進行中的工作(請求驅動的背景送出:派出動作在回覆之前,所以回覆之後等這個就夠)。
    pub async fn idle(&self, kind: WorkKind) {
        self.wait(kind, 0, true).await;
    }

    async fn wait(&self, kind: WorkKind, at_least: u64, quiet: bool) {
        // 先訂閱再檢查:檢查之後才發生的變動一定會讓 `changed()` 醒來。
        let mut receiver = self.inner.version.subscribe();
        let expired = Arc::new(AtomicBool::new(false));
        let _watchdog = Watchdog::start(self.inner.clone(), expired.clone());
        loop {
            let state = self.snapshot();
            if state.finished(kind) >= at_least && (!quiet || state.in_flight_in(kind.scope()) == 0) {
                return;
            }
            if expired.load(Ordering::SeqCst) {
                panic!(
                    "等 {kind:?} 超過 {WAIT_LIMIT:?}:要 {at_least} 次{},現在 finished={} aborted={} in_flight={}(範圍 {:?})",
                    if quiet { "且範圍內沒有進行中的工作" } else { "" },
                    state.finished(kind),
                    state.aborted.get(&kind).copied().unwrap_or(0),
                    state.in_flight_in(kind.scope()),
                    kind.scope(),
                );
            }
            receiver.changed().await.expect("sender 與 receiver 同在");
        }
    }
}

/// 真實時間的期限(不用 tokio 的計時器:暫停時鐘的 runtime 在背景工作進行時會把它瞬間推到期)。
struct Watchdog {
    cancelled: Arc<AtomicBool>,
    thread: std::thread::Thread,
}

impl Watchdog {
    fn start(inner: Arc<Inner>, expired: Arc<AtomicBool>) -> Watchdog {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + WAIT_LIMIT;
            while !flag.load(Ordering::SeqCst) {
                let now = std::time::Instant::now();
                if now >= deadline {
                    expired.store(true, Ordering::SeqCst);
                    inner.version.send_modify(|version| *version += 1);
                    return;
                }
                std::thread::park_timeout(deadline - now);
            }
        });
        Watchdog {
            cancelled,
            thread: handle.thread().clone(),
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

impl Work {
    /// 正常做完:記一筆完成。
    pub fn finish(mut self) {
        self.done = true;
        let kind = self.kind;
        self.signal.update(|state| {
            *state.in_flight.entry(kind).or_default() -= 1;
            *state.finished.entry(kind).or_default() += 1;
        });
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let kind = self.kind;
        self.signal.update(|state| {
            *state.in_flight.entry(kind).or_default() -= 1;
            *state.aborted.entry(kind).or_default() += 1;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn settled_waits_for_children_in_scope_and_ignores_unrelated_kinds() {
        let signal = WorkSignal::default();
        let parent = signal.begin(WorkKind::Event);
        let child = signal.begin(WorkKind::Push);
        let unrelated = signal.begin(WorkKind::ShellTrack);
        parent.finish();
        assert_eq!((signal.finished(WorkKind::Event), signal.in_flight(WorkKind::Push)), (1, 1));
        // 暫停時鐘:子工作還在,等待不會完成(決定性,不靠讓出幾次)。
        let waiting = tokio::time::timeout(Duration::from_secs(1), signal.settled(WorkKind::Event, 1)).await;
        assert!(waiting.is_err(), "子工作還在,不算 settled");
        child.finish();
        // 無關種類(ShellTrack)還在進行,不拖住 Event 的等待。
        signal.settled(WorkKind::Event, 1).await;
        unrelated.finish();
    }

    #[tokio::test]
    async fn dropping_a_guard_without_finish_counts_as_aborted_not_finished() {
        let signal = WorkSignal::default();
        drop(signal.begin(WorkKind::Push));
        let task = tokio::spawn({
            let work = signal.begin(WorkKind::Push);
            async move {
                let _work = work;
                std::future::pending::<()>().await
            }
        });
        task.abort();
        let _ = task.await;
        assert_eq!(
            (
                signal.finished(WorkKind::Push),
                signal.aborted(WorkKind::Push),
                signal.in_flight(WorkKind::Push)
            ),
            (0, 2, 0)
        );
    }

    #[tokio::test]
    async fn mark_counts_without_holding_in_flight() {
        let signal = WorkSignal::default();
        signal.mark(WorkKind::ConnectionClosed);
        signal.reached(WorkKind::ConnectionClosed, 1).await;
        assert_eq!(signal.in_flight(WorkKind::ConnectionClosed), 0);
    }
}
