//! 請主機判讀一個 Pane 的畫面;這裡不讀畫面上的文字。

use purrdr_protocol::{ClientMessage, PaneScreenState, PaneScreenStateResult, ScreenStateItem, ServerMessage};

use crate::error::Error;
use crate::host::Host;

/// 主機說讀不到時是空的。
pub(crate) async fn read(host: &Host, pane: &str, item: ScreenStateItem) -> Result<Option<PaneScreenStateResult>, Error> {
    let ask = |request_id| {
        ClientMessage::PaneScreenState(PaneScreenState {
            request_id,
            pane_id: pane.to_owned(),
            want: vec![item],
        })
    };
    match host.request(ask).await? {
        ServerMessage::PaneScreenStateResult(screen) => Ok(Some(screen)),
        ServerMessage::ErrorMessage(_) => Ok(None),
        _ => Err(Error::ConnectionFailed),
    }
}
