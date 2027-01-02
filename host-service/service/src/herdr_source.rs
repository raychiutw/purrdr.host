//! herdr 的 Agent 來源 adapter(ADR-0042)。

use std::path::PathBuf;

use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream};
use futures_util::{FutureExt, StreamExt};
use serde_json::json;

use crate::agent_kind::AgentKind;
use crate::agent_observer::ObserverOptions;
use crate::agent_sessions::{InUse, Occupancy};
use crate::agent_source::{
    AWAITS_ANSWER, ActFailure, ActOnce, ActResult, ActTarget, Action, AgentSource, Outcome, ReadAt, ReadRequest, Reading, SourceChange, SourceFailure,
    SourcePresence, SourceSession, Unavailable,
};
use crate::agent_stop::{self, StopFailure};
use crate::connection::{agents_list_result, sendable_status};
use crate::conversation::{self, ConversationSource};
use crate::follow;
use crate::herdr_cli::HerdrCli;
use crate::herdr_client::{HerdrClient, HerdrFailure, Reach};
use crate::herdr_prompt;
use crate::herdr_setup;
use crate::herdr_socket::HerdrSocket;
use crate::herdr_state::{HerdrState, StateEvent, TrackOptions};
use crate::http::blocking;
use crate::protocol::{
    AdeCreatableKind, AdeSetup, AdeState, Agent, AgentCapability, AgentStatus, AgentStopTarget, AgentsListResult, HerdrReadiness, PromptWait,
};
use crate::source_updates::until_gone;
use crate::transcript::{self, AgentSessionInfo, TranscriptEnvironment, TranscriptFailure};
use crate::work_signal::WorkSignal;

#[derive(Clone)]
pub struct HerdrSource {
    state: HerdrState,
    transcripts: TranscriptEnvironment,
    tracking: TrackOptions,
    acts: ActOnce,
    /// 用來分辨沒裝 herdr 與 herdr 沒在執行。
    cli: HerdrCli,
}

impl std::fmt::Debug for HerdrSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HerdrSource").finish_non_exhaustive()
    }
}

impl HerdrSource {
    pub fn new(socket: HerdrSocket, cli: HerdrCli, transcripts: TranscriptEnvironment, options: &ObserverOptions) -> Self {
        HerdrSource::over(HerdrState::new(HerdrClient::new(socket)), cli, transcripts, options)
    }

    pub(crate) fn over(state: HerdrState, cli: HerdrCli, transcripts: TranscriptEnvironment, options: &ObserverOptions) -> Self {
        HerdrSource {
            state,
            transcripts,
            tracking: TrackOptions {
                reconnect_initial: options.reconnect_initial,
                reconnect_maximum: options.reconnect_maximum,
                pane_check_interval: options.screen_check_interval,
            },
            acts: ActOnce::default(),
            cli,
        }
    }

    /// herdr 目前占用的東西(同其他來源的 [`InUse`])。沒在聽是沒執行,Agent 也就不在;其他讀不到的情況是不知道。
    pub(crate) async fn occupied(&self) -> InUse {
        let failure = match self.state.snapshot().await {
            Ok(snapshot) => return InUse::Read(Occupancy::of_herdr(&snapshot)),
            Err(failure) => failure,
        };
        let client = self.state.client();
        if !client.nobody_listening().await {
            return InUse::Unknown(Some(failure));
        }
        match herdr_setup::is_absent(Some(client), &self.cli).await {
            true => InUse::Absent,
            false => InUse::NotRunning(failure),
        }
    }

    pub(crate) async fn listing(&self, request_id: String) -> Result<AgentsListResult, HerdrFailure> {
        let snapshot = self.state.snapshot().await?;
        Ok(agents_list_result(request_id, &snapshot, self.state.shell_activity()))
    }

    async fn state_and_version(&self) -> (AdeState, Option<String>) {
        let client = self.state.client();
        let failure = match client.request("ping", json!({})).await {
            Ok(pong) => return (AdeState::Available, pong["version"].as_str().map(str::to_owned)),
            Err(failure) => failure,
        };
        match herdr_setup::readiness_after(client, &self.cli, &failure).await {
            HerdrReadiness::Ready => (AdeState::Available, None),
            HerdrReadiness::NotRunning => (AdeState::NotRunning, herdr_setup::installed_version(&self.cli).await),
            HerdrReadiness::NotInstalled => (AdeState::NotInstalled, None),
            HerdrReadiness::Unknown | HerdrReadiness::Unrecognized => (AdeState::Unknown, None),
        }
    }

    async fn sessions(&self) -> Option<Vec<SourceSession>> {
        let listing = self.listing(String::new()).await.ok()?;
        Some(listing.agents.into_iter().map(source_session).collect())
    }

    async fn act_now(self, target: ActTarget, action: Action) -> ActResult {
        let sessions = self.sessions().await.ok_or(ActFailure::Unavailable)?;
        let session = sessions
            .into_iter()
            .find(|session| session.key == target.session && session.conversation == target.conversation)
            .ok_or(ActFailure::Changed)?;
        if !session.offers(action.capabilities()) {
            return Err(ActFailure::Unsupported);
        }
        match action {
            // herdr 的 Agent 走自己的 agent.prompt,不帶附件。
            Action::SendAttached { .. } => Err(ActFailure::Unsupported),
            Action::Send { text } => self.send(&session, &text).await,
            Action::Stop => self.stop(&session.key).await,
            Action::Answer { .. } => Err(ActFailure::Unsupported),
        }
    }

    async fn send(&self, session: &SourceSession, text: &str) -> ActResult {
        if session.status == AgentStatus::Blocked {
            return Err(ActFailure::Refused(AWAITS_ANSWER.to_owned()));
        }
        let expected = session.session.as_ref().map(|session| session.value.as_str());
        let wait = PromptWait {
            until: vec![AgentStatus::Working, AgentStatus::Blocked],
            timeout_ms: PROMPT_WAIT_MS,
        };
        match herdr_prompt::submit(&self.state, &session.key, text, expected, Some(wait)).await {
            Ok(submitted) => Ok(match submitted.submit_confirmed {
                Some(true) => Outcome::Confirmed,
                Some(false) => Outcome::Unproven,
                None => Outcome::Accepted,
            }),
            Err(HerdrFailure::Herdr { code, .. }) if code == "timeout" => Ok(Outcome::Unproven),
            Err(HerdrFailure::Herdr { message, .. }) => Err(ActFailure::Refused(message)),
            Err(HerdrFailure::Unreachable(_)) => Err(ActFailure::Unavailable),
            Err(HerdrFailure::Unavailable(_) | HerdrFailure::UnexpectedResponse(_)) => Ok(Outcome::Unproven),
        }
    }

    async fn stop(&self, pane_id: &str) -> ActResult {
        match agent_stop::stop_in_pane(&self.state, pane_id, AgentStopTarget::Turn).await {
            Ok(report) => report.into(),
            Err(StopFailure::NoAgent) => Err(ActFailure::Changed),
            Err(StopFailure::Herdr { reach: Reach::Never, .. }) => Err(ActFailure::Unavailable),
            Err(StopFailure::Herdr { .. }) => Ok(Outcome::Unproven),
        }
    }

    async fn change(&self, event: StateEvent) -> Option<SourceChange> {
        match event {
            StateEvent::Subscribed { .. } => Some(
                self.sessions()
                    .await
                    .map_or(SourceChange::Unavailable(Unavailable::NotRunning), SourceChange::Listed),
            ),
            StateEvent::Changed { pane_id, status, .. } => {
                let session = self.sessions().await?.into_iter().find(|session| session.key == pane_id);
                Some(match session {
                    Some(session) => SourceChange::Changed(Box::new(SourceSession {
                        status: sendable_status(Some(status)),
                        ..session
                    })),
                    None => SourceChange::Removed { key: pane_id },
                })
            }
            StateEvent::PanesResized { .. } => None,
            StateEvent::Lost => Some(SourceChange::Unavailable(Unavailable::NotRunning)),
        }
    }
}

const PROMPT_WAIT_MS: i64 = 5000;

fn source_session(agent: Agent) -> SourceSession {
    let conversation = agent.session.as_ref().zip(agent.agent.as_ref()).and_then(|(session, name)| {
        AgentKind::from_herdr(name)?;
        serde_json::to_string(&(name, agent.cwd.as_deref().unwrap_or_default(), &session.kind, &session.value)).ok()
    });
    let kind = agent.agent.as_deref().and_then(AgentKind::from_herdr).filter(|_| conversation.is_some());
    let capabilities = kind.map_or(Vec::new(), |kind| {
        let mut capabilities = vec![AgentCapability::Read, AgentCapability::Send];
        if kind.screen_read().stop {
            capabilities.push(AgentCapability::Stop);
        }
        capabilities
    });
    SourceSession {
        key: agent.pane_id,
        capabilities,
        conversation,
        agent: agent.agent,
        status: agent.status,
        title: agent.title,
        group_name: None,
        group_member_count: None,
        background_work: None,
        activity: None,
        chat_kind: None,
        cwd: agent.cwd,
        runs_here: true,
        agent_session_id: agent
            .session
            .as_ref()
            .filter(|session| session.kind == "id")
            .map(|session| session.value.clone()),
        has_ended: false,
        session: agent.session,
        requests: Vec::new(),
    }
}

impl AgentSource for HerdrSource {
    fn id(&self) -> &str {
        "herdr"
    }

    fn name(&self) -> &str {
        "herdr"
    }

    fn presence(&self) -> BoxFuture<'static, SourcePresence> {
        let source = self.clone();
        async move {
            let (state, version) = source.state_and_version().await;
            let setup = match state {
                AdeState::NotInstalled | AdeState::NotRunning => AdeSetup::ByPurrdr,
                _ => AdeSetup::Manual,
            };
            SourcePresence {
                creates: vec![AdeCreatableKind::Chat],
                ..SourcePresence::new(state, version, setup)
            }
        }
        .boxed()
    }

    fn watch(&self) -> BoxStream<'static, SourceChange> {
        let tracked = self.state.track(self.tracking, WorkSignal::default());
        stream::unfold((self.clone(), tracked), |(source, (mut events, tracking))| async move {
            loop {
                let (event, work) = events.recv().await?;
                let change = source.change(event).await;
                work.finish();
                if let Some(change) = change {
                    return Some((change, (source, (events, tracking))));
                }
            }
        })
        .boxed()
    }

    fn read(&self, conversation: &str, request: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>> {
        let session = serde_json::from_str(conversation).map(|(agent, cwd, kind, value)| AgentSessionInfo { agent, cwd, kind, value });
        let transcripts = self.transcripts.clone();
        let (source, conversation) = (self.clone(), conversation.to_owned());
        async move {
            let session = session.map_err(|_| SourceFailure::Conversation(TranscriptFailure::NotAllowed))?;
            let agent = AgentKind::from_herdr(&session.agent).ok_or(SourceFailure::Conversation(TranscriptFailure::NotAllowed))?;
            let path = blocking(move || transcript::locate(&transcripts, &session))
                .await
                .map_err(SourceFailure::Conversation)?;
            let has_updates = !matches!(request.at, ReadAt::Before(_));
            let mut reading = read_transcript(path, agent, request).await.map_err(SourceFailure::Conversation)?;
            if has_updates {
                reading.updates = until_gone(reading.updates, move || source.watch(), conversation, None);
            }
            Ok(reading)
        }
        .boxed()
    }

    fn act(&self, target: ActTarget, action: Action, key: &str) -> BoxFuture<'static, ActResult> {
        self.acts.run(key, self.clone().act_now(target, action))
    }
}

/// 讀一份對話紀錄;以路徑定址的 `conversation.open`／`older` 與 herdr 的來源共用。
pub(crate) async fn read_transcript(path: PathBuf, agent: AgentKind, request: ReadRequest) -> Result<Reading, TranscriptFailure> {
    let ReadRequest { at, limit, max_bytes, .. } = request;
    let cursor = match at {
        ReadAt::Before(cursor) => {
            let page = blocking(move || conversation::older(&path, agent, &cursor, limit, max_bytes)).await?;
            return Ok(Reading {
                page,
                updates: stream::empty().boxed(),
            });
        }
        ReadAt::After(cursor) => Some(cursor),
        ReadAt::Latest => None,
    };
    let reading = path.clone();
    let (page, stream) = blocking(move || conversation::open(&reading, agent, limit, max_bytes, cursor.as_deref())).await?;
    let source = ConversationSource::new(path, agent, stream, limit, max_bytes);
    Ok(Reading {
        page,
        updates: follow::messages(source).boxed(),
    })
}
