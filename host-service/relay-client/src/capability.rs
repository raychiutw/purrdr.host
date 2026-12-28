//! 主機打招呼時說的事:宣告的功能,以及這台裝置能不能改變主機。

use std::sync::{Arc, Mutex, PoisonError};

use crate::resume::Link;

/// 主機服務不一定有的功能。沒有時,需要它的操作回 [`Error::HostTooOld`](crate::Error::HostTooOld),什麼都不送。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Capability {
    /// 開啟對話。
    Conversations,
    /// 停止 Agent。
    Stop,
    /// 接收與回答核准。
    Approvals,
    /// 拒絕時附理由。
    DenyReason,
    /// 接收與回答提問。
    Questions,
    /// 主機也從 Agent 的畫面判讀核准與提問;沒有的話,等你回答的聊天可能沒有對應的請求。
    ScreenRequests,
    /// 開終端機時先補上歷史與目前畫面。
    TerminalReplay,
}

impl Capability {
    fn feature(self) -> &'static str {
        match self {
            Capability::Conversations => "conversation_channel",
            Capability::Stop => "agent_stop",
            Capability::Approvals => "agent_requests",
            Capability::DenyReason => "deny_reason",
            Capability::Questions => "agent_questions",
            Capability::ScreenRequests => "screen_requests",
            Capability::TerminalReplay => "terminal_replay",
        }
    }
}

/// 最近一次打招呼的內容;主機更新後重新連上會換掉。
#[derive(Clone, Default)]
pub(crate) struct Greeting(Arc<Mutex<Facts>>);

#[derive(Default)]
struct Facts {
    read_only: bool,
    features: Vec<String>,
    host_id: Option<String>,
}

impl Greeting {
    pub(crate) fn update(&self, link: &mut Link) {
        let Some(welcome) = link.welcome.take() else { return };
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Facts {
            read_only: welcome.read_only,
            features: welcome.features.unwrap_or_default(),
            host_id: welcome.host_id,
        };
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).read_only
    }

    pub(crate) fn host_id(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).host_id.clone()
    }

    pub(crate) fn supports(&self, capability: Capability) -> bool {
        let facts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        facts.features.iter().any(|feature| feature == capability.feature())
    }
}
