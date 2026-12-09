//! 每條 app 連線第一個請求與第一個回應的時間(raychiutw/purrdr.host#321):實機「連上後卡住」時,
//! 從主機日誌分得出是主機沒收到請求、收到了沒回應,還是連線根本沒有人說話。
//!
//! 只記時間、協定 `type` 字串(長度與字元受限)與數字,不記訊息內容、路徑或權杖;每條連線只記第一個,不記個別請求。
//! 行文字樣(`<label>` 是 `transport=<https|ssh|relay> device_id=<id>`;`at` 是 RFC 3339 毫秒,可和手機的診斷時間對):
//!
//! ```text
//! app first request <label> type=<type> after_connect_ms=<n> at=<時刻>
//! app first response <label> after_request_ms=<n> at=<時刻>
//! app closed before first request <label> after_connect_ms=<n> at=<時刻>
//! app closed before first response <label> after_request_ms=<n> at=<時刻>
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use serde::Deserialize;

use crate::service_log::ServiceLog;

/// 協定 `type` 字串的長度上限;更長(或含不允許的字元)記 `invalid`,避免內容經由這個欄位進日誌。
const MAXIMUM_TYPE_LENGTH: usize = 64;

enum Stage {
    AwaitingRequest,
    AwaitingResponse { request_at: Instant },
    Done,
}

#[derive(Clone)]
pub struct FirstRequestProbe {
    stage: Arc<Mutex<Stage>>,
    connected_at: Instant,
    log: ServiceLog,
    label: String,
}

#[derive(Deserialize)]
struct Kind {
    r#type: Option<String>,
}

/// 請求的 `type`;只取這個欄位,其餘內容不看也不留。缺少記 `none`,不合格記 `invalid`。
fn request_type(text: &str) -> String {
    let Ok(Kind { r#type }) = serde_json::from_str(text) else {
        return "invalid".to_owned();
    };
    match r#type {
        None => "none".to_owned(),
        Some(kind)
            if kind.len() <= MAXIMUM_TYPE_LENGTH
                && !kind.is_empty()
                && kind.chars().all(|character| matches!(character, 'a'..='z' | '0'..='9' | '.' | '_' | '-')) =>
        {
            kind
        }
        Some(_) => "invalid".to_owned(),
    }
}

fn now() -> String {
    humantime::format_rfc3339_millis(SystemTime::now()).to_string()
}

impl FirstRequestProbe {
    pub fn new(log: ServiceLog, transport: &str, device_id: &str) -> FirstRequestProbe {
        FirstRequestProbe {
            stage: Arc::new(Mutex::new(Stage::AwaitingRequest)),
            connected_at: Instant::now(),
            log,
            label: format!("transport={transport} device_id={device_id}"),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Stage> {
        self.stage.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 收到一則文字訊息;只有連線的第一個會記。
    pub fn request_arrived(&self, text: &str) {
        let mut stage = self.lock();
        if !matches!(*stage, Stage::AwaitingRequest) {
            return;
        }
        let arrived = Instant::now();
        *stage = Stage::AwaitingResponse { request_at: arrived };
        drop(stage);
        self.log.record(&format!(
            "app first request {} type={} after_connect_ms={} at={}",
            self.label,
            request_type(text),
            arrived.duration_since(self.connected_at).as_millis(),
            now()
        ));
    }

    /// 送出一則回應訊息;第一個請求之後的第一則才會記。
    pub fn response_sent(&self) {
        let mut stage = self.lock();
        let Stage::AwaitingResponse { request_at } = *stage else {
            return;
        };
        *stage = Stage::Done;
        drop(stage);
        self.log.record(&format!(
            "app first response {} after_request_ms={} at={}",
            self.label,
            request_at.elapsed().as_millis(),
            now()
        ));
    }

    /// 連線結束:還停在第一個請求或第一個回應之前,就記在哪一步結束。
    pub fn closed(&self) {
        let mut stage = self.lock();
        let line = match *stage {
            Stage::AwaitingRequest => format!(
                "app closed before first request {} after_connect_ms={} at={}",
                self.label,
                self.connected_at.elapsed().as_millis(),
                now()
            ),
            Stage::AwaitingResponse { request_at } => format!(
                "app closed before first response {} after_request_ms={} at={}",
                self.label,
                request_at.elapsed().as_millis(),
                now()
            ),
            Stage::Done => return,
        };
        *stage = Stage::Done;
        drop(stage);
        self.log.record(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> (tempfile::TempDir, FirstRequestProbe) {
        let directory = tempfile::tempdir().unwrap();
        let probe = FirstRequestProbe::new(ServiceLog::under(directory.path()), "relay", "dev1");
        (directory, probe)
    }

    fn written(directory: &tempfile::TempDir) -> String {
        std::fs::read_to_string(directory.path().join("logs").join("host-service.log")).unwrap_or_default()
    }

    #[test]
    fn only_the_type_is_kept_and_anything_unsafe_becomes_invalid_or_none() {
        assert_eq!(request_type(r#"{"type":"hello","request_id":"x","secret":"SECRET"}"#), "hello");
        assert_eq!(request_type(r#"{"request_id":"x"}"#), "none");
        assert_eq!(request_type("not json"), "invalid");
        assert_eq!(request_type(r#"{"type":""}"#), "invalid");
        assert_eq!(request_type(r#"{"type":"Hello World\nforged line"}"#), "invalid");
        assert_eq!(request_type(&format!(r#"{{"type":"{}"}}"#, "a".repeat(65))), "invalid");
        assert_eq!(request_type(&format!(r#"{{"type":"{}"}}"#, "a".repeat(64))), "a".repeat(64));
    }

    #[test]
    fn the_first_request_and_the_first_response_are_logged_once_each() {
        let (directory, probe) = probe();
        probe.response_sent();
        assert!(written(&directory).is_empty(), "還沒有請求就沒有回應可記");
        probe.request_arrived(r#"{"type":"hello","note":"SECRETCONTENT"}"#);
        probe.request_arrived(r#"{"type":"agents.list"}"#);
        probe.response_sent();
        probe.response_sent();
        probe.closed();
        let log = written(&directory);
        assert_eq!(
            log.matches("app first request transport=relay device_id=dev1 type=hello after_connect_ms=")
                .count(),
            1,
            "{log}"
        );
        assert_eq!(
            log.matches("app first response transport=relay device_id=dev1 after_request_ms=").count(),
            1,
            "{log}"
        );
        assert!(
            !log.contains("agents.list") && !log.contains("SECRETCONTENT") && !log.contains("closed before"),
            "{log}"
        );
    }

    #[test]
    fn a_connection_that_ends_early_says_which_step_it_never_reached() {
        let (directory, silent) = probe();
        silent.closed();
        silent.closed();
        let log = written(&directory);
        assert_eq!(
            log.matches("app closed before first request transport=relay device_id=dev1 after_connect_ms=")
                .count(),
            1,
            "{log}"
        );

        let (directory, unanswered) = probe();
        unanswered.request_arrived(r#"{"type":"hello"}"#);
        unanswered.closed();
        let log = written(&directory);
        assert!(
            log.contains("app closed before first response transport=relay device_id=dev1 after_request_ms="),
            "{log}"
        );
        assert!(!log.contains("closed before first request"), "{log}");
    }
}
