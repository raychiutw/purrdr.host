//! 未驗證入口的速率限制(`/v1/pair/status`)與被拒稽核的合併(raychiutw/purrdr.host#205 review)。
//! `AttemptLimiter`(比照 paseo 的 password-attempt-limiter)／`EventThrottle` 的公開介面(時間注入)，與 HTTP 入口。

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use purrdr_host_service::rate_limit::{
    Admission, AttemptLimiter, AttemptLimiterConfig, EventThrottle, FailureBudget, FailureBudgetConfig, PerSourceLimiter, Throttled,
};
use serde_json::Value;
use support::{FakeHerdr, http_request, recorded, start_service};
use tokio::sync::Semaphore;

const WINDOW: Duration = Duration::from_secs(60);

/// 假時鐘與假 sleep(照 paseo 的測試):sleep 只記下時間並把時鐘撥快，測試不必真的等。
#[derive(Clone)]
struct FakeClock {
    base: Instant,
    elapsed: Arc<Mutex<Duration>>,
    delays: Arc<Mutex<Vec<Duration>>>,
}

impl FakeClock {
    fn new() -> Self {
        FakeClock {
            base: Instant::now(),
            elapsed: Arc::default(),
            delays: Arc::default(),
        }
    }

    fn advance(&self, duration: Duration) {
        *self.elapsed.lock().unwrap() += duration;
    }

    fn delays_ms(&self) -> Vec<u64> {
        self.delays.lock().unwrap().iter().map(|delay| delay.as_millis() as u64).collect()
    }

    fn clear_delays(&self) {
        self.delays.lock().unwrap().clear();
    }

    fn limiter(&self, config: AttemptLimiterConfig) -> AttemptLimiter {
        let (clock, sleeper) = (self.clone(), self.clone());
        AttemptLimiter::with_clock(
            config,
            move || clock.base + *clock.elapsed.lock().unwrap(),
            move |delay| {
                sleeper.delays.lock().unwrap().push(delay);
                sleeper.advance(delay);
                Box::pin(std::future::ready(()))
            },
        )
    }
}

impl FakeClock {
    fn now(&self) -> Instant {
        self.base + *self.elapsed.lock().unwrap()
    }

    fn per_source(&self, config: AttemptLimiterConfig, capacity: usize) -> PerSourceLimiter {
        let (clock, sleeper) = (self.clone(), self.clone());
        PerSourceLimiter::with_clock(
            config,
            capacity,
            Arc::new(move || clock.now()),
            Arc::new(move |delay| {
                sleeper.delays.lock().unwrap().push(delay);
                sleeper.advance(delay);
                Box::pin(std::future::ready(()))
            }),
        )
    }

    fn failure_budget(&self, config: FailureBudgetConfig) -> FailureBudget {
        let clock = self.clone();
        FailureBudget::with_clock(config, move || clock.now())
    }
}

async fn fail(limiter: &AttemptLimiter) {
    assert_eq!(limiter.run(async { false }).await, Ok(false));
}

#[tokio::test]
async fn the_first_three_failures_are_free_then_backoff_doubles_up_to_five_seconds() {
    let clock = FakeClock::new();
    let limiter = clock.limiter(AttemptLimiterConfig::default());

    for _ in 0..4 {
        fail(&limiter).await;
    }
    assert!(clock.delays_ms().is_empty(), "前 4 次嘗試前都不用等");

    for _ in 0..6 {
        fail(&limiter).await;
    }
    assert_eq!(clock.delays_ms(), [500, 1000, 2000, 4000, 5000, 5000]);
}

#[tokio::test]
async fn a_valid_attempt_waits_its_slot_then_resets_the_failure_streak() {
    let clock = FakeClock::new();
    let limiter = clock.limiter(AttemptLimiterConfig::default());
    for _ in 0..5 {
        fail(&limiter).await;
    }
    assert_eq!(clock.delays_ms(), [500]);

    assert_eq!(limiter.run(async { true }).await, Ok(true));
    assert_eq!(clock.delays_ms(), [500, 1000], "合法的嘗試照樣要等到自己的時段(比照 paseo)");

    clock.clear_delays();
    for _ in 0..4 {
        fail(&limiter).await;
    }
    assert!(clock.delays_ms().is_empty(), "成功後計數歸零，又有 3 次免費");
}

#[tokio::test]
async fn the_streak_resets_after_sixty_seconds_without_failures() {
    let clock = FakeClock::new();
    let limiter = clock.limiter(AttemptLimiterConfig::default());
    for _ in 0..5 {
        fail(&limiter).await;
    }
    clock.clear_delays();

    clock.advance(Duration::from_secs(60));
    fail(&limiter).await;

    assert!(clock.delays_ms().is_empty());
}

// 暫停的 tokio 時鐘:sleep 只是讓出執行權給排隊中的 task、虛擬時間快轉,不靠真實時間湊(#354)。
#[tokio::test(start_paused = true)]
async fn at_most_two_run_at_once_and_only_beyond_sixteen_queued_are_throttled() {
    let clock = FakeClock::new();
    let limiter = Arc::new(clock.limiter(AttemptLimiterConfig::default()));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Semaphore::new(0));

    let attempts: Vec<_> = (0..20)
        .map(|_| {
            let (limiter, active, peak, gate) = (limiter.clone(), active.clone(), peak.clone(), gate.clone());
            tokio::spawn(async move {
                limiter
                    .run(async move {
                        let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now_active, Ordering::SeqCst);
                        gate.acquire().await.unwrap().forget();
                        active.fetch_sub(1, Ordering::SeqCst);
                        true
                    })
                    .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    gate.add_permits(20);

    let mut throttled = 0;
    let mut succeeded = 0;
    for attempt in attempts {
        match attempt.await.unwrap() {
            Err(Throttled) => throttled += 1,
            Ok(true) => succeeded += 1,
            Ok(false) => panic!("不該有失敗"),
        }
    }
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert_eq!((throttled, succeeded), (2, 18));
}

// 暫停的 tokio 時鐘:sleep 只是讓出執行權給排隊中的 task、虛擬時間快轉,不靠真實時間湊(#354)。
#[tokio::test(start_paused = true)]
async fn attempts_that_give_up_while_queued_free_their_place_in_the_queue() {
    // 排隊中的請求被取消(客戶端斷線、逾時,handler 的 future 被丟掉)不能讓排隊計數永遠偏高,否則累積滿 16 個之後所有人都被擋。
    let clock = FakeClock::new();
    let limiter = Arc::new(clock.limiter(AttemptLimiterConfig::default()));
    let gate = Arc::new(Semaphore::new(0));
    let spawn_attempt = |limiter: Arc<AttemptLimiter>, gate: Arc<Semaphore>| {
        tokio::spawn(async move {
            limiter
                .run(async move {
                    gate.acquire().await.unwrap().forget();
                    true
                })
                .await
        })
    };

    let holders: Vec<_> = (0..2).map(|_| spawn_attempt(limiter.clone(), gate.clone())).collect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waiters: Vec<_> = (0..16).map(|_| spawn_attempt(limiter.clone(), gate.clone())).collect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    for waiter in &waiters {
        waiter.abort();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let late = spawn_attempt(limiter.clone(), gate.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.add_permits(3);
    assert_eq!(late.await.unwrap(), Ok(true), "取消的排隊者已讓出位置,新的請求排得進去");
    for holder in holders {
        assert_eq!(holder.await.unwrap(), Ok(true));
    }
}

#[test]
fn event_throttle_records_up_to_the_limit_then_folds_the_rest_into_one_summary() {
    let throttle = EventThrottle::new(WINDOW, 3);
    let start = Instant::now();

    for _ in 0..3 {
        assert_eq!(throttle.admit(start), Admission::Record { suppressed_before: 0 });
    }
    for _ in 0..7 {
        assert_eq!(throttle.admit(start + Duration::from_secs(5)), Admission::Suppress);
    }

    assert_eq!(throttle.admit(start + WINDOW), Admission::Record { suppressed_before: 7 });
    assert_eq!(throttle.admit(start + WINDOW), Admission::Record { suppressed_before: 0 });
}

// ---- HTTP ----

async fn service() -> (FakeHerdr, support::TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

#[tokio::test]
async fn valid_polls_are_never_refused_however_often_a_device_asks() {
    let (_herdr, service) = service().await;

    for _ in 0..300 {
        let (status, _) = http_request(&service, "GET", "/v1/pair/status", Some(&service.device_token), None).await;
        assert_eq!(status, 200, "查得到的權杖不算失敗，不該被限流");
    }
}

#[tokio::test]
async fn the_first_unknown_tokens_are_answered_at_once_with_401() {
    let (_herdr, service) = service().await;
    let token = format!("purrdr_dt_{}", "0".repeat(64));

    for _ in 0..3 {
        let (status, _) = http_request(&service, "GET", "/v1/pair/status", Some(&token), None).await;
        assert_eq!(status, 401, "前 3 次失敗免費，不延遲、不 429");
    }
}

#[tokio::test]
async fn rejected_unknown_tokens_are_audited() {
    let (_herdr, service) = service().await;
    let token = format!("purrdr_dt_{}", "0".repeat(64));

    for _ in 0..3 {
        http_request(&service, "GET", "/v1/pair/status", Some(&token), None).await;
    }

    let rejections = service
        .audit_log()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["event"] == "connection_rejected")
        .count();
    assert!((1..=20).contains(&rejections), "稽核有 {rejections} 筆被拒");
}

#[tokio::test]
async fn requests_with_an_unknown_token_do_not_sweep_or_rewrite_the_device_file() {
    let (_herdr, service) = service().await;
    // 背景定時掃描啟動時會先掃一次;等它過了，再放一筆過期的待核准。
    tokio::time::sleep(Duration::from_millis(300)).await;
    let store = service.store();
    let long_ago = SystemTime::now() - Duration::from_secs(660);
    let code = store.create_pairing_code(false, long_ago).unwrap().code;
    let stale = store.redeem_pairing_code_for_approval(&code, "沒人理的手機", long_ago, None).unwrap();
    let path = service.state_path.join("devices.json");
    let before = std::fs::read(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    let (status, _) = http_request(&service, "GET", "/v1/pair/status", Some("purrdr_dt_bogus"), None).await;

    assert_eq!(status, 401);
    assert_eq!(std::fs::read(&path).unwrap(), before, "沒驗過權杖就不該寫裝置檔");
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert!(!service.audit_log().contains("\"expired\""), "沒驗過權杖就不該掃描作廢");
    // 帶得出真權杖的才會觸發掃描。
    let (_, polled) = http_request(&service, "GET", "/v1/pair/status", Some(&stale.device_token), None).await;
    assert_eq!(polled["status"], "expired");
    assert!(service.audit_log().contains("\"expired\""));
}

#[tokio::test]
async fn a_valid_poll_with_nothing_to_expire_does_not_rewrite_the_device_file() {
    let (_herdr, service) = service().await;
    let path = service.state_path.join("devices.json");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    for _ in 0..3 {
        let (status, _) = http_request(&service, "GET", "/v1/pair/status", Some(&service.device_token), None).await;
        assert_eq!(status, 200);
    }

    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified, "沒有要作廢的就不該重寫裝置檔");
}

// ---- TLS 對外監聽的依來源限速與全域配對碼額度(#420 review S2) ----

fn source(text: &str) -> std::net::IpAddr {
    text.parse().unwrap()
}

#[tokio::test]
async fn rotating_through_many_sources_does_not_throttle_an_unrelated_source() {
    let clock = FakeClock::new();
    let config = AttemptLimiterConfig {
        free_failures: 0,
        ..AttemptLimiterConfig::default()
    };
    let limiters = clock.per_source(config, 2);

    for attacker in ["2001:db8:0:1::1", "2001:db8:0:2::1", "2001:db8:0:3::1", "2001:db8:0:4::1"] {
        fail(&limiters.for_source(source(attacker))).await;
    }
    clock.clear_delays();
    fail(&limiters.for_source(source("198.51.100.7"))).await;

    assert!(clock.delays_ms().is_empty(), "沒失敗過的來源不該被延遲:{:?}", clock.delays_ms());
}

#[tokio::test]
async fn sources_in_the_same_ipv6_64_share_one_bucket() {
    let clock = FakeClock::new();
    let config = AttemptLimiterConfig {
        free_failures: 0,
        ..AttemptLimiterConfig::default()
    };
    let limiters = clock.per_source(config, 16);

    fail(&limiters.for_source(source("2001:db8:0:1::1"))).await;
    fail(&limiters.for_source(source("2001:db8:0:1::ffff"))).await;

    assert_eq!(clock.delays_ms(), [500]);
}

const BUDGET: FailureBudgetConfig = FailureBudgetConfig {
    max_failures: 3,
    window: Duration::from_secs(60),
};

#[test]
fn the_failure_budget_refuses_once_it_is_spent_until_the_window_passes() {
    let clock = FakeClock::new();
    let budget = clock.failure_budget(BUDGET);

    let spent: Vec<bool> = (0..4).map(|_| budget.try_spend()).collect();
    assert_eq!(spent, [true, true, true, false]);

    clock.advance(Duration::from_secs(60));
    assert!(budget.try_spend(), "視窗過了額度恢復");
}

#[test]
fn a_refunded_attempt_does_not_use_up_the_failure_budget() {
    let clock = FakeClock::new();
    let budget = clock.failure_budget(BUDGET);

    for _ in 0..10 {
        assert!(budget.try_spend());
        budget.refund();
    }
}
