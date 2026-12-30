//! 主機服務認得的 Agent 種類;herdr／協定的字串只在邊界轉一次。

use crate::claude_transcript::{self, TranscriptMessage};
use crate::transcript_context::ContextDialect;
use crate::transcript_reader::{Options, Transcript};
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

/// 編號選項要送的按鍵(行為規格 §5.5)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenAnswers {
    /// 數字本身就是回答:多一個 Enter 會回答下一題(Claude)或落進輸入框(Antigravity)。
    DigitAlone,
    /// 數字只移動游標,要再按 Enter(Codex)。
    DigitThenEnter,
}

/// 即時預覽的 Agent 專屬規則(raychiutw/purrdr.host#347):其他 Agent 沒有就是空的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewRules {
    /// 錨點前最後一個 `• ` 行以這些字開頭就是在跑工具、不是在寫散文(Codex:Ran、Running、Viewed Image、Explored、Searched)。
    pub tool_turn_prefixes: &'static [&'static str],
    /// 含這段字的行起到畫面結尾都是介面(Codex 的排隊輸入面板)。
    pub queued_panel_marker: Option<&'static str>,
    /// 含這段字的行是輸入框頁尾:從輸入框上緣起都是介面(Codex 的 `← for agents`)。
    pub footer_marker: Option<&'static str>,
}

/// 畫面判讀(即時預覽、建議提示詞)的 Agent 差異;Agent 之間的不同只寫在 [`AgentKind::screen_read`] 這張表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenReadProfile {
    /// 讀得出建議提示詞(輸入列的 dim 文字,只有驗證過的 Claude Code)。
    pub suggestion: bool,
    /// 讀得出背景 agents 窗格(Claude Code 的介面,raychiutw/purrdr.host#348)。
    pub agents_pane: bool,
    /// 讀得出輸入框下方的自訂狀態列與警告(Claude Code,#348)。
    pub status_bar: bool,
    /// 主機能由畫面判斷主回合與背景子代理並停止(Claude Code,raychiutw/purrdr.host#429,`agent.stop`)。
    pub stop: bool,
    /// 主機能列出背景 Agent 並只停其中一個(`agent.background`、`agent.stop` 的 target `agent`;#549、#579)。
    pub stop_one: bool,
    pub composer: bool,
    pub preview: PreviewRules,
}

/// session 標題從終端機標題取哪一段(raychiutw/purrdr.host#349,對照 app 的 `SessionDialect.TitleRule`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRule {
    /// herdr 的 session 標題,沒有才用整個終端機標題(Claude Code 與其他種類;app 的 `sessionTitle ?? terminalTitle`)。
    SessionThenTerminal,
    /// Codex:只看終端機標題,是「名稱 | 資料夾」,名稱是最後一個「 | 」之前的部分;沒有「 | 」就沒有名稱。
    BeforeFolderSuffix,
}

/// 核准請求裡「套用修改」類工具的名稱(raychiutw/purrdr.host#349):預覽改列要改的檔案路徑。Agent 之間的不同只寫在這張表;
/// 欄位形狀還沒有真實錄製的 Agent 看不懂時,預覽是 `unknown`。
pub const PATCH_APPROVAL_TOOLS: [(AgentKind, &str); 1] = [(AgentKind::Codex, "apply_patch")];

impl ScreenReadProfile {
    /// 沒有專屬規則的 Agent(含主機不認得的種類)。
    pub const GENERIC: ScreenReadProfile = ScreenReadProfile {
        suggestion: false,
        agents_pane: false,
        status_bar: false,
        stop: false,
        stop_one: false,
        composer: false,
        preview: PreviewRules {
            tool_turn_prefixes: &[],
            queued_panel_marker: None,
            footer_marker: None,
        },
    };
}

impl AgentKind {
    /// 畫面判讀的 Agent 差異表。
    pub fn screen_read(self) -> ScreenReadProfile {
        match self {
            AgentKind::Claude => ScreenReadProfile {
                suggestion: true,
                agents_pane: true,
                status_bar: true,
                stop: true,
                stop_one: true,
                composer: true,
                ..ScreenReadProfile::GENERIC
            },
            AgentKind::Codex => ScreenReadProfile {
                suggestion: false,
                agents_pane: false,
                status_bar: false,
                stop: false,
                stop_one: true,
                composer: false,
                preview: PreviewRules {
                    tool_turn_prefixes: &["Ran", "Running", "Viewed Image", "Explored", "Searched"],
                    queued_panel_marker: Some("Queued follow-up inputs"),
                    footer_marker: Some("← for agents"),
                },
            },
            AgentKind::Antigravity => ScreenReadProfile {
                stop_one: true,
                ..ScreenReadProfile::GENERIC
            },
            AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => ScreenReadProfile::GENERIC,
        }
    }

    /// session 標題的取法;Agent 之間的不同只寫在這張表。不認得的種類(沒有 `AgentKind`)用 [`TitleRule::SessionThenTerminal`]。
    pub fn title_rule(self) -> TitleRule {
        match self {
            AgentKind::Codex => TitleRule::BeforeFolderSuffix,
            AgentKind::Claude | AgentKind::Grok | AgentKind::Antigravity | AgentKind::Pi | AgentKind::Omp => TitleRule::SessionThenTerminal,
        }
    }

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

    /// 其他 Agent 來源回報的名稱;herdr 叫 `agy` 的,別人用全名。
    pub fn from_source(agent: &str) -> Option<AgentKind> {
        match agent {
            "antigravity" => Some(AgentKind::Antigravity),
            name => AgentKind::from_herdr(name),
        }
    }

    /// 回答畫面上的選單(沒有 hook 時,raychiutw/purrdr.host#346)要送的按鍵規則,同 app 的 `AnswerDialect`;
    /// 沒有驗證過的種類是 `None`(不送可能選錯的按鍵,只能到終端機回答)。
    pub fn screen_answers(self) -> Option<ScreenAnswers> {
        match self {
            AgentKind::Claude | AgentKind::Antigravity => Some(ScreenAnswers::DigitAlone),
            AgentKind::Codex => Some(ScreenAnswers::DigitThenEnter),
            AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => None,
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

    /// 依序解析多行(行序號, 訊息);Claude 會把 App 上傳圖片的來源註記併回 prompt(見 `transcript_reader`)。
    pub fn parse_lines<'a>(self, lines: impl IntoIterator<Item = &'a str>) -> Vec<(usize, TranscriptMessage)> {
        let lines: Vec<&str> = lines.into_iter().collect();
        Transcript::new(self, Options::default()).feed_complete(&lines)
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
