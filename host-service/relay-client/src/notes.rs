//! You Should Know 註記:Claude Code 的外掛給一個對話的提醒。內容在主機上外掛自己的檔案裡,每次處理都帶著讀到的版本由主機比對,所以不會蓋掉外掛同時做的修改。

use purrdr_protocol::{
    ClientMessage, ServerMessage, YouShouldKnowDismiss, YouShouldKnowKnewIt, YouShouldKnowLearnMore, YouShouldKnowRead, YouShouldKnowRestore,
};
use serde_json::Value;

use crate::capability::Capability;
use crate::chats::{Chat, shown};
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};

const OFFER: &str = "offer";
const EXPLAINED: &str = "explained";

/// 一個聊天目前的註記。是對話衍生的內容:不要寫進檔案或記錄。
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Note {
    /// 一行,已去掉控制字元。
    pub text: String,
    /// 外掛給的標籤,例如「Heads up」。
    pub label: Option<String>,
    /// 外掛寫的說明,原文,可以有好幾行;還沒寫就是空的。
    pub explanation: Option<String>,
    /// 已經展開說明了。
    pub is_explained: bool,
    /// 可以用 [`NoteAction::LearnMore`];外掛已經寫好說明、還沒展開的才可以。
    pub can_learn_more: bool,
    key: NoteKey,
    version: String,
}

/// 主機認得出是哪一則所需要的,照外掛的原文。
#[derive(Clone, PartialEq, Eq)]
struct NoteKey {
    session: String,
    kind: String,
    line: String,
    shown_at: Option<i64>,
}

impl std::fmt::Debug for Note {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Note").finish_non_exhaustive()
    }
}

/// 使用者對註記的處理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteAction {
    /// 展開說明;需要 [`Capability::NoteActions`]。
    LearnMore,
    /// 早就知道:註記消失,外掛以後不再提這句。
    KnewIt,
    /// 只關掉這一則;需要 [`Capability::NoteActions`]。
    Dismiss,
}

impl Note {
    /// `store` 是外掛的檔案;看不懂的部分當成沒有註記。
    fn of(store: &Value, version: String, session: &str) -> Option<Note> {
        let sessions = store.get("sessions")?.as_array()?;
        let row = sessions.iter().find(|row| row.get("id").and_then(Value::as_str) == Some(session))?;
        let view = row.get("view")?;
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let (kind, line) = (text(view, "kind")?, text(view, "line")?);
        let is_explained = match kind.as_str() {
            OFFER => false,
            EXPLAINED => true,
            _ => return None,
        };
        let explanation = text(view, if is_explained { "text" } else { "explanation" }).filter(|text| !text.trim().is_empty());
        Some(Note {
            text: shown(Some(line.clone()))?,
            label: shown(text(row, "tag")),
            can_learn_more: !is_explained && explanation.is_some(),
            explanation,
            is_explained,
            key: NoteKey {
                session: session.to_owned(),
                kind,
                line,
                shown_at: view.get("shownAt").and_then(Value::as_f64).map(|at| at as i64),
            },
            version,
        })
    }
}

pub(crate) async fn read(host: &Host, chat: &Chat) -> Result<Option<Note>, Error> {
    host.require(Capability::Notes)?;
    match chat.session() {
        Some(session) => of_session(host, &session).await,
        None => Ok(None),
    }
}

async fn of_session(host: &Host, session: &str) -> Result<Option<Note>, Error> {
    let ask = |request_id| {
        ClientMessage::YouShouldKnowRead(YouShouldKnowRead {
            request_id,
            known_version: None,
        })
    };
    let ServerMessage::YouShouldKnowReadResult(read) = host.read(Capability::Notes, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let (Some(store), Some(version)) = (read.store, read.version) else {
        return Ok(None);
    };
    let store = serde_json::from_str(&store).map_err(|_| Error::NotesUnreadable)?;
    Ok(Note::of(&store, version, session))
}

/// 外掛同時改過時重讀,還是同一則才再試一次。
pub(crate) async fn handle(host: &Host, note: &Note, action: NoteAction) -> Result<(), Error> {
    match write(host, note, action).await {
        Err(Error::NotesChanged) => {}
        result => return result,
    }
    match of_session(host, &note.key.session).await? {
        Some(now) if now.key == note.key => write(host, &now, action).await,
        _ => Err(Error::NoteGone),
    }
}

async fn write(host: &Host, note: &Note, action: NoteAction) -> Result<(), Error> {
    let needs = match action {
        NoteAction::KnewIt => Capability::Notes,
        NoteAction::LearnMore | NoteAction::Dismiss => Capability::NoteActions,
    };
    let NoteKey {
        session: session_id,
        kind,
        line,
        shown_at,
    } = note.key.clone();
    let expected_version = note.version.clone();
    let ask = |request_id| match action {
        NoteAction::KnewIt => ClientMessage::YouShouldKnowKnewIt(YouShouldKnowKnewIt {
            request_id,
            session_id,
            kind,
            line,
            shown_at,
            expected_version,
        }),
        NoteAction::Dismiss => ClientMessage::YouShouldKnowDismiss(YouShouldKnowDismiss {
            request_id,
            session_id,
            kind,
            line,
            shown_at,
            expected_version,
        }),
        NoteAction::LearnMore => ClientMessage::YouShouldKnowLearnMore(YouShouldKnowLearnMore {
            request_id,
            session_id,
            kind,
            line,
            shown_at,
            expected_version,
        }),
    };
    match host.change(needs, REQUEST_TIMEOUT, Error::NoteGone, ask).await? {
        ServerMessage::YouShouldKnowKnewItResult(_) | ServerMessage::YouShouldKnowDismissResult(_) | ServerMessage::YouShouldKnowLearnMoreResult(_) => Ok(()),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn restore(host: &Host) -> Result<bool, Error> {
    let ask = |request_id| ClientMessage::YouShouldKnowRestore(YouShouldKnowRestore { request_id });
    match host.change(Capability::Notes, REQUEST_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::YouShouldKnowRestoreResult(result) => Ok(result.restored),
        _ => Err(Error::OutcomeUnknown),
    }
}
