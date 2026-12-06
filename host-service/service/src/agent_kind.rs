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
    /// 主機偵測列出的種類(順序同 app 新增聊天的選單)。
    pub const ALL: [AgentKind; 6] = [
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Grok,
        AgentKind::Antigravity,
        AgentKind::Pi,
        AgentKind::Omp,
    ];

    /// herdr／協定用的 agent 名稱(`from_herdr` 的反向)。
    pub fn herdr_name(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Grok => "grok",
            AgentKind::Antigravity => "agy",
            AgentKind::Pi => "pi",
            AgentKind::Omp => "omp",
        }
    }

    /// herdr 整合指令(install／uninstall)的目標名稱;與 `herdr_name` 只有 antigravity 不同(agy 對 antigravity-cli)。
    pub fn integration_target(self) -> &'static str {
        match self {
            AgentKind::Antigravity => "antigravity-cli",
            other => other.herdr_name(),
        }
    }

    /// 家目錄底下放這個 Agent 設定的資料夾(以 `/` 分隔的相對路徑，同 app 的 `HostAgentSettings.configurationFolder`);在就當作裝了。
    pub fn configuration_folder(self) -> &'static str {
        match self {
            AgentKind::Claude => ".claude",
            AgentKind::Codex => ".codex",
            AgentKind::Grok => ".grok",
            AgentKind::Antigravity => ".gemini/antigravity-cli",
            AgentKind::Pi => ".pi",
            AgentKind::Omp => ".omp",
        }
    }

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

    /// 依序解析多行(行序號, 訊息);Claude 會把 App 上傳圖片的來源註記併回 prompt。
    pub fn parse_lines<'a>(self, lines: impl IntoIterator<Item = &'a str>) -> Vec<(usize, TranscriptMessage)> {
        self.parse_lines_from(lines, None)
    }

    /// 同 [`Self::parse_lines`],往前翻的視窗帶接點(只有 Claude 有分支,其他 Agent 忽略)。
    pub fn parse_lines_from<'a>(
        self,
        lines: impl IntoIterator<Item = &'a str>,
        anchor: Option<&crate::claude_branch::Anchor>,
    ) -> Vec<(usize, TranscriptMessage)> {
        match self {
            AgentKind::Claude => claude_transcript::parse_lines_from(lines, anchor),
            _ => lines
                .into_iter()
                .enumerate()
                .flat_map(|(index, line)| self.messages(line).into_iter().map(move |message| (index, message)))
                .collect(),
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
