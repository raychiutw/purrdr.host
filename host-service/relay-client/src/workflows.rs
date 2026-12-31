//! 對話裡啟動的 workflow 的進度。主機不會推送,由 client 定時問;沒有變就不重送內容。

use std::time::Duration;

use purrdr_protocol::{ClientMessage, ServerMessage, TranscriptWorkflowRun, WorkflowAgentState as AgentState, WorkflowRun};
use tokio::time::sleep;

use crate::capability::Capability;
use crate::conversation::{ConversationId, locate_path};
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet};
use crate::message::WorkflowId;

const POLL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkflowProgress {
    Known(Workflow),
    /// 主機看不懂紀錄,這是原文;不知道結束了沒有。
    Raw(String),
}

/// 一個 workflow 現在的樣子。文字是原文(可能有多行與控制字元)。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Workflow {
    pub name: Option<String>,
    pub summary: Option<String>,
    /// 假的就是結束了;有沒有做成看各個 Agent。
    pub is_running: bool,
    /// 能不能以 [`Connection::stop_workflow`](crate::Connection::stop_workflow) 只停這一個;主機較舊時一律是假的。
    pub can_stop: bool,
    /// 現在是第幾個階段,從 1 起;結束了或主機不知道時是空的。
    pub current_phase: Option<u64>,
    /// 一共幾個階段;主機不知道時是空的。`phases` 執行中只有已經開始的,不能拿來數。
    pub phase_count: Option<u64>,
    pub phases: Vec<WorkflowPhase>,
    pub logs: Vec<String>,
    pub duration: Option<Duration>,
    pub tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkflowPhase {
    pub title: String,
    pub detail: Option<String>,
    pub agents: Vec<WorkflowAgent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkflowAgent {
    pub label: String,
    pub model: Option<String>,
    pub state: WorkflowAgentState,
    /// 現在在做什麼。
    pub activity: Option<String>,
    /// 結果的開頭。
    pub result: Option<String>,
    pub error: Option<String>,
    pub duration: Option<Duration>,
    pub tokens: Option<u64>,
    pub tool_calls: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkflowAgentState {
    Running,
    Completed,
    Failed,
    /// 這個版本不認得的。
    Unrecognized,
}

fn count(number: Option<i64>) -> Option<u64> {
    number.and_then(|number| u64::try_from(number).ok())
}

fn duration(milliseconds: Option<i64>) -> Option<Duration> {
    count(milliseconds).map(Duration::from_millis)
}

impl Workflow {
    fn of(run: WorkflowRun, can_stop: bool) -> Self {
        let phases = run.phases.into_iter().map(|phase| WorkflowPhase {
            title: phase.title,
            detail: phase.detail,
            agents: phase.agents.into_iter().map(WorkflowAgent::of).collect(),
        });
        Workflow {
            name: run.name,
            summary: run.summary,
            is_running: run.is_running,
            can_stop,
            current_phase: count(run.current_phase),
            phase_count: count(run.phase_count),
            phases: phases.collect(),
            logs: run.logs,
            duration: duration(run.duration_ms),
            tokens: count(run.total_tokens),
        }
    }
}

impl WorkflowAgent {
    fn of(agent: purrdr_protocol::WorkflowAgent) -> Self {
        WorkflowAgent {
            label: agent.label,
            model: agent.model,
            state: match agent.state {
                AgentState::Running => WorkflowAgentState::Running,
                AgentState::Completed => WorkflowAgentState::Completed,
                AgentState::Failed => WorkflowAgentState::Failed,
                AgentState::Unrecognized => WorkflowAgentState::Unrecognized,
            },
            activity: agent.activity,
            result: agent.result_preview,
            error: agent.error,
            duration: duration(agent.duration_ms),
            tokens: count(agent.tokens),
            tool_calls: count(agent.tool_calls),
        }
    }
}

/// 開著的 workflow 進度。放掉就停止。
pub struct WorkflowUpdates(Feed<WorkflowProgress>);

impl WorkflowUpdates {
    pub(crate) fn start(host: Host, conversation: ConversationId, workflow: WorkflowId) -> Self {
        WorkflowUpdates(Feed::start(host, Reader { conversation, workflow }))
    }

    /// 下一次變化,先是現在的樣子。錯誤表示暫時讀不到、仍在重試(剛啟動時主機可能還沒有紀錄);`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<WorkflowProgress, Error>> {
        self.0.next().await
    }
}

struct Reader {
    conversation: ConversationId,
    workflow: WorkflowId,
}

impl Follow for Reader {
    type Update = WorkflowProgress;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<WorkflowProgress>) -> Result<(), Error> {
        host.require(Capability::Workflows)?;
        let mut path = locate_path(host, &self.conversation).await?;
        let mut is_just_located = true;
        let mut known = None;
        let mut shown: Option<Workflow> = None;
        loop {
            let ask = |request_id| {
                ClientMessage::TranscriptWorkflowRun(TranscriptWorkflowRun {
                    request_id,
                    path: path.clone(),
                    run_id: self.workflow.0.clone(),
                    known_checksum: known.clone(),
                })
            };
            let read = match host.request(ask).await? {
                ServerMessage::TranscriptWorkflowRunResult(read) => read,
                ServerMessage::ErrorMessage(_) if !is_just_located => {
                    path = locate_path(host, &self.conversation).await?;
                    is_just_located = true;
                    continue;
                }
                ServerMessage::ErrorMessage(error) => return Err(Error::of_host(&error)),
                _ => return Err(Error::ConnectionFailed),
            };
            is_just_located = false;
            known = Some(read.checksum);
            let can_stop = read.can_stop == Some(true);
            match (read.run, read.content) {
                (Some(run), _) => {
                    let workflow = shown.insert(Workflow::of(run, can_stop));
                    outlet.publish(WorkflowProgress::Known(workflow.clone())).await;
                }
                (None, Some(raw)) => {
                    shown = None;
                    outlet.publish(WorkflowProgress::Raw(raw)).await;
                }
                (None, None) => {
                    if let Some(workflow) = shown.as_mut().filter(|workflow| workflow.can_stop != can_stop) {
                        workflow.can_stop = can_stop;
                        outlet.publish(WorkflowProgress::Known(workflow.clone())).await;
                    }
                }
            }
            sleep(POLL).await;
        }
    }
}
