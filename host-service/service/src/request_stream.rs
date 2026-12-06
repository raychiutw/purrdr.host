//! 一條連線的 Agent 請求訂閱(`agent_requests.subscribe`,raychiutw/purrdr.host#129):
//! 把登記裡的變化推給這個裝置。請求與結束通知一律必送(不因壅塞遺失);連線結束時訂閱隨之停止。

use std::collections::HashMap;

use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::agent_requests::{AgentRequests, Change, PermissionListener};
use crate::connection::error;
use crate::protocol::{
    AgentRequest, AgentRequestClosed, AgentRequestKind, AgentRequestOpened, AgentRequestsSubscribe, AgentRequestsSubscribeResult, AgentRequestsUnsubscribe,
    AgentRequestsUnsubscribeResult, ErrorCode, ServerMessage,
};
use crate::subscription_queue::{SubscriptionQueue, SubscriptionQueues};

/// 這條連線開著的請求訂閱。
pub(crate) struct RequestStreams {
    requests: AgentRequests,
    queues: SubscriptionQueues,
    /// 串流識別碼 → 轉送的 task,收權限請求的另帶守衛(Antigravity 的 hook 只在有人收時等)。
    streams: HashMap<String, (JoinHandle<()>, Option<PermissionListener>)>,
    /// 剛接受、等訂閱結果送出後才開始轉送的訂閱(結果不會晚於第一則推送)。
    accepted: Option<(String, broadcast::Receiver<Change>, Vec<AgentRequestKind>, bool)>,
}

impl RequestStreams {
    pub fn new(requests: AgentRequests, queues: SubscriptionQueues) -> Self {
        RequestStreams {
            requests,
            queues,
            streams: HashMap::new(),
            accepted: None,
        }
    }

    /// 接受訂閱:結果帶目前在等的請求;先開始聽變化再取清單，兩者之間的變化不會漏。
    /// `can_answer` 是這支裝置能不能回答權限請求(唯讀裝置不能):不能回答的裝置仍收得到卡片,但不算「有人在等」,
    /// 否則 Antigravity 的工具呼叫會被一個回答不了的裝置擋住。
    pub fn subscribe(&mut self, request: AgentRequestsSubscribe, can_answer: bool) -> ServerMessage {
        if self.streams.contains_key(&request.stream_id) {
            return error(
                Some(request.request_id),
                ErrorCode::InvalidMessage,
                "stream_id is already used on this connection",
            );
        }
        let kinds = wanted_kinds(request.kinds.as_deref());
        let changes = self.requests.subscribe();
        let pending = filtered(self.requests.pending(), &kinds);
        self.accepted = Some((request.stream_id.clone(), changes, kinds, can_answer));
        ServerMessage::AgentRequestsSubscribeResult(AgentRequestsSubscribeResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
            pending,
        })
    }

    /// 訂閱結果送出後才呼叫:開始轉送。
    pub fn start_accepted(&mut self) {
        let Some((stream_id, changes, kinds, can_answer)) = self.accepted.take() else {
            return;
        };
        let listener = (can_answer && kinds.contains(&AgentRequestKind::Permission)).then(|| self.requests.listen_for_permissions());
        let forwarding = tokio::spawn(forward(stream_id.clone(), changes, kinds, self.requests.clone(), self.queues.open()));
        self.streams.insert(stream_id, (forwarding, listener));
    }

    pub fn unsubscribe(&mut self, request: AgentRequestsUnsubscribe) -> ServerMessage {
        if let Some((forwarding, _listener)) = self.streams.remove(&request.stream_id) {
            forwarding.abort();
        }
        ServerMessage::AgentRequestsUnsubscribeResult(AgentRequestsUnsubscribeResult {
            request_id: request.request_id,
            stream_id: request.stream_id,
        })
    }
}

impl Drop for RequestStreams {
    fn drop(&mut self) {
        for (forwarding, _listener) in self.streams.values() {
            forwarding.abort();
        }
    }
}

/// 訂閱要收的種類:沒要求就只有權限請求(舊 app 不受影響)。
fn wanted_kinds(requested: Option<&[AgentRequestKind]>) -> Vec<AgentRequestKind> {
    match requested {
        None => vec![AgentRequestKind::Permission],
        Some(kinds) => kinds.iter().copied().filter(|kind| *kind != AgentRequestKind::Unrecognized).collect(),
    }
}

fn filtered(requests: Vec<AgentRequest>, kinds: &[AgentRequestKind]) -> Vec<AgentRequest> {
    requests.into_iter().filter(|request| kinds.contains(&request.kind)).collect()
}

fn wants(change: &Change, kinds: &[AgentRequestKind]) -> bool {
    match change {
        Change::Opened(request) => kinds.contains(&request.kind),
        Change::Closed { kind, .. } => kinds.contains(kind),
    }
}

async fn forward(stream_id: String, mut changes: broadcast::Receiver<Change>, kinds: Vec<AgentRequestKind>, requests: AgentRequests, queue: SubscriptionQueue) {
    loop {
        match changes.recv().await {
            Ok(change) => {
                if wants(&change, &kinds) {
                    queue.offer(&message(&stream_id, change), true);
                }
            }
            // 落後而漏掉變化:重送現在還在等的請求(app 以識別碼去重);漏掉的結束通知由對帳補上。
            Err(broadcast::error::RecvError::Lagged(_)) => {
                for request in filtered(requests.pending(), &kinds) {
                    queue.offer(&message(&stream_id, Change::Opened(request)), true);
                }
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

fn message(stream_id: &str, change: Change) -> ServerMessage {
    match change {
        Change::Opened(agent_request) => ServerMessage::AgentRequestOpened(AgentRequestOpened {
            stream_id: stream_id.to_owned(),
            agent_request,
        }),
        Change::Closed { agent_request_id, outcome, .. } => ServerMessage::AgentRequestClosed(AgentRequestClosed {
            stream_id: stream_id.to_owned(),
            agent_request_id,
            outcome,
        }),
    }
}
