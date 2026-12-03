//! 主機服務認得的 Agent 種類;herdr／協定的字串只在邊界轉一次。

use crate::claude_transcript::{self, TranscriptMessage};
use crate::transcript_context::ContextDialect;
use crate::{antigravity_transcript, codex_transcript, grok_transcript, pi_journal};

/// 主機服務讀得懂對話紀錄的 Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
    Grok,
    Antigravity,
    Pi,
    Omp,
}

impl AgentKind {
    /// herdr 回報的 agent 名稱;不認得的回 `None`。
    pub fn from_herdr(agent: &str) -> Option<AgentKind> {
        match agent {
            "claude" => Some(AgentKind::Claude),
            "codex" => Some(AgentKind::Codex),
            "grok" => Some(AgentKind::Grok),
            "agy" => Some(AgentKind::Antigravity),
            "pi" => Some(AgentKind::Pi),
            "omp" => Some(AgentKind::Omp),
            _ => None,
        }
    }

    /// 解析對話紀錄的一行。
    pub fn messages(self, line: &str) -> Vec<TranscriptMessage> {
        match self {
            AgentKind::Claude => claude_transcript::messages(line),
            AgentKind::Codex => codex_transcript::messages(line),
            AgentKind::Grok => grok_transcript::messages(line),
            AgentKind::Antigravity => antigravity_transcript::messages(line),
            AgentKind::Pi | AgentKind::Omp => pi_journal::messages(line),
        }
    }

    /// 能算 context 的種類。
    pub fn context_dialect(self) -> Option<ContextDialect> {
        match self {
            AgentKind::Claude => Some(ContextDialect::Claude),
            AgentKind::Codex => Some(ContextDialect::Codex),
            AgentKind::Antigravity => Some(ContextDialect::Antigravity),
            AgentKind::Pi | AgentKind::Omp => Some(ContextDialect::Pi),
            AgentKind::Grok => None,
        }
    }
}
