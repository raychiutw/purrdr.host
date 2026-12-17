//! 工具步驟的顯示名稱由主機排出(raychiutw/purrdr.host#349、purrdr.ios spec #1401):`conversation.*` 的 `toolCall` 片段多帶
//! `displayName`,app 不再自己拆前綴(取代 app 的 `Conversation.displayName(ofTool:)`)。
//!
//! 規則:Claude Code 的 MCP 工具名稱是 `mcp__<伺服器>__<工具>`,顯示成「伺服器 工具」(前綴之後以 `__` 切開、省略空段、以空白相接);
//! 其他名稱原樣。共用案例在 `protocol/tool-display-name-cases.json`。

/// MCP 工具名稱的前綴(Claude Code 的命名;目前沒有其他 Agent 的對照,所以只有這一個)。
const MCP_PREFIX: &str = "mcp__";
const MCP_SEPARATOR: &str = "__";

/// 工具的顯示名稱。
pub fn display_name(tool: &str) -> String {
    match tool.strip_prefix(MCP_PREFIX) {
        Some(rest) => rest.split(MCP_SEPARATOR).filter(|segment| !segment.is_empty()).collect::<Vec<_>>().join(" "),
        None => tool.to_owned(),
    }
}
