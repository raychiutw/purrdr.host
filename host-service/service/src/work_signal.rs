//! 背景工作的完成訊號(#354):主機服務有一批「事件進來、背景做完才有外部可見的結果」的工作
//! (觀察者處理狀態事件與定時檢查、送推播、做完一輪查用量、登入 Shell 的輸出與後代程序記錄、連線結束),
//! 做不做、做完沒有原本外面看不到,測試只好 sleep 猜。這裡是**唯一**的機制:每個服務一個 [`WorkSignal`],
//! 各模組在工作開始時 [`WorkSignal::begin`] 拿一個 [`Work`],正常做完呼叫 [`Work::finish`];一次性的完成點用 [`WorkSignal::mark`]。
//!
//! - **種類是列舉**([`WorkKind`]):編譯期防打錯;每種自己計「進行中」與「正常完成」,所以一種工作卡住(例如 herdr 掛住的定期檢查)
//!   不會拖住無關的等待。**子工作由父工作的 guard 衍生**([`Work::child`]):子工作的「進行中」記在父工作的根種類底下,
//!   所以 `settled(根種類)` 一定等得到它,不靠任何手寫的「範圍表」(忘了登記就會提早放行的那種)。
//! - **完成與中止分開**:guard 預設在 drop 時記「中止」(任務被取消、panic、提早 return 沒走到 `finish`);只有 `finish()` 記「完成」。
//!   `reached`／`settled` 只數完成,中止另外記(`aborted`,出現在逾時的 panic 訊息裡)。
//! - **等待有期限**:`reached`／`settled` 最多等 [`WAIT_LIMIT`](120 秒,卡死保險,用真實時間,暫停時鐘的 runtime 也不會誤判),
//!   逾時 panic 並附種類與目前計數,不等 CI 的 timeout 才發現。
//!
//! 成本(正式程式也有):每個工作開始與結束各一次不爭用的 `Mutex` 更新;**只有在有人等待時**才多一次 `watch` 通知(沒有訂閱者時只是讀一個原子計數),
//! 所以登入 Shell 每個輸出分塊的成本是兩次 `Mutex` 與一次原子讀取。不放在 `cfg(test)` 後面:整合測試編的是正常的 library。
//!
//! 用法:先記下 `finished(kind)` 當基準,觸發之後 `settled(kind, 基準 + 預期次數)`,再斷言「沒有送出」。
//! 前提:要被等的子工作(`spawn`、`spawn_blocking`)必須**在派出前**由父工作 `child` 出來、再把 guard 搬進去,這樣父工作結束到子工作開始之間不會誤判為閒置。
//! 沒有父工作可衍生的(請求驅動的背景送出)自己 `begin` 成根。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

/// 一次等待的上限(卡死保險)。
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);

/// 完成次數的標籤(讀取端用):每個 [`RootKind`]、[`ChildKind`]、[`MarkKind`] **各對應自己獨有的一個**(一對一、不共用),
/// 所以 `finished`／`aborted`／`reached` 讀到的數字永遠只屬於那一種工作,不會把根與子的次數加在一起。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkKind {
    Event,
    Check,
    ShellCheck,
    Push,
    UsageRound,
    /// 由用量查詢衍生的用量通知([`ChildKind::UsageNotification`])。
    UsageNotification,
    /// 請求直接觸發的用量通知([`RootKind::RequestedUsageNotification`])。
    RequestedUsageNotification,
    ShellOutput,
    ShellTrack,
    QueuedPrompt,
    ConnectionClosed,
    HerdrLine,
    SnapshotRequest,
}

/// **根工作**:只有它能用 [`WorkSignal::begin`] 開始,也只有它能被 `settled`／`idle` 等。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RootKind {
    /// 觀察者處理一個 herdr 狀態事件(含訂閱成功的那一筆);事件追蹤端產生事件時開始。
    Event,
    /// 觀察者一輪定時檢查(卡住、仍在等你)。
    Check,
    /// 觀察者一輪 shell Pane 前景程序檢查。
    ShellCheck,
    /// 登入 Shell 處理完一個輸出分塊。
    ShellOutput,
    /// 登入 Shell 記後代程序的一輪。
    ShellTrack,
    /// **既是根也是子的種類**(用量通知):由「做完一輪的用量查詢」衍生時是 [`ChildKind::UsageNotification`](算在那一輪的根底下),
    /// 由請求(app 問方案用量)直接觸發時沒有父工作,就以這個根開始。
    /// 兩者的完成與中止次數**各有自己的標籤**(`WorkKind::UsageNotification`／`WorkKind::RequestedUsageNotification`),不會加總;
    /// 請求驅動的測試等 `idle(RootKind::RequestedUsageNotification)`。
    RequestedUsageNotification,
}

/// **子工作**:只能由父工作的 [`Work::child`] 產生(`WorkSignal::begin` 不收它),所以漏掉衍生會編譯失敗。
/// 「進行中」記在父工作的根底下。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChildKind {
    /// 一則 Agent 狀態推播的送出。
    Push,
    /// 做完一輪的用量查詢。
    UsageRound,
    /// 用量通知的背景送出(由用量查詢衍生的那一種)。
    UsageNotification,
    /// 送出 Send When Done 佇列的一則,含排順位的等待。
    QueuedPrompt,
}

/// 一次性的完成點(不佔進行中,只記次數)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MarkKind {
    /// 一條 app 連線結束。
    ConnectionClosed,
    /// 事件追蹤端讀完並處理完 herdr 訂閱的一行;測試拿它對 FakeHerdr 送出的行數,兩邊都是「行」。
    HerdrLine,
    /// 有呼叫者要 snapshot、已經排進某一次讀取(測試用它取代「排程順序剛好如此」的假設)。
    SnapshotRequest,
}

impl From<RootKind> for WorkKind {
    fn from(kind: RootKind) -> WorkKind {
        match kind {
            RootKind::Event => WorkKind::Event,
            RootKind::Check => WorkKind::Check,
            RootKind::ShellCheck => WorkKind::ShellCheck,
            RootKind::ShellOutput => WorkKind::ShellOutput,
            RootKind::ShellTrack => WorkKind::ShellTrack,
            RootKind::RequestedUsageNotification => WorkKind::RequestedUsageNotification,
        }
    }
}

impl From<ChildKind> for WorkKind {
    fn from(kind: ChildKind) -> WorkKind {
        match kind {
            ChildKind::Push => WorkKind::Push,
            ChildKind::UsageRound => WorkKind::UsageRound,
            ChildKind::UsageNotification => WorkKind::UsageNotification,
            ChildKind::QueuedPrompt => WorkKind::QueuedPrompt,
        }
    }
}

impl From<MarkKind> for WorkKind {
    fn from(kind: MarkKind) -> WorkKind {
        match kind {
            MarkKind::ConnectionClosed => WorkKind::ConnectionClosed,
            MarkKind::HerdrLine => WorkKind::HerdrLine,
            MarkKind::SnapshotRequest => WorkKind::SnapshotRequest,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    /// 依**根種類**計:根工作與它衍生的所有子工作。
    in_flight: BTreeMap<RootKind, usize>,
    finished: BTreeMap<WorkKind, u64>,
    /// 依工作自己的種類計。
    aborted: BTreeMap<WorkKind, u64>,
    /// 依根種類計:根工作或它的任何子工作中止。
    aborted_under_root: BTreeMap<RootKind, u64>,
}

impl State {
    fn finished(&self, kind: WorkKind) -> u64 {
        self.finished.get(&kind).copied().unwrap_or(0)
    }

    fn in_flight_under(&self, root: RootKind) -> usize {
        self.in_flight.get(&root).copied().unwrap_or(0)
    }

    fn aborted(&self, kind: WorkKind) -> u64 {
        self.aborted.get(&kind).copied().unwrap_or(0)
    }

    fn aborted_under(&self, root: RootKind) -> u64 {
        self.aborted_under_root.get(&root).copied().unwrap_or(0)
    }

    fn describe(&self, label: WorkKind, root: Option<RootKind>, at_least: u64) -> String {
        format!(
            "目標 {at_least} 次;現在 finished={} aborted={} 根底下 aborted={} in_flight={}",
            self.finished(label),
            self.aborted(label),
            root.map_or(0, |root| self.aborted_under(root)),
            root.map_or(0, |root| self.in_flight_under(root)),
        )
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
    /// 這份工作屬於哪個根(根工作自己是自己)。
    root: RootKind,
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

    /// 開始一份**根**工作。子工作沒有這個入口,只能經 [`Work::child`](編譯期保證):
    ///
    /// ```compile_fail
    /// use purrdr_host_service::work_signal::{ChildKind, WorkSignal};
    /// let signal = WorkSignal::default();
    /// let _ = signal.begin(ChildKind::Push); // 子種類不能自己當根開始
    /// ```
    pub fn begin(&self, kind: RootKind) -> Work {
        self.start(kind.into(), kind)
    }

    fn start(&self, kind: WorkKind, root: RootKind) -> Work {
        self.update(|state| *state.in_flight.entry(root).or_default() += 1);
        Work {
            signal: self.clone(),
            kind,
            root,
            done: false,
        }
    }

    /// 記一筆 `kind` 的完成,不佔進行中(一次性的完成點,例如一條連線結束了)。
    pub fn mark(&self, kind: MarkKind) {
        self.update(|state| *state.finished.entry(kind.into()).or_default() += 1);
    }

    /// `kind` 累計正常完成幾次。
    pub fn finished(&self, kind: impl Into<WorkKind>) -> u64 {
        self.snapshot().finished(kind.into())
    }

    /// `kind` 累計中止幾次(沒走到 `finish` 就結束)。
    pub fn aborted(&self, kind: impl Into<WorkKind>) -> u64 {
        self.snapshot().aborted(kind.into())
    }

    /// 以 `root` 為根的工作(含衍生的子工作)現在進行中的數量。
    pub fn in_flight(&self, root: RootKind) -> usize {
        self.snapshot().in_flight_under(root)
    }

    /// 等 `kind` 累計正常完成至少 `at_least` 次。逾時([`WAIT_LIMIT`])panic。
    pub async fn reached(&self, kind: impl Into<WorkKind>, at_least: u64) {
        self.wait(kind.into(), None, at_least).await;
    }

    /// 等 `kind` 累計正常完成至少 `at_least` 次、**而且**以 `kind` 為根的工作(含衍生的子工作)都沒有進行中的。逾時 panic。
    pub async fn settled(&self, root: RootKind, at_least: u64) {
        self.wait(root.into(), Some(root), at_least).await;
    }

    /// 等以 `kind` 為根的工作都沒有進行中的(請求驅動的背景送出:派出動作在回覆之前,所以回覆之後等這個就夠)。
    pub async fn idle(&self, root: RootKind) {
        self.wait(root.into(), Some(root), 0).await;
    }

    /// `root` 有值時是 settled／idle(根底下也要沒有進行中的)。
    async fn wait(&self, kind: WorkKind, root: Option<RootKind>, at_least: u64) {
        // 先訂閱再檢查:檢查之後才發生的變動一定會讓 `changed()` 醒來。
        let mut receiver = self.inner.version.subscribe();
        let expired = Arc::new(AtomicBool::new(false));
        let _watchdog = Watchdog::start(self.inner.clone(), expired.clone());
        // 等待期間被等的工作中止(任務被取消、panic、提早 return)就不會再完成:立刻 panic,不等 120 秒。
        let started = self.snapshot();
        let (aborted_before, aborted_under_before) = (started.aborted(kind), root.map_or(0, |root| started.aborted_under(root)));
        loop {
            let state = self.snapshot();
            let aborted = state.aborted(kind) - aborted_before;
            let aborted_under = root.map_or(0, |root| state.aborted_under(root)) - aborted_under_before;
            if aborted > 0 || aborted_under > 0 {
                panic!(
                    "等 {kind:?} 的期間有工作中止(沒走到 finish):自己中止 {aborted} 次、根底下共 {aborted_under} 次;{}",
                    state.describe(kind, root, at_least),
                );
            }
            if state.finished(kind) >= at_least && root.is_none_or(|root| state.in_flight_under(root) == 0) {
                return;
            }
            if expired.load(Ordering::SeqCst) {
                panic!(
                    "等 {kind:?} 超過 {WAIT_LIMIT:?}:要 {at_least} 次{};{}",
                    if root.is_some() { "且根底下沒有進行中的工作" } else { "" },
                    state.describe(kind, root, at_least),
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
    /// 從這份工作衍生一份 `kind` 的子工作:它的「進行中」記在這份工作的根底下,等根的人一定等得到它。
    /// 要在父工作還沒結束、子工作派出去之前呼叫,再把回傳的 guard 搬進子工作。
    pub fn child(&self, kind: ChildKind) -> Work {
        self.signal.start(kind.into(), self.root)
    }

    /// 正常做完:記一筆完成。
    pub fn finish(mut self) {
        self.done = true;
        let (kind, root) = (self.kind, self.root);
        self.signal.update(|state| {
            *state.in_flight.entry(root).or_default() -= 1;
            *state.finished.entry(kind).or_default() += 1;
        });
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let (kind, root) = (self.kind, self.root);
        self.signal.update(|state| {
            *state.in_flight.entry(root).or_default() -= 1;
            *state.aborted.entry(kind).or_default() += 1;
            *state.aborted_under_root.entry(root).or_default() += 1;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn settled_waits_for_derived_children_and_ignores_other_roots() {
        let signal = WorkSignal::default();
        let parent = signal.begin(RootKind::Event);
        let child = parent.child(ChildKind::Push);
        let unrelated = signal.begin(RootKind::ShellTrack);
        parent.finish();
        assert_eq!((signal.finished(RootKind::Event), signal.in_flight(RootKind::Event)), (1, 1));
        // 暫停時鐘:子工作還在,等待不會完成(決定性,不靠讓出幾次)。
        let waiting = tokio::time::timeout(Duration::from_secs(1), signal.settled(RootKind::Event, 1)).await;
        assert!(waiting.is_err(), "子工作還在,不算 settled");
        child.finish();
        // 別的根(ShellTrack)還在進行,不拖住 Event 的等待。
        signal.settled(RootKind::Event, 1).await;
        assert_eq!(signal.finished(ChildKind::Push), 1);
        unrelated.finish();
    }

    /// 結構保證的對照:衍生的子工作被等得到;自己 `begin` 的(忘了衍生)是另一個根,`settled(父)` 看不到它。
    /// 所以呼叫端有父工作時一律 `child`,不是登記範圍表。
    #[tokio::test(start_paused = true)]
    async fn a_child_not_derived_from_the_parent_is_invisible_to_the_parents_wait() {
        let signal = WorkSignal::default();
        let parent = signal.begin(RootKind::Event);
        let forgotten = signal.begin(RootKind::RequestedUsageNotification);
        parent.finish();
        signal.settled(RootKind::Event, 1).await;
        assert_eq!(signal.in_flight(RootKind::RequestedUsageNotification), 1);
        forgotten.finish();
    }

    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "有工作中止")]
    async fn a_wait_panics_at_once_when_the_awaited_work_aborts() {
        let signal = WorkSignal::default();
        let parent = signal.begin(RootKind::Event);
        let child = parent.child(ChildKind::Push);
        parent.finish();
        let waiting = signal.settled(RootKind::Event, 1);
        tokio::pin!(waiting);
        // 先讓等待者進入等待,再中止子工作(drop 沒 finish):等待者要立刻 panic,不等 120 秒。
        let _ = tokio::time::timeout(Duration::from_millis(1), &mut waiting).await;
        drop(child);
        waiting.await;
    }

    #[tokio::test]
    async fn dropping_a_guard_without_finish_counts_as_aborted_not_finished() {
        let signal = WorkSignal::default();
        drop(signal.begin(RootKind::RequestedUsageNotification));
        let task = tokio::spawn({
            let work = signal.begin(RootKind::RequestedUsageNotification);
            async move {
                let _work = work;
                std::future::pending::<()>().await
            }
        });
        task.abort();
        let _ = task.await;
        assert_eq!(
            (
                signal.finished(ChildKind::Push),
                signal.aborted(RootKind::RequestedUsageNotification),
                signal.in_flight(RootKind::RequestedUsageNotification)
            ),
            (0, 2, 0)
        );
    }

    /// 同一種工作可以是根也可以是子(用量通知):兩種各有自己的標籤,次數不會加在一起。
    #[tokio::test]
    async fn a_kind_that_is_both_root_and_child_keeps_separate_counts() {
        let signal = WorkSignal::default();
        signal.begin(RootKind::RequestedUsageNotification).finish();
        let round = signal.begin(RootKind::Event);
        round.child(ChildKind::UsageNotification).finish();
        round.finish();
        assert_eq!(signal.finished(RootKind::RequestedUsageNotification), 1);
        assert_eq!(signal.finished(ChildKind::UsageNotification), 1);
        signal.reached(RootKind::RequestedUsageNotification, 1).await;
    }

    #[tokio::test]
    async fn mark_counts_without_holding_in_flight() {
        let signal = WorkSignal::default();
        signal.mark(MarkKind::ConnectionClosed);
        signal.reached(MarkKind::ConnectionClosed, 1).await;
        assert_eq!(signal.finished(MarkKind::ConnectionClosed), 1);
    }
}
