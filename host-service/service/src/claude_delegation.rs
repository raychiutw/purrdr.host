//! 委派(subagent／workflow)工具結果的結構化資訊(raychiutw/purrdr.host#343、purrdr.ios#1401)。
//!
//! 取代 app 端比對 `Async agent launched`、`agentId:`、`<usage>`、`The report follows:` 等文字:
//! 主機解析 Claude Code 的工具結果文字,在 `toolResult` 片段多帶 `delegation`。
//! 沒有呼叫的上下文(解析以單行為單位),所以只靠結果文字本身的特徵判斷;app 只對委派呼叫的結果讀它。
//! 看不懂(有啟動的特徵卻抽不出 id)時回 `unknown` 並記診斷(只記類別與 Agent 版本,不記內容)。

use serde::Serialize;

/// 委派結果的種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationOutcome {
    /// 背景 subagent 已啟動(還沒結束)。
    AsyncLaunched,
    /// Workflow 已在背景啟動(還沒結束)。
    WorkflowLaunched,
    /// 前景 subagent 或 workflow 的結果(結束了):報告、用量。
    Completed,
    /// `SendMessage` 讓已存在的背景 agent 繼續跑。
    Resumed,
    /// 有委派的特徵但看不懂。
    #[default]
    Unknown,
}

/// `toolResult` 片段的 `delegation`。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationResult {
    pub outcome: DelegationOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumed_agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

fn is_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// `key` 之後(略過空白)連續的 id 字元;`allowed_prefix` 不空時要以它開頭。
fn id_after(text: &str, key: &str, prefix: &str) -> Option<String> {
    text.match_indices(key).find_map(|(start, _)| {
        let rest = text[start + key.len()..].trim_start_matches([' ', '\t']);
        let end = rest.bytes().position(|byte| !is_id_char(byte)).unwrap_or(rest.len());
        let id = &rest[..end];
        (!id.is_empty() && id.starts_with(prefix)).then(|| id.to_owned())
    })
}

/// `"key" : "value"` 的值(只認 id 字元)。
fn json_id(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    text.match_indices(&needle).find_map(|(start, _)| {
        let rest = text[start + needle.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
        let end = rest.bytes().position(|byte| !is_id_char(byte)).unwrap_or(rest.len());
        (end > 0 && rest[end..].starts_with('"')).then(|| rest[..end].to_owned())
    })
}

fn usage_block(text: &str) -> Option<&str> {
    let start = text.find("<usage>")? + "<usage>".len();
    let end = text[start..].find("</usage>")?;
    Some(&text[start..start + end])
}

fn usage_number(block: &str, key: &str) -> Option<i64> {
    block.match_indices(key).find_map(|(start, _)| {
        let rest = block[start + key.len()..].trim_start().strip_prefix(':')?.trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// Hand-back 報告:「The report follows:」之後、每行去掉兩格縮排;遇到沒有縮排的行停止。
fn hand_back_report(text: &str) -> Option<String> {
    let marker = text.find("The report follows:")?;
    let mut lines: Vec<&str> = Vec::new();
    for line in text[marker..].split('\n').skip(1) {
        if let Some(indented) = line.strip_prefix("  ") {
            lines.push(indented);
        } else if line.chars().all(char::is_whitespace) {
            lines.push("");
        } else {
            break;
        }
    }
    while lines.last().is_some_and(|line| line.chars().all(char::is_whitespace)) {
        lines.pop();
    }
    while lines.first().is_some_and(|line| line.chars().all(char::is_whitespace)) {
        lines.remove(0);
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// 前景結果顯示的報告:hand-back 框取報告;否則去掉尾端的 `agentId:` 行與 `<usage>` 區塊。
fn report(text: &str) -> String {
    if let Some(report) = hand_back_report(text) {
        return report;
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if let Some(usage) = lines.iter().rposition(|line| line.starts_with("<usage>")) {
        lines.truncate(usage);
    }
    if lines.last().is_some_and(|line| line.starts_with("agentId:")) {
        lines.pop();
    }
    lines.join("\n").trim().to_owned()
}

/// 會產生委派結果的工具:啟動與結果(Agent／Task／Workflow)、讓背景 agent 繼續的 SendMessage。
pub(crate) fn is_delegation_tool(name: &str) -> bool {
    matches!(name, "Agent" | "Task" | "Workflow" | "SendMessage")
}

/// 這個工具的結果可以帶哪些 outcome:SendMessage 只有 `resumed`,其餘不會有 `resumed`。
pub(crate) fn accepts(tool: &str, result: &DelegationResult) -> bool {
    (tool == "SendMessage") == (result.outcome == DelegationOutcome::Resumed)
}

/// 診斷:只記類別與 Agent 版本,不記內容。
pub fn unknown_diagnostic(agent_version: Option<&str>) -> String {
    format!("delegation_unknown agent=claude version={}", agent_version.unwrap_or("-"))
}

/// 解析一則工具結果的完整文字;沒有委派特徵回 `None`。
pub fn parse(text: &str, agent_version: Option<&str>) -> Option<DelegationResult> {
    let launched_async = text.starts_with("Async agent launched");
    let launched_workflow = text.starts_with("Workflow launched");
    if launched_async || launched_workflow {
        let mut result = DelegationResult::default();
        if launched_async {
            result.agent_id = id_after(text, "agentId:", "");
            if result.agent_id.is_some() {
                result.outcome = DelegationOutcome::AsyncLaunched;
            }
        } else {
            result.run_id = id_after(text, "Run ID:", "wf_");
            if result.run_id.is_some() {
                result.outcome = DelegationOutcome::WorkflowLaunched;
            }
        }
        if result.outcome == DelegationOutcome::Unknown {
            eprintln!("{}", unknown_diagnostic(agent_version));
        }
        return Some(result);
    }
    if let Some(resumed) = json_id(text, "resumedAgentId") {
        return Some(DelegationResult {
            outcome: DelegationOutcome::Resumed,
            resumed_agent_id: Some(resumed),
            ..DelegationResult::default()
        });
    }
    let usage = usage_block(text);
    let agent_id = id_after(text, "agentId:", "");
    let has_report = text.contains("The report follows:");
    if usage.is_none() && agent_id.is_none() && !has_report {
        return None;
    }
    Some(DelegationResult {
        outcome: DelegationOutcome::Completed,
        agent_id,
        tokens: usage.and_then(|block| usage_number(block, "subagent_tokens").or_else(|| usage_number(block, "total_tokens"))),
        tool_uses: usage.and_then(|block| usage_number(block, "tool_uses")),
        duration_ms: usage.and_then(|block| usage_number(block, "duration_ms")),
        report: Some(report(text)),
        ..DelegationResult::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_names_only_category_and_version() {
        assert_eq!(unknown_diagnostic(Some("2.1.340")), "delegation_unknown agent=claude version=2.1.340");
        assert_eq!(unknown_diagnostic(None), "delegation_unknown agent=claude version=-");
    }
}
