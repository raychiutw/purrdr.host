//! 兩條通道(`transcript.follow`、`conversation.open`)共用的跟讀核心:定期檢查、推送、結束時停止。
//! 兩條通道只差每次檢查讀什麼、推什麼格式。

use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};

use crate::http::blocking;
use crate::protocol::{ServerMessage, TranscriptStreamEnd};
use crate::subscription_queue::SubscriptionQueue;
use crate::transcript::TranscriptFailure;

/// 追蹤中的對話紀錄多久檢查一次(主機本機的檔案大小，不經 herdr)。
pub(crate) const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);

/// 一次檢查的結果。
pub(crate) enum Check<T> {
    /// 沒有要推送的訊息;`caught_up` 為 false 表示後面還有，立刻再讀。
    Quiet {
        caught_up: bool,
    },
    Push {
        message: T,
        caught_up: bool,
    },
    /// 推送後停止。
    Finished(T),
}

/// 一條串流的讀取端:每次檢查在 blocking 執行緒跑,狀態留在自己身上。
pub(crate) trait Source: Send + 'static {
    type Message: Send;

    fn check(&mut self) -> Check<Self::Message>;
}

/// 定期檢查並推送。app 跟不上時等這條串流有空間才讀下一段:內容留在磁碟上，從游標接著讀，不缺也不佔記憶體。
pub(crate) async fn run<S: Source<Message = ServerMessage>>(source: S, queue: SubscriptionQueue) {
    let mut messages = std::pin::pin!(messages(source));
    while let Some(message) = messages.next().await {
        queue.send(&message).await;
    }
}

/// 定期檢查得到的推送;取下一則才讀下一段。
pub(crate) fn messages<S: Source>(source: S) -> impl Stream<Item = S::Message> + Send {
    stream::unfold(Some((source, true)), |state| async move {
        let (mut source, mut caught_up) = state?;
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
                Check::Push { message, caught_up: next } => return Some((message, Some((source, next)))),
                Check::Finished(message) => return Some((message, None)),
            }
        }
    })
}

/// 讀不到對話紀錄時,串流結束的原因。
pub(crate) fn end_reason(failure: &TranscriptFailure) -> TranscriptStreamEnd {
    match failure {
        TranscriptFailure::Absent => TranscriptStreamEnd::Absent,
        _ => TranscriptStreamEnd::Unreadable,
    }
}
