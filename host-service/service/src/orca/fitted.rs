//! 排成手機尺寸、還欠電腦還原的紀錄,與「現在該做什麼」的規則(ADR-0042)。
//!
//! 兩個不變式:
//! - 紀錄只有在 Orca 確認尺寸已經還原、終端機結束、或別人已經選了自己的尺寸時才刪。
//! - 只還原我們自己造成的尺寸,不蓋掉電腦或其他 Orca 手機的選擇。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::service_log::ServiceLog;

pub(super) type Size = (usize, usize);

/// 紀錄最多記幾個要過的尺寸。
const MAXIMUM_SIZES: usize = 16;
static NEXT_ASK: AtomicU64 = AtomicU64::new(1);
/// 寫檔失敗後、再試之前等多久;只有 Windows 的檔案占用需要等。
const PAUSE: Duration = Duration::from_millis(if cfg!(windows) { 50 } else { 0 });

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
    /// 最後一次要尺寸的序號,整個執行期間不重複;還原做完時用來分辨途中有沒有新的手機。
    #[serde(skip)]
    asks: u64,
}

/// 剛看到的終端機尺寸是誰的。只用看一眼的結果決定,訂閱串流裡的回報可能是舊的。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Standing {
    /// 確認是我們排的:換回電腦尺寸(desktop),解除訂閱後改回 auto。
    Ours,
    /// 確認尺寸已經是電腦的,只差我們停在 desktop 沒改回 auto。
    Pinned,
    /// 確認是別人的(電腦收回控制、其他手機選了尺寸):什麼都不送,紀錄可以刪。
    Theirs,
    /// 看了也不知道(要的尺寸還沒確認):留著紀錄,什麼都不送。
    Unknown,
}

/// 這個回報是現況時,它是誰的。
fn classify(debt: &Debt, report: Report) -> Standing {
    match report.is_desktop {
        true if debt.pinned => Standing::Pinned,
        true => Standing::Theirs,
        false if debt.sizes.contains(&report.size) => Standing::Ours,
        // 要的可能還沒套用,不能當成別人選的。
        false if debt.unconfirmed.is_some() => Standing::Unknown,
        false => Standing::Theirs,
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
        self.asks = NEXT_ASK.fetch_add(1, Ordering::Relaxed);
    }

    pub fn asks(&self) -> u64 {
        self.asks
    }

    /// 剛看到的終端機現況(串流裡的回報可能過時,不拿來決定)。
    pub fn looked(&mut self, report: Report) -> Standing {
        self.observe(report);
        // 現在是手機顯示:我們停的 desktop 已經不在了。
        self.pinned &= report.is_desktop;
        classify(self, report)
    }

    pub fn observe(&mut self, report: Report) {
        if !report.is_desktop && self.unconfirmed == Some(report.size) {
            self.unconfirmed = None;
            self.pinned = false;
        }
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
    /// 讀不了的舊紀錄挪不開時不寫,免得蓋掉。
    can_save: bool,
    panes: Arc<Mutex<BTreeMap<String, Debt>>>,
}

impl Fitted {
    pub fn load(path: PathBuf, log: ServiceLog) -> Self {
        let panes = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.to_string()),
        };
        let mut can_save = true;
        let panes = panes.unwrap_or_else(|error| {
            let mut kept = path.clone().into_os_string();
            kept.push(".corrupt");
            let moved = retried(PAUSE, || std::fs::rename(&path, &kept));
            can_save = moved.is_ok();
            log.record(&format!(
                "orca: cannot read {}; terminals left at phone size stay so; kept as {}: {}: {error}",
                path.display(),
                kept.to_string_lossy(),
                moved.map_or_else(|error| format!("no ({error})"), |()| "yes".to_owned()),
            ));
            BTreeMap::new()
        });
        Fitted {
            path,
            log,
            can_save,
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
        let is_saved = before.is_some_and(|before| Debt { asks: debt.asks, ..before } == debt);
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
        if !self.can_save {
            return;
        }
        let written = serde_json::to_vec(panes)
            .map_err(|error| error.to_string())
            .and_then(|contents| retried(PAUSE, || crate::atomic_file::write_atomically(&self.path, &contents)).map_err(|error| error.to_string()));
        if let Err(error) = written {
            self.log.record(&format!(
                "orca: cannot save {}; terminals may stay at phone size after a restart: {error}",
                self.path.display()
            ));
        }
    }
}

/// 換檔時檔案被別人開著(Windows)會失敗;等一下再試一次。
fn retried(pause: std::time::Duration, mut write: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    write().or_else(|_| {
        std::thread::sleep(pause);
        write()
    })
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

    const ROTATED: Size = (30, 10);
    const OTHER: Size = (77, 20);
    const COMPUTER: Report = Report {
        is_desktop: true,
        size: (40, 6),
    };

    fn phone(size: Size) -> Report {
        Report { is_desktop: false, size }
    }

    fn situations() -> [(&'static str, Debt); 6] {
        let taken_back = seeing(fitted(), true, COMPUTER.size);
        let other_phone = seeing(fitted(), false, OTHER);
        let restarted = serde_json::from_slice(&serde_json::to_vec(&fitted()).unwrap()).unwrap();
        [
            ("是我們的", fitted()),
            ("電腦收回了", taken_back),
            ("別的手機選了", other_phone),
            ("我們停在 desktop", seeing(pinned(), true, COMPUTER.size)),
            ("要了還沒回報", asked()),
            ("重啟後", restarted),
        ]
    }

    type Event = fn(&mut Debt);

    const EVENTS: [(&str, Event); 8] = [
        ("旋轉有套用", |debt| {
            debt.ask(ROTATED);
            debt.observe(phone(ROTATED));
        }),
        ("旋轉沒套用", |debt| {
            debt.ask(ROTATED);
            debt.refused(ROTATED);
        }),
        ("旋轉出錯", |debt| debt.ask(ROTATED)),
        ("離開", |_| {}),
        ("重接後畫面到之前就取消", |debt| debt.ask(PHONE)),
        ("重接時電腦持有", |debt| {
            debt.ask(PHONE);
            debt.observe(COMPUTER);
        }),
        ("接管有套用", |debt| {
            debt.ask(PHONE);
            debt.observe(phone(PHONE));
        }),
        ("還原被拒", |debt| {
            debt.pin();
            debt.unpin();
        }),
    ];

    /// 看一眼看到電腦尺寸、手機要過的尺寸、別的尺寸時,各是誰的。
    fn seen(debt: &Debt) -> [Standing; 3] {
        [COMPUTER, phone(PHONE), phone(OTHER)].map(|report| debt.clone().looked(report))
    }

    #[test]
    fn every_situation_after_every_event_says_what_a_look_means() {
        use Standing::{Ours, Pinned, Theirs, Unknown};
        const T: [Standing; 3] = [Theirs, Ours, Theirs];
        // 還沒看到要的尺寸:別的尺寸可能只是還沒套用。
        const U: [Standing; 3] = [Theirs, Ours, Unknown];
        const P: [Standing; 3] = [Pinned, Ours, Theirs];
        const Q: [Standing; 3] = [Pinned, Ours, Unknown];
        // 列是現況,欄依 `EVENTS`。
        let expected = [
            [T, T, U, T, U, U, T, T],
            [T, T, U, T, U, U, T, T],
            [T, T, U, T, U, U, T, T],
            [T, P, Q, P, Q, Q, T, T],
            [T, T, U, U, U, U, T, T],
            [T, T, U, T, U, U, T, T],
        ];
        for ((situation, debt), row) in situations().into_iter().zip(expected) {
            for ((event, happen), expected) in EVENTS.into_iter().zip(row) {
                let mut debt = debt.clone();
                happen(&mut debt);
                assert_eq!(seen(&debt), expected, "{situation} → {event}");
            }
        }
    }

    #[test]
    fn a_fresh_look_decides_what_the_stream_could_not() {
        use Standing::{Ours, Pinned, Theirs, Unknown};
        let mut asked_while_pinned = pinned();
        asked_while_pinned.ask(PHONE);
        let mut restore_refused = fitted();
        restore_refused.pin();
        restore_refused.unpin();
        // 欄依看到的:電腦尺寸、我們要過的尺寸、別的尺寸。
        let cases = [
            ("是我們的", fitted(), [Theirs, Ours, Theirs]),
            ("要了還沒回報", asked(), [Theirs, Ours, Unknown]),
            ("我們停在 desktop", pinned(), [Pinned, Ours, Theirs]),
            ("停在 desktop 時又要了尺寸", asked_while_pinned, [Pinned, Ours, Unknown]),
            ("還原被拒", restore_refused, [Theirs, Ours, Theirs]),
        ];
        for (name, debt, expected) in cases {
            for (report, expected) in [COMPUTER, phone(PHONE), phone(OTHER)].into_iter().zip(expected) {
                assert_eq!(debt.clone().looked(report), expected, "{name} 看到 {report:?}");
            }
        }
    }

    #[test]
    fn a_bad_record_that_cannot_be_moved_aside_is_not_overwritten() {
        let state = tempfile::tempdir().unwrap();
        let log = ServiceLog::under(state.path());
        let path = state.path().join("record.json");
        std::fs::write(&path, "not json").unwrap();
        std::fs::create_dir_all(state.path().join("record.json.corrupt/occupied")).unwrap();

        Fitted::load(path.clone(), log).change("pane", |debt| debt.ask(PHONE));

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }

    #[test]
    fn a_record_made_again_is_told_apart_from_the_one_before_it() {
        let state = tempfile::tempdir().unwrap();
        let fitted = Fitted::load(state.path().join("record.json"), ServiceLog::under(state.path()));
        let ask = || {
            fitted.change("pane", |debt| debt.ask(PHONE));
            fitted.debt("pane").unwrap().asks()
        };
        let first = ask();
        fitted.remove("pane");

        assert_ne!(ask(), first);
    }

    #[test]
    fn a_busy_file_is_written_on_the_second_try() {
        let mut tries = 0;
        let written = retried(std::time::Duration::ZERO, || {
            tries += 1;
            if tries == 1 {
                Err(std::io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        });
        assert!(written.is_ok());
        assert_eq!(tries, 2);
    }

    /// 看到手機顯示:我們停的 desktop 已經不在,之後的 desktop 是別人停的。
    #[test]
    fn a_desktop_seen_after_a_phone_display_is_not_our_pin() {
        let mut debt = pinned();
        debt.ask(PHONE);
        debt.looked(phone(OTHER));

        assert_eq!(debt.looked(COMPUTER), Standing::Theirs);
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
        std::fs::create_dir(&path).unwrap();

        fitted.change("pane", |debt| debt.ask(PHONE));

        let kept = std::fs::read_to_string(state.path().join("record.json.corrupt")).unwrap();
        assert_eq!(kept, "not json");
        let log = std::fs::read_to_string(state.path().join("logs").join("host-service.log")).unwrap();
        assert!(log.contains("cannot read") && log.contains("cannot save"), "{log}");
    }
}
