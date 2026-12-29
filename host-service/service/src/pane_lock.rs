//! 同一 Pane 的寫入依收到順序一個接一個做完，整串按鍵不被其他寫入插入;不同 Pane 互不等待。app 的請求與 Send When Done 佇列都排。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

/// 全主機共用：每個 Pane 最後一個排隊的寫入。
#[derive(Clone, Default)]
pub(crate) struct PaneLocks {
    tails: Arc<Mutex<HashMap<String, oneshot::Receiver<()>>>>,
}

/// 一次寫入在 Pane 上的順位;drop 時輪到下一個。
pub(crate) struct PaneTurn {
    previous: Option<oneshot::Receiver<()>>,
    _finished: oneshot::Sender<()>,
}

impl PaneLocks {
    /// 立刻排到這個 Pane 的最後(順序以呼叫順序為準)。
    pub fn enqueue(&self, pane_id: &str) -> PaneTurn {
        let (finished, next) = oneshot::channel();
        let mut tails = self.tails.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // 已做完的寫入不必留著，表格只剩還在進行或排隊的 Pane。
        tails.retain(|_, tail| !matches!(tail.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        let previous = tails.insert(pane_id.to_owned(), next);
        PaneTurn { previous, _finished: finished }
    }
}

impl PaneTurn {
    /// 等前一個寫入做完(或被中止);回報有沒有真的等到。
    pub async fn wait(&mut self) -> bool {
        let Some(mut previous) = self.previous.take() else { return false };
        if !matches!(previous.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return false;
        }
        let _ = previous.await;
        true
    }
}
