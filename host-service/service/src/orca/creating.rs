//! 在 Orca 新增一般聊天、專案對話、Bot 與 Bot 群組,以及新增前要選的項目。
//!
//! 新的工作區分兩步:先 `worktree.create`,再對它 `agent.launchReplay`。一次做完的 `create-worktree` 在 Agent
//! 沒有啟動時不說工作區有沒有建好。兩步都帶同一個識別碼,重送時 Orca 回原來的結果。

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::actions::operation_id;
use super::calls::{CALL_TIMEOUT, CallFailure, OrcaCalls, Reply};
use super::chats::{Chats, chat_key, text};
use super::controls::{self, CLAUDE};
use super::creation::plain_chats_trouble;
use super::link::OrcaFeatures;
use super::new_groups::{self, Known};
use super::source;
use super::terminals::UNDECIDED;
use crate::agent_source::{ActFailure, AddEnd, CreateEnd, CreateOptions, NewInSource};
use crate::http::blocking;
use crate::protocol::{
    AdeCannotCreateReason, AdeCreatableKind, AgentSourceAgent, AgentSourceAgentChoices, AgentSourceBot, AgentSourceCreateField, AgentSourceCreateFieldName,
    AgentSourceCreateReason, AgentSourceFirstMessage, AgentSourceModel, AgentSourceNewBot, AgentSourceNewBotGroup, AgentSourceNewChat, AgentSourceNewPlainChat,
    AgentSourceOpening, AgentSourceProject, AgentSourceWorkspace,
};
use crate::running_service::unix_millis;

/// Orca 第一次列出模型最多要這麼久。
const CATALOG_TIMEOUT: Duration = Duration::from_secs(90);
const WORKSPACE_TIMEOUT: Duration = Duration::from_secs(120);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(90);
/// 建立群組時 Orca 先替每個 Bot 開好對話才回。
const MAKE_TIMEOUT: Duration = Duration::from_secs(120);
const LIST_CHECKS: usize = 15;
const LIST_CHECK_INTERVAL: Duration = Duration::from_millis(200);
/// Orca 不給上限時只回 200 個。
const EVERY_WORKSPACE: usize = 100_000;
const NAME_LIMIT: usize = 64;
const GROUP_LIMIT: usize = 32;
const LOCAL_HOST: &str = "local";
/// Orca 裡不屬於任何專案的工作區,每台都是這個 id;資料夾由使用者在 Orca 設定。
const PLAIN_CHATS: &str = "global-floating-terminal";
const AUTO: &str = "auto";
const UNKNOWN_RESULT: &str = "agent_session_operation_unknown";

async fn ask(calls: &OrcaCalls, method: &'static str, params: Value, limit: Duration) -> Result<Value, ActFailure> {
    calls.call_within(method, params, limit).await.map_err(|failure| match failure {
        CallFailure::Refused(code) if code == "method_not_found" => ActFailure::Unsupported,
        _ => ActFailure::Unavailable,
    })
}

fn rows(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

fn is_here(host: &Value) -> bool {
    host.is_null() || host == LOCAL_HOST
}

pub(super) async fn projects(calls: &OrcaCalls) -> Result<Vec<AgentSourceProject>, ActFailure> {
    let limit = CALL_TIMEOUT;
    let (repos, workspaces) = tokio::try_join!(
        ask(calls, "repo.list", json!({}), limit),
        ask(calls, "worktree.list", json!({ "limit": EVERY_WORKSPACE }), limit),
    )?;
    let here = rows(&repos["repos"]).filter(|repo| repo["connectionId"].is_null() && is_here(&repo["executionHostId"]));
    Ok(here.filter_map(|repo| project(repo, &workspaces["worktrees"])).collect())
}

fn project(repo: &Value, workspaces: &Value) -> Option<AgentSourceProject> {
    let id = text(repo, "id")?;
    let own = rows(workspaces).filter(|workspace| {
        let is_open = workspace["isArchived"] != true && is_here(&workspace["hostId"]);
        is_open && workspace["repoId"].as_str() == Some(&id)
    });
    Some(AgentSourceProject {
        name: text(repo, "displayName")?,
        path: text(repo, "path")?,
        can_add_workspace: repo["kind"] != "folder",
        workspaces: own.filter_map(workspace).collect(),
        id,
    })
}

fn workspace(row: &Value) -> Option<AgentSourceWorkspace> {
    let branch = text(row, "branch").map(|branch| branch.trim_start_matches("refs/heads/").to_owned());
    Some(AgentSourceWorkspace {
        id: text(row, "id")?,
        name: text(row, "displayName").or_else(|| branch.clone())?,
        path: text(row, "path")?,
        branch,
    })
}

pub(super) async fn options(
    calls: &OrcaCalls,
    features: OrcaFeatures,
    kind: AdeCreatableKind,
    agent: Option<String>,
    model: Option<String>,
    workspace: Option<String>,
) -> Result<CreateOptions, ActFailure> {
    if kind == AdeCreatableKind::Chat {
        require_plain_chats(calls, features).await?;
    }
    let (agents, default_agent) = match kind {
        AdeCreatableKind::Chat | AdeCreatableKind::Project => agents_for_chats(calls, workspace.as_deref()).await?,
        AdeCreatableKind::Bot => agents_for_bots(calls).await?,
        AdeCreatableKind::BotGroup => {
            return Ok(CreateOptions {
                bots: Some(bots(calls).await?),
                ..CreateOptions::default()
            });
        }
        AdeCreatableKind::Unrecognized => return Err(ActFailure::Unsupported),
    };
    let choices = match agent {
        Some(agent) => {
            let models = models(calls, &agent, model.as_deref(), workspace.as_deref()).await?;
            let has_modes = kind == AdeCreatableKind::Bot;
            let permission_modes = controls::offered_modes(&agent).filter(|_| has_modes).map(str::to_owned).collect();
            Some(AgentSourceAgentChoices { models, permission_modes })
        }
        None => None,
    };
    Ok(CreateOptions {
        agents: Some(agents),
        default_agent,
        choices,
        bots: None,
        fields: (kind == AdeCreatableKind::Chat).then(plain_chat_fields),
    })
}

fn plain_chat_fields() -> Vec<AgentSourceCreateField> {
    let fields = [
        (AgentSourceCreateFieldName::Agent, true),
        (AgentSourceCreateFieldName::Opening, true),
        (AgentSourceCreateFieldName::Model, false),
        (AgentSourceCreateFieldName::Effort, false),
        (AgentSourceCreateFieldName::FirstMessage, false),
    ];
    fields.map(|(name, is_required)| AgentSourceCreateField { name, is_required }).to_vec()
}

async fn require_plain_chats(calls: &OrcaCalls, features: OrcaFeatures) -> Result<(), ActFailure> {
    match plain_chats_trouble(calls, features).await {
        None => Ok(()),
        Some(AdeCannotCreateReason::Unknown) => Err(ActFailure::Unavailable),
        Some(_) => Err(ActFailure::Unsupported),
    }
}

async fn agents_for_chats(calls: &OrcaCalls, workspace: Option<&str>) -> Result<(Vec<AgentSourceAgent>, Option<String>), ActFailure> {
    let limit = CALL_TIMEOUT;
    let place = workspace.map_or_else(|| json!({}), |workspace| json!({ "worktreeId": workspace }));
    let (installed, chats) = tokio::join!(
        ask(calls, "preflight.installedAgents", place, limit),
        ask(calls, "bots.agentChoices", json!({}), limit),
    );
    let installed = installed?;
    let cannot_chat: HashSet<&str> = match &chats {
        Ok(choices) => rows(&choices["newChatAgents"])
            .filter(|entry| entry["unavailable"].is_string())
            .filter_map(|entry| entry["agent"].as_str())
            .collect(),
        Err(_) => HashSet::new(),
    };
    let can_chat: Option<HashSet<&str>> = chats
        .as_ref()
        .ok()
        .map(|choices| rows(&choices["newChatAgents"]).filter_map(|entry| entry["agent"].as_str()).collect());
    let turned_off: Vec<&str> = rows(&installed["settings"]["disabledTuiAgents"]).filter_map(Value::as_str).collect();
    let agents: Vec<AgentSourceAgent> = rows(&installed["agents"])
        .filter_map(Value::as_str)
        .filter(|agent| !turned_off.contains(agent))
        .map(|agent| {
            let chats = !cannot_chat.contains(agent) && can_chat.as_ref().is_none_or(|known| known.contains(agent));
            let opens = chats.then_some(AgentSourceOpening::Chat).into_iter().chain([AgentSourceOpening::Terminal]);
            AgentSourceAgent {
                agent: agent.to_owned(),
                opens: opens.collect(),
            }
        })
        .collect();
    let suggested = [
        &installed["settings"]["defaultTuiAgent"],
        chats.as_ref().map_or(&Value::Null, |choices| &choices["defaultAgent"]),
    ];
    let default_agent = suggested
        .iter()
        .filter_map(|agent| agent.as_str())
        .find(|agent| agents.iter().any(|offered| offered.agent == *agent))
        .map(str::to_owned);
    Ok((agents, default_agent))
}

async fn agents_for_bots(calls: &OrcaCalls) -> Result<(Vec<AgentSourceAgent>, Option<String>), ActFailure> {
    let choices = ask(calls, "bots.agentChoices", json!({}), CALL_TIMEOUT).await?;
    let agents: Vec<AgentSourceAgent> = rows(&choices["agents"])
        .filter_map(Value::as_str)
        .filter(|agent| choices["unavailable"][*agent].is_null())
        .map(|agent| AgentSourceAgent {
            agent: agent.to_owned(),
            opens: vec![AgentSourceOpening::Chat],
        })
        .collect();
    let default_agent = text(&choices, "defaultAgent").filter(|agent| agents.iter().any(|offered| offered.agent == *agent));
    Ok((agents, default_agent))
}

async fn bots(calls: &OrcaCalls) -> Result<Vec<AgentSourceBot>, ActFailure> {
    let list = ask(calls, "bots.list", Value::Null, CALL_TIMEOUT).await?;
    if list["botsEnabled"] == false {
        return Err(ActFailure::Unsupported);
    }
    let projects = match rows(&list["bots"]).any(|bot| text(bot, "projectId").is_some()) {
        true => ask(calls, "project.list", json!({}), CALL_TIMEOUT).await.unwrap_or_default(),
        false => Value::Null,
    };
    let bot = |bot: &Value| {
        Some(AgentSourceBot {
            id: text(bot, "id")?,
            name: text(bot, "name")?,
            agent: text(bot, "agent"),
            project: text(bot, "projectId").and_then(|project| project_name(&projects, &project)),
        })
    };
    Ok(rows(&list["bots"]).filter_map(bot).collect())
}

/// 對不到剛好一個專案時是空的。
fn project_name(projects: &Value, id: &str) -> Option<String> {
    let mut found = rows(&projects["projects"]).filter(|project| project["id"].as_str() == Some(id));
    match (found.next(), found.next()) {
        (Some(project), None) => text(project, "displayName"),
        _ => None,
    }
}

/// `None` 是 Orca 這次沒有這種 Agent 的清單。有些 Agent 的推理強度要帶著選好的模型(`picked`)問,Orca 才會去查。
async fn models(calls: &OrcaCalls, agent: &str, picked: Option<&str>, workspace: Option<&str>) -> Result<Option<Vec<AgentSourceModel>>, ActFailure> {
    let mut params = json!({ "agent": agent, "waitForListing": true });
    if let Some(workspace) = workspace {
        params["worktree"] = json!(selector(workspace));
    }
    let about_picked = match picked {
        Some(model) => {
            let mut about_model = params.clone();
            about_model["selectedModel"] = json!(model);
            Some(calls.call_within("agentSession.modelCatalog", about_model, CATALOG_TIMEOUT).await)
        }
        None => None,
    };
    // 舊版 Orca 不收 `selectedModel`,逐模型查詢也可能逾時或沒給清單:照沒選模型再問,不比原本拿到的少。
    let answered = match about_picked {
        Some(Ok(catalog)) if catalog["models"].is_array() => Ok(catalog),
        Some(Err(failure @ (CallFailure::NotSent | CallFailure::Disconnected))) => Err(failure),
        _ => calls.call_within("agentSession.modelCatalog", params, CATALOG_TIMEOUT).await,
    };
    let catalog = match answered {
        Ok(catalog) => catalog,
        Err(CallFailure::Refused(_) | CallFailure::NoAnswer) => return Ok(None),
        Err(CallFailure::NotSent | CallFailure::Disconnected) => return Err(ActFailure::Unavailable),
    };
    if !catalog["models"].is_array() {
        return Ok(None);
    }
    let names_default = catalog["listingNamesConfiguredModel"] != false;
    let model = |row: &Value| {
        let value = text(row, "id").filter(|_| row["hidden"] != true)?;
        let cannot_auto = agent == CLAUDE && row["supportsAutoMode"] != true;
        let effort_options = levels(&row["efforts"]);
        Some(AgentSourceModel {
            effort_options_unknown: (row["effortsKnown"] == false && effort_options.is_empty()).then_some(true),
            display: text(row, "label").unwrap_or_else(|| value.clone()),
            is_default: names_default && row["isDefault"] == true,
            default_effort: text(row, "defaultEffort"),
            effort_options,
            chat_effort_options: Some(levels(&row["chatEfforts"])).filter(|levels| !levels.is_empty()),
            unavailable_permission_modes: cannot_auto.then(|| vec![AUTO.to_owned()]),
            value,
        })
    };
    Ok(Some(rows(&catalog["models"]).filter_map(model).collect()))
}

fn levels(offered: &Value) -> Vec<String> {
    rows(offered).filter_map(|level| text(level, "value")).collect()
}

/// 要用的設定是不是 Orca 現在有的;它沒有這種 Agent 的清單時無從檢查,當成有。
async fn offers(calls: &OrcaCalls, agent: &str, workspace: Option<&str>, picked: Picked<'_>) -> Result<bool, ActFailure> {
    if picked.model.is_none() && picked.effort.is_none() && picked.mode != Some(AUTO) {
        return Ok(true);
    }
    let Some(models) = models(calls, agent, picked.effort.and(picked.model).map(String::as_str), workspace).await? else {
        return Ok(true);
    };
    let model = models.iter().find(|model| picked.model.map_or(model.is_default, |id| model.value == *id));
    let Some(model) = model else { return Ok(picked.model.is_none()) };
    let chat_only = model.chat_effort_options.iter().flatten().filter(|_| picked.is_chat);
    let mut efforts = model.effort_options.iter().chain(chat_only);
    let has_effort = picked.effort.is_none_or(|level| efforts.any(|offered| offered == level));
    let mut cannot = model.unavailable_permission_modes.iter().flatten();
    Ok(has_effort && cannot.all(|mode| Some(mode.as_str()) != picked.mode))
}

#[derive(Clone, Copy)]
struct Picked<'a> {
    model: Option<&'a String>,
    effort: Option<&'a String>,
    mode: Option<&'a str>,
    is_chat: bool,
}

fn selector(id: &str) -> String {
    format!("id:{id}")
}

pub(super) async fn add_project(calls: &OrcaCalls, folder: &Path) -> Result<AddEnd, ActFailure> {
    let Some(path) = folder.to_str() else {
        return Ok(AddEnd::Refused(AgentSourceCreateReason::Refused));
    };
    let is_git = {
        let git = folder.join(".git");
        blocking(move || git.exists()).await
    };
    let params = json!({ "path": path, "kind": if is_git { "git" } else { "folder" } });
    match calls.call("repo.add", params).await {
        Ok(added) => Ok(text(&added["repo"], "id").map_or(AddEnd::Unproven, |project| AddEnd::Added { project })),
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) if code == "method_not_found" => Err(ActFailure::Unsupported),
        Err(CallFailure::Refused(code)) if !UNDECIDED.contains(&code.as_str()) => Ok(AddEnd::Refused(AgentSourceCreateReason::Refused)),
        Err(CallFailure::Refused(_) | CallFailure::Disconnected | CallFailure::NoAnswer) => Ok(AddEnd::Unproven),
    }
}

/// 這一步沒有成功的原因:確定沒做的原因,或不知道結果。
enum Failed {
    NotSent,
    Never(AgentSourceCreateReason),
    Unknown,
}

impl Failed {
    /// 還沒建立任何東西時的結果。
    fn before_anything(self) -> Result<CreateEnd, ActFailure> {
        match self {
            Failed::NotSent => Err(ActFailure::Unavailable),
            Failed::Never(reason) => Ok(CreateEnd::Refused(reason)),
            Failed::Unknown => Ok(CreateEnd::Unproven { workspace: None }),
        }
    }
}

fn failed(failure: CallFailure, reason_of: impl FnOnce(&str) -> Option<AgentSourceCreateReason>) -> Failed {
    match failure {
        CallFailure::NotSent => Failed::NotSent,
        CallFailure::Refused(code) => reason_of(&code).map_or(Failed::Unknown, Failed::Never),
        CallFailure::Disconnected | CallFailure::NoAnswer => Failed::Unknown,
    }
}

pub(super) async fn create(calls: &OrcaCalls, features: OrcaFeatures, new: NewInSource, key: &str) -> Result<CreateEnd, ActFailure> {
    let is_offered = match &new {
        NewInSource::PlainChat(_) | NewInSource::Chat(_) => features.launches,
        NewInSource::Bot(_) => features.creates_bots,
        NewInSource::BotGroup(_) => features.groups,
    };
    if !is_offered {
        return Err(ActFailure::Unsupported);
    }
    match new {
        NewInSource::PlainChat(chat) => create_plain_chat(calls, features, &chat, key).await,
        NewInSource::Chat(chat) => create_chat(calls, features, &chat, key).await,
        NewInSource::Bot(bot) => create_bot(calls, features, &bot, key).await,
        NewInSource::BotGroup(group) => create_group(calls, features, &group, key).await,
    }
}

/// 開不起來的原因;`workspace` 是 `None` 時看這台電腦預設的。
async fn launch_refusal(calls: &OrcaCalls, new: &AgentSourceNewPlainChat, workspace: Option<&str>) -> Result<Option<AgentSourceCreateReason>, ActFailure> {
    let (agents, _) = agents_for_chats(calls, workspace).await?;
    let Some(agent) = agents.iter().find(|offered| offered.agent == new.agent) else {
        return Ok(Some(AgentSourceCreateReason::AgentNotInstalled));
    };
    if !agent.opens.contains(&new.opening) {
        return Ok(Some(AgentSourceCreateReason::ChatUnavailable));
    }
    let picked = Picked {
        model: new.model.as_ref(),
        effort: new.effort.as_ref(),
        mode: None,
        is_chat: new.opening == AgentSourceOpening::Chat,
    };
    let has_options = offers(calls, &new.agent, workspace, picked).await?;
    Ok((!has_options).then_some(AgentSourceCreateReason::OptionUnavailable))
}

async fn create_plain_chat(calls: &OrcaCalls, features: OrcaFeatures, chat: &AgentSourceNewPlainChat, key: &str) -> Result<CreateEnd, ActFailure> {
    require_plain_chats(calls, features).await?;
    if let Some(reason) = launch_refusal(calls, chat, None).await? {
        return Ok(CreateEnd::Refused(reason));
    }
    match launch(calls, chat, PLAIN_CHATS, key).await {
        Ok(launched) => Ok(created(calls, features, chat, &launched, None).await),
        Err(failed) => failed.before_anything(),
    }
}

async fn create_chat(calls: &OrcaCalls, features: OrcaFeatures, chat: &AgentSourceNewChat, key: &str) -> Result<CreateEnd, ActFailure> {
    let new = &AgentSourceNewPlainChat {
        agent: chat.agent.clone(),
        opening: chat.opening,
        model: chat.model.clone(),
        effort: chat.effort.clone(),
        first_message: chat.first_message.clone(),
    };
    if let Some(reason) = launch_refusal(calls, new, chat.workspace_id.as_deref()).await? {
        return Ok(CreateEnd::Refused(reason));
    }
    let (workspace, is_new) = match (&chat.workspace_id, &chat.new_workspace_name) {
        (Some(workspace), _) => (workspace.clone(), false),
        (None, name) => match create_workspace(calls, &chat.project_id, name.as_deref().unwrap_or_default(), key).await {
            Ok(workspace) => (workspace, true),
            Err(failed) => return failed.before_anything(),
        },
    };
    let launched = match launch(calls, new, &workspace, key).await {
        Ok(launched) => launched,
        Err(Failed::Unknown) => return Ok(CreateEnd::Unproven { workspace: Some(workspace) }),
        Err(failed) if !is_new => return failed.before_anything(),
        Err(Failed::Never(reason)) => return Ok(CreateEnd::WorkspaceOnly { workspace, reason }),
        Err(Failed::NotSent) => {
            return Ok(CreateEnd::WorkspaceOnly {
                workspace,
                reason: AgentSourceCreateReason::Refused,
            });
        }
    };
    Ok(created(calls, features, new, &launched, Some(workspace)).await)
}

async fn created(calls: &OrcaCalls, features: OrcaFeatures, new: &AgentSourceNewPlainChat, launched: &Value, workspace: Option<String>) -> CreateEnd {
    let first_message = new.first_message.as_ref().map(|_| match launched["prompt"]["outcome"].as_str() {
        Some("journaled" | "handed-to-terminal") => AgentSourceFirstMessage::Delivered,
        Some("not-delivered") => AgentSourceFirstMessage::NotDelivered,
        _ => AgentSourceFirstMessage::Unknown,
    });
    let outcome = &launched["outcome"];
    let session = match (outcome["sessionId"].as_str(), outcome["paneKey"].as_str()) {
        (Some(session), _) => listed(calls, features, |chats| chats.key_of_chat(session)).await,
        (None, Some(pane_key)) => listed(calls, features, |chats| chats.key_of_terminal(pane_key)).await,
        (None, None) => None,
    };
    CreateEnd::Created {
        session,
        workspace,
        first_message,
    }
}

async fn create_workspace(calls: &OrcaCalls, project: &str, name: &str, key: &str) -> Result<String, Failed> {
    let name = named(name).ok_or(Failed::Never(AgentSourceCreateReason::InvalidName))?;
    if asks_about_setup(calls, project).await {
        return Err(Failed::Never(AgentSourceCreateReason::SetupChoiceRequired));
    }
    let params = json!({ "repo": selector(project), "name": name, "clientMutationId": key, "activate": false });
    let created = calls.call_within("worktree.create", params, WORKSPACE_TIMEOUT).await;
    let created = created.map_err(|failure| {
        failed(failure, |code| match code {
            "worktree_create_collision" => Some(AgentSourceCreateReason::WorkspaceNameTaken),
            "repo_not_found" | "selector_not_found" | "selector_ambiguous" => Some(AgentSourceCreateReason::ProjectNotFound),
            "invalid_argument" => Some(AgentSourceCreateReason::InvalidName),
            "method_not_found" | "unauthorized" => Some(AgentSourceCreateReason::Refused),
            _ => None,
        })
    })?;
    text(&created["worktree"], "id").ok_or(Failed::Unknown)
}

/// 專案有 setup 而且設定成每次都問:沒有帶答案的 `worktree.create` 會被拒,錯誤碼說不出原因。
async fn asks_about_setup(calls: &OrcaCalls, project: &str) -> bool {
    let hooks = calls.call("repo.hooks", json!({ "repo": selector(project) })).await.unwrap_or_default();
    hooks["setupRunPolicy"] == "ask" && text(&hooks["hooks"]["scripts"], "setup").is_some()
}

async fn launch(calls: &OrcaCalls, new: &AgentSourceNewPlainChat, workspace: &str, key: &str) -> Result<Value, Failed> {
    let mut params = json!({
        "operationId": operation_id(key, unix_millis(SystemTime::now())),
        "agent": new.agent,
        "target": { "kind": "existing", "worktree": selector(workspace) },
        "surface": if new.opening == AgentSourceOpening::Chat { "chat" } else { "terminal" },
        "presentation": "background",
    });
    let picked = [("model", &new.model), ("effort", &new.effort)];
    let picked: serde_json::Map<String, Value> = picked
        .into_iter()
        .filter_map(|(option, value)| Some((option.to_owned(), json!(value.as_ref()?))))
        .collect();
    if !picked.is_empty() {
        params["sessionOptions"] = Value::Object(picked);
    }
    if let Some(message) = &new.first_message {
        params["prompt"] = json!({ "text": message, "delivery": "submit" });
    }
    calls.call_within("agent.launchReplay", params, LAUNCH_TIMEOUT).await.map_err(|failure| {
        failed(failure, |code| match code {
            code if code == UNKNOWN_RESULT || UNDECIDED.contains(&code) => None,
            "agent_launch_surface_unavailable" => Some(AgentSourceCreateReason::ChatUnavailable),
            "selector_not_found" | "selector_ambiguous" | "repo_not_found" => Some(AgentSourceCreateReason::WorkspaceNotFound),
            _ => Some(AgentSourceCreateReason::Refused),
        })
    })
}

/// 去掉頭尾空白後的名稱;空的、太長或有控制字元的是 `None`。長度照 Orca 以 UTF-16 計算。
fn named(name: &str) -> Option<&str> {
    let name = name.trim();
    let is_plain = !name.is_empty() && !name.contains(char::is_control);
    (is_plain && name.encode_utf16().count() <= NAME_LIMIT).then_some(name)
}

/// 新對話要等 Orca 列出來才有識別碼;等不到就是 `None`。
async fn listed(calls: &OrcaCalls, features: OrcaFeatures, key: impl Fn(&Chats) -> Option<String>) -> Option<String> {
    for attempt in 0..LIST_CHECKS {
        if attempt > 0 {
            tokio::time::sleep(LIST_CHECK_INTERVAL).await;
        }
        let mut chats = Chats::new(features);
        if source::list(calls, &mut chats).await.is_ok()
            && let Some(key) = key(&chats)
        {
            return Some(key);
        }
    }
    None
}

/// Bot 與群組的建立;沒有列出來的錯誤碼不能證明沒有建立。
async fn made(calls: &OrcaCalls, method: &'static str, mut params: Value, key: &str) -> Result<Value, Failed> {
    params["clientWriteId"] = json!(key);
    let reply: Reply = calls.call_within(method, params, MAKE_TIMEOUT).await;
    reply.map_err(|failure| {
        failed(failure, |code| match code {
            "bot_name_taken" => Some(AgentSourceCreateReason::NameTaken),
            "bots_disabled" => Some(AgentSourceCreateReason::TurnedOff),
            "bot_not_found" | "groupBotGone" => Some(AgentSourceCreateReason::BotNotFound),
            "invalid_argument" | "method_not_found" | "unauthorized" | "groupBotTwice" | "groupNameTaken" | "groupLocalOnly" => {
                Some(AgentSourceCreateReason::Refused)
            }
            _ => None,
        })
    })
}

async fn create_bot(calls: &OrcaCalls, features: OrcaFeatures, bot: &AgentSourceNewBot, key: &str) -> Result<CreateEnd, ActFailure> {
    let Some(name) = named(&bot.name) else {
        return Ok(CreateEnd::Refused(AgentSourceCreateReason::InvalidName));
    };
    let (agents, _) = agents_for_bots(calls).await?;
    if agents.iter().all(|offered| offered.agent != bot.agent) {
        return Ok(CreateEnd::Refused(AgentSourceCreateReason::AgentNotInstalled));
    }
    let mut params = json!({ "name": name, "agent": bot.agent });
    if let Some(mode) = &bot.permission_mode {
        let is_offered = controls::offered_modes(&bot.agent).any(|offered| offered == mode);
        let Some(theirs) = controls::orca_mode(mode).filter(|_| is_offered) else {
            return Ok(CreateEnd::Refused(AgentSourceCreateReason::OptionUnavailable));
        };
        params["permissionMode"] = json!(theirs);
    }
    let picked = Picked {
        model: bot.model.as_ref(),
        effort: bot.effort.as_ref(),
        mode: bot.permission_mode.as_deref(),
        is_chat: true,
    };
    if !offers(calls, &bot.agent, None, picked).await? {
        return Ok(CreateEnd::Refused(AgentSourceCreateReason::OptionUnavailable));
    }
    if let Some(model) = &bot.model {
        params["launch"]["model"] = json!(model);
    }
    if let Some(effort) = &bot.effort {
        params["launch"]["options"]["effort"] = json!(effort);
    }
    if let Some(project) = &bot.project_id {
        let Some(project) = bot_project(calls, project).await? else {
            return Ok(CreateEnd::Refused(AgentSourceCreateReason::ProjectNotFound));
        };
        params["projectId"] = json!(project);
    }
    let made = match made(calls, "bots.create", params, key).await {
        Ok(made) => made,
        Err(failed) => return failed.before_anything(),
    };
    let opened = calls.call_within("bots.chat.open", json!({ "botId": made["bot"]["id"] }), LAUNCH_TIMEOUT).await;
    let opened = match opened {
        Ok(opened) => text(&opened, "sessionId"),
        Err(CallFailure::NotSent) => return Ok(CreateEnd::BotOnly),
        Err(CallFailure::Refused(code)) if !UNDECIDED.contains(&code.as_str()) => return Ok(CreateEnd::BotOnly),
        Err(_) => None,
    };
    let session = match opened {
        Some(session) => listed(calls, features, |chats| chats.key_of_chat(&session)).await,
        None => None,
    };
    Ok(CreateEnd::Created {
        session,
        workspace: None,
        first_message: None,
    })
}

/// Bot 綁的是 Orca 的專案,`agent_source.projects` 列的是專案裡的資料夾。
async fn bot_project(calls: &OrcaCalls, folder: &str) -> Result<Option<String>, ActFailure> {
    let list = ask(calls, "project.list", json!({}), CALL_TIMEOUT).await?;
    let has = |project: &&Value| {
        let sources = rows(&project["sourceRepoIds"]).filter_map(Value::as_str);
        let members = rows(&project["members"]).filter_map(|member| member["repoId"].as_str());
        sources.chain(members).any(|id| id == folder)
    };
    Ok(rows(&list["projects"]).find(has).and_then(|project| text(project, "id")))
}

async fn create_group(calls: &OrcaCalls, features: OrcaFeatures, group: &AgentSourceNewBotGroup, key: &str) -> Result<CreateEnd, ActFailure> {
    let Some(name) = named(&group.name) else {
        return Ok(CreateEnd::Refused(AgentSourceCreateReason::InvalidName));
    };
    let different: HashSet<&String> = group.bot_ids.iter().collect();
    if !(1..=GROUP_LIMIT).contains(&group.bot_ids.len()) || different.len() != group.bot_ids.len() {
        return Ok(CreateEnd::Refused(AgentSourceCreateReason::Refused));
    }
    let made = match made(calls, "bots.groups.create", json!({ "name": name, "botIds": group.bot_ids }), key).await {
        Ok(made) => made,
        Err(failed) => return failed.before_anything(),
    };
    let members: Vec<&str> = rows(&made["group"]["members"]).filter_map(|member| member["sessionId"].as_str()).collect();
    let new_groups = new_groups::read(calls, &Known::default(), CALL_TIMEOUT).await.unwrap_or_default();
    let new_group = new_groups.iter().find(|group| members.contains(&group.session_id.as_str()));
    let session = match new_group {
        Some(group) => Some(chat_key(group.session_id.clone())),
        None => listed(calls, features, |chats| members.iter().find_map(|session| chats.key_of_chat(session))).await,
    };
    Ok(CreateEnd::Created {
        session,
        workspace: None,
        first_message: None,
    })
}
