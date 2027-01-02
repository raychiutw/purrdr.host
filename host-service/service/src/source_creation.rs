//! 在其他 Agent 來源新增一般聊天、專案對話、Bot 與 Bot 群組:`agent_source.*`。
//!
//! 能選什麼、名稱的規則與怎麼建立都由來源決定;這裡只管主機自己的限制:允許的資料夾,與使用者有沒有關掉略過權限。

use std::path::Path;

use crate::agent_arguments::BYPASS_PERMISSIONS;
use crate::agent_sessions::ConnectionSessions;
use crate::agent_source::{ActFailure, AddEnd, CreateEnd, NewInSource};
use crate::file_scope::{FileScope, ScopeError};
use crate::host_policy;
use crate::http::blocking;
use crate::protocol::{
    AgentSourceAddProject, AgentSourceAddProjectResult, AgentSourceCreate, AgentSourceCreateOptions, AgentSourceCreateOptionsResult, AgentSourceCreateOutcome,
    AgentSourceCreateReason, AgentSourceCreateResult, AgentSourceProjects, AgentSourceProjectsResult,
};

pub(crate) struct SourceCreation<'a> {
    pub sessions: &'a ConnectionSessions,
    pub home: Option<&'a Path>,
    pub state_directory: &'a Path,
}

/// 請求要新增的那一個;不是剛好一個時是 `None`。
pub(crate) fn requested(request: &AgentSourceCreate) -> Option<NewInSource> {
    match (&request.chat, &request.project, &request.bot, &request.bot_group) {
        (Some(chat), None, None, None) => Some(NewInSource::PlainChat(chat.clone())),
        (None, Some(chat), None, None) if chat.workspace_id.is_some() != chat.new_workspace_name.is_some() => Some(NewInSource::Chat(chat.clone())),
        (None, None, Some(bot), None) => Some(NewInSource::Bot(bot.clone())),
        (None, None, None, Some(group)) => Some(NewInSource::BotGroup(group.clone())),
        _ => None,
    }
}

impl SourceCreation<'_> {
    pub(crate) async fn projects(&self, request: AgentSourceProjects) -> Result<AgentSourceProjectsResult, ActFailure> {
        Ok(AgentSourceProjectsResult {
            projects: self.sessions.creating(&request.source)?.projects().await?,
            request_id: request.request_id,
        })
    }

    pub(crate) async fn options(&self, request: AgentSourceCreateOptions) -> Result<AgentSourceCreateOptionsResult, ActFailure> {
        let source = self.sessions.creating(&request.source)?;
        let mut options = source.options(request.kind, request.agent, request.model, request.workspace_id).await?;
        if let Some(choices) = options.choices.as_mut()
            && !self.allows_bypass().await
        {
            choices.permission_modes.retain(|mode| mode != BYPASS_PERMISSIONS);
        }
        Ok(AgentSourceCreateOptionsResult {
            request_id: request.request_id,
            agents: options.agents,
            default_agent: options.default_agent,
            choices: options.choices,
            bots: options.bots,
            fields: options.fields,
        })
    }

    pub(crate) async fn add_project(&self, request: AgentSourceAddProject) -> Result<AgentSourceAddProjectResult, ActFailure> {
        let source = self.sessions.creating(&request.source)?;
        let result = |outcome, reason, project_id| AgentSourceAddProjectResult {
            request_id: request.request_id.clone(),
            outcome,
            reason,
            project_id,
        };
        let refused = |reason| Ok(result(AgentSourceCreateOutcome::Refused, Some(reason), None));
        let (state_directory, home, path) = (self.state_directory.to_owned(), self.home.map(Path::to_owned), request.path.clone());
        let found = blocking(move || {
            let scoped = FileScope::load(&state_directory, home.as_deref()).resolve_existing(&path)?;
            if scoped.resolved.is_dir() {
                Ok(scoped.resolved)
            } else {
                Err(ScopeError::NotFound)
            }
        });
        let folder = match found.await {
            Ok(folder) => folder,
            Err(ScopeError::NotFound) => return refused(AgentSourceCreateReason::FolderNotFound),
            Err(ScopeError::InvalidPath | ScopeError::OutOfScope | ScopeError::PermissionDenied) => {
                return refused(AgentSourceCreateReason::FolderNotAllowed);
            }
        };
        match source.add_project(&folder).await? {
            AddEnd::Added { project } => Ok(result(AgentSourceCreateOutcome::Created, None, Some(project))),
            AddEnd::Refused(reason) => refused(reason),
            AddEnd::Unproven => Ok(result(AgentSourceCreateOutcome::Unconfirmed, None, None)),
        }
    }

    pub(crate) async fn create(&self, request: AgentSourceCreate, new: NewInSource, key: &str) -> Result<AgentSourceCreateResult, ActFailure> {
        let source = self.sessions.creating(&request.source)?;
        let wants_bypass = matches!(&new, NewInSource::Bot(bot) if bot.permission_mode.as_deref() == Some(BYPASS_PERMISSIONS));
        let end = if wants_bypass && !self.allows_bypass().await {
            CreateEnd::Refused(AgentSourceCreateReason::OptionUnavailable)
        } else {
            source.create(new, key).await?
        };
        let mut result = AgentSourceCreateResult {
            request_id: request.request_id,
            outcome: AgentSourceCreateOutcome::Unconfirmed,
            reason: None,
            conversation: None,
            workspace_id: None,
            first_message: None,
            chat_not_opened: None,
        };
        match end {
            CreateEnd::Created {
                session,
                workspace,
                first_message,
            } => {
                result.outcome = AgentSourceCreateOutcome::Created;
                result.conversation = session.map(|key| format!("{}:{key}", request.source));
                result.workspace_id = workspace;
                result.first_message = first_message;
            }
            CreateEnd::BotOnly => {
                result.outcome = AgentSourceCreateOutcome::Created;
                result.chat_not_opened = Some(true);
            }
            CreateEnd::WorkspaceOnly { workspace, reason } => {
                result.outcome = AgentSourceCreateOutcome::WorkspaceOnly;
                result.workspace_id = Some(workspace);
                result.reason = Some(reason);
            }
            CreateEnd::Refused(reason) => {
                result.outcome = AgentSourceCreateOutcome::Refused;
                result.reason = Some(reason);
            }
            CreateEnd::Unproven { workspace } => result.workspace_id = workspace,
        }
        Ok(result)
    }

    async fn allows_bypass(&self) -> bool {
        let state_directory = self.state_directory.to_owned();
        blocking(move || host_policy::allows_bypass_permissions(&state_directory)).await
    }
}
