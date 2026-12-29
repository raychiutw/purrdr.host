//! Orca 對話用的是哪個帳號、Orca 回報的方案用量(#522)。判斷不出帳號時兩者都不給,由核心回報沒有。

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};

use super::calls::{CallFailure, OrcaCalls};
use crate::agent_kind::AgentKind;
use crate::agent_source::{HostLogin, ReportedUsage, SessionUsage, SourceFailure};
use crate::codex_usage::{in_order, period_kind};
use crate::protocol::{PlanUsagePeriod, PlanUsagePeriodKind};

/// Orca 端讀一次帳號用量最多 40 秒(它要問供應商)。
const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(45);

async fn ask(calls: &OrcaCalls, method: &'static str, params: Value) -> Result<Option<Value>, SourceFailure> {
    match calls.call_within(method, params, ACCOUNT_TIMEOUT).await {
        Ok(reply) => Ok(Some(reply)),
        // 舊版 Orca 沒有這個方法,或不給手機用。
        Err(CallFailure::Refused(_)) => Ok(None),
        Err(CallFailure::NotSent | CallFailure::Disconnected | CallFailure::NoAnswer) => Err(SourceFailure::Unavailable),
    }
}

async fn accounts(calls: &OrcaCalls) -> Result<Value, SourceFailure> {
    Ok(ask(calls, "accounts.list", json!({ "refreshUsage": false })).await?.unwrap_or_default())
}

/// 原生聊天:Orca 直接說這個聊天用哪個帳號。跑在別台電腦(`is_here` 是假)的聊天與本機的登入無關。
pub(super) async fn of_chat(calls: &OrcaCalls, session_id: &str, agent: AgentKind, is_here: bool) -> Result<SessionUsage, SourceFailure> {
    let Some(reply) = ask(calls, "agentSession.accountUsage", json!({ "sessionId": session_id })).await? else {
        return Ok(SessionUsage::default());
    };
    match reply["status"].as_str() {
        Some("ok") => {}
        Some("failed") => return Err(SourceFailure::Unavailable),
        _ => return Ok(SessionUsage::default()),
    }
    let account = &reply["account"];
    let email = text(&account["email"]);
    let kind = account["kind"].as_str();
    let (email, host_login, may_change) = match kind {
        Some("system") if is_here => {
            let (email, host_login) = system_login(calls, agent, email).await?;
            let may_change = host_login.is_none();
            (email, host_login, may_change)
        }
        Some("system" | "managed" | "shared") => (email, None, false),
        _ => return Ok(SessionUsage::default()),
    };
    Ok(SessionUsage {
        host_login,
        reported: reported(&reply["rateLimits"], email, None),
        may_change,
    })
}

/// 這台電腦系統登入的帳號。同一個 email 可能分屬個人與團隊,要連組織(Claude)或工作區帳號(Codex)的識別一起拿到才算。
async fn system_login(calls: &OrcaCalls, agent: AgentKind, email: Option<String>) -> Result<(Option<String>, Option<HostLogin>), SourceFailure> {
    let listed = accounts(calls).await?;
    let (default_email, id) = match agent {
        AgentKind::Claude => {
            let claude = &listed["claude"];
            (text(&claude["systemDefaultEmail"]), text(&claude["systemDefaultOrganizationUuid"]))
        }
        AgentKind::Codex => {
            let default = &listed["codex"]["systemDefault"];
            let is_oauth = default["authKind"] == "oauth";
            (text(&default["email"]).filter(|_| is_oauth), text(&default["providerAccountId"]))
        }
        AgentKind::Antigravity | AgentKind::Grok | AgentKind::Pi | AgentKind::Omp => (None, None),
    };
    // Codex 的 `system` 帳號不帶 email。
    let email = email.or_else(|| default_email.clone().filter(|_| agent == AgentKind::Codex));
    let is_same = email
        .as_ref()
        .zip(default_email.as_ref())
        .is_some_and(|(own, default)| own.eq_ignore_ascii_case(default));
    let host_login = email.clone().zip(id).filter(|_| is_same).map(|(email, id)| HostLogin::Account { email, id });
    Ok((email, host_login))
}

/// 終端機裡的 Claude:由對話紀錄的位置看它用哪個設定資料夾。
pub(super) async fn of_claude_terminal(calls: &OrcaCalls, transcript: &Path) -> Result<SessionUsage, SourceFailure> {
    let Some(folder) = before(transcript, "projects") else {
        return Ok(SessionUsage::default());
    };
    let listed = accounts(calls).await?;
    let claude = &listed["claude"];
    let of_folder = claude["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|account| account["home"].as_str().is_some_and(|home| Path::new(home) == folder));
    let reported = of_folder.and_then(|account| {
        let limits = &listed["rateLimits"];
        let of_account = if claude["activeAccountId"] == account["id"] {
            &limits["claude"]
        } else {
            let inactive = limits["inactiveClaudeAccounts"].as_array()?;
            &inactive.iter().find(|read| read["accountId"] == account["id"])?["rateLimits"]
        };
        reported(of_account, text(&account["email"]), text(&account["organizationName"]))
    });
    Ok(SessionUsage {
        host_login: Some(HostLogin::Folder(folder)),
        reported,
        may_change: false,
    })
}

/// 終端機裡的 Codex。Orca 管了帳號時分不出這個終端機用的是哪一個。
pub(super) async fn of_codex_terminal(calls: &OrcaCalls, transcript: &Path) -> Result<SessionUsage, SourceFailure> {
    let Some(folder) = before(transcript, "sessions") else {
        return Ok(SessionUsage::default());
    };
    let listed = accounts(calls).await?;
    let is_unmanaged = listed["codex"]["accounts"].as_array().is_some_and(Vec::is_empty);
    Ok(SessionUsage {
        host_login: is_unmanaged.then_some(HostLogin::Folder(folder)),
        reported: None,
        may_change: false,
    })
}

/// 最後一個叫 `name` 的資料夾上一層。
fn before(path: &Path, name: &str) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|own| own == name))?
        .parent()
        .map(Path::to_owned)
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

fn time(milliseconds: &Value) -> Option<String> {
    let time = UNIX_EPOCH.checked_add(Duration::from_millis(milliseconds.as_u64()?))?;
    Some(humantime::format_rfc3339_seconds(time).to_string())
}

/// Orca 的 `ProviderRateLimits`:`session` 是 5 小時、`weekly` 是 7 天。
fn reported(limits: &Value, email: Option<String>, workspace: Option<String>) -> Option<ReportedUsage> {
    let mut periods: Vec<PlanUsagePeriod> = [("session", PlanUsagePeriodKind::FiveHour), ("weekly", PlanUsagePeriodKind::Week)]
        .into_iter()
        .filter_map(|(key, slot)| {
            let window = &limits[key];
            let used = window["usedPercent"].as_f64().filter(|used| used.is_finite())?;
            Some(PlanUsagePeriod {
                // Codex 的月方案也放在 `session`,由長度決定種類。
                kind: period_kind(window["windowMinutes"].as_f64(), slot)?,
                used_percentage: used.clamp(0.0, 100.0),
                resets_at: time(&window["resetsAt"]),
            })
        })
        .collect();
    in_order(&mut periods);
    periods.dedup_by_key(|period| period.kind);
    if periods.is_empty() {
        return None;
    }
    Some(ReportedUsage {
        periods,
        captured_at: time(&limits["updatedAt"])?,
        email,
        workspace,
        stale: limits["status"] != "ok",
    })
}
