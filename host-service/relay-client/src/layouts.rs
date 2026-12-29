//! Tab 裡的 Pane 怎麼排列。單位是終端機的格子,從 Tab 的左上角算起。

use purrdr_protocol::{Layout, LayoutRect};

use crate::workspaces::PaneId;

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TabLayout {
    /// 整個 Tab 的大小。
    pub columns: u32,
    pub rows: u32,
    pub panes: Vec<PanePlace>,
    /// 由外而內;沒有分割時是空的。
    pub splits: Vec<PaneSplit>,
    /// 主機上有一個 Pane 放大到整個 Tab。
    pub zoomed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanePlace {
    pub pane: PaneId,
    pub area: PaneArea,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSplit {
    pub direction: SplitDirection,
    /// 左邊或上面的那一塊占 `area` 的千分之幾。
    pub first_permille: u16,
    /// 被分割的範圍。
    pub area: PaneArea,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    /// 分成左右。
    Right,
    /// 分成上下。
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneArea {
    pub left: u32,
    pub top: u32,
    pub columns: u32,
    pub rows: u32,
}

/// 有一處看不懂就整個當成不知道,不給一部分。
pub(crate) fn tab_layout(layout: &Layout) -> Option<TabLayout> {
    let whole = &layout.area;
    let panes = layout.panes.iter().map(|pane| {
        Some(PanePlace {
            pane: PaneId(pane.pane_id.clone()),
            area: area(&pane.rect, whole)?,
        })
    });
    let splits = layout.splits.iter().map(|split| {
        Some(PaneSplit {
            direction: match split.direction.as_str() {
                "right" => SplitDirection::Right,
                "down" => SplitDirection::Down,
                _ => return None,
            },
            first_permille: permille(split.ratio)?,
            area: area(&split.rect, whole)?,
        })
    });
    Some(TabLayout {
        columns: u32::try_from(whole.width).ok()?,
        rows: u32::try_from(whole.height).ok()?,
        panes: panes.collect::<Option<_>>()?,
        splits: splits.collect::<Option<_>>()?,
        zoomed: layout.zoomed,
    })
}

fn area(rect: &LayoutRect, whole: &LayoutRect) -> Option<PaneArea> {
    Some(PaneArea {
        left: u32::try_from(rect.x.checked_sub(whole.x)?).ok()?,
        top: u32::try_from(rect.y.checked_sub(whole.y)?).ok()?,
        columns: u32::try_from(rect.width).ok()?,
        rows: u32::try_from(rect.height).ok()?,
    })
}

fn permille(ratio: f64) -> Option<u16> {
    (0.0..=1.0).contains(&ratio).then(|| (ratio * 1000.0).round() as u16)
}
