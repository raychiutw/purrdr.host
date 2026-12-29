//! 一條 app 連線讀 herdr 以外來源的對話(ADR-0042)。讀取不佔用依序通道,一個來源不回應時其他請求照常。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{StreamExt, stream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;

use crate::agent_sessions::{ConnectionSessions, READ_TIMEOUT};
use crate::agent_source::{ReadAt, ReadRequest, SourceFailure};
use crate::codex_live;
use crate::connection::error;
use crate::conversation;
use crate::protocol::{ConversationOlderResult, ConversationOpenResult, ConversationPreviewsResult, ErrorCode, ServerMessage, TranscriptPreviewEntry};
use crate::subscription_queue::SubscriptionQueues;
use crate::transcript_session::failure_message;

/// 一條連線同時等來源回答的讀取上限;滿了就當成來源不能用,不讓依序通道跟著等。
const MAXIMUM_WAITING_READS: usize = 32;
const PREVIEWS_AT_ONCE: usize = 8;
const PREVIEW_MESSAGES: usize = 20;

pub(crate) struct SourceConversations {
    sessions: ConnectionSessions,
    queues: SubscriptionQueues,
    waiting: Arc<Semaphore>,
    tasks: JoinSet<()>,
}

#[derive(Default)]
pub(crate) struct SourceStream {
    closed: Notify,
    failed: AtomicBool,
}

impl SourceStream {
    pub(crate) fn close(&self) {
        self.closed.notify_one();
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

pub(crate) struct OpenConversation {
    pub request_id: String,
    pub stream_id: String,
    pub reference: String,
    pub read: ReadRequest,
    pub live: bool,
}

impl SourceConversations {
    pub(crate) fn new(sessions: ConnectionSessions, queues: SubscriptionQueues) -> Self {
        SourceConversations {
            sessions,
            queues,
            waiting: Arc::new(Semaphore::new(MAXIMUM_WAITING_READS)),
            tasks: JoinSet::new(),
        }
    }

    /// 結果與之後的更新走同一個佇列,更新不會比結果早到;`Err` 是當場的拒絕。
    pub(crate) fn open(&mut self, mut open: OpenConversation) -> Result<Arc<SourceStream>, Box<ServerMessage>> {
        open.read.agent_messages = self.sessions.reads_agent_messages();
        let conversation = match self.sessions.conversation(&open.reference) {
            Ok(conversation) => conversation,
            Err(failure) => return Err(Box::new(source_failure(open.request_id, failure))),
        };
        let Some(permit) = self.permit() else {
            return Err(Box::new(source_failure(open.request_id, SourceFailure::Unavailable)));
        };
        let stream = Arc::new(SourceStream::default());
        let opened = stream.clone();
        let queues = self.queues.clone();
        self.tasks.spawn(async move {
            let queue = queues.open();
            let reading = conversation.read(open.read).await;
            drop(permit);
            let reading = match reading {
                Ok(reading) => reading,
                Err(failure) => {
                    stream.failed.store(true, Ordering::Release);
                    return queue.send(&source_failure(open.request_id, failure)).await;
                }
            };
            queue
                .send(&ServerMessage::ConversationOpenResult(ConversationOpenResult {
                    request_id: open.request_id,
                    stream_id: open.stream_id.clone(),
                    page: reading.page,
                    ended: None,
                }))
                .await;
            let updates = async {
                if open.live {
                    codex_live::unsupported(open.stream_id.clone(), queues.open()).await;
                }
                conversation::forward_updates(open.stream_id, reading.updates, queue).await;
            };
            tokio::select! {
                biased;
                () = stream.closed.notified() => {}
                () = updates => {}
            }
        });
        Ok(opened)
    }

    pub(crate) fn older(&mut self, request_id: String, reference: &str, mut read: ReadRequest) -> Option<ServerMessage> {
        read.agent_messages = self.sessions.reads_agent_messages();
        let conversation = match self.sessions.conversation(reference) {
            Ok(conversation) => conversation,
            Err(failure) => return Some(source_failure(request_id, failure)),
        };
        let Some(permit) = self.permit() else {
            return Some(source_failure(request_id, SourceFailure::Unavailable));
        };
        let queue = self.queues.open();
        self.tasks.spawn(async move {
            let reply = match conversation.read(read).await {
                Ok(reading) => ServerMessage::ConversationOlderResult(ConversationOlderResult {
                    request_id,
                    page: reading.page,
                }),
                Err(failure) => source_failure(request_id, failure),
            };
            drop(permit);
            queue.send(&reply).await;
        });
        None
    }

    /// 不認得、過期或讀不到的不在結果裡。
    pub(crate) fn previews(&mut self, request_id: String, entries: Vec<(String, TranscriptPreviewEntry)>) -> Option<ServerMessage> {
        let readable: Vec<_> = entries
            .into_iter()
            .filter_map(|(reference, entry)| Some((self.sessions.conversation(&reference).ok()?, entry)))
            .collect();
        let Some(permit) = self.permit() else {
            return Some(source_failure(request_id, SourceFailure::Unavailable));
        };
        let queue = self.queues.open();
        self.tasks.spawn(async move {
            let previews = stream::iter(readable)
                .map(|(conversation, entry)| async move {
                    let latest = ReadRequest {
                        at: ReadAt::Latest,
                        limit: PREVIEW_MESSAGES,
                        max_bytes: None,
                        agent_messages: false,
                    };
                    let reading = conversation.read(latest).await.ok()?;
                    Some(conversation::preview_of_page(&reading.page, entry.key, entry.known_version.as_deref()))
                })
                .buffer_unordered(PREVIEWS_AT_ONCE)
                .filter_map(std::future::ready)
                .take_until(tokio::time::sleep(READ_TIMEOUT))
                .collect()
                .await;
            drop(permit);
            queue
                .send(&ServerMessage::ConversationPreviewsResult(ConversationPreviewsResult { request_id, previews }))
                .await;
        });
        None
    }

    fn permit(&mut self) -> Option<OwnedSemaphorePermit> {
        while self.tasks.try_join_next().is_some() {}
        self.waiting.clone().try_acquire_owned().ok()
    }
}

fn source_failure(request_id: String, failure: SourceFailure) -> ServerMessage {
    match failure {
        SourceFailure::Unavailable => error(Some(request_id), ErrorCode::AgentSourceUnavailable, "the agent source is not available"),
        SourceFailure::Conversation(failure) => failure_message(request_id, failure),
    }
}
