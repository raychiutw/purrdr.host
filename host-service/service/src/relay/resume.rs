//! 中繼通道的接回與序號補送(raychiutw/purrdr.host#220、ADR-0029):線格式與規則在 `purrdr_relay_wire::resume`(這裡重新匯出),
//! 這裡只有主機端的設定(環境變數)與等待接回的上限。

use std::ops::RangeInclusive;
use std::time::Duration;

pub use purrdr_relay_wire::resume::*;

/// 環境變數可調的範圍(超出範圍或讀不懂就用預設值)。
pub const REPLAY_BYTES_RANGE: RangeInclusive<usize> = 1024..=16 * 1024 * 1024;
pub const REPLAY_SECONDS_RANGE: RangeInclusive<u64> = 1..=300;
pub const REPLAY_BYTES_VARIABLE: &str = "PURRDR_RELAY_REPLAY_BYTES";
pub const REPLAY_SECONDS_VARIABLE: &str = "PURRDR_RELAY_REPLAY_SECONDS";

/// 等待接回時,多久餵一次 `serve` 讓它不因閒置逾時而結束。
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// 同時最多保留幾個等待接回的 session。
pub const MAXIMUM_DETACHED: usize = 3;

/// 從環境變數讀(`lookup` 取變數值);回傳設定與「被忽略(讀不懂或超出範圍)的變數名稱」。
pub fn replay_settings_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> (ReplaySettings, Vec<&'static str>) {
    let mut settings = ReplaySettings::default();
    let mut ignored = Vec::new();
    if let Some(raw) = lookup(REPLAY_BYTES_VARIABLE) {
        match raw.trim().parse::<usize>() {
            Ok(bytes) if REPLAY_BYTES_RANGE.contains(&bytes) => settings.bytes = bytes,
            _ => ignored.push(REPLAY_BYTES_VARIABLE),
        }
    }
    if let Some(raw) = lookup(REPLAY_SECONDS_VARIABLE) {
        match raw.trim().parse::<u64>() {
            Ok(seconds) if REPLAY_SECONDS_RANGE.contains(&seconds) => settings.retention = Duration::from_secs(seconds),
            _ => ignored.push(REPLAY_SECONDS_VARIABLE),
        }
    }
    (settings, ignored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_environment_variables_within_range() {
        let lookup = |name: &str| match name {
            REPLAY_BYTES_VARIABLE => Some("4096".to_owned()),
            REPLAY_SECONDS_VARIABLE => Some(" 60 ".to_owned()),
            _ => None,
        };
        let (settings, ignored) = replay_settings_from_lookup(lookup);
        assert_eq!((settings.bytes, settings.retention, ignored.len()), (4096, Duration::from_secs(60), 0));
    }

    #[test]
    fn unreadable_or_out_of_range_values_fall_back_to_the_defaults() {
        for (bytes, seconds) in [("0", "0"), ("abc", "-1"), ("17000000", "301"), ("1023", "")] {
            let lookup = |name: &str| match name {
                REPLAY_BYTES_VARIABLE => Some(bytes.to_owned()),
                REPLAY_SECONDS_VARIABLE => Some(seconds.to_owned()),
                _ => None,
            };
            let (settings, ignored) = replay_settings_from_lookup(lookup);
            assert_eq!(settings, ReplaySettings::default(), "{bytes}／{seconds}");
            assert_eq!(ignored, vec![REPLAY_BYTES_VARIABLE, REPLAY_SECONDS_VARIABLE]);
        }
    }
}
