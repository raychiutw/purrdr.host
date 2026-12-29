//! 問各來源有沒有 `working` 的 Agent(raychiutw/purrdr.host#20)。

use std::path::PathBuf;

use tokio::runtime::Handle;

use crate::agent_sessions::AgentSessions;
use crate::herdr_setup::SetupLock;
use crate::update::AgentActivity;

/// 問各來源的 `AgentActivity`。
#[derive(Clone)]
pub struct HostAgentActivity {
    sessions: AgentSessions,
    runtime: Handle,
    /// 安裝鎖所在的家目錄;None 不看。
    setup_home: Option<PathBuf>,
}

impl HostAgentActivity {
    pub(crate) fn of(sessions: AgentSessions, runtime: Handle) -> Self {
        HostAgentActivity {
            sessions,
            runtime,
            setup_home: None,
        }
    }

    /// 正在安裝或啟動 herdr 也算忙碌:換版重啟會結束安裝程式。
    pub fn with_setup_home(mut self, home: Option<PathBuf>) -> Self {
        self.setup_home = home;
        self
    }
}

impl AgentActivity for HostAgentActivity {
    fn has_working_agent(&mut self) -> bool {
        self.setup_home.as_deref().is_some_and(SetupLock::held) || self.runtime.block_on(self.sessions.agents_working())
    }
}
