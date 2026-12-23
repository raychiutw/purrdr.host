//! 純中繼配對(raychiutw/purrdr.host#255、ADR-0030)的線上格式(在 `purrdr_relay_wire::pairing_wire`,這裡重新匯出)與主機端的配對碼猜測限流時序。

pub use purrdr_relay_wire::pairing_wire::*;

const FREE_FAILURES: u32 = 3;
const INITIAL_DELAY_MS: u64 = 500;
const MAX_DELAY_MS: u64 = 5000;
const RESET_AFTER_MS: u64 = 60_000;

/// 配對碼猜測的全域限流:前 3 次失敗免費,之後最近一次失敗後要等 500 ms,每多一次失敗倍增、上限 5 秒;
/// 距離最近一次失敗滿 60 秒沒有再失敗就歸零;不永久鎖定。時間由呼叫端以毫秒傳入(單調時鐘)。
#[derive(Debug, Default)]
pub struct PairingThrottle {
    failures: u32,
    last_failure_ms: u64,
    /// 已放行、結果還沒回來的嘗試數(0 或 1;`reserve` 加、`release` 減):並行連線不能各拿一次免費猜碼。
    in_flight: u32,
    last_reserve_ms: u64,
}

impl PairingThrottle {
    fn expire(&mut self, now_ms: u64) {
        if self.failures > 0 && now_ms.saturating_sub(self.last_failure_ms) >= RESET_AFTER_MS {
            self.failures = 0;
        }
    }

    pub fn record_failure(&mut self, now_ms: u64) {
        self.expire(now_ms);
        self.failures = self.failures.saturating_add(1);
        self.last_failure_ms = now_ms;
    }

    /// 此刻還要等幾毫秒才能再試一次;0 表示可以。
    pub fn wait_ms(&mut self, now_ms: u64) -> u64 {
        self.expire(now_ms);
        self.wait_for(self.failures, self.last_failure_ms, now_ms)
    }

    fn wait_for(&self, failures: u32, anchor_ms: u64, now_ms: u64) -> u64 {
        if failures <= FREE_FAILURES {
            return 0;
        }
        let doublings = (failures - FREE_FAILURES - 1).min(10);
        let delay = (INITIAL_DELAY_MS << doublings).min(MAX_DELAY_MS);
        (anchor_ms + delay).saturating_sub(now_ms)
    }

    /// 檢查並保留一次嘗試(同一次操作,呼叫端持同一把鎖):同一時間只放行一次(結果還沒回來的嘗試占住窗口),
    /// 其他並行請求立即被限流、不排隊,所以 N 條並行連線合計只有一次猜碼。回 0 表示已放行並保留;
    /// 否則是要等的毫秒(沒有保留),至少 1。窗口占住時的等待以「再失敗一次」的延遲估算,從放行那一刻起算。
    pub fn reserve(&mut self, now_ms: u64) -> u64 {
        self.expire(now_ms);
        if self.in_flight > 0 {
            let next_failures = (self.failures + 1).max(FREE_FAILURES + 1);
            return self.wait_for(next_failures, self.last_reserve_ms, now_ms).max(1);
        }
        let wait = self.wait_for(self.failures, self.last_failure_ms, now_ms);
        if wait == 0 {
            self.in_flight = 1;
            self.last_reserve_ms = now_ms;
        }
        wait
    }

    /// 歸還一次 `reserve` 的名額;`failed` 為真才記一次失敗。
    pub fn release(&mut self, now_ms: u64, failed: bool) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if failed {
            self.record_failure(now_ms);
        }
    }
}
