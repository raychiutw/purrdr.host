//! Claude Code 自己畫的狀態列在終端機畫面的哪裡。由主機判讀,這裡不讀畫面上的文字。

use purrdr_protocol::{ScreenStateItem, StructuredReadingState};

use crate::capability::Capability;
use crate::error::Error;
use crate::host::Host;
use crate::screen;
use crate::terminal::TerminalSize;
use crate::workspaces::PaneId;

/// 讀取當下,畫面最下面有幾列是 Claude Code 自己的狀態列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusBar {
    rows: u16,
    screen_rows: u16,
}

/// 舊主機只讀畫面最後幾列,也不說有沒有截掉。
const OLD_HOST_ROWS: u16 = 40;

impl StatusBar {
    /// 最下面幾列可以不顯示:輸入框下緣以下的狀態列、權限模式提示、背景 Agent 的窗格與空白列,不含輸入框的框線。
    /// `size` 是現在顯示的終端機;列數和主機判讀的畫面不同就是空的。只在畫面停在最新的位置時,最下面幾列才是狀態列。
    pub fn rows_in(&self, size: TerminalSize) -> Option<u16> {
        (size.rows == self.screen_rows).then_some(self.rows)
    }
}

pub(crate) async fn read(host: &Host, pane: &PaneId) -> Result<Option<StatusBar>, Error> {
    host.require(Capability::StatusBar)?;
    let reading = screen::read(host, &pane.0, ScreenStateItem::StatusBar)
        .await?
        .and_then(|screen| screen.status_bar);
    Ok(reading.filter(|bar| bar.state == StructuredReadingState::Found).and_then(|bar| {
        let rows = u16::try_from(bar.bottom_rows?).ok()?;
        let screen_rows = u16::try_from(bar.screen_rows?).ok()?;
        let may_be_cut = bar.whole_screen != Some(true) && screen_rows == OLD_HOST_ROWS;
        (0 < rows && rows < screen_rows && !may_be_cut).then_some(StatusBar { rows, screen_rows })
    }))
}
