//! 委派(subagent／workflow)工具結果的結構化資訊(raychiutw/purrdr.host#343、purrdr.ios#1401)。
//!
//! 取代 app 端比對 `Async agent launched`、`agentId:`、`<usage>`、`The report follows:` 等文字:
//! 主機解析 Claude Code 的工具結果文字,在 `toolResult` 片段多帶 `delegation`。
//! 只對委派工具(`DelegationTool`)的結果判讀,工具名由呼叫 id 對出(`transcript_reader`);
//! 委派工具的結果一律帶 `delegation`,看不懂時 `outcome` 是 `unknown` 並記診斷(`interpretation_diagnostics`,只記類別與 Agent 版本)。

use serde::Serialize;

use crate::interpretation_diagnostics::{Interpretation, note_unknown};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DelegationTool {
    Agent,
    Task,
    Workflow,
    SendMessage,
}

impl DelegationTool {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "Agent" => Some(Self::Agent),
            "Task" => Some(Self::Task),
            "Workflow" => Some(Self::Workflow),
            "SendMessage" => Some(Self::SendMessage),
            _ => None,
        }
    }

    /// 呼叫表記的工具名(Delegation 呼叫片段沒有原名,依種類記)。
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Task => "Task",
            Self::Workflow => "Workflow",
            Self::SendMessage => "SendMessage",
        }
    }

    /// 這個工具的結果只可能是 `resumed`(SendMessage),或只可能不是(其餘)。
    fn only_resumes(self) -> bool {
        self == Self::SendMessage
    }
}

/// 解析一則委派工具結果的完整文字;一律回結果,看不懂是 `unknown`(並記診斷)。
pub(crate) fn interpret(tool: DelegationTool, text: &str, agent_version: Option<&str>) -> DelegationResult {
    let unknown = || {
        note_unknown(Interpretation::DelegationResult, agent_version);
        DelegationResult::default()
    };
    if tool.only_resumes() {
        return match json_id(text, "resumedAgentId") {
            Some(resumed) => DelegationResult {
                outcome: DelegationOutcome::Resumed,
                resumed_agent_id: Some(resumed),
                ..DelegationResult::default()
            },
            None => unknown(),
        };
    }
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
            note_unknown(Interpretation::DelegationResult, agent_version);
        }
        return result;
    }
    if text.trim().is_empty() {
        return unknown();
    }
    // 前景結果:報告與用量(沒有的欄位就缺席)。
    let usage = usage_block(text);
    DelegationResult {
        outcome: DelegationOutcome::Completed,
        agent_id: id_after(text, "agentId:", ""),
        tokens: usage.and_then(|block| usage_number(block, "subagent_tokens").or_else(|| usage_number(block, "total_tokens"))),
        tool_uses: usage.and_then(|block| usage_number(block, "tool_uses")),
        duration_ms: usage.and_then(|block| usage_number(block, "duration_ms")),
        report: Some(report(text)),
        ..DelegationResult::default()
    }
}
