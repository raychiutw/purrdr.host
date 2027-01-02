use sha2::{Digest, Sha256};

use crate::agent_kind::AgentKind;
use crate::agent_source::{RequestContent, SourceOption, SourceQuestion, SourceQuestionOption, SourceRequest};
use crate::agent_terminal::ScreenView;
use crate::claude_composer;
use crate::screen_prompt::{self, Content, Interpretation, ScreenState};
use crate::text_format::hex;

const ONLY_QUESTION: &str = "screen";

pub(crate) fn waiting(view: &ScreenView, agent: AgentKind) -> Option<Interpretation> {
    let is_composing = match agent {
        AgentKind::Claude => claude_composer::content(&view.styled).is_some(),
        _ => screen_prompt::has_input_row(&view.text),
    };
    if is_composing {
        return None;
    }
    Some(screen_prompt::interpret(&view.text, Some(agent))).filter(|prompt| !prompt.is_unknown())
}

pub(crate) fn revision(state: &ScreenState) -> Option<String> {
    let signature = state.signature.as_ref()?;
    Some(hex(&Sha256::digest(signature)[..16]))
}

pub(crate) fn request(prompt: &Interpretation, agent: AgentKind, key: &str) -> Option<SourceRequest> {
    let state = &prompt.state;
    let listed = || state.options.iter().enumerate().filter(|(_, option)| state.is_permission || option.is_listed());
    if !prompt.is_complete || listed().count() < 2 || listed().any(|(_, option)| option.keys.is_none()) {
        return None;
    }
    let content = match &prompt.content {
        Content::Permission(_) => RequestContent::Permission {
            tool_name: prompt.title.clone()?,
            tool_input_json: prompt.text.clone(),
            options: listed()
                .map(|(index, option)| SourceOption {
                    id: index.to_string(),
                    label: option.label.clone(),
                    description: None,
                    semantic: option.semantic,
                    persistent: option.persistent,
                    accepts_text: option.accepts_text && agent == AgentKind::Claude,
                })
                .collect(),
        },
        Content::Question(question) => {
            let asked = question.questions.first().filter(|asked| !asked.question.is_empty())?;
            RequestContent::Question {
                questions: vec![SourceQuestion {
                    id: ONLY_QUESTION.to_owned(),
                    question: asked.question.clone(),
                    header: asked.header.clone(),
                    options: listed()
                        .map(|(index, option)| SourceQuestionOption {
                            id: index.to_string(),
                            label: option.label.clone(),
                            description: None,
                            preview: None,
                            recommended: false,
                        })
                        .collect(),
                    multi_select: false,
                    allow_other: asked.allow_other == Some(true),
                }],
            }
        }
    };
    Some(SourceRequest {
        key: key.to_owned(),
        revision: revision(state)?,
        content,
    })
}
