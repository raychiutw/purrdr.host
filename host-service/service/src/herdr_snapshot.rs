//! herdr `session.snapshot` 的結果解析成有型別的資料:缺少或格式不對的欄位一律是 `None`,項目不會因此消失。

use serde_json::{Value, json};

use crate::protocol::{AgentSession, AgentStatus};

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrSnapshot {
    pub workspaces: Vec<HerdrWorkspace>,
    pub tabs: Vec<HerdrTab>,
    pub panes: Vec<HerdrPane>,
    pub layouts: Vec<HerdrLayout>,
    /// 有 Agent 的 Pane,欄位與 `panes` 的項目相同。
    pub agents: Vec<HerdrPane>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrWorkspace {
    pub workspace_id: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrTab {
    pub tab_id: Option<String>,
    pub workspace_id: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrPane {
    pub pane_id: Option<String>,
    pub terminal_id: Option<String>,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    pub focused: Option<bool>,
    pub cwd: Option<String>,
    pub foreground_cwd: Option<String>,
    pub agent: Option<String>,
    pub agent_status: Option<AgentStatus>,
    pub terminal_title: Option<String>,
    pub terminal_title_stripped: Option<String>,
    pub session: Option<HerdrSession>,
    pub viewport_rows: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrSession {
    pub source: Option<String>,
    pub agent: Option<String>,
    pub kind: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrLayout {
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    pub zoomed: Option<bool>,
    pub area: HerdrRect,
    pub focused_pane_id: Option<String>,
    pub panes: Vec<HerdrLayoutPane>,
    pub splits: Vec<HerdrLayoutSplit>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrLayoutPane {
    pub pane_id: Option<String>,
    pub focused: Option<bool>,
    pub rect: HerdrRect,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct HerdrLayoutSplit {
    pub id: Option<String>,
    pub direction: Option<String>,
    pub ratio: Option<f64>,
    pub rect: HerdrRect,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct HerdrRect {
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl HerdrSnapshot {
    pub(crate) fn parse(result: &Value) -> Self {
        let snapshot = &result["snapshot"];
        HerdrSnapshot {
            workspaces: list(&snapshot["workspaces"], |workspace| HerdrWorkspace {
                workspace_id: text(&workspace["workspace_id"]),
                label: text(&workspace["label"]),
            }),
            tabs: list(&snapshot["tabs"], |tab| HerdrTab {
                tab_id: text(&tab["tab_id"]),
                workspace_id: text(&tab["workspace_id"]),
                label: text(&tab["label"]),
            }),
            panes: list(&snapshot["panes"], HerdrPane::parse),
            layouts: list(&snapshot["layouts"], HerdrLayout::parse),
            agents: list(&snapshot["agents"], HerdrPane::parse),
        }
    }

    pub(crate) fn agent(&self, pane_id: &str) -> Option<&HerdrPane> {
        find(&self.agents, pane_id)
    }

    /// 先找 Agent 的項目,沒有(純終端機 Pane)才找 `panes` 的。
    pub(crate) fn pane(&self, pane_id: &str) -> Option<&HerdrPane> {
        self.agent(pane_id).or_else(|| find(&self.panes, pane_id))
    }

    pub(crate) fn has_working_agent(&self) -> bool {
        self.agents.iter().any(|agent| agent.agent_status == Some(AgentStatus::Working))
    }

    /// 把和 `reported`(`raw` 更正前的解析結果)不同的 session 寫回 `raw`。
    pub(crate) fn write_sessions(&self, reported: &HerdrSnapshot, raw: &mut Value) {
        for (key, corrected, reported) in [("agents", &self.agents, &reported.agents), ("panes", &self.panes, &reported.panes)] {
            let entries = raw.get_mut("snapshot").and_then(|snapshot| snapshot.get_mut(key)?.as_array_mut());
            for ((corrected, reported), entry) in corrected.iter().zip(reported).zip(entries.into_iter().flatten()) {
                if corrected.session == reported.session {
                    continue;
                }
                match &corrected.session {
                    Some(session) => {
                        entry["agent_session"] = json!({"source": session.source, "agent": session.agent, "kind": session.kind, "value": session.value});
                    }
                    None => {
                        entry.as_object_mut().map(|entry| entry.remove("agent_session"));
                    }
                }
            }
        }
    }
}

impl HerdrPane {
    fn parse(entry: &Value) -> Self {
        HerdrPane {
            pane_id: text(&entry["pane_id"]),
            terminal_id: text(&entry["terminal_id"]),
            workspace_id: text(&entry["workspace_id"]),
            tab_id: text(&entry["tab_id"]),
            focused: entry["focused"].as_bool(),
            cwd: text(&entry["cwd"]),
            foreground_cwd: text(&entry["foreground_cwd"]),
            agent: text(&entry["agent"]),
            agent_status: entry["agent_status"].as_str().map(agent_status),
            terminal_title: text(&entry["terminal_title"]),
            terminal_title_stripped: text(&entry["terminal_title_stripped"]),
            session: entry["agent_session"].is_object().then(|| HerdrSession::parse(&entry["agent_session"])),
            viewport_rows: entry["scroll"]["viewport_rows"].as_u64(),
        }
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session.as_ref()?.value.as_deref()
    }

    /// 四個欄位都有的 session;缺任何一個就沒有。
    pub(crate) fn complete_session(&self) -> Option<AgentSession> {
        let session = self.session.clone()?;
        Some(AgentSession {
            source: session.source?,
            agent: session.agent?,
            kind: session.kind?,
            value: session.value?,
        })
    }
}

impl HerdrSession {
    fn parse(session: &Value) -> Self {
        HerdrSession {
            source: text(&session["source"]),
            agent: text(&session["agent"]),
            kind: text(&session["kind"]),
            value: text(&session["value"]),
        }
    }
}

impl HerdrLayout {
    fn parse(layout: &Value) -> Self {
        HerdrLayout {
            workspace_id: text(&layout["workspace_id"]),
            tab_id: text(&layout["tab_id"]),
            zoomed: layout["zoomed"].as_bool(),
            area: HerdrRect::parse(&layout["area"]),
            focused_pane_id: text(&layout["focused_pane_id"]),
            panes: list(&layout["panes"], |pane| HerdrLayoutPane {
                pane_id: text(&pane["pane_id"]),
                focused: pane["focused"].as_bool(),
                rect: HerdrRect::parse(&pane["rect"]),
            }),
            splits: list(&layout["splits"], |split| HerdrLayoutSplit {
                id: text(&split["id"]),
                direction: text(&split["direction"]),
                ratio: split["ratio"].as_f64(),
                rect: HerdrRect::parse(&split["rect"]),
            }),
        }
    }
}

impl HerdrRect {
    fn parse(rect: &Value) -> Self {
        HerdrRect {
            x: rect["x"].as_i64(),
            y: rect["y"].as_i64(),
            width: rect["width"].as_i64(),
            height: rect["height"].as_i64(),
        }
    }
}

/// herdr 的狀態名稱;不認得的是 `Unrecognized`。
pub(crate) fn agent_status(name: &str) -> AgentStatus {
    serde_json::from_value(Value::from(name)).unwrap_or(AgentStatus::Unrecognized)
}

fn find<'a>(entries: &'a [HerdrPane], pane_id: &str) -> Option<&'a HerdrPane> {
    entries.iter().find(|entry| entry.pane_id.as_deref() == Some(pane_id))
}

fn list<T>(value: &Value, parse: impl Fn(&Value) -> T) -> Vec<T> {
    value.as_array().into_iter().flatten().map(parse).collect()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests;
