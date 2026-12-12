//! 中繼用量(raychiutw/purrdr.host#333):依 UTC 日期記下經中繼收到與送出的訊息數,存在狀態資料夾的 `relay-usage.json`,
//! 跨重啟保留、只留最近 `RETAINED_DAYS` 天。只有數字,不含金鑰、網址、連線 id 或內容。
//!
//! 計數對應中繼服務(Cloudflare Workers)計費的「進入 Worker 的 WebSocket 訊息」:
//! - 收到:中繼轉來的 app 資料框(每則在中繼那邊就是一則進入的訊息)。
//! - 送出:主機送出的資料框與文字控制訊息(例如 app 金鑰清單)。
//! - 不算:協定 ping／pong、關閉框(WebSocket 控制框),以及中繼自己發的通知(app 連上／離開、訊息被丟棄)。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const USAGE_FILE: &str = "relay-usage.json";
/// 保留最近幾個有紀錄的日期。
const RETAINED_DAYS: usize = 7;
/// 寫檔的最短間隔:每則訊息都寫太頻繁;連線結束、配對移除與每次 ping 時另外補寫。
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// UTC 時鐘(測試可換掉)。
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// 一天的訊息數。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayUsage {
    pub received: u64,
    pub sent: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct UsageFile {
    days: BTreeMap<String, DayUsage>,
}

struct State {
    days: BTreeMap<String, DayUsage>,
    dirty: bool,
    last_flush: Option<Instant>,
}

/// 用量計數器:多個 task 共用(複製出去的把手指向同一份計數)。
#[derive(Clone)]
pub struct UsageMeter {
    state: Arc<Mutex<State>>,
    path: PathBuf,
    clock: Clock,
}

/// `unix` 時間的 UTC 日期(`YYYY-MM-DD`)。
pub fn utc_date(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    let (year, month, day) = civil_from_days(i64::try_from(seconds / 86_400).unwrap_or(0));
    format!("{year:04}-{month:02}-{day:02}")
}

/// 自 1970-01-01 起的天數轉成西曆年月日(Howard Hinnant 的 civil_from_days)。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// 讀用量檔;沒有或壞掉都當成沒有紀錄。
fn load(path: &Path) -> BTreeMap<String, DayUsage> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<UsageFile>(&text).ok())
        .map(|file| file.days)
        .unwrap_or_default()
}

/// 唯讀查某時間那一天(UTC)的用量(給另一個程序的 `purrdr relay status`;最多比執行中的主機服務慢一個寫檔間隔)。
pub fn read_day(directory: &Path, now: SystemTime) -> (String, DayUsage) {
    let date = utc_date(now);
    let usage = load(&directory.join(USAGE_FILE)).get(&date).copied().unwrap_or_default();
    (date, usage)
}

impl UsageMeter {
    pub fn new(directory: &Path, clock: Clock) -> Self {
        let path = directory.join(USAGE_FILE);
        UsageMeter {
            state: Arc::new(Mutex::new(State {
                days: load(&path),
                dirty: false,
                last_flush: None,
            })),
            path,
            clock,
        }
    }

    pub fn record_received(&self) {
        self.record(|day| day.received += 1);
    }

    pub fn record_sent(&self) {
        self.record(|day| day.sent += 1);
    }

    fn record(&self, count: impl FnOnce(&mut DayUsage)) {
        let date = utc_date((self.clock)());
        let mut state = self.state.lock().expect("未中毒");
        count(state.days.entry(date).or_default());
        while state.days.len() > RETAINED_DAYS {
            state.days.pop_first();
        }
        state.dirty = true;
        if state.last_flush.is_none_or(|last| last.elapsed() >= FLUSH_INTERVAL) {
            self.write(&mut state);
        }
    }

    /// 今天(UTC)的日期與數字。
    pub fn today(&self) -> (String, DayUsage) {
        let date = utc_date((self.clock)());
        let usage = self.state.lock().expect("未中毒").days.get(&date).copied().unwrap_or_default();
        (date, usage)
    }

    /// 有未寫的變動就寫檔。
    pub fn flush(&self) {
        let mut state = self.state.lock().expect("未中毒");
        if state.dirty {
            self.write(&mut state);
        }
    }

    /// 寫失敗(例如磁碟滿)不影響中繼本身,保持 dirty 下次再試。
    fn write(&self, state: &mut State) {
        let bytes = serde_json::to_vec(&UsageFile { days: state.days.clone() }).expect("用量可序列化");
        if crate::atomic_file::write_atomically(&self.path, &bytes).is_ok() {
            state.dirty = false;
        }
        state.last_flush = Some(Instant::now());
    }
}
