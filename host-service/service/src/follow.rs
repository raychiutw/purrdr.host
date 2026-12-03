//! 兩條通道(`transcript.follow`、`conversation.open`)共用的跟讀核心:定期檢查、推送、結束時停止。
//! 兩條通道只差每次檢查讀什麼、推什麼格式。

use std::time::Duration;

use crate::http::blocking;
use crate::protocol::{ServerMessage, TranscriptStreamEnd};
use crate::subscription_queue::SubscriptionQueue;
use crate::transcript::TranscriptFailure;

/// 追蹤中的對話紀錄多久檢查一次(主機本機的檔案大小，不經 herdr)。
pub(crate) const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);

/// 一次檢查的結果。
pub(crate) enum Check {
    /// 沒有要推送的訊息;`caught_up` 為 false 表示後面還有，立刻再讀。
    Quiet {
        caught_up: bool,
    },
    Push {
        message: ServerMessage,
        caught_up: bool,
    },
    /// 推送後停止。
    Finished(ServerMessage),
}

/// 一條串流的讀取端:每次檢查在 blocking 執行緒跑,狀態留在自己身上。
pub(crate) trait Source: Send + 'static {
    fn check(&mut self) -> Check;
}

/// 定期檢查並推送。app 跟不上時等這條串流有空間才讀下一段:內容留在磁碟上，從游標接著讀，不缺也不佔記憶體。
pub(crate) async fn run<S: Source>(mut source: S, queue: SubscriptionQueue) {
    let mut caught_up = true;
    loop {
        if caught_up {
            tokio::time::sleep(FOLLOW_INTERVAL).await;
        }
        let (check, returned) = blocking(move || {
            let check = source.check();
            (check, source)
        })
        .await;
        source = returned;
        match check {
            Check::Quiet { caught_up: next } => caught_up = next,
            Check::Push { message, caught_up: next } => {
                caught_up = next;
                queue.send(&message).await;
            }
            Check::Finished(message) => {
                queue.send(&message).await;
                return;
            }
        }
    }
}

/// 讀不到對話紀錄時,串流結束的原因。
pub(crate) fn end_reason(failure: &TranscriptFailure) -> TranscriptStreamEnd {
    match failure {
        TranscriptFailure::Absent => TranscriptStreamEnd::Absent,
        _ => TranscriptStreamEnd::Unreadable,
    }
}
