use std::path::PathBuf;
use std::time::Duration;

use crate::agent_controls_switch;
use crate::agent_kind::AgentKind;
use crate::agent_pane::Pane;
use crate::agent_requests::AnswerFailure;
use crate::agent_source::{AWAITS_ANSWER, ActFailure, ActResult, Answer, Outcome};
use crate::agent_stop;
use crate::agent_terminal::{AttachedTerminal, ScreenView, TerminalAccess, TerminalInput};
use crate::claude_composer;
use crate::http::blocking;
use crate::protocol::{AgentStatus, AgentStopTarget};
use crate::screen_answer;
use crate::screen_prompt::{Interpretation, ScreenState};
use crate::switch_observations;
use crate::terminal_prompt;

const REDRAW_PAUSE: Duration = Duration::from_millis(300);
const WAIT_ATTEMPTS: usize = 14;
const GONE_READS: usize = 4;
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";
const HAS_DRAFT: &str = "the terminal has an unsent draft";
const HAS_PANEL: &str = "a panel is open in the terminal";
const PANEL_HINT: &str = "esc to cancel";
const FIELD_HINT: &str = "ctrl+g to edit";
const UNREADABLE: &str = "the screen could not be read";
const BEING_TYPED: &str = "someone is typing an answer in the terminal";

pub(crate) enum TerminalAction<'a> {
    Answer { is_current: bool, revision: &'a str, answer: &'a Answer },
    Send { text: &'a str },
    Stop,
}

pub(crate) enum Performed {
    Done(ActResult),
    NeedsControl,
}

pub(crate) async fn perform(terminal: AttachedTerminal, agent: AgentKind, status: AgentStatus, action: &TerminalAction<'_>) -> Performed {
    let mut pane = TerminalPane::new(terminal, agent, None);
    let result = match action {
        TerminalAction::Answer { is_current, revision, answer } => pane.answer(*is_current, revision, answer).await,
        TerminalAction::Send { .. } if status == AgentStatus::Blocked => refused(AWAITS_ANSWER),
        TerminalAction::Send { text } => pane.send_message(text).await,
        TerminalAction::Stop => pane.stop(status).await,
    };
    if pane.needs_control {
        Performed::NeedsControl
    } else {
        Performed::Done(result)
    }
}

pub(crate) struct Switched {
    pub report: agent_controls_switch::Report,
    pub has_written: bool,
    pub failure: Option<ActFailure>,
}

/// 照 herdr 的 Pane 同一套程序切換;`None` 是要能打字的連接才做得下去,還沒送任何鍵。
pub(crate) async fn switch(terminal: AttachedTerminal, request: &agent_controls_switch::Request<'_>, transcript: Option<(PathBuf, u64)>) -> Option<Switched> {
    let mut pane = TerminalPane::new(terminal, request.agent, transcript);
    let report = agent_controls_switch::switch(&mut pane, request).await;
    (!pane.needs_control).then_some(Switched {
        report,
        has_written: pane.has_written,
        failure: pane.failure,
    })
}

fn refused(reason: &str) -> ActResult {
    Err(ActFailure::Refused(reason.to_owned()))
}

struct TerminalPane {
    terminal: AttachedTerminal,
    agent: AgentKind,
    needs_control: bool,
    has_written: bool,
    failure: Option<ActFailure>,
    /// 對話紀錄與動作開始時的位置。
    transcript: Option<(PathBuf, u64)>,
}

impl Pane for TerminalPane {
    async fn screen(&mut self) -> Option<String> {
        self.terminal.view().map(|view| view.text)
    }

    async fn styled_screen(&mut self) -> Option<String> {
        self.terminal.view().map(|view| view.styled)
    }

    async fn send_text(&mut self, text: &str) -> bool {
        self.write(TerminalInput::Text(text.to_owned())).await
    }

    async fn send_keys(&mut self, keys: &[&str]) -> bool {
        self.write(TerminalInput::Keys(keys.iter().map(|key| (*key).to_owned()).collect())).await
    }

    async fn recorded_ultracode(&mut self) -> Option<String> {
        let (path, mark) = self.transcript.clone()?;
        blocking(move || switch_observations::recorded_ultracode_since(&path, mark)).await
    }

    async fn pause(&mut self) {
        tokio::time::sleep(REDRAW_PAUSE).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    Left,
    Focused,
    Waiting,
}

impl TerminalPane {
    fn new(terminal: AttachedTerminal, agent: AgentKind, transcript: Option<(PathBuf, u64)>) -> Self {
        TerminalPane {
            terminal,
            agent,
            needs_control: false,
            has_written: false,
            failure: None,
            transcript,
        }
    }

    async fn write(&mut self, input: TerminalInput) -> bool {
        if self.terminal.access() == TerminalAccess::View {
            self.needs_control = true;
            return false;
        }
        match self.terminal.write(input).await {
            Ok(_) => self.has_written = true,
            Err(failure) => {
                self.failure.get_or_insert(failure);
                return false;
            }
        }
        true
    }

    fn cut_short(&self) -> ActResult {
        match &self.failure {
            Some(failure) if !self.has_written => Err(failure.clone()),
            None if !self.has_written => Err(ActFailure::Unavailable),
            _ => Ok(Outcome::Unproven),
        }
    }

    fn view(&self) -> Result<ScreenView, ActFailure> {
        self.terminal.view().ok_or(ActFailure::Unavailable)
    }

    async fn waiting(&mut self) -> Result<(ScreenView, Interpretation), ActFailure> {
        for attempt in 0..GONE_READS {
            if attempt > 0 {
                self.pause().await;
            }
            let view = self.view()?;
            if let Some(shown) = terminal_prompt::waiting(&view, self.agent) {
                return Ok((view, shown));
            }
        }
        Err(ActFailure::Gone)
    }

    async fn answer(&mut self, is_current: bool, revision: &str, answer: &Answer) -> ActResult {
        let (view, shown) = self.waiting().await?;
        let is_offered = terminal_prompt::request(&shown, self.agent, "").is_some_and(|request| request.revision == revision);
        if !is_current || !is_offered {
            return Err(ActFailure::Changed);
        }
        let shown = shown.state;
        let (index, text) = chosen(&shown, answer)?;
        let plan = screen_answer::option_plan(&shown, index, text).map_err(|failure| match failure {
            AnswerFailure::Invalid(reason) => ActFailure::Refused(reason),
            AnswerFailure::Unknown | AnswerFailure::TerminalOnly => ActFailure::Unsupported,
        })?;
        let is_focused = shown.cursor == Some(index);
        if plan.text.is_some() && (is_focused || shown.options[index].has_draft) {
            return refused(BEING_TYPED);
        }
        let mut select: Vec<&str> = plan.keys.iter().map(String::as_str).collect();
        let ends_with_enter = select.pop_if(|key| *key == "enter").is_some();
        let mut submits = plan.submit || ends_with_enter;
        if submits && is_focused {
            select.clear();
        }
        if let Some(field) = shown.cursor.filter(|cursor| *cursor != index && is_text_field(&view.text)) {
            let field_option = &shown.options[field];
            if !field_option.accepts_text || field_option.has_draft {
                return refused(BEING_TYPED);
            }
            let arrow = if index < field { "up" } else { "down" };
            select = vec![arrow; index.abs_diff(field)];
            submits = true;
        }
        if !select.is_empty() {
            if !self.send_keys(&select).await {
                return self.cut_short();
            }
            match self.settle(&shown, index, submits).await {
                Seen::Left if plan.text.is_some() && !shown.is_permission => return Ok(Outcome::Unproven),
                Seen::Left => return self.explain(plan.text.as_deref()).await,
                Seen::Focused if submits => {}
                Seen::Focused | Seen::Waiting => return Ok(Outcome::Unproven),
            }
        }
        if let Some(text) = &plan.text {
            if !self.send_text(text).await {
                return self.cut_short();
            }
            if !self.shows_typed(&shown, index, text).await {
                return Ok(Outcome::Unproven);
            }
        }
        if !self.send_keys(&["enter"]).await {
            return self.cut_short();
        }
        Ok(match self.settle(&shown, index, false).await {
            Seen::Left => Outcome::Confirmed,
            Seen::Focused | Seen::Waiting => Outcome::Unproven,
        })
    }

    async fn explain(&mut self, reason: Option<&str>) -> ActResult {
        let Some(reason) = reason else {
            return Ok(Outcome::Confirmed);
        };
        Ok(match self.send_message(reason).await {
            Ok(Outcome::Accepted) => Outcome::Confirmed,
            _ => Outcome::Unproven,
        })
    }

    fn seen(&self, shown: &ScreenState, index: usize) -> Option<Seen> {
        let view = self.terminal.view().filter(|view| !view.text.trim().is_empty())?;
        Some(match terminal_prompt::waiting(&view, self.agent) {
            Some(Interpretation { state: now, .. }) if shown.is_same_prompt(&now) => {
                if now.cursor == Some(index) {
                    Seen::Focused
                } else {
                    Seen::Waiting
                }
            }
            _ => Seen::Left,
        })
    }

    async fn settle(&mut self, shown: &ScreenState, index: usize, stops_when_focused: bool) -> Seen {
        let mut last = None;
        for _ in 0..WAIT_ATTEMPTS {
            self.pause().await;
            let now = self.seen(shown, index);
            match now {
                Some(Seen::Left) if last == now => return Seen::Left,
                Some(Seen::Focused) if last == now && stops_when_focused => return Seen::Focused,
                _ => last = now,
            }
        }
        Seen::Waiting
    }

    async fn shows_typed(&mut self, shown: &ScreenState, index: usize, text: &str) -> bool {
        for _ in 0..WAIT_ATTEMPTS {
            self.pause().await;
            let is_typed = self.view().is_ok_and(|view| squeezed(&view.text).contains(&squeezed(text)));
            if is_typed && self.seen(shown, index) == Some(Seen::Focused) {
                return true;
            }
        }
        false
    }

    fn composer(&self) -> Option<Vec<String>> {
        claude_composer::content(&self.terminal.view()?.styled)
    }

    async fn send_message(&mut self, text: &str) -> ActResult {
        let text = text.replace("\r\n", "\n");
        let text = text.trim();
        if text.is_empty() || text.starts_with('!') || text.chars().any(|character| character.is_control() && !matches!(character, '\n' | '\t')) {
            return refused("this text cannot be typed into the terminal as a message");
        }
        let view = self.view()?;
        match claude_composer::content(&view.styled) {
            None if terminal_prompt::waiting(&view, self.agent).is_some() => return refused(AWAITS_ANSWER),
            None => return refused(UNREADABLE),
            Some(content) if !content.is_empty() => return refused(HAS_DRAFT),
            Some(_) if view.text.to_lowercase().contains(PANEL_HINT) => return refused(HAS_PANEL),
            Some(_) => {}
        }
        let is_one_line = !text.contains(['\n', '\t']);
        let typed = if view.takes_paste {
            format!("{PASTE_START}{}{PASTE_END}", text.replace('\n', "\r"))
        } else if is_one_line {
            text.to_owned()
        } else {
            return refused("the terminal does not take several lines at once");
        };
        if !self.send_text(&typed).await {
            return self.cut_short();
        }
        if !self.holds_only(text, is_one_line).await {
            return Ok(Outcome::Unproven);
        }
        if !self.send_keys(&["enter"]).await {
            return self.cut_short();
        }
        let mut was_empty = false;
        for _ in 0..WAIT_ATTEMPTS {
            self.pause().await;
            let is_empty = self.composer().is_some_and(|content| content.is_empty());
            if is_empty && was_empty {
                return Ok(Outcome::Accepted);
            }
            was_empty = is_empty;
        }
        Ok(Outcome::Unproven)
    }

    async fn holds_only(&mut self, text: &str, is_one_line: bool) -> bool {
        let wanted = squeezed(text);
        for _ in 0..WAIT_ATTEMPTS {
            self.pause().await;
            let Some(content) = self.composer() else { continue };
            let held = squeezed(&content.concat());
            if held == wanted || is_folded_paste(&content) {
                return true;
            }
            if wanted.starts_with(&held) {
                continue;
            }
            if is_one_line && content.last().is_some_and(|last| last.ends_with(text)) {
                self.send_keys(&vec!["backspace"; text.chars().count()]).await;
            }
            return false;
        }
        false
    }

    async fn stop(&mut self, status: AgentStatus) -> ActResult {
        let agent = self.agent;
        self.view()?;
        let report = agent_stop::stop(self, agent, status, AgentStopTarget::Turn).await;
        if self.failure.is_some() && !self.has_written {
            self.cut_short()
        } else {
            report.into()
        }
    }
}

fn chosen<'a>(shown: &ScreenState, answer: &'a Answer) -> Result<(usize, Option<&'a str>), ActFailure> {
    let unknown = || ActFailure::Refused("the answer does not fit this request".to_owned());
    let position = |id: &str| id.parse().ok().filter(|index| *index < shown.options.len()).ok_or_else(unknown);
    match answer {
        Answer::Option { id, message } => Ok((position(id)?, message.as_deref())),
        Answer::Questions(replies) => match replies.as_slice() {
            [reply] => match (reply.options.as_slice(), &reply.text) {
                ([id], None) => Ok((position(id)?, None)),
                ([], Some(text)) => {
                    let write_in = shown.options.iter().position(|option| option.accepts_text);
                    Ok((write_in.ok_or_else(unknown)?, Some(text)))
                }
                _ => Err(unknown()),
            },
            _ => Err(unknown()),
        },
    }
}

fn is_text_field(screen: &str) -> bool {
    let footer = screen.lines().rev().find(|line| !line.trim().is_empty());
    footer.is_some_and(|line| line.contains(FIELD_HINT))
}

fn squeezed(text: &str) -> String {
    text.chars().filter(|character| !character.is_whitespace()).collect()
}

fn is_folded_paste(content: &[String]) -> bool {
    matches!(content, [only] if only.strip_prefix("[Pasted text #").and_then(|rest| rest.strip_suffix(']')).is_some_and(|rest| !rest.contains(['[', ']'])))
}
