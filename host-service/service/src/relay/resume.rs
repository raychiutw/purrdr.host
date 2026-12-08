//! 中繼通道的接回與序號補送(raychiutw/purrdr.host#220、ADR-0029)的純邏輯:重送緩衝、接收端去重與 ack 時機、接回請求／回覆的 JSON。
//! 沒有 I/O、沒有 task;時間以參數傳入,測試不用真的等。

use std::collections::VecDeque;
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;

/// 緩衝大小(bytes)、則數與保留時間的預設值(ADR-0029)。
pub const DEFAULT_REPLAY_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_REPLAY_FRAMES: usize = 256;
pub const DEFAULT_REPLAY_RETENTION: Duration = Duration::from_secs(30);
/// 環境變數可調的範圍(超出範圍或讀不懂就用預設值)。
pub const REPLAY_BYTES_RANGE: RangeInclusive<usize> = 1024..=16 * 1024 * 1024;
pub const REPLAY_SECONDS_RANGE: RangeInclusive<u64> = 1..=300;
pub const REPLAY_BYTES_VARIABLE: &str = "PURRDR_RELAY_REPLAY_BYTES";
pub const REPLAY_SECONDS_VARIABLE: &str = "PURRDR_RELAY_REPLAY_SECONDS";

/// 每收到這麼多則、或距離上次送出超過 `ACK_INTERVAL`,就補送一個純 ack。
pub const ACK_EVERY_FRAMES: u32 = 16;
pub const ACK_INTERVAL: Duration = Duration::from_secs(1);
/// 等待接回時,多久餵一次 `serve` 讓它不因閒置逾時而結束。
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// 同時最多保留幾個等待接回的 session。
pub const MAXIMUM_DETACHED: usize = 3;

/// 重送緩衝的上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplaySettings {
    pub bytes: usize,
    pub frames: usize,
    pub retention: Duration,
}

impl Default for ReplaySettings {
    fn default() -> Self {
        ReplaySettings {
            bytes: DEFAULT_REPLAY_BYTES,
            frames: DEFAULT_REPLAY_FRAMES,
            retention: DEFAULT_REPLAY_RETENTION,
        }
    }
}

impl ReplaySettings {
    /// 從環境變數讀(`lookup` 取變數值);回傳設定與「被忽略(讀不懂或超出範圍)的變數名稱」。
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> (Self, Vec<&'static str>) {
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
}

struct Entry {
    seq: u64,
    text: String,
    at: Instant,
}

/// 送出方向的重送緩衝:存加密之前的明文框,只在記憶體。序號從 1 起。
pub struct SendBuffer {
    settings: ReplaySettings,
    entries: VecDeque<Entry>,
    bytes: usize,
    next_seq: u64,
    /// 已經不在緩衝裡的最大序號(被 ack 或被丟掉);對方回報的最後序號比它小就補不回來。
    discarded_through: u64,
}

impl SendBuffer {
    pub fn new(settings: ReplaySettings) -> Self {
        SendBuffer {
            settings,
            entries: VecDeque::new(),
            bytes: 0,
            next_seq: 1,
            discarded_through: 0,
        }
    }

    /// 最後送出的序號(還沒送過是 0)。
    pub fn last_sent(&self) -> u64 {
        self.next_seq - 1
    }

    /// 放進一則訊息並回傳它的序號,以及因為超過上限被丟掉的則數(包含它自己)。
    pub fn push(&mut self, text: String, now: Instant) -> (u64, usize) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.bytes += text.len();
        self.entries.push_back(Entry { seq, text, at: now });
        let mut dropped = 0;
        while self.bytes > self.settings.bytes || self.entries.len() > self.settings.frames {
            self.discard_oldest();
            dropped += 1;
        }
        (seq, dropped)
    }

    fn discard_oldest(&mut self) {
        if let Some(entry) = self.entries.pop_front() {
            self.bytes -= entry.text.len();
            self.discarded_through = entry.seq;
        }
    }

    /// 對方確認連續收到 `through` 為止:丟掉已確認的。
    pub fn acknowledge(&mut self, through: u64) {
        while self.entries.front().is_some_and(|entry| entry.seq <= through) {
            self.discard_oldest();
        }
    }

    /// 丟掉超過保留時間的,回傳丟掉的則數。
    pub fn expire(&mut self, now: Instant) -> usize {
        let mut dropped = 0;
        while self
            .entries
            .front()
            .is_some_and(|entry| now.saturating_duration_since(entry.at) >= self.settings.retention)
        {
            self.discard_oldest();
            dropped += 1;
        }
        dropped
    }

    /// 對方回報連續收到 `last_received`:回傳之後所有要補送的訊息(依序號);緩衝已經涵蓋不到(或對方回報的比我們送過的還大)回 None。
    pub fn replay_after(&self, last_received: u64) -> Option<Vec<(u64, &str)>> {
        if last_received < self.discarded_through || last_received > self.last_sent() {
            return None;
        }
        Some(
            self.entries
                .iter()
                .filter(|entry| entry.seq > last_received)
                .map(|entry| (entry.seq, entry.text.as_str()))
                .collect(),
        )
    }
}

/// 一則收到的有序號訊息該怎麼處理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// 剛好是預期的下一則:交給處理端。
    Deliver,
    /// 序號比預期小:重送的,丟掉。
    Duplicate,
    /// 序號比預期大:不該發生(通道內有序),視為錯誤。
    Gap,
}

/// 接收方向:去重與 ack 時機。
pub struct ReceiveState {
    expected: u64,
    unacknowledged: u32,
    last_ack_at: Instant,
}

impl ReceiveState {
    pub fn new(now: Instant) -> Self {
        ReceiveState {
            expected: 1,
            unacknowledged: 0,
            last_ack_at: now,
        }
    }

    /// 連續收到第幾號(還沒收過是 0)。
    pub fn last_received(&self) -> u64 {
        self.expected - 1
    }

    /// 看這個序號到了會是什麼結果,但不記錄收到(要先確定交得出去才 `arrive`)。
    pub fn classify(&self, seq: u64) -> Arrival {
        match seq.cmp(&self.expected) {
            std::cmp::Ordering::Equal => Arrival::Deliver,
            std::cmp::Ordering::Less => Arrival::Duplicate,
            std::cmp::Ordering::Greater => Arrival::Gap,
        }
    }

    pub fn arrive(&mut self, seq: u64) -> Arrival {
        match seq.cmp(&self.expected) {
            std::cmp::Ordering::Equal => {
                self.expected += 1;
                self.unacknowledged = self.unacknowledged.saturating_add(1);
                Arrival::Deliver
            }
            std::cmp::Ordering::Less => Arrival::Duplicate,
            std::cmp::Ordering::Greater => Arrival::Gap,
        }
    }

    /// 該補送純 ack 了嗎:有還沒確認的,而且累積 `ACK_EVERY_FRAMES` 則或距離上次超過 `ACK_INTERVAL`。
    pub fn ack_due(&self, now: Instant) -> bool {
        self.unacknowledged > 0 && (self.unacknowledged >= ACK_EVERY_FRAMES || now.saturating_duration_since(self.last_ack_at) >= ACK_INTERVAL)
    }

    /// 剛送出了帶 ack 的框:純 ack(種類 10)或接回回覆裡的 `last_received_seq`。有序號的資料框(種類 8／9)不夾帶 ack,不算。
    pub fn acknowledged(&mut self, now: Instant) {
        self.unacknowledged = 0;
        self.last_ack_at = now;
    }
}

/// app 自己產生的 128-bit session id。內容不進 log。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId([u8; 16]);

impl std::fmt::Debug for SessionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SessionId(..)")
    }
}

impl SessionId {
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        SessionId(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// 32 位小寫 hex。
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() != 32 || !text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut bytes = [0u8; 16];
        for (index, slot) in bytes.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(SessionId(bytes))
    }
}

/// 種類 6:app 的接回請求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeRequest {
    pub session_id: SessionId,
    pub last_received_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    /// `v` 不是 1:回 `relay_unsupported_version`。
    UnsupportedVersion,
    /// 格式不對。
    Invalid,
}

#[derive(Deserialize)]
struct VersionOnly {
    v: u64,
}

#[derive(Deserialize)]
struct RequestJson {
    session_id: String,
    last_received_seq: u64,
}

/// 目前唯一的接回協定版本。
pub const RESUME_VERSION: u64 = 1;

impl ResumeRequest {
    pub fn parse(content: &[u8]) -> Result<Self, RequestError> {
        let version: VersionOnly = serde_json::from_slice(content).map_err(|_| RequestError::Invalid)?;
        if version.v != RESUME_VERSION {
            return Err(RequestError::UnsupportedVersion);
        }
        let request: RequestJson = serde_json::from_slice(content).map_err(|_| RequestError::Invalid)?;
        Ok(ResumeRequest {
            session_id: SessionId::parse(&request.session_id).ok_or(RequestError::Invalid)?,
            last_received_seq: request.last_received_seq,
        })
    }

    /// 欄位順序固定(`v`、`session_id`、`last_received_seq`):位元組要與 feature 組合無關,測試向量才對得上。
    pub fn to_json(&self) -> Vec<u8> {
        let hex: String = self.session_id.0.iter().map(|byte| format!("{byte:02x}")).collect();
        format!(
            r#"{{"v":{RESUME_VERSION},"session_id":"{hex}","last_received_seq":{}}}"#,
            self.last_received_seq
        )
        .into_bytes()
    }
}

/// 種類 7 的內容:`{"v":1,"resumed":…,"last_received_seq":…}`。
pub fn reply_json(resumed: bool, last_received_seq: u64) -> Vec<u8> {
    format!(r#"{{"v":{RESUME_VERSION},"resumed":{resumed},"last_received_seq":{last_received_seq}}}"#).into_bytes()
}

/// 不認得接回版本時的錯誤回覆(格式同 ADR-0027 的握手錯誤)。
pub fn unsupported_version_reply() -> Vec<u8> {
    format!(r#"{{"v":{RESUME_VERSION},"error":{{"code":"relay_unsupported_version","message":"unsupported resume version"}}}}"#).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(bytes: usize, frames: usize, seconds: u64) -> ReplaySettings {
        ReplaySettings {
            bytes,
            frames,
            retention: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn sequence_numbers_start_at_one_and_replay_follows_the_peers_last_received() {
        let now = Instant::now();
        let mut buffer = SendBuffer::new(ReplaySettings::default());
        assert_eq!(buffer.push("a".into(), now), (1, 0));
        assert_eq!(buffer.push("b".into(), now), (2, 0));
        assert_eq!(buffer.push("c".into(), now), (3, 0));
        assert_eq!(buffer.replay_after(1), Some(vec![(2, "b"), (3, "c")]));
        assert_eq!(buffer.replay_after(3), Some(vec![]));
        assert_eq!(buffer.replay_after(0).map(|frames| frames.len()), Some(3));
    }

    #[test]
    fn acknowledged_messages_are_dropped_and_cannot_be_replayed_again() {
        let now = Instant::now();
        let mut buffer = SendBuffer::new(ReplaySettings::default());
        for text in ["a", "b", "c"] {
            buffer.push(text.into(), now);
        }
        buffer.acknowledge(2);
        assert_eq!(buffer.replay_after(2), Some(vec![(3, "c")]));
        // 對方回報的比自己已確認過的還小:資料已經沒了,補不回來。
        assert_eq!(buffer.replay_after(1), None);
    }

    #[test]
    fn a_peer_claiming_more_than_was_ever_sent_cannot_be_resumed() {
        let mut buffer = SendBuffer::new(ReplaySettings::default());
        buffer.push("a".into(), Instant::now());
        assert_eq!(buffer.replay_after(2), None);
    }

    #[test]
    fn the_buffer_drops_the_oldest_when_over_the_byte_limit() {
        let now = Instant::now();
        let mut buffer = SendBuffer::new(settings(10, 100, 30));
        assert_eq!(buffer.push("aaaa".into(), now), (1, 0));
        assert_eq!(buffer.push("bbbb".into(), now), (2, 0));
        assert_eq!(buffer.push("cccc".into(), now), (3, 1));
        assert_eq!(buffer.replay_after(0), None, "第 1 則被丟掉,從頭補送補不回來");
        assert_eq!(buffer.replay_after(1), Some(vec![(2, "bbbb"), (3, "cccc")]));
    }

    #[test]
    fn the_buffer_drops_the_oldest_when_over_the_frame_limit() {
        let now = Instant::now();
        let mut buffer = SendBuffer::new(settings(1024, 2, 30));
        buffer.push("a".into(), now);
        buffer.push("b".into(), now);
        assert_eq!(buffer.push("c".into(), now), (3, 1));
        assert_eq!(buffer.replay_after(1), Some(vec![(2, "b"), (3, "c")]));
        assert_eq!(buffer.replay_after(0), None);
    }

    #[test]
    fn one_message_larger_than_the_whole_buffer_is_not_kept() {
        let mut buffer = SendBuffer::new(settings(4, 100, 30));
        assert_eq!(buffer.push("too long".into(), Instant::now()), (1, 1));
        assert_eq!(buffer.last_sent(), 1);
        assert_eq!(buffer.replay_after(0), None);
        assert_eq!(buffer.replay_after(1), Some(vec![]));
    }

    #[test]
    fn messages_older_than_the_retention_expire() {
        let start = Instant::now();
        let mut buffer = SendBuffer::new(settings(1024, 100, 30));
        buffer.push("old".into(), start);
        buffer.push("new".into(), start + Duration::from_secs(20));
        assert_eq!(buffer.expire(start + Duration::from_secs(29)), 0);
        assert_eq!(buffer.expire(start + Duration::from_secs(31)), 1);
        assert_eq!(buffer.replay_after(0), None);
        assert_eq!(buffer.replay_after(1), Some(vec![(2, "new")]));
    }

    #[test]
    fn the_receiver_delivers_in_order_drops_duplicates_and_flags_gaps() {
        let mut receive = ReceiveState::new(Instant::now());
        assert_eq!(receive.arrive(1), Arrival::Deliver);
        assert_eq!(receive.arrive(2), Arrival::Deliver);
        assert_eq!(receive.arrive(2), Arrival::Duplicate);
        assert_eq!(receive.arrive(1), Arrival::Duplicate);
        assert_eq!(receive.arrive(4), Arrival::Gap);
        assert_eq!(receive.last_received(), 2);
        assert_eq!(receive.arrive(3), Arrival::Deliver);
    }

    #[test]
    fn an_ack_is_due_after_sixteen_messages_or_one_second() {
        let start = Instant::now();
        let mut receive = ReceiveState::new(start);
        assert!(!receive.ack_due(start + Duration::from_secs(5)), "沒有待確認的就不送");
        receive.arrive(1);
        assert!(!receive.ack_due(start + Duration::from_millis(999)));
        assert!(receive.ack_due(start + Duration::from_secs(1)));
        receive.acknowledged(start + Duration::from_secs(1));
        assert!(!receive.ack_due(start + Duration::from_secs(5)));
        for seq in 2..=17 {
            receive.arrive(seq);
        }
        assert!(receive.ack_due(start + Duration::from_secs(1)), "累積 16 則馬上送,不用等 1 秒");
    }

    #[test]
    fn settings_come_from_environment_variables_within_range() {
        let lookup = |name: &str| match name {
            REPLAY_BYTES_VARIABLE => Some("4096".to_owned()),
            REPLAY_SECONDS_VARIABLE => Some(" 60 ".to_owned()),
            _ => None,
        };
        let (settings, ignored) = ReplaySettings::from_lookup(lookup);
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
            let (settings, ignored) = ReplaySettings::from_lookup(lookup);
            assert_eq!(settings, ReplaySettings::default(), "{bytes}／{seconds}");
            assert_eq!(ignored, vec![REPLAY_BYTES_VARIABLE, REPLAY_SECONDS_VARIABLE]);
        }
    }

    #[test]
    fn a_resume_request_round_trips_and_checks_version_and_shape() {
        let id = "00112233445566778899aabbccddeeff";
        let request = ResumeRequest {
            session_id: SessionId::parse(id).unwrap(),
            last_received_seq: 7,
        };
        assert_eq!(ResumeRequest::parse(&request.to_json()), Ok(request));
        assert_eq!(
            ResumeRequest::parse(br#"{"v":2,"session_id":"00112233445566778899aabbccddeeff","last_received_seq":0}"#),
            Err(RequestError::UnsupportedVersion)
        );
        for bad in [
            &br#"{"v":1,"session_id":"zz","last_received_seq":0}"#[..],
            br#"{"v":1,"session_id":"00112233445566778899AABBCCDDEEFF","last_received_seq":0}"#,
            br#"{"v":1,"session_id":"00112233445566778899aabbccddeeff"}"#,
            br#"{"v":1,"session_id":"00112233445566778899aabbccddeeff","last_received_seq":-1}"#,
            b"not json",
        ] {
            assert_eq!(ResumeRequest::parse(bad), Err(RequestError::Invalid), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn the_json_bytes_have_a_fixed_field_order() {
        let request = ResumeRequest {
            session_id: SessionId::parse("00112233445566778899aabbccddeeff").unwrap(),
            last_received_seq: 7,
        };
        assert_eq!(
            String::from_utf8(request.to_json()).unwrap(),
            r#"{"v":1,"session_id":"00112233445566778899aabbccddeeff","last_received_seq":7}"#
        );
        assert_eq!(
            String::from_utf8(reply_json(true, 3)).unwrap(),
            r#"{"v":1,"resumed":true,"last_received_seq":3}"#
        );
        let unsupported: serde_json::Value = serde_json::from_slice(&unsupported_version_reply()).unwrap();
        assert_eq!(unsupported["error"]["code"], "relay_unsupported_version");
    }

    #[test]
    fn the_session_id_never_appears_in_debug_output() {
        let id = SessionId::parse("00112233445566778899aabbccddeeff").unwrap();
        // 精確比對:只斷言「不含 0011」會被 derive(Debug) 的十進位輸出(`[0, 17, ...]`)蒙混過去。
        assert_eq!(format!("{id:?}"), "SessionId(..)");
    }
}
