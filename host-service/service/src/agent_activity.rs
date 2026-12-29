//! 問各來源有沒有 `working` 的 Agent(raychiutw/purrdr.host#20)。

use std::path::PathBuf;

use tokio::runtime::Handle;

use crate::agent_observer::ObserverOptions;
use crate::agent_sessions::AgentSessions;
use crate::herdr_setup::SetupLock;
use crate::herdr_socket::HerdrSocket;
use crate::herdr_source::HerdrSource;
use crate::transcript::TranscriptEnvironment;
use crate::update::AgentActivity;

/// 問各來源的 `AgentActivity`。
pub struct HostAgentActivity {
    sessions: AgentSessions,
    runtime: Handle,
    /// 安裝鎖所在的家目錄;None 不看。
    setup_home: Option<PathBuf>,
}

impl HostAgentActivity {
    /// 只問這個 herdr(沒有其他來源)。`runtime` 用來在同步的更新流程裡等回應。
    pub fn new(socket: HerdrSocket, runtime: Handle) -> Self {
        let herdr = HerdrSource::new(socket, TranscriptEnvironment::default(), &ObserverOptions::default());
        let (sessions, _watching) = AgentSessions::start(herdr, Vec::new(), None, None);
        HostAgentActivity::of(sessions, runtime)
    }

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

impl Clone for HostAgentActivity {
    fn clone(&self) -> Self {
        HostAgentActivity {
            sessions: self.sessions.clone(),
            runtime: self.runtime.clone(),
            setup_home: self.setup_home.clone(),
        }
    }
}

impl AgentActivity for HostAgentActivity {
    fn has_working_agent(&mut self) -> bool {
        self.setup_home.as_deref().is_some_and(SetupLock::held) || self.runtime.block_on(self.sessions.agents_working())
    }
}
