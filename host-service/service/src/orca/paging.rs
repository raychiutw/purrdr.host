use std::time::Duration;

use crate::agent_source::{ReadRequest, SourceFailure};
use crate::conversation::{MAX_PAGE_MESSAGES, snapshot_max_bytes};
use crate::transcript::TranscriptFailure;

pub(super) const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(1);
pub(super) const UNREADABLE: SourceFailure = SourceFailure::Conversation(TranscriptFailure::Unreadable);

const VERSION_PREFIX: &str = concat!(env!("CARGO_PKG_VERSION"), "~");

pub(super) fn versioned_cursor(position: &str) -> String {
    format!("{VERSION_PREFIX}{position}")
}

pub(super) fn position_from_this_version(cursor: &str) -> Option<&str> {
    cursor.strip_prefix(VERSION_PREFIX)
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    pub limit: usize,
    pub max_bytes: u64,
    pub agent_messages: bool,
}

impl Bounds {
    pub fn of(request: &ReadRequest) -> Self {
        Bounds {
            limit: request.limit.clamp(1, MAX_PAGE_MESSAGES),
            max_bytes: snapshot_max_bytes(request.max_bytes),
            agent_messages: request.agent_messages,
        }
    }
}

pub(super) struct Backwards<T> {
    bounds: Bounds,
    newest_first: Vec<T>,
    messages: usize,
    bytes: u64,
}

impl<T> Backwards<T> {
    pub fn new(bounds: Bounds) -> Self {
        Backwards {
            bounds,
            newest_first: Vec::new(),
            messages: 0,
            bytes: 0,
        }
    }

    pub fn take_if_it_fits(&mut self, group: T, messages: usize, bytes: u64) -> bool {
        let is_over = self.messages + messages > self.bounds.limit || self.bytes + bytes > self.bounds.max_bytes;
        if self.messages > 0 && messages > 0 && is_over {
            return false;
        }
        self.messages += messages;
        self.bytes += bytes;
        self.newest_first.push(group);
        true
    }

    pub fn missing(&self) -> usize {
        self.bounds.limit.saturating_sub(self.messages)
    }

    pub fn oldest(&self) -> Option<&T> {
        self.newest_first.last()
    }

    pub fn oldest_first(self) -> impl Iterator<Item = T> {
        self.newest_first.into_iter().rev()
    }
}
