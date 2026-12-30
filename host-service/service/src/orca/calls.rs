use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::Value;
use tokio::sync::mpsc;

pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const WAITING_REPLIES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallFailure {
    NotSent,
    Disconnected,
    NoAnswer,
    Refused(String),
}

pub(crate) type Reply = Result<Value, CallFailure>;

pub(crate) enum Event {
    Reply(Reply),
    Binary(Bytes),
}

pub(crate) enum Outgoing {
    Request {
        id: String,
        method: &'static str,
        params: Value,
        replies: mpsc::Sender<Event>,
        is_subscription: bool,
    },
    Forget {
        id: String,
        unsubscribe: Option<(&'static str, Value)>,
    },
}

impl Outgoing {
    pub(super) fn not_sent(self) {
        if let Outgoing::Request { replies, .. } = self {
            let _ = replies.try_send(Event::Reply(Err(CallFailure::NotSent)));
        }
    }
}

#[derive(Clone)]
pub(crate) struct OrcaCalls {
    outgoing: mpsc::UnboundedSender<Outgoing>,
    issued: Arc<AtomicU64>,
}

impl OrcaCalls {
    pub(super) fn channel() -> (Self, mpsc::UnboundedReceiver<Outgoing>) {
        let (outgoing, receiver) = mpsc::unbounded_channel();
        let calls = OrcaCalls {
            outgoing,
            issued: Arc::default(),
        };
        (calls, receiver)
    }

    pub(super) fn next_id(&self) -> String {
        format!("purrdr-{}", self.issued.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.outgoing.is_closed()
    }

    pub(crate) async fn call(&self, method: &'static str, params: Value) -> Reply {
        self.call_within(method, params, CALL_TIMEOUT).await
    }

    pub(crate) async fn call_within(&self, method: &'static str, params: Value, limit: Duration) -> Reply {
        let mut request = self.open(method, params, false);
        tokio::time::timeout(limit, request.next()).await.unwrap_or(Err(CallFailure::NoAnswer))
    }

    pub(crate) fn subscribe(&self, method: &'static str, params: Value, unsubscribe: impl FnOnce(&str) -> Option<(&'static str, Value)>) -> Subscription {
        let mut subscription = self.open(method, params, true);
        subscription.unsubscribe = unsubscribe(&subscription.id);
        subscription
    }

    fn open(&self, method: &'static str, params: Value, is_subscription: bool) -> Subscription {
        let (sender, replies) = mpsc::channel(WAITING_REPLIES);
        let id = self.next_id();
        let request = Outgoing::Request {
            id: id.clone(),
            method,
            params,
            replies: sender,
            is_subscription,
        };
        if let Err(unsent) = self.outgoing.send(request) {
            unsent.0.not_sent();
        }
        Subscription {
            id,
            replies,
            unsubscribe: None,
            outgoing: self.outgoing.clone(),
        }
    }
}

pub(crate) struct Subscription {
    id: String,
    replies: mpsc::Receiver<Event>,
    unsubscribe: Option<(&'static str, Value)>,
    outgoing: mpsc::UnboundedSender<Outgoing>,
}

impl Subscription {
    pub(crate) async fn next(&mut self) -> Reply {
        loop {
            if let Event::Reply(reply) = self.next_event().await {
                return reply;
            }
        }
    }

    pub(crate) async fn next_event(&mut self) -> Event {
        self.replies.recv().await.unwrap_or(Event::Reply(Err(CallFailure::Disconnected)))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.outgoing.send(Outgoing::Forget {
            id: std::mem::take(&mut self.id),
            unsubscribe: self.unsubscribe.take(),
        });
    }
}
