//! 使用者要求持續更新的列表立刻重讀。

use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep;

use crate::error::Error;
use crate::host::backoff;

type Waiter = oneshot::Sender<Result<(), Error>>;

/// 要求立刻重讀一份持續更新的列表;可以複製,拿著它不會讓更新繼續。
#[derive(Clone)]
pub struct Refresher(mpsc::UnboundedSender<Waiter>);

impl Refresher {
    /// 重讀一次,等到讀完或失敗。變了的內容照樣從 `next` 出來,而且比這裡早;沒變就只有這裡回來。
    /// 正在重讀時再要求不會多讀一次,等的是同一次。失敗時原來的內容仍然有效,更新也繼續;只有其他來源的聊天讀不到的最後一句會清掉。可以取消。
    pub async fn refresh(&self) -> Result<(), Error> {
        let (done, read) = oneshot::channel();
        self.0.send(done).map_err(|_| Error::ConnectionFailed)?;
        read.await.unwrap_or(Err(Error::ConnectionFailed))
    }
}

/// 收要求的一端。
pub(crate) struct Refreshes {
    asked: mpsc::UnboundedReceiver<Waiter>,
    waiting: Vec<Waiter>,
}

pub(crate) fn refreshing() -> (Refresher, Refreshes) {
    let (asking, asked) = mpsc::unbounded_channel();
    let waiting = Vec::new();
    (Refresher(asking), Refreshes { asked, waiting })
}

impl Refreshes {
    /// 有人在等重讀的結果。
    pub(crate) fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// 等到有新的要求;已經有人在等的時候,新的算同一次,不會回來。可以取消。
    pub(crate) async fn requested(&mut self) {
        loop {
            let Some(waiter) = self.asked.recv().await else {
                return std::future::pending().await;
            };
            let is_first = self.waiting.is_empty();
            self.waiting.push(waiter);
            if is_first {
                return;
            }
        }
    }

    /// 等著重試時等到該提早再試:有新的要求就馬上,重讀到一半訂閱沒了的只等最短的時間。可以取消。
    pub(crate) async fn hurried(&mut self) {
        if self.is_waiting() {
            sleep(backoff(0)).await;
        } else {
            self.requested().await;
        }
    }

    /// 告訴在等的人;重讀途中才要求的也算同一次。
    pub(crate) fn finish(&mut self, result: Result<(), Error>) {
        if !self.is_waiting() {
            return;
        }
        while let Ok(waiter) = self.asked.try_recv() {
            self.waiting.push(waiter);
        }
        for waiter in self.waiting.drain(..) {
            let _ = waiter.send(result);
        }
    }
}
