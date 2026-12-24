//! Agent 種類的顯示名稱(與 app 相同)。

/// `(顯示名稱, herdr 可能用的名稱)`,比對不分大小寫。
const NAMES: [(&str, &[&str]); 21] = [
    ("Claude Code", &["claude", "claude-code"]),
    ("Codex", &["codex"]),
    ("Gemini", &["gemini"]),
    ("opencode", &["opencode", "opencode2", "open-code", "open_code"]),
    ("GitHub Copilot", &["copilot", "github-copilot", "ghcs", "github_copilot"]),
    ("Antigravity", &["agy", "antigravity", "antigravity-cli"]),
    ("Cline", &["cline", ".cline"]),
    ("Amp", &["amp", "amp-local"]),
    ("Droid", &["droid"]),
    ("Cursor", &["cursor", "cursor-agent"]),
    ("Devin", &["devin", "devin-cli", "devin cli"]),
    ("Mastra Code", &["mastracode", "mastra-code", "mastra code"]),
    ("Kimi", &["kimi", "kimi-code", "kimi code"]),
    ("Kiro", &["kiro", "kiro-cli"]),
    ("Hermes", &["hermes", "hermes-agent"]),
    ("Kilo", &["kilo", "kilo-code", "kilo code"]),
    ("Qoder", &["qodercli", "qoderclicn", "qoder", "qodercn"]),
    ("Qwen", &["qwen", "qwen-code", "qwen code"]),
    ("Letta", &["letta", "letta-code", "letta code"]),
    ("Maki", &["maki"]),
    ("Muse", &["muse", "muse-code", "muse-cli"]),
];

/// 認不得的種類沒有顯示名稱。
pub(crate) fn display_name(agent: &str) -> Option<&'static str> {
    let agent = agent.trim().to_lowercase();
    NAMES.iter().find(|(_, aliases)| aliases.contains(&agent.as_str())).map(|(name, _)| *name)
}
