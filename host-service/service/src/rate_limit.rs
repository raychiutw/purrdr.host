//! 未驗證入口的失敗限流(比照 paseo)與稽核合併(#205 review)。時間由呼叫端給(`Instant`)，測試不必真的等。

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

/// 同時處理的上限(同 paseo `DEFAULT_MAX_CONCURRENT`)。
const MAX_CONCURRENT: usize = 2;
/// 排隊的上限,超過才回 [`Throttled`](同 paseo `DEFAULT_MAX_QUEUED`)。
const MAX_QUEUED: usize = 16;

/// [`AttemptLimiter`] 的參數;預設值與 paseo 的 `PasswordAttemptLimiter` 相同。
#[derive(Debug, Clone, Copy)]
pub struct AttemptLimiterConfig {
    pub max_concurrent: usize,
    pub max_queued: usize,
    /// 連續失敗幾次內不延遲。
    pub free_failures: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    /// 這麼久沒有失敗,計數歸零(沒有永久鎖定)。
    pub reset_window: Duration,
}

impl Default for AttemptLimiterConfig {
    fn default() -> Self {
        AttemptLimiterConfig {
            max_concurrent: MAX_CONCURRENT,
            max_queued: MAX_QUEUED,
            free_failures: 3,
            base_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(5),
            reset_window: Duration::from_secs(60),
        }
    }
}

/// 排隊的人太多,這次嘗試被拒絕(HTTP 回 429)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled;

type Sleep = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
struct Pacing {
    consecutive_failures: u32,
    last_failure_at: Option<Instant>,
    next_slot_at: Option<Instant>,
}

/// 未驗證入口的全域限流,逐行移植自 paseo 的 `PasswordAttemptLimiter`(`packages/server/src/server/auth/password-attempt-limiter.ts`)。
///
/// 主機只綁 loopback,經 Tailscale Serve 或 SSH 橋接進來的連線來源位址都一樣,看不到真正的來源,所以**不分來源**,
/// 整個服務共用一個:同時最多 `max_concurrent` 個在處理、`max_queued` 個排隊,再多回 [`Throttled`];
/// 失敗的嘗試(查不到的權杖)前幾次免費,之後每次失敗,下一次嘗試要多等一段**延遲**(倍增到上限),
/// 一段時間沒失敗或成功一次就歸零。延遲不分合法與否:退避期間合法的嘗試也要等到自己的時段(最多 `max_backoff`)。
pub struct AttemptLimiter {
    config: AttemptLimiterConfig,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    sleeper: Box<dyn Fn(Duration) -> Sleep + Send + Sync>,
    slots: Semaphore,
    queued: Mutex<usize>,
    pacing: Mutex<Pacing>,
}

impl AttemptLimiter {
    pub fn new(config: AttemptLimiterConfig) -> Self {
        Self::with_clock(config, Instant::now, |delay| Box::pin(tokio::time::sleep(delay)))
    }

    /// 時間與 sleep 由呼叫端注入(測試不必真的等)。
    pub fn with_clock(
        config: AttemptLimiterConfig,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
        sleeper: impl Fn(Duration) -> Sleep + Send + Sync + 'static,
    ) -> Self {
        AttemptLimiter {
            slots: Semaphore::new(config.max_concurrent.max(1)),
            config,
            clock: Box::new(clock),
            sleeper: Box::new(sleeper),
            queued: Mutex::new(0),
            pacing: Mutex::default(),
        }
    }

    /// 跑一次嘗試:`verify` 回 `true` 是成功(計數歸零),`false` 是失敗(記一次)。排隊太多回 [`Throttled`]。
    pub async fn run(&self, verify: impl Future<Output = bool>) -> Result<bool, Throttled> {
        let _slot = match self.slots.try_acquire() {
            Ok(permit) => permit,
            Err(_) => {
                {
                    let mut queued = self.queued.lock().unwrap_or_else(PoisonError::into_inner);
                    if *queued >= self.config.max_queued {
                        return Err(Throttled);
                    }
                    *queued += 1;
                }
                // 排隊中被取消(客戶端斷線、逾時,handler 的 future 被丟掉)也要把位置還回去,所以用 guard。
                let waiting = QueuedGuard(&self.queued);
                let permit = self.slots.acquire().await;
                drop(waiting);
                permit.map_err(|_| Throttled)?
            }
        };
        let wait = self.reserve_pacing_delay();
        if !wait.is_zero() {
            (self.sleeper)(wait).await;
        }
        let ok = verify.await;
        if ok {
            *self.pacing.lock().unwrap_or_else(PoisonError::into_inner) = Pacing::default();
        } else {
            self.record_failure();
        }
        Ok(ok)
    }

    fn reserve_pacing_delay(&self) -> Duration {
        let now = (self.clock)();
        let mut pacing = self.pacing.lock().unwrap_or_else(PoisonError::into_inner);
        if pacing.consecutive_failures > 0
            && pacing
                .last_failure_at
                .is_some_and(|at| now.saturating_duration_since(at) >= self.config.reset_window)
        {
            *pacing = Pacing::default();
            return Duration::ZERO;
        }
        let Some(next) = pacing.next_slot_at.filter(|next| *next > now) else {
            return Duration::ZERO;
        };
        let wait = next - now;
        // 退避中讓並發的嘗試錯開,一擁而上不能把通量加倍。
        let spacing = self.backoff(pacing.consecutive_failures);
        if !spacing.is_zero() {
            pacing.next_slot_at = Some(next + spacing);
        }
        wait
    }

    fn record_failure(&self) {
        let now = (self.clock)();
        let mut pacing = self.pacing.lock().unwrap_or_else(PoisonError::into_inner);
        if pacing.consecutive_failures > 0
            && pacing
                .last_failure_at
                .is_some_and(|at| now.saturating_duration_since(at) >= self.config.reset_window)
        {
            pacing.consecutive_failures = 0;
        }
        pacing.consecutive_failures = pacing.consecutive_failures.saturating_add(1);
        pacing.last_failure_at = Some(now);
        let backoff = self.backoff(pacing.consecutive_failures);
        if !backoff.is_zero() {
            let candidate = now + backoff;
            pacing.next_slot_at = Some(pacing.next_slot_at.map_or(candidate, |next| next.max(candidate)));
        }
    }

    fn backoff(&self, failures: u32) -> Duration {
        if failures <= self.config.free_failures || self.config.base_backoff.is_zero() {
            return Duration::ZERO;
        }
        let exponent = (failures - self.config.free_failures - 1).min(30);
        self.config.base_backoff.saturating_mul(1u32 << exponent).min(self.config.max_backoff)
    }
}

/// 同時記著的來源數上限;滿了丟掉最久沒用、沒人在用的那一桶(不共用溢位桶,換來源的攻擊者拖累不到別人)。
const MAX_SOURCES: usize = 4096;

type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;
type Sleeper = Arc<dyn Fn(Duration) -> Sleep + Send + Sync>;

/// 依來源 IP 分桶的 [`AttemptLimiter`]:一個來源被限速不影響其他來源(TLS 對外監聽,ADR-0036)。
/// IPv6 以 /64 為一桶(同一個網段的位址很容易換)。
pub struct PerSourceLimiter {
    config: AttemptLimiterConfig,
    capacity: usize,
    clock: Clock,
    sleeper: Sleeper,
    buckets: Mutex<SourceBuckets>,
}

#[derive(Default)]
struct SourceBuckets {
    limiters: HashMap<IpAddr, SourceBucket>,
    /// 每次取用遞增,當作「最近用過」的順序。
    uses: u64,
}

struct SourceBucket {
    limiter: Arc<AttemptLimiter>,
    last_used: u64,
}

impl PerSourceLimiter {
    pub fn new(config: AttemptLimiterConfig) -> Self {
        Self::with_clock(
            config,
            MAX_SOURCES,
            Arc::new(Instant::now),
            Arc::new(|delay| Box::pin(tokio::time::sleep(delay))),
        )
    }

    /// 記著的來源數上限、時間與 sleep 由呼叫端注入(測試不必真的等)。
    pub fn with_clock(config: AttemptLimiterConfig, capacity: usize, clock: Clock, sleeper: Sleeper) -> Self {
        PerSourceLimiter {
            config,
            capacity: capacity.max(1),
            clock,
            sleeper,
            buckets: Mutex::default(),
        }
    }

    /// 這個來源的限流器(沒有就建立)。
    pub fn for_source(&self, source: IpAddr) -> Arc<AttemptLimiter> {
        let key = source_bucket(source);
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.uses += 1;
        let now = buckets.uses;
        if let Some(bucket) = buckets.limiters.get_mut(&key) {
            bucket.last_used = now;
            return bucket.limiter.clone();
        }
        if buckets.limiters.len() >= self.capacity {
            let least_recently_used = buckets
                .limiters
                .iter()
                .filter(|(_, bucket)| Arc::strong_count(&bucket.limiter) == 1)
                .min_by_key(|(_, bucket)| bucket.last_used)
                .map(|(key, _)| *key);
            if let Some(evicted) = least_recently_used {
                buckets.limiters.remove(&evicted);
            }
        }
        let limiter = Arc::new(self.new_limiter());
        // 全部都在用(連線數遠小於上限,實際上不會發生)時不記,也不和別人共用。
        if buckets.limiters.len() < self.capacity {
            buckets.limiters.insert(
                key,
                SourceBucket {
                    limiter: limiter.clone(),
                    last_used: now,
                },
            );
        }
        limiter
    }

    fn new_limiter(&self) -> AttemptLimiter {
        let (clock, sleeper) = (self.clock.clone(), self.sleeper.clone());
        AttemptLimiter::with_clock(self.config, move || clock(), move |delay| sleeper(delay))
    }
}

/// [`FailureBudget`] 的參數。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureBudgetConfig {
    pub max_failures: u32,
    pub window: Duration,
}

/// 不分來源的失敗額度(TLS 對外監聽的配對碼):分散到很多 IP 的猜碼合計也有上限。
/// 嘗試前先扣、沒失敗再退回,並行的嘗試不會一起超額。視窗從第一次扣起算。
pub struct FailureBudget {
    config: FailureBudgetConfig,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    spending: Mutex<Spending>,
}

#[derive(Default)]
struct Spending {
    window_started_at: Option<Instant>,
    spent: u32,
}

impl FailureBudget {
    pub fn new(config: FailureBudgetConfig) -> Self {
        Self::with_clock(config, Instant::now)
    }

    pub fn with_clock(config: FailureBudgetConfig, clock: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        FailureBudget {
            config,
            clock: Box::new(clock),
            spending: Mutex::default(),
        }
    }

    /// 先扣一次;額度用完回 `false`。
    pub fn try_spend(&self) -> bool {
        let now = (self.clock)();
        let mut spending = self.spending.lock().unwrap_or_else(PoisonError::into_inner);
        if spending
            .window_started_at
            .is_none_or(|started| now.saturating_duration_since(started) >= self.config.window)
        {
            *spending = Spending {
                window_started_at: Some(now),
                spent: 0,
            };
        }
        if spending.spent >= self.config.max_failures {
            return false;
        }
        spending.spent += 1;
        true
    }

    /// 退回一次(嘗試沒有失敗)。
    pub fn refund(&self) {
        let mut spending = self.spending.lock().unwrap_or_else(PoisonError::into_inner);
        spending.spent = spending.spent.saturating_sub(1);
    }
}

/// 來源分桶的鍵:IPv4 一個位址一桶,IPv6 以 /64 為一桶。
pub(crate) fn source_bucket(source: IpAddr) -> IpAddr {
    match source.to_canonical() {
        IpAddr::V6(address) => {
            let [first, second, third, fourth, ..] = address.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(first, second, third, fourth, 0, 0, 0, 0))
        }
        address => address,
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

/// 離開排隊(拿到位置或被取消)時把排隊計數減一。
struct QueuedGuard<'a>(&'a Mutex<usize>);

impl Drop for QueuedGuard<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
    }
}
