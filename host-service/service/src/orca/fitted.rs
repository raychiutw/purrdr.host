//! 排成手機尺寸、還欠電腦還原的紀錄,與「現在該做什麼」的規則(ADR-0042)。
//!
//! 兩個不變式:
//! - 紀錄只有在 Orca 確認尺寸已經還原、終端機結束、或別人已經選了自己的尺寸時才刪。
//! - 只還原我們自己造成的尺寸,不蓋掉電腦或其他 Orca 手機的選擇。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::service_log::ServiceLog;

pub(super) type Size = (usize, usize);

/// 紀錄最多記幾個要過的尺寸。
const MAXIMUM_SIZES: usize = 16;

/// Orca 說終端機現在是什麼樣子。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Report {
    /// 顯示模式是 desktop:電腦收回了控制,或已經換回電腦尺寸。
    pub is_desktop: bool,
    pub size: Size,
}

/// 一個 Pane 欠的還原。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Debt {
    /// 要過的格數;終端機是其中一個,就是我們排的。
    sizes: Vec<Size>,
    /// 要了、還沒在回報裡看到的格數。
    unconfirmed: Option<Size>,
    /// 我們叫 Orca 停在 desktop 模式,還沒改回 auto。
    pinned: bool,
    /// 最近一次回報;`None` 是不知道。重啟後由呼叫端重新看。
    #[serde(skip)]
    last: Option<Report>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Settlement {
    /// 換回電腦尺寸(desktop),解除訂閱後改回 auto。
    Restore,
    /// 尺寸已經是電腦的,只要改回 auto。
    Unpin,
    /// 沒有欠什麼,紀錄可以刪。
    Nothing,
}

/// 一筆紀錄加上 Orca 最近一次回報,現在該做什麼。
pub(super) fn settle(debt: &Debt) -> Settlement {
    let is_waiting = debt.unconfirmed.is_some();
    match debt.last {
        // 不知道現在的樣子:照欠的還。
        None => Settlement::Restore,
        Some(report) if report.is_desktop => match (debt.pinned, is_waiting) {
            (false, _) => Settlement::Nothing,
            (true, false) => Settlement::Unpin,
            // 叫它回 auto 排手機尺寸的途中:之後可能又變成手機尺寸。
            (true, true) => Settlement::Restore,
        },
        Some(report) if is_waiting || debt.sizes.contains(&report.size) => Settlement::Restore,
        Some(_) => Settlement::Nothing,
    }
}

impl Debt {
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn ask(&mut self, size: Size) {
        if !self.sizes.contains(&size) {
            if self.sizes.len() == MAXIMUM_SIZES {
                self.sizes.remove(0);
            }
            self.sizes.push(size);
        }
        self.unconfirmed = Some(size);
        self.last = None;
    }

    pub fn observe(&mut self, report: Report) {
        if !report.is_desktop && self.unconfirmed == Some(report.size) {
            self.unconfirmed = None;
        }
        self.last = Some(report);
    }

    /// Orca 沒有套用:那個尺寸不是我們排的。
    pub fn refused(&mut self, size: Size) {
        if self.unconfirmed == Some(size) {
            self.unconfirmed = None;
            self.sizes.retain(|known| *known != size);
        }
    }

    pub fn pin(&mut self) {
        self.pinned = true;
        self.unconfirmed = None;
        self.last = None;
    }

    pub fn unpin(&mut self) {
        self.pinned = false;
    }

    fn is_empty(&self) -> bool {
        self.sizes.is_empty() && !self.pinned
    }
}

/// 所有 Pane 的紀錄;寫進檔案,主機服務重啟後才補得回來。
#[derive(Clone)]
pub(super) struct Fitted {
    path: PathBuf,
    log: ServiceLog,
    panes: Arc<Mutex<BTreeMap<String, Debt>>>,
}

impl Fitted {
    pub fn load(path: PathBuf, log: ServiceLog) -> Self {
        let panes = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.to_string()),
        };
        let panes = panes.unwrap_or_else(|error| {
            log.record(&format!("orca: cannot read {}; terminals left at phone size stay so: {error}", path.display()));
            BTreeMap::new()
        });
        Fitted {
            path,
            log,
            panes: Arc::new(Mutex::new(panes)),
        }
    }

    pub fn panes(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }

    pub fn debt(&self, pane_key: &str) -> Option<Debt> {
        self.lock().get(pane_key).cloned()
    }

    /// 改一個 Pane 的紀錄;沒有欠東西的紀錄不留。
    pub fn change(&self, pane_key: &str, change: impl FnOnce(&mut Debt)) {
        let mut panes = self.lock();
        let before = panes.get(pane_key).cloned();
        let mut debt = before.clone().unwrap_or_default();
        change(&mut debt);
        let is_saved = before.is_some_and(|before| Debt { last: debt.last, ..before } == debt);
        if debt.is_empty() {
            if panes.remove(pane_key).is_some() {
                self.save(&panes);
            }
        } else {
            panes.insert(pane_key.to_owned(), debt);
            if !is_saved {
                self.save(&panes);
            }
        }
    }

    /// 只改已經有紀錄的 Pane。
    pub fn update(&self, pane_key: &str, change: impl FnOnce(&mut Debt)) {
        if self.lock().contains_key(pane_key) {
            self.change(pane_key, change);
        }
    }

    pub fn remove(&self, pane_key: &str) {
        let mut panes = self.lock();
        if panes.remove(pane_key).is_some() {
            self.save(&panes);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Debt>> {
        self.panes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, panes: &BTreeMap<String, Debt>) {
        let written = serde_json::to_vec(panes)
            .map_err(|error| error.to_string())
            .and_then(|contents| crate::atomic_file::write_atomically(&self.path, &contents).map_err(|error| error.to_string()));
        if let Err(error) = written {
            self.log.record(&format!(
                "orca: cannot save {}; terminals may stay at phone size after a restart: {error}",
                self.path.display()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: Size = (100, 50);

    fn asked() -> Debt {
        let mut debt = Debt::default();
        debt.ask(PHONE);
        debt
    }

    fn seeing(mut debt: Debt, is_desktop: bool, size: Size) -> Debt {
        debt.observe(Report { is_desktop, size });
        debt
    }

    fn fitted() -> Debt {
        seeing(asked(), false, PHONE)
    }

    fn pinned() -> Debt {
        let mut debt = fitted();
        debt.pin();
        debt
    }

    #[test]
    fn what_is_owed_follows_what_orca_reports() {
        let cases = [
            ("排好了,還是我們的尺寸", fitted(), Settlement::Restore),
            (
                "要過的另一個尺寸(還沒輪到最新的)",
                seeing(
                    {
                        let mut debt = fitted();
                        debt.ask((30, 10));
                        debt
                    },
                    false,
                    PHONE,
                ),
                Settlement::Restore,
            ),
            ("要了還沒看到回報", asked(), Settlement::Restore),
            ("要了、回報還是舊的電腦尺寸", seeing(asked(), false, (40, 6)), Settlement::Restore),
            ("電腦收回控制", seeing(fitted(), true, (40, 6)), Settlement::Nothing),
            ("電腦收回控制時最新的還沒確認", seeing(asked(), true, (40, 6)), Settlement::Nothing),
            ("其他手機選了尺寸", seeing(fitted(), false, (77, 20)), Settlement::Nothing),
            ("我們停在 desktop", seeing(pinned(), true, (40, 6)), Settlement::Unpin),
            ("送了 desktop,還沒看到回報", pinned(), Settlement::Restore),
            (
                "停在 desktop 時又要了尺寸",
                seeing(
                    {
                        let mut debt = pinned();
                        debt.ask((30, 10));
                        debt
                    },
                    true,
                    (40, 6),
                ),
                Settlement::Restore,
            ),
            ("停在 desktop 後別人排了尺寸", seeing(pinned(), false, (77, 20)), Settlement::Nothing),
        ];
        for (name, debt, expected) in cases {
            assert_eq!(settle(&debt), expected, "{name}");
        }
    }

    #[test]
    fn a_size_orca_did_not_apply_is_not_ours() {
        let mut debt = asked();
        debt.refused(PHONE);
        assert!(debt.is_empty());
    }

    #[test]
    fn a_record_that_cannot_be_read_or_saved_is_written_to_the_log() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("record.json");
        std::fs::write(&path, "not json").unwrap();
        let fitted = Fitted::load(path.clone(), ServiceLog::under(state.path()));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        fitted.change("pane", |debt| debt.ask(PHONE));

        let log = std::fs::read_to_string(state.path().join("logs").join("host-service.log")).unwrap();
        assert!(log.contains("cannot read") && log.contains("cannot save"), "{log}");
    }
}
