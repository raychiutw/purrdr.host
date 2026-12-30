//! 同一 Pane 的寫入依收到順序一個接一個做完，整串按鍵不被其他寫入插入;不同 Pane 互不等待。app 的請求與 Send When Done 佇列都排。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

/// 全主機共用：每個 Pane 最後一個排隊的寫入。
#[derive(Clone, Default)]
pub(crate) struct PaneLocks {
    tails: Arc<Mutex<HashMap<String, Ahead>>>,
}

/// 排在前面的那一個。它還沒輪到就放棄時，交出它自己在等的那一個。
struct Ahead(oneshot::Receiver<Option<Ahead>>);

impl Ahead {
    /// 還沒做完;放棄了的換成它前面那一個再看。
    fn is_pending(&mut self) -> bool {
        loop {
            match self.0.try_recv() {
                Ok(Some(earlier)) => *self = earlier,
                Ok(None) | Err(oneshot::error::TryRecvError::Closed) => return false,
                Err(oneshot::error::TryRecvError::Empty) => return true,
            }
        }
    }
}

/// 一次寫入在 Pane 上的順位;drop 時輪到下一個，還沒輪到就 drop 的，下一個改等前面那一個。
pub(crate) struct PaneTurn {
    ahead: Option<Ahead>,
    finished: Option<oneshot::Sender<Option<Ahead>>>,
}

impl PaneLocks {
    /// 立刻排到這個 Pane 的最後(順序以呼叫順序為準)。
    pub fn enqueue(&self, pane_id: &str) -> PaneTurn {
        let (finished, next) = oneshot::channel();
        let mut tails = self.tails.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // 已做完的寫入不必留著，表格只剩還在進行或排隊的 Pane。
        tails.retain(|_, tail| tail.is_pending());
        let ahead = tails.insert(pane_id.to_owned(), Ahead(next));
        PaneTurn {
            ahead,
            finished: Some(finished),
        }
    }
}

impl PaneTurn {
    /// 等排在前面的都做完或放棄;回報有沒有真的等到。等到一半取消時順位還在。
    pub async fn wait(&mut self) -> bool {
        let mut has_waited = false;
        while let Some(ahead) = &mut self.ahead {
            if !ahead.is_pending() {
                self.ahead = None;
                break;
            }
            has_waited = true;
            self.ahead = (&mut ahead.0).await.ok().flatten();
        }
        has_waited
    }
}

impl Drop for PaneTurn {
    fn drop(&mut self) {
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(self.ahead.take());
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::PaneLocks;

    #[tokio::test]
    async fn one_that_gives_up_before_its_turn_does_not_let_the_next_one_in() {
        let locks = PaneLocks::default();
        let mut first = locks.enqueue("p");
        assert!(!first.wait().await);
        let mut second = locks.enqueue("p");
        let mut third = locks.enqueue("p");
        assert_eq!(second.wait().now_or_never(), None);
        assert_eq!(third.wait().now_or_never(), None);

        drop(second);
        assert_eq!(third.wait().now_or_never(), None, "第一個還在做");
        drop(third);
        let mut fourth = locks.enqueue("p");
        assert_eq!(fourth.wait().now_or_never(), None, "第一個還在做");
        assert!(!locks.enqueue("other").wait().await);

        drop(first);
        assert!(!fourth.wait().await, "前面都做完了");
    }

    #[tokio::test]
    async fn whoever_waited_for_an_earlier_one_knows_it() {
        let locks = PaneLocks::default();
        let first = locks.enqueue("p");
        let second = locks.enqueue("p");
        let mut third = locks.enqueue("p");
        let waiting = tokio::spawn(async move { third.wait().await });
        tokio::task::yield_now().await;
        drop(second);
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(first);
        assert!(waiting.await.unwrap());
    }
}
