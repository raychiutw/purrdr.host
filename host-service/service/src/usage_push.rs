//! 方案用量推播(raychiutw/purrdr.host#98、#145,purrdr.server#ADR-0016／0017／0023):Claude、Codex、Antigravity 的週期用量跨過 80%／95% 時，
//! 對每支配對的裝置送 `{"key","status":"usage","agent","threshold","resetsAt"[,"group"]}`(不帶 workspace、pane、tab;resetsAt 是 Unix 秒)。
//!
//! - 不定時查:Agent 做完一輪時(agent_observer),或 app 查用量時，Claude／Codex 在 `plan_usage` 真的查完(受 5 分鐘限制、同時只查一個)後順帶發出，
//!   Antigravity 在讀 status line 存下的用量檔時順帶發出。
//! - 跨過幾個門檻就各送一則;每個(agent、群組、週期種類、resetsAt、門檻)主機端只送一次，數字回跳再上來不重送，
//!   週期重置(resetsAt 變了)後可再送。記憶只放在記憶體:主機服務重啟後可能重送，後台以 (會員, agent, resetsAt, threshold, group) 去重。
//! - 沒有重置時間就不送(後台無從去重)。
//! - 舊後台不認得 `agy`(回 400):該 endpoint 之後不再送 Antigravity，Claude／Codex 照常。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use crate::protocol::{AntigravityModelGroup, AntigravityUsagePeriod, PlanUsagePeriod, PlanUsagePeriodKind};
use crate::push_delivery;
use crate::update_push::{HttpPushTransport, PushTransport, pairings};

/// 要通知的用量門檻(百分比)。
pub const THRESHOLDS: [u8; 2] = [80, 95];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageAgent {
    Claude,
    Codex,
    Antigravity,
}

impl UsageAgent {
    fn name(self) -> &'static str {
        match self {
            UsageAgent::Claude => "claude",
            UsageAgent::Codex => "codex",
            UsageAgent::Antigravity => "agy",
        }
    }
}

/// 某個 Agent 某個週期的讀數。
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub agent: UsageAgent,
    /// 模型群組(Antigravity 的 `gemini`／`third_party`);沒有群組的 Agent 是 `None`。
    pub group: Option<&'static str>,
    pub kind: PlanUsagePeriodKind,
    pub used_percentage: f64,
    /// 週期重置時間(Unix 秒);沒有就不送。
    pub resets_at: Option<u64>,
}

/// 把協定的週期(重置時間為 RFC 3339)轉成讀數。
pub fn readings_from(agent: UsageAgent, periods: &[PlanUsagePeriod]) -> Vec<Reading> {
    periods
        .iter()
        .map(|period| Reading {
            agent,
            group: None,
            kind: period.kind,
            used_percentage: period.used_percentage,
            resets_at: unix_seconds(period.resets_at.as_deref()),
        })
        .collect()
}

/// 把 Antigravity 的週期(分模型群組)轉成讀數;不認得的群組略過。
pub fn antigravity_readings_from(periods: &[AntigravityUsagePeriod]) -> Vec<Reading> {
    periods
        .iter()
        .filter_map(|period| {
            let group = match period.group {
                AntigravityModelGroup::Gemini => "gemini",
                AntigravityModelGroup::ThirdParty => "third_party",
                AntigravityModelGroup::Unrecognized => return None,
            };
            Some(Reading {
                agent: UsageAgent::Antigravity,
                group: Some(group),
                kind: period.kind,
                used_percentage: period.used_percentage,
                resets_at: unix_seconds(period.resets_at.as_deref()),
            })
        })
        .collect()
}

fn unix_seconds(rfc3339: Option<&str>) -> Option<u64> {
    rfc3339
        .and_then(|text| humantime::parse_rfc3339(text).ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs())
}

/// 記住已送過的(agent、群組、週期種類、resetsAt、門檻)，與不認得 Antigravity 的 endpoint。
#[derive(Default)]
pub struct UsageNotifier {
    sent: HashSet<SentKey>,
    /// 回 400 拒絕 Antigravity 的(舊後台)endpoint。
    antigravity_unsupported: HashSet<String>,
}

type SentKey = (UsageAgent, Option<&'static str>, PlanUsagePeriodKind, u64, u8);

impl UsageNotifier {
    pub fn new() -> Self {
        UsageNotifier::default()
    }

    /// 對每個跨過門檻、還沒送過的讀數送一則;沒有配對、連不上都不記成已送(之後再試)。
    pub fn notify(&mut self, home: &Path, transport: &mut dyn PushTransport, readings: &[Reading]) {
        let pairings = pairings(&home.join(".purrdr"));
        if pairings.is_empty() {
            return;
        }
        for reading in readings {
            let Some(resets_at) = reading.resets_at else { continue };
            // 週期重置了:同群組同種類舊的 resetsAt 記錄不會再用到。
            self.sent
                .retain(|(agent, group, kind, reset, _)| (*agent, *group, *kind) != (reading.agent, reading.group, reading.kind) || *reset == resets_at);
            for threshold in THRESHOLDS {
                let id = (reading.agent, reading.group, reading.kind, resets_at, threshold);
                if reading.used_percentage < f64::from(threshold) || self.sent.contains(&id) {
                    continue;
                }
                let mut delivered = false;
                for pairing in &pairings {
                    if reading.agent == UsageAgent::Antigravity && self.antigravity_unsupported.contains(&pairing.endpoint) {
                        continue;
                    }
                    let mut body = serde_json::json!({
                        "status": "usage",
                        "agent": reading.agent.name(),
                        "threshold": threshold,
                        "resetsAt": resets_at,
                    });
                    if let Some(group) = reading.group {
                        body["group"] = group.into();
                    }
                    // 只有 2xx 才算送達(與外掛一致);其他狀態、連不上都留待下次重試。
                    match push_delivery::deliver(transport, pairing, body, push_delivery::EVENT_TTL) {
                        Ok((200..=299, _)) => delivered = true,
                        // 舊後台不認得 Antigravity:別再問它(重啟主機服務後會再試一次)。
                        Ok((400, _)) if reading.agent == UsageAgent::Antigravity => {
                            self.antigravity_unsupported.insert(pairing.endpoint.clone());
                        }
                        _ => {}
                    }
                }
                if delivered {
                    self.sent.insert(id);
                }
            }
        }
    }
}

/// 整個主機服務共用的用量通知:記憶體裡的去重記憶，送出在背景執行緒(不拖慢查詢的回應)。
#[derive(Clone)]
pub(crate) struct UsageNotifications {
    home: Option<PathBuf>,
    notifier: Arc<Mutex<UsageNotifier>>,
    signal: crate::work_signal::WorkSignal,
}

impl UsageNotifications {
    pub fn new(home: Option<PathBuf>, signal: crate::work_signal::WorkSignal) -> Self {
        UsageNotifications {
            home,
            notifier: Arc::default(),
            signal,
        }
    }

    /// 對一批讀數發通知;沒有家目錄或讀數是空的時什麼都不做。
    /// `parent` 是這次通知所屬的工作(做完一輪的用量查詢);請求驅動、沒有父工作時給 `None`,自成一個根。
    pub fn send(&self, readings: Vec<Reading>, parent: Option<&crate::work_signal::Work>) {
        let Some(home) = self.home.clone() else { return };
        if readings.is_empty() {
            return;
        }
        let notifier = self.notifier.clone();
        // 背景送出做完才算完成(#354):guard 在派出前就開始。
        let work = match parent {
            Some(parent) => parent.child(crate::work_signal::ChildKind::UsageNotification),
            None => self.signal.begin(crate::work_signal::RootKind::RequestedUsageNotification),
        };
        tokio::task::spawn_blocking(move || {
            let mut notifier = notifier.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            notifier.notify(&home, &mut HttpPushTransport::default(), &readings);
            work.finish();
        });
    }
}
