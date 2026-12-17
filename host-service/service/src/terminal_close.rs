//! Pane 終端機結束原因的分類(raychiutw/purrdr.host#350、purrdr.ios spec #1401):herdr 的 `terminal.closed`
//! 只給人讀的字串,主機把它轉成穩定的錯誤碼,app 不再比對 herdr 的文字。
//!
//! 規則與順序照 app 原本的分類(purrdr.ios `TerminalCloseReason.init(herdr:)`),依真實錄製(herdr 0.9.5,
//! macOS 與 Windows)寫成共用案例 `protocol/terminal-close-cases.json`。認不得的原因一律是 `unknown`
//! (呼叫端記診斷,只記類別),不猜。

use crate::protocol::PaneTerminalCloseCode;

/// 依 herdr `terminal.closed` 的原文分類。
pub fn classify(reason: &str) -> PaneTerminalCloseCode {
    if reason == "detached" {
        PaneTerminalCloseCode::Detached
    } else if reason == "terminal attach taken over" {
        PaneTerminalCloseCode::TakenOver
    } else if reason.contains("already has an attached client") {
        PaneTerminalCloseCode::AlreadyAttached
    } else if reason.ends_with(" not found") {
        PaneTerminalCloseCode::NotFound
    } else if reason.starts_with("terminal ") && reason.ends_with(" exited") {
        PaneTerminalCloseCode::Exited
    } else {
        PaneTerminalCloseCode::Unknown
    }
}

/// 依 herdr 沒跑起來(`ending: failed`)時的 stderr 分類:找不到 herdr 是 `HerdrNotInstalled`,其餘 `Unknown`(呼叫端記診斷)。
pub fn classify_failure(stderr: &str) -> PaneTerminalCloseCode {
    if stderr.contains("command not found") {
        PaneTerminalCloseCode::HerdrNotInstalled
    } else {
        PaneTerminalCloseCode::Unknown
    }
}
