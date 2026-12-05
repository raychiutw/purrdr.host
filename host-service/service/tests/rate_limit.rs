//! 未驗證入口的速率限制(`/v1/pair/status`)與被拒稽核的合併(raychiutw/purrdr.host#205 review)。
//! 兩層:`SlidingWindowLimiter`／`EventThrottle` 的公開介面(時間注入)，與 HTTP 入口。

mod support;

use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use purrdr_host_service::rate_limit::{Admission, EventThrottle, SlidingWindowLimiter};
use serde_json::Value;
use support::{FakeHerdr, http_request, recorded, start_service};

const WINDOW: Duration = Duration::from_secs(60);

fn address(last: u8) -> IpAddr {
    IpAddr::from([10, 0, 0, last])
}

#[test]
fn a_source_is_refused_after_its_own_limit_and_allowed_again_when_the_window_slides() {
    let limiter = SlidingWindowLimiter::new(WINDOW, 3, 100, 16);
    let start = Instant::now();

    assert!(limiter.allow(address(1), start));
    assert!(limiter.allow(address(1), start + Duration::from_secs(1)));
    assert!(limiter.allow(address(1), start + Duration::from_secs(2)));
    assert!(!limiter.allow(address(1), start + Duration::from_secs(3)));
    assert!(limiter.allow(address(2), start + Duration::from_secs(3)), "別的來源不受影響");

    // 第一個請求滑出視窗後，空出一個名額。
    assert!(limiter.allow(address(1), start + WINDOW));
    assert!(
        !limiter.allow(address(1), start + WINDOW + Duration::from_millis(500)),
        "又滿了(+1 秒與 +2 秒那兩筆還在視窗內)"
    );
}

#[test]
fn the_global_limit_holds_even_when_every_request_comes_from_a_new_source() {
    let limiter = SlidingWindowLimiter::new(WINDOW, 10, 5, 16);
    let start = Instant::now();

    let allowed = (0..20u8).filter(|index| limiter.allow(address(*index), start)).count();

    assert_eq!(allowed, 5);
    assert!(limiter.allow(address(1), start + WINDOW), "視窗過了就恢復");
}

#[test]
fn refused_requests_do_not_use_up_the_other_tier() {
    let limiter = SlidingWindowLimiter::new(WINDOW, 1, 3, 16);
    let start = Instant::now();

    assert!(limiter.allow(address(1), start));
    for _ in 0..10 {
        assert!(!limiter.allow(address(1), start), "來源額度用完");
    }
    // 被來源層擋掉的不佔全域額度:另兩個來源還進得去。
    assert!(limiter.allow(address(2), start));
    assert!(limiter.allow(address(3), start));
}

#[test]
fn tracked_sources_stay_bounded_under_many_distinct_sources() {
    let limiter = SlidingWindowLimiter::new(WINDOW, 5, 1_000_000, 8);
    let start = Instant::now();

    for index in 0..=255u8 {
        for second in 0..2u8 {
            limiter.allow(IpAddr::from([172, 16, second, index]), start);
        }
    }

    // 上限 8 個來源，外加共用的「其他」桶。
    assert!(limiter.tracked_sources() <= 8 + 1, "記著 {} 個來源", limiter.tracked_sources());
}

#[test]
fn idle_sources_are_forgotten_once_their_window_passes() {
    let limiter = SlidingWindowLimiter::new(WINDOW, 5, 1_000, 1_000);
    let start = Instant::now();
    for index in 0..50u8 {
        limiter.allow(address(index), start);
    }

    limiter.allow(address(200), start + WINDOW * 2);

    assert_eq!(limiter.tracked_sources(), 1);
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
async fn pair_status_answers_429_once_a_source_floods_it() {
    let (_herdr, service) = service().await;
    let token = format!("purrdr_dt_{}", "0".repeat(64));

    let mut statuses = Vec::new();
    for _ in 0..300 {
        statuses.push(http_request(&service, "GET", "/v1/pair/status", Some(&token), None).await.0);
    }

    let first_refused = statuses.iter().position(|status| *status == 429).expect("有被限流");
    assert!(first_refused >= 30, "正常輪詢的量不能被擋(第 {first_refused} 個就 429)");
    assert!(statuses[..first_refused].iter().all(|status| *status == 401));
    assert!(statuses[first_refused..].iter().all(|status| *status == 429), "超過之後持續被擋");
}

#[tokio::test]
async fn a_refused_flood_does_not_flood_the_audit_log() {
    let (_herdr, service) = service().await;
    let token = format!("purrdr_dt_{}", "0".repeat(64));

    for _ in 0..100 {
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
    let stale = store.redeem_pairing_code_for_approval(&code, "沒人理的手機", long_ago).unwrap();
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
