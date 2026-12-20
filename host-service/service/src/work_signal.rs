//! 背景工作的完成訊號(#354):主機服務有一批「事件進來、背景做完才有外部可見的結果」的工作
//! (觀察者處理狀態事件與定時檢查、送推播、做完一輪查用量、登入 Shell 的輸出與後代程序記錄、連線結束),
//! 做不做、做完沒有原本外面看不到,測試只好 sleep 猜。這裡是**唯一**的機制:每個服務一個 [`WorkSignal`],
//! 各模組在工作開始時 [`WorkSignal::begin`] 拿一個 [`Work`],工作做完(guard drop)才記一筆完成;一次性的完成點用 [`WorkSignal::mark`]。
//!
//! - `in_flight`:現在做到一半的工作數。派出去的子工作(spawn 的推播、`spawn_blocking`)在**派出前**由父工作先 `begin` 再把 guard 搬進去,
//!   所以父工作結束到子工作開始之間 `in_flight` 不會誤歸零。
//! - `finished(kind)`:某種工作累計完成幾次(`kind` 是呼叫端寫死的字串常數)。
//!
//! 測試的用法:先記下 `finished(kind)` 當基準,觸發之後 `settled(kind, 基準 + 預期次數)` 等「該種工作已完成那麼多次、而且沒有進行中的工作」,
//! 再斷言「沒有送出」。產品行為不變:只多兩個計數與一個 `watch` 通知,沒有人訂閱時只是更新記憶體裡的數字。
//! 不放在 `cfg(test)` 後面:整合測試編的是正常的 library;這個成本(每個工作兩次原子更新)與服務其餘部分相比可忽略。

use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::sync::watch;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    in_flight: usize,
    finished: BTreeMap<&'static str, u64>,
}

/// 一個主機服務共用的完成訊號;`clone` 共用同一份。
#[derive(Debug, Clone)]
pub struct WorkSignal {
    state: Arc<watch::Sender<State>>,
}

impl Default for WorkSignal {
    fn default() -> Self {
        WorkSignal {
            state: Arc::new(watch::channel(State::default()).0),
        }
    }
}

/// 進行中的一份工作;drop 時記一筆 `kind` 的完成。
#[must_use = "guard 要一直拿到工作做完(drop 才算完成)"]
#[derive(Debug)]
pub struct Work {
    signal: WorkSignal,
    kind: &'static str,
}

impl WorkSignal {
    /// 開始一份 `kind` 的工作;回傳的 guard drop 時才算完成。
    pub fn begin(&self, kind: &'static str) -> Work {
        self.state.send_modify(|state| state.in_flight += 1);
        Work { signal: self.clone(), kind }
    }

    /// 記一筆 `kind` 的完成,不佔 `in_flight`(一次性的完成點,例如一條連線結束了)。
    pub fn mark(&self, kind: &'static str) {
        self.state.send_modify(|state| *state.finished.entry(kind).or_default() += 1);
    }

    /// `kind` 累計完成幾次。
    pub fn finished(&self, kind: &'static str) -> u64 {
        self.state.borrow().finished.get(kind).copied().unwrap_or(0)
    }

    /// 現在進行中的工作數。
    pub fn in_flight(&self) -> usize {
        self.state.borrow().in_flight
    }

    /// 等 `kind` 累計完成至少 `at_least` 次。
    pub async fn reached(&self, kind: &'static str, at_least: u64) {
        self.wait(|state| state.finished.get(kind).copied().unwrap_or(0) >= at_least).await;
    }

    /// 等 `kind` 累計完成至少 `at_least` 次、**而且**沒有進行中的工作(含它派出去的子工作)。
    pub async fn settled(&self, kind: &'static str, at_least: u64) {
        self.wait(|state| state.in_flight == 0 && state.finished.get(kind).copied().unwrap_or(0) >= at_least)
            .await;
    }

    async fn wait(&self, condition: impl Fn(&State) -> bool) {
        let mut receiver = self.state.subscribe();
        receiver
            .wait_for(|state| condition(state))
            .await
            .expect("WorkSignal 的 sender 與 receiver 同在");
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let kind = self.kind;
        self.signal.state.send_modify(|state| {
            state.in_flight -= 1;
            *state.finished.entry(kind).or_default() += 1;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settled_waits_for_every_started_work_and_the_count() {
        let signal = WorkSignal::default();
        let parent = signal.begin("event");
        let child = signal.begin("push");
        drop(parent);
        assert_eq!((signal.finished("event"), signal.in_flight()), (1, 1), "子工作還在,不算 settled");
        let waiting = tokio::spawn({
            let signal = signal.clone();
            async move { signal.settled("event", 1).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(child);
        waiting.await.unwrap();
        assert_eq!(signal.finished("push"), 1);
    }

    #[tokio::test]
    async fn mark_counts_without_holding_in_flight() {
        let signal = WorkSignal::default();
        signal.mark("closed");
        signal.reached("closed", 1).await;
        assert_eq!(signal.in_flight(), 0);
    }
}
