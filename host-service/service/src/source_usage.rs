//! 其他 Agent 來源的對話用的方案用量(#522):確定和這台主機登入的是同一個帳號才沿用本機讀法,
//! 否則用來源回報的值,判斷不出來就回報沒有。每段對話和本機讀法一樣 5 分鐘最多查一次。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::agent_kind::AgentKind;
use crate::agent_sessions::ConnectionSessions;
use crate::agent_source::{HostLogin, ReportedUsage, SessionUsage};
use crate::plan_usage::{PlanUsage, ServedUsage, UsageAccount, UsageFailure, UsageSnapshot, without_expired_periods};
use crate::protocol::PlanUsageUnavailableReason as NoUsage;

const MINIMUM_INTERVAL: Duration = Duration::from_secs(5 * 60);
const SOURCE_TIMEOUT: Duration = Duration::from_secs(60);
const REMEMBERED: usize = 256;

#[derive(Default)]
struct Entry {
    asked: Option<Instant>,
    usage: SessionUsage,
}

type Key = (String, Option<String>);

#[derive(Clone, Default)]
pub(crate) struct SourceUsage {
    entries: Arc<Mutex<HashMap<Key, Arc<tokio::sync::Mutex<Entry>>>>>,
}

impl SourceUsage {
    /// `Ok(Err(_))` 是沒有用量可回報與原因;錯誤是本機讀法的錯誤。
    pub async fn read(
        &self,
        host: &PlanUsage,
        sessions: &ConnectionSessions,
        agent: AgentKind,
        pane_id: &str,
        refresh: bool,
    ) -> Result<Result<ServedUsage, NoUsage>, UsageFailure> {
        let Some(entry) = self.entry(sessions, agent, pane_id) else {
            return Ok(Err(NoUsage::NotAnswered));
        };
        let mut entry = entry.lock().await;
        let ask = refresh || entry.asked.is_none_or(|asked| asked.elapsed() >= MINIMUM_INTERVAL);
        let mut answered = false;
        let mut none = NoUsage::AccountUnknown;
        if ask {
            let Some(asked) = sessions.usage(pane_id) else {
                return Ok(Err(NoUsage::AccountUnknown));
            };
            entry.asked = None;
            match tokio::time::timeout(SOURCE_TIMEOUT, asked).await {
                Ok(Ok(usage)) => {
                    entry.usage = usage;
                    answered = true;
                }
                // 問不到時保留同一段對話上次的值。
                Ok(Err(_)) | Err(_) => {
                    none = NoUsage::NotAnswered;
                    if let Some(reported) = &mut entry.usage.reported {
                        reported.stale = true;
                    }
                }
            }
        }
        let served = resolve(host, agent, entry.usage.clone(), refresh).await;
        // 判斷得出來的才記住;帳號或對話紀錄之後才出現時,下一次請求就要讀得到。
        if answered && !entry.usage.may_change && matches!(served, Ok(Some(_))) {
            entry.asked = Some(Instant::now());
        }
        if matches!(entry.usage.host_login, Some(HostLogin::Account { .. })) {
            none = NoUsage::NotAnswered;
        }
        served.map(|served| served.ok_or(none))
    }

    fn entry(&self, sessions: &ConnectionSessions, agent: AgentKind, pane_id: &str) -> Option<Arc<tokio::sync::Mutex<Entry>>> {
        let session = sessions.listed(pane_id).ok()?;
        if session.agent.as_deref().and_then(AgentKind::from_source) != Some(agent) {
            return None;
        }
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= REMEMBERED {
            entries.clear();
        }
        Some(entries.entry((pane_id.to_owned(), session.conversation.clone())).or_default().clone())
    }
}

/// 確定是本機同一個登入才用本機讀法,否則用來源回報的值。
async fn resolve(host: &PlanUsage, agent: AgentKind, usage: SessionUsage, refresh: bool) -> Result<Option<ServedUsage>, UsageFailure> {
    let SessionUsage { host_login, reported, .. } = usage;
    let reported = reported.map(served);
    match host_login {
        Some(HostLogin::Folder(folder)) if is_same_folder(host.folder(agent).as_deref(), &folder) => host.of_host(agent, refresh).await.map(Some),
        Some(HostLogin::Account { email, id }) => match host.of_host(agent, refresh).await {
            Ok(read) if is_account(&read, &email, &id) => Ok(Some(read)),
            _ => Ok(reported),
        },
        _ => Ok(reported),
    }
}

fn served(reported: ReportedUsage) -> ServedUsage {
    ServedUsage {
        snapshot: without_expired_periods(&UsageSnapshot {
            captured_at: reported.captured_at,
            periods: reported.periods,
            account: Some(UsageAccount {
                email: reported.email,
                workspace: reported.workspace,
                id: None,
            }),
        }),
        stale: reported.stale,
    }
}

fn is_account(read: &ServedUsage, email: &str, id: &str) -> bool {
    read.snapshot
        .account
        .as_ref()
        .is_some_and(|account| account.email.as_deref().is_some_and(|own| own.eq_ignore_ascii_case(email)) && account.id.as_deref() == Some(id))
}

fn is_same_folder(host: Option<&Path>, other: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    host.is_some_and(|host| real(host) == real(other))
}
