//! 從 Workspace 新增 worktree,並事先判斷它是不是 Git 專案。

use std::collections::BTreeSet;

use purrdr_protocol::{ClientMessage, ErrorCode, GitStatus, ServerMessage, WorktreeCreate};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::{CREATE_TIMEOUT, NewTab};
use crate::workspaces::{Workspace, WorkspaceId};

/// 主機接受的分支名稱最多幾個 bytes。
const BRANCH_LENGTH: usize = 200;

/// 新增 worktree 沒有完成的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorktreeError {
    pub reason: Error,
    /// 主機上的 git 說的原因,已去掉控制字元,可能有好幾行;用主機的語言。只有 [`Error::WorktreeRefused`] 可能有。
    pub detail: Option<String>,
}

impl From<Error> for WorktreeError {
    fn from(reason: Error) -> Self {
        WorktreeError { reason, detail: None }
    }
}

impl std::fmt::Display for WorktreeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(formatter)
    }
}

impl std::error::Error for WorktreeError {}

/// 一個 Workspace 是不是 Git 專案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitProject {
    Yes,
    No,
    /// 主機判斷不了。
    Unknown,
}

pub(crate) async fn create(host: &Host, workspace: &WorkspaceId, branch: &str) -> Result<NewTab, WorktreeError> {
    host.may_write()?;
    if !is_accepted(branch) {
        return Err(Error::InvalidBranch.into());
    }
    let create = |request_id| {
        ClientMessage::WorktreeCreate(WorktreeCreate {
            request_id,
            workspace_id: workspace.0.clone(),
            branch: branch.to_owned(),
        })
    };
    let answer = host.try_change(Capability::Worktrees, CREATE_TIMEOUT, Error::InvalidBranch, create).await;
    match answer {
        Ok(ServerMessage::WorktreeCreateResult(created)) => Ok(NewTab::in_new_workspace(created.workspace_id, created.root_pane_id)?),
        Ok(_) => Err(Error::OutcomeUnknown.into()),
        Err((Error::WorktreeRefused, said)) => Err(WorktreeError {
            reason: Error::WorktreeRefused,
            detail: said.map(|said| readable(&said.message)).filter(|said| !said.is_empty()),
        }),
        Err((reason, _)) => Err(reason.into()),
    }
}

fn is_accepted(branch: &str) -> bool {
    let refused = |character: char| character.is_whitespace() || character.is_control() || "~^:?*[\\".contains(character);
    !branch.is_empty() && branch.len() <= BRANCH_LENGTH && !branch.starts_with('-') && !branch.contains("..") && !branch.contains(refused)
}

fn readable(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(printable).filter(|line| !line.is_empty()).collect();
    lines.join("\n")
}

/// 主機只看得到有 Agent 的資料夾;每個 Pane 的資料夾都問得到而且答案相同才算知道。
pub(crate) async fn git_project(host: &Host, workspace: &Workspace) -> Result<GitProject, Error> {
    host.require(Capability::GitProjects)?;
    let panes: Vec<_> = workspace.tabs.iter().flat_map(|tab| &tab.panes).collect();
    let with_agent: BTreeSet<&str> = panes
        .iter()
        .filter(|pane| pane.agent.is_some())
        .filter_map(|pane| pane.folder.as_deref())
        .collect();
    if with_agent.is_empty()
        || !panes
            .iter()
            .all(|pane| pane.folder.as_deref().is_some_and(|folder| with_agent.contains(folder)))
    {
        return Ok(GitProject::Unknown);
    }
    let mut known = None;
    for folder in with_agent {
        let answer = ask(host, folder).await?;
        if answer == GitProject::Unknown || known.is_some_and(|known| known != answer) {
            return Ok(GitProject::Unknown);
        }
        known = Some(answer);
    }
    Ok(known.unwrap_or(GitProject::Unknown))
}

async fn ask(host: &Host, folder: &str) -> Result<GitProject, Error> {
    let status = |request_id| {
        ClientMessage::GitStatus(GitStatus {
            request_id,
            cwd: folder.to_owned(),
        })
    };
    match host.request(status).await? {
        ServerMessage::GitStatusResult(_) => Ok(GitProject::Yes),
        ServerMessage::ErrorMessage(error) => match error.code {
            ErrorCode::NotGitRepository => Ok(GitProject::No),
            ErrorCode::CwdNotAllowed | ErrorCode::InternalError | ErrorCode::InvalidMessage => Ok(GitProject::Unknown),
            _ => Err(Error::reason(&error)),
        },
        _ => Err(Error::ConnectionFailed),
    }
}
