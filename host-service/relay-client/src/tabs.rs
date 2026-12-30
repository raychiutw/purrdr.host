//! 替 Tab 改名與關閉 Tab。都沒有識別碼,不自動重送。

use purrdr_protocol::{ClientMessage, ServerMessage, TabClose, TabRename};

use crate::capability::Capability;
use crate::chats::TabId;
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};
use crate::workspaces::CloseError;

/// 主機接受的名稱最多幾個字元。
const NAME_LENGTH: usize = 200;

/// 主機接受的名稱原樣回傳。
pub(crate) fn checked_name(name: &str) -> Result<String, Error> {
    if !name.trim().is_empty() && name.chars().count() <= NAME_LENGTH && !name.chars().any(char::is_control) {
        Ok(name.to_owned())
    } else {
        Err(Error::InvalidName)
    }
}

pub(crate) async fn rename(host: &Host, tab: &TabId, name: &str) -> Result<(), Error> {
    host.may_write()?;
    let (tab_id, label) = (tab.0.clone(), checked_name(name)?);
    let rename = |request_id| ClientMessage::TabRename(TabRename { request_id, tab_id, label });
    match host.change(Capability::RenameTab, REQUEST_TIMEOUT, Error::TabGone, rename).await? {
        ServerMessage::TabRenameResult(_) => Ok(()),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn close(host: &Host, tab: &TabId) -> Result<(), CloseError> {
    let tab_id = tab.0.clone();
    let close = |request_id| ClientMessage::TabClose(TabClose { request_id, tab_id });
    match host.try_change(Capability::CloseTab, REQUEST_TIMEOUT, Error::TabGone, close).await {
        Ok(ServerMessage::TabCloseResult(_)) => Ok(()),
        Ok(_) => Err(Error::OutcomeUnknown.into()),
        Err((reason, answer)) => Err(CloseError::of(reason, answer)),
    }
}
