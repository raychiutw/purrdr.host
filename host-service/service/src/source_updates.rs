use futures_util::StreamExt;
use futures_util::stream::{BoxStream, unfold};

use crate::agent_source::{ConversationChange, SourceChange};
use crate::protocol::{AgentCapability, TranscriptStreamEnd};

pub(crate) fn until_gone(
    updates: BoxStream<'static, ConversationChange>,
    changes: impl FnOnce() -> BoxStream<'static, SourceChange> + Send + 'static,
    conversation: String,
    key: Option<String>,
) -> BoxStream<'static, ConversationChange> {
    let following = async move {
        let mut following = Following {
            updates,
            changes: changes(),
            conversation,
            key,
        };
        let first = following.changes.next().await;
        if let Some(why) = following.end_after(first) {
            following.updates = futures_util::stream::iter([ConversationChange::Ended(why)]).boxed();
        }
        following
    };
    futures_util::stream::once(following)
        .flat_map(|following| unfold(Some(following), |following| async move { following?.next().await }))
        .boxed()
}

struct Following {
    updates: BoxStream<'static, ConversationChange>,
    changes: BoxStream<'static, SourceChange>,
    conversation: String,
    key: Option<String>,
}

impl Following {
    async fn next(mut self) -> Option<(ConversationChange, Option<Self>)> {
        loop {
            tokio::select! {
                biased;
                change = self.changes.next() => {
                    if let Some(why) = self.end_after(change) {
                        return Some((ConversationChange::Ended(why), None));
                    }
                }
                update = self.updates.next() => {
                    let update = update?;
                    let is_over = matches!(update, ConversationChange::Ended(_));
                    return Some((update, (!is_over).then_some(self)));
                }
            }
        }
    }

    fn end_after(&mut self, change: Option<SourceChange>) -> Option<TranscriptStreamEnd> {
        let sessions = match change {
            None | Some(SourceChange::NotConfigured | SourceChange::Unavailable(_)) => return Some(TranscriptStreamEnd::Unreadable),
            Some(SourceChange::Removed { key }) => return (self.key.as_ref() == Some(&key)).then_some(TranscriptStreamEnd::Absent),
            Some(SourceChange::Changed(session) | SourceChange::CaughtUp(session)) if self.key.as_ref().is_none_or(|key| *key != session.key) => return None,
            Some(SourceChange::Changed(session) | SourceChange::CaughtUp(session)) => vec![*session],
            Some(SourceChange::Listed(sessions)) => sessions,
        };
        if let Some(session) = sessions.iter().find(|session| session.conversation.as_ref() == Some(&self.conversation)) {
            self.key = Some(session.key.clone());
            return (!session.capabilities.contains(&AgentCapability::Read)).then_some(TranscriptStreamEnd::Unreadable);
        }
        let is_swapped = sessions.iter().any(|session| Some(&session.key) == self.key.as_ref());
        Some(if is_swapped {
            TranscriptStreamEnd::Replaced
        } else {
            TranscriptStreamEnd::Absent
        })
    }
}
