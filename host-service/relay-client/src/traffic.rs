//! 一條連線收送了多少;量的是 WebSocket 訊息的內容,由實際讀寫的工作計數。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// 從連上開始到讀取時,收到與送出的位元組數。
///
/// 四種連線都量 WebSocket 訊息的內容。經中繼時是端對端加密之後的密文(含握手與中繼服務的通知);
/// 這台電腦、SSH 與 HTTPS 是協定訊息(JSON)本身,在 SSH 或 TLS 加密之前。都沒有壓縮,SSH 自己設定的壓縮不反映在這裡。
/// 不含 WebSocket 的標頭、升級請求、ping 與關閉通知,也不含 TLS、SSH、TCP/IP 的額外位元組。
/// 經中繼時,端對端的 ping、pong、收到確認與道別也是密文訊息,算在內,所以閒置時也會慢慢增加。
/// 以整則訊息計:斷線時只傳了一部分的那一則不算。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Traffic {
    pub received: u64,
    pub sent: u64,
}

/// 讀一條連線的收送量;連線放掉之後仍讀得到最後的數字。複製出來的是同一條連線的。
#[derive(Debug, Clone)]
pub struct TrafficMeter(pub(crate) TrafficCounter);

impl TrafficMeter {
    /// 到現在為止的數字;只會增加。
    pub fn read(&self) -> Traffic {
        self.0.read()
    }
}

/// 通道把收送的位元組記在這裡;複製出來的是同一個。
#[derive(Debug, Clone, Default)]
pub struct TrafficCounter(Arc<Counts>);

#[derive(Debug, Default)]
struct Counts {
    received: AtomicU64,
    sent: AtomicU64,
}

impl TrafficCounter {
    /// 收到一則訊息,不論之後有沒有人處理。
    pub fn received(&self, bytes: usize) {
        self.0.received.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// 一則訊息寫出去了;還在排隊的不算。
    pub fn sent(&self, bytes: usize) {
        self.0.sent.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub(crate) fn read(&self) -> Traffic {
        Traffic {
            received: self.0.received.load(Ordering::Relaxed),
            sent: self.0.sent.load(Ordering::Relaxed),
        }
    }
}
