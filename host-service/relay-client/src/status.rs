//! 連線現在的狀態,與它的變化。

use std::sync::Arc;

use tokio::sync::watch;

use crate::error::Error;

/// 與主機的連線現在怎麼樣。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Connected,
    /// 斷了,正在自動重連;原因隨每次嘗試更新。
    Reconnecting(Error),
    /// 不會再自動重連;要用的話重新連線,或依原因處理(例如重新配對)。
    Ended(Error),
}

/// 連線狀態的變化。
pub struct ConnectionStatuses {
    now: watch::Receiver<Option<ConnectionStatus>>,
    told: Option<ConnectionStatus>,
}

impl ConnectionStatuses {
    /// 先是現在的狀態,之後有變才再給,中間來不及看的略過;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<ConnectionStatus> {
        if matches!(self.told, Some(ConnectionStatus::Ended(_))) {
            return None;
        }
        let told = self.told;
        self.told = *self.now.wait_for(|now| *now != told).await.ok()?;
        self.told
    }
}

/// 連線自己記的狀態;`None` 是放掉了。
#[derive(Clone)]
pub(crate) struct Trouble(Arc<watch::Sender<Option<ConnectionStatus>>>);

impl Default for Trouble {
    fn default() -> Self {
        Trouble(Arc::new(watch::Sender::new(Some(ConnectionStatus::Connected))))
    }
}

impl Trouble {
    pub(crate) fn set(&self, status: ConnectionStatus) {
        self.0.send_replace(Some(status));
    }

    /// 不會再有變化;說過為什麼結束的留著。
    pub(crate) fn over(&self) {
        self.0.send_if_modified(|status| {
            let ended = matches!(status, Some(ConnectionStatus::Ended(_)));
            if !ended {
                *status = None;
            }
            !ended
        });
    }

    /// 現在為什麼連不上;連著時是空的,再也連不上時留著最後的原因。
    pub(crate) fn get(&self) -> Option<Error> {
        match *self.0.borrow() {
            Some(ConnectionStatus::Reconnecting(reason) | ConnectionStatus::Ended(reason)) => Some(reason),
            Some(ConnectionStatus::Connected) | None => None,
        }
    }

    pub(crate) fn statuses(&self) -> ConnectionStatuses {
        ConnectionStatuses {
            now: self.0.subscribe(),
            told: None,
        }
    }
}
