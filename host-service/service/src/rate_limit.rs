//! 未驗證入口的速率限制與稽核合併(#205 review)。時間由呼叫端給(`Instant`)，測試不必真的等。

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// 依來源位址與全域兩層的滑動視窗限流;狀態有上限，不會被大量不同來源撐大。
///
/// 兩層都放行才算放行，也才各記一次:被某一層擋掉的請求不佔另一層的額度。
/// 記著的來源數超過上限時，新來源共用一個「其他」桶(不另佔記憶體，也不會讓新來源直接被拒)。
pub struct SlidingWindowLimiter {
    window: Duration,
    per_source: usize,
    global: usize,
    max_sources: usize,
    state: Mutex<LimiterState>,
}

#[derive(Default)]
struct LimiterState {
    global: VecDeque<Instant>,
    /// `None` 是「其他」桶。
    sources: HashMap<Option<IpAddr>, VecDeque<Instant>>,
}

impl SlidingWindowLimiter {
    pub fn new(window: Duration, per_source: usize, global: usize, max_sources: usize) -> Self {
        SlidingWindowLimiter {
            window,
            per_source,
            global,
            max_sources,
            state: Mutex::default(),
        }
    }

    /// 這個來源這一刻能不能再發一個請求(能就記一次)。
    pub fn allow(&self, source: IpAddr, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let window = self.window;
        forget_old(&mut state.global, now, window);
        // 滑出視窗的來源整筆忘掉，記著的來源才不會只增不減。
        state.sources.retain(|_, hits| {
            forget_old(hits, now, window);
            !hits.is_empty()
        });
        let key = if state.sources.contains_key(&Some(source)) || state.sources.len() < self.max_sources {
            Some(source)
        } else {
            None
        };
        let source_hits = state.sources.get(&key).map_or(0, VecDeque::len);
        if state.global.len() >= self.global || source_hits >= self.per_source {
            return false;
        }
        state.global.push_back(now);
        state.sources.entry(key).or_default().push_back(now);
        true
    }

    /// 目前記著的來源數(測試用:確認有上限)。
    pub fn tracked_sources(&self) -> usize {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).sources.len()
    }
}

fn forget_old(hits: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while hits.front().is_some_and(|hit| now.saturating_duration_since(*hit) >= window) {
        hits.pop_front();
    }
}

/// 一個稽核事件的處理方式。
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// 照常記;`suppressed_before` 是上一個視窗被合併掉的筆數(大於 0 時另記一筆摘要)。
    Record { suppressed_before: u32 },
    /// 這個視窗的額度用完了，不記(只計數)。
    Suppress,
}

/// 同一類稽核事件每個視窗最多記幾筆，超過的合併成下個視窗開頭的一筆摘要。
pub struct EventThrottle {
    window: Duration,
    limit: u32,
    state: Mutex<ThrottleState>,
}

#[derive(Default)]
struct ThrottleState {
    window_started: Option<Instant>,
    recorded: u32,
    suppressed: u32,
}

impl EventThrottle {
    pub fn new(window: Duration, limit: u32) -> Self {
        EventThrottle {
            window,
            limit,
            state: Mutex::default(),
        }
    }

    pub fn admit(&self, now: Instant) -> Admission {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = state.window_started.is_none_or(|started| now.saturating_duration_since(started) >= self.window);
        if expired {
            let suppressed_before = std::mem::take(&mut state.suppressed);
            state.window_started = Some(now);
            state.recorded = 1;
            return Admission::Record { suppressed_before };
        }
        if state.recorded < self.limit {
            state.recorded += 1;
            Admission::Record { suppressed_before: 0 }
        } else {
            state.suppressed = state.suppressed.saturating_add(1);
            Admission::Suppress
        }
    }
}
