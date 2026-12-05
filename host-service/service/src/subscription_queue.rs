//! 每個訂閱(事件串流、對話紀錄追蹤)自己的待送佇列(purrdr.ios#ADR-0018):1,000 則或 8 MiB 為界，送出段輪流取。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::Notify;

use crate::protocol::ServerMessage;

/// 一個訂閱待送的上限。
pub(crate) const MAXIMUM_PENDING_MESSAGES: usize = 1_000;
pub(crate) const MAXIMUM_PENDING_BYTES: usize = 8 << 20;

/// 一條連線所有訂閱的待送佇列。
#[derive(Clone, Default)]
pub(crate) struct SubscriptionQueues {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    queues: Mutex<Queues>,
    /// 有訊息可送(送出段只有一個，用 notify_one 保留通知)。
    pending: Notify,
    /// 有訂閱的待送少了(等空間的對話紀錄追蹤)。
    room: Notify,
}

#[derive(Default)]
struct Queues {
    open: Vec<Queue>,
    next_id: u64,
    /// 輪流取的下一個位置。
    turn: usize,
}

struct Queue {
    id: u64,
    messages: VecDeque<Pending>,
    bytes: usize,
    /// 訂閱已結束;送完剩下的就移除。
    released: bool,
}

struct Pending {
    text: String,
    must_deliver: bool,
}

impl Queue {
    /// 空的時候一定收得下(單則超過 8 MiB 也送得出去)。
    fn has_room(&self, size: usize) -> bool {
        self.messages.is_empty() || (self.messages.len() < MAXIMUM_PENDING_MESSAGES && self.bytes + size <= MAXIMUM_PENDING_BYTES)
    }

    fn push(&mut self, text: String, must_deliver: bool) {
        self.bytes += text.len();
        self.messages.push_back(Pending { text, must_deliver });
    }
}

/// `offer` 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offered {
    Queued,
    /// 超過上限：待送的一般訊息已丟掉(必送的留著),這則也沒收。
    Overflowed,
}

impl SubscriptionQueues {
    /// 為一個訂閱開佇列;handle drop 後剩下的訊息照樣送完。
    pub fn open(&self) -> SubscriptionQueue {
        let mut queues = self.lock();
        let id = queues.next_id;
        queues.next_id += 1;
        queues.open.push(Queue {
            id,
            messages: VecDeque::new(),
            bytes: 0,
            released: false,
        });
        SubscriptionQueue {
            id,
            shared: self.shared.clone(),
        }
    }

    /// 輪流從各訂閱取下一則;都沒有時等待。
    pub async fn next(&self) -> String {
        loop {
            let pending = self.shared.pending.notified();
            tokio::pin!(pending);
            pending.as_mut().enable();
            if let Some(text) = self.take_next() {
                self.shared.room.notify_waiters();
                return text;
            }
            pending.await;
        }
    }

    fn take_next(&self) -> Option<String> {
        let mut queues = self.lock();
        let count = queues.open.len();
        for offset in 0..count {
            let index = (queues.turn + offset) % count;
            let queue = &mut queues.open[index];
            let Some(pending) = queue.messages.pop_front() else {
                continue;
            };
            queue.bytes -= pending.text.len();
            if queue.messages.is_empty() && queue.released {
                queues.open.remove(index);
                queues.turn = index;
            } else {
                queues.turn = index + 1;
            }
            return Some(pending.text);
        }
        None
    }

    fn lock(&self) -> MutexGuard<'_, Queues> {
        self.shared.queues.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 一個訂閱的待送佇列。
pub(crate) struct SubscriptionQueue {
    id: u64,
    shared: Arc<Shared>,
}

impl SubscriptionQueue {
    /// 不等待地排入;超過上限時丟掉待送的一般訊息。`must_deliver`(核准、提問、結束通知)一律收下。
    pub fn offer(&self, message: &ServerMessage, must_deliver: bool) -> Offered {
        let text = serialized(message);
        let mut queues = self.lock();
        let queue = queues.open.iter_mut().find(|queue| queue.id == self.id).expect("handle 在時佇列還在");
        if !must_deliver && !queue.has_room(text.len()) {
            queue.messages.retain(|pending| pending.must_deliver);
            queue.bytes = queue.messages.iter().map(|pending| pending.text.len()).sum();
            return Offered::Overflowed;
        }
        queue.push(text, must_deliver);
        drop(queues);
        self.shared.pending.notify_one();
        Offered::Queued
    }

    /// 等到這個訂閱有空間再排入(內容在磁碟上、可以晚點讀的來源用)。
    pub async fn send(&self, message: &ServerMessage) {
        let text = serialized(message);
        loop {
            let room = self.shared.room.notified();
            tokio::pin!(room);
            room.as_mut().enable();
            {
                let mut queues = self.lock();
                let queue = queues.open.iter_mut().find(|queue| queue.id == self.id).expect("handle 在時佇列還在");
                if queue.has_room(text.len()) {
                    queue.push(text, false);
                    drop(queues);
                    self.shared.pending.notify_one();
                    return;
                }
            }
            room.await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queues> {
        self.shared.queues.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for SubscriptionQueue {
    fn drop(&mut self) {
        let mut queues = self.lock();
        if let Some(index) = queues.open.iter().position(|queue| queue.id == self.id) {
            if queues.open[index].messages.is_empty() {
                queues.open.remove(index);
            } else {
                queues.open[index].released = true;
            }
        }
    }
}

fn serialized(message: &ServerMessage) -> String {
    serde_json::to_string(message).expect("協定訊息可序列化")
}
