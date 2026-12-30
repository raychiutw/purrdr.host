//! 其他 Agent 來源的 `agent.controls` 與 `agent.controls.switch`(#523)。
//!
//! 來源自己管設定時照它回報的,由它切換;終端機裡的 Agent 由主機讀畫面、送鍵,規則與 herdr 的 Pane 同一套。

use std::path::Path;

use crate::agent_arguments::BYPASS_PERMISSIONS;
use crate::agent_controls::{self, Gathered, Subject};
use crate::agent_controls_switch::{self, Report, Request};
use crate::agent_kind::AgentKind;
use crate::agent_sessions::{ConnectionSessions, request_key};
use crate::agent_source::{ActFailure, SwitchEnd};
use crate::agent_terminal::TerminalAccess;
use crate::host_policy;
use crate::http::blocking;
use crate::launch_options;
use crate::protocol::{
    AgentCapability, AgentControlValue, AgentControls, AgentControlsResult, AgentControlsState, AgentControlsSwitch, AgentControlsSwitchResult,
    AgentModelOption, AgentStatus, AgentSwitchControl, AgentSwitchOutcome, AgentSwitchReason,
};
use crate::terminal_agent;
use crate::transcript::{AgentSessionInfo, TranscriptEnvironment};

pub(crate) struct SourceControls<'a> {
    pub sessions: &'a ConnectionSessions,
    pub environment: &'a TranscriptEnvironment,
    pub state_directory: &'a Path,
}

impl SourceControls<'_> {
    pub(crate) async fn read(&self, request: AgentControls) -> Result<AgentControlsResult, ActFailure> {
        let state = match self.sessions.reported_controls(&request.pane_id, None).await? {
            Some(reported) => self.allowed(reported).await,
            None => {
                let runs_here = self.sessions.listed(&request.pane_id)?.runs_here;
                self.shown(runs_here, self.read_terminal(&request.pane_id).await?).await
            }
        };
        Ok(agent_controls::into_result(request.request_id, state))
    }

    pub(crate) async fn switch(&self, request: AgentControlsSwitch) -> Result<AgentControlsSwitchResult, ActFailure> {
        let (report, controls) = match self.sessions.reported_controls(&request.pane_id, request.expected_session.as_deref()).await? {
            Some(before) => self.switch_reported(&request, self.allowed(before).await).await?,
            None => self.switch_in_terminal(&request).await?,
        };
        Ok(AgentControlsSwitchResult {
            request_id: request.request_id,
            control: request.control,
            requested: request.value,
            outcome: report.outcome,
            reason: report.reason,
            controls,
        })
    }

    async fn switch_reported(&self, request: &AgentControlsSwitch, before: AgentControlsState) -> Result<(Report, AgentControlsState), ActFailure> {
        let (pane_id, expected) = (request.pane_id.as_str(), request.expected_session.as_deref());
        if let Err(report) = check(&before, request.control, &request.value) {
            return Ok((report, before));
        }
        if self.sessions.listed(pane_id)?.status == AgentStatus::Blocked {
            return Ok((Report::refused(AgentSwitchOutcome::Busy, AgentSwitchReason::WaitingForAnswer), before));
        }
        let key = request_key("", None).ok_or_else(|| ActFailure::Refused("cannot create a request key".to_owned()))?;
        let switched = self.sessions.switch_reported(pane_id, expected, request.control, &request.value, &key).await;
        let report = match switched {
            Ok(SwitchEnd::InEffect) => Report {
                outcome: AgentSwitchOutcome::Switched,
                reason: None,
                verified: None,
            },
            Ok(SwitchEnd::NextTurn) => Report {
                outcome: AgentSwitchOutcome::NextTurn,
                reason: None,
                verified: None,
            },
            Ok(SwitchEnd::Unproven) => Report::not_applied(AgentSwitchReason::Unconfirmed),
            Err(ActFailure::Refused(_)) => Report::not_applied(AgentSwitchReason::Refused),
            Err(failure) => return Err(failure),
        };
        let after = self.sessions.reported_controls(pane_id, expected).await;
        let mut after = match after {
            Ok(Some(after)) => self.allowed(after).await,
            Ok(None) | Err(_) => {
                let mut assumed = before.clone();
                if report.outcome == AgentSwitchOutcome::Switched {
                    *value_of(&mut assumed, request.control) = known(&before, request);
                }
                assumed
            }
        };
        if report.outcome == AgentSwitchOutcome::NextTurn {
            *value_of(&mut after, request.control) = value_of(&mut before.clone(), request.control).clone();
        }
        Ok((report, after))
    }

    /// 主機上關掉略過權限時,來源的對話也不能從 app 切過去。
    async fn allows_bypass(&self) -> bool {
        let state_directory = self.state_directory.to_owned();
        blocking(move || host_policy::allows_bypass_permissions(&state_directory)).await
    }

    async fn allowed(&self, mut controls: AgentControlsState) -> AgentControlsState {
        if !self.allows_bypass().await {
            controls.permission_mode_options.retain(|mode| mode != BYPASS_PERMISSIONS);
        }
        controls
    }

    async fn switch_in_terminal(&self, request: &AgentControlsSwitch) -> Result<(Report, AgentControlsState), ActFailure> {
        let (pane_id, expected) = (request.pane_id.as_str(), request.expected_session.as_deref());
        let runs_here = self.sessions.listed(pane_id)?.runs_here;
        let turn = match self.sessions.terminal_turn(pane_id, expected).await {
            Err(ActFailure::Refused(_)) => {
                let before = self.read_terminal(pane_id).await?;
                return Ok((Report::not_applied(AgentSwitchReason::Refused), self.shown(runs_here, before).await));
            }
            turn => turn?,
        };
        let mut before = self.read_terminal(pane_id).await?;
        before.status = turn.status.unwrap_or(before.status);
        let Some(agent) = before.kind else {
            let report = Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::AgentUnsupported);
            return Ok((report, self.shown(runs_here, before).await));
        };
        let observations = self.sessions.switch_observations();
        let report = match self.press(request, agent, &before).await {
            Err(ActFailure::Refused(_)) => Report::not_applied(AgentSwitchReason::Refused),
            report => report?,
        };
        agent_controls_switch::note(&report, agent, request.control, before.version.as_deref());
        let screen = self.screen(pane_id);
        agent_controls_switch::observe(observations, pane_id, &before, request.control, &request.value, &report, screen).await;
        observations.keep_only(|pane_id| self.sessions.listed(pane_id).is_ok());
        let after = if report.leaves_things_alone() {
            before
        } else {
            let after = self.read_terminal(pane_id).await.unwrap_or(before);
            agent_controls_switch::settled(after, request.control, &report)
        };
        Ok((report, self.shown(runs_here, after).await))
    }

    /// 只看得到畫面的連接先做,要打字了才接上能打字的:不必要時不動別人正在看的終端機。
    async fn press(&self, request: &AgentControlsSwitch, agent: AgentKind, before: &Gathered) -> Result<Report, ActFailure> {
        let step = Request {
            agent,
            status: before.status,
            control: request.control,
            value: &request.value,
            controls: &before.controls,
        };
        let mark = agent_controls_switch::transcript_mark(before.transcript_path.clone()).await;
        for access in [TerminalAccess::View, TerminalAccess::Control] {
            let terminal = self
                .sessions
                .open_terminal(&request.pane_id, request.expected_session.as_deref(), access)
                .await?;
            let Some(switched) = terminal_agent::switch(terminal, &step, mark.clone()).await else {
                continue;
            };
            if switched.has_written && switched.report.verified.is_none() {
                self.sessions.switch_observations().forget(&request.pane_id, request.control);
            }
            return match switched.failure {
                Some(failure) if !switched.has_written => Err(failure),
                _ => Ok(switched.report),
            };
        }
        Err(ActFailure::Unavailable)
    }

    async fn read_terminal(&self, pane_id: &str) -> Result<Gathered, ActFailure> {
        let listed = self.sessions.listed(pane_id)?;
        if !listed.offers(&[AgentCapability::Terminal]) {
            return Err(ActFailure::Unsupported);
        }
        let name = listed.agent.unwrap_or_default();
        let kind = AgentKind::from_source(&name);
        let session = kind.zip(listed.agent_session_id).map(|(kind, value)| AgentSessionInfo {
            agent: kind.herdr_name().to_owned(),
            cwd: listed.cwd.unwrap_or_default(),
            kind: "id".to_owned(),
            value,
        });
        let subject = Subject {
            kind,
            name,
            status: listed.status,
            session,
        };
        let environment = self.environment_of(listed.runs_here);
        let observations = self.sessions.switch_observations();
        let mut gathered = agent_controls::read(&environment, observations, pane_id, subject, self.screen(pane_id)).await;
        if !self.allows_bypass().await {
            gathered.controls.permission_mode_options.retain(|mode| *mode != BYPASS_PERMISSIONS);
        }
        Ok(gathered)
    }

    async fn screen(&self, pane_id: &str) -> Option<String> {
        let terminal = self.sessions.open_terminal(pane_id, None, TerminalAccess::View).await.ok()?;
        terminal.view().map(|view| view.text)
    }

    /// Agent 在別台電腦上跑時,這台主機的紀錄與模型目錄都不是它的。
    fn environment_of(&self, runs_here: bool) -> TranscriptEnvironment {
        if runs_here {
            self.environment.clone()
        } else {
            TranscriptEnvironment::default()
        }
    }

    /// 不能切換的項目不列可選的。
    async fn shown(&self, runs_here: bool, gathered: Gathered) -> AgentControlsState {
        let can_switch = |control| gathered.kind.is_some_and(|kind| agent_controls::can_switch(kind, control));
        let can_switch_effort = can_switch(AgentSwitchControl::Effort);
        let models = match can_switch(AgentSwitchControl::Model) {
            true => launch_options::claude_models(&self.environment_of(runs_here)).await,
            false => Some(Vec::new()),
        };
        let option = |model: crate::protocol::LaunchModel| AgentModelOption {
            value: model.value,
            display: model.display,
        };
        let mut state = gathered.into_state();
        state.model_options = models.map(|models| models.into_iter().map(option).collect());
        if !can_switch_effort {
            state.effort_options.clear();
            state.effort_options_source = None;
        }
        state
    }
}

fn check(controls: &AgentControlsState, control: AgentSwitchControl, value: &str) -> Result<(), Report> {
    let is_one_of = |options: &[String]| options.iter().any(|option| option == value);
    let (state, is_offered) = match control {
        AgentSwitchControl::Model => {
            let models = controls.model_options.as_deref().unwrap_or_default();
            (Some(&controls.model), models.iter().any(|model| model.value == value))
        }
        AgentSwitchControl::Effort => (Some(&controls.effort), is_one_of(&controls.effort_options)),
        AgentSwitchControl::PermissionMode => (Some(&controls.permission_mode), is_one_of(&controls.permission_mode_options)),
        AgentSwitchControl::Ultracode | AgentSwitchControl::Unrecognized => (None, false),
    };
    if state.is_none_or(|control| control.state == "unsupported") {
        return Err(Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::AgentUnsupported));
    }
    if is_offered {
        Ok(())
    } else {
        Err(Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered))
    }
}

fn known(before: &AgentControlsState, request: &AgentControlsSwitch) -> AgentControlValue {
    let models = before.model_options.iter().flatten();
    let model = models
        .into_iter()
        .find(|model| request.control == AgentSwitchControl::Model && model.value == request.value);
    AgentControlValue {
        state: "known".to_owned(),
        value: Some(request.value.clone()),
        display: model.map(|model| model.display.clone()),
        source: None,
    }
}

/// `check` 已經擋下另外兩種。
fn value_of(controls: &mut AgentControlsState, control: AgentSwitchControl) -> &mut AgentControlValue {
    match control {
        AgentSwitchControl::Model => &mut controls.model,
        AgentSwitchControl::Effort => &mut controls.effort,
        AgentSwitchControl::PermissionMode | AgentSwitchControl::Ultracode | AgentSwitchControl::Unrecognized => &mut controls.permission_mode,
    }
}
