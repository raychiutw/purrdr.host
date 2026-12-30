//! 主機上每種 Agent 的方案用量,與一個聊天的 Context 用量。

use std::time::{Duration, SystemTime};

use purrdr_protocol::{
    AntigravityModelGroup, ClientMessage, PlanUsagePeriod, PlanUsagePeriodKind, PlanUsageUnavailableReason, ServerMessage, TranscriptContext, TranscriptFollow,
    TranscriptUnfollow, UsageAntigravity, UsageClaude, UsageCodex,
};

use crate::capability::Capability;
use crate::chats::Chat;
use crate::conversation;
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::AgentKind;
use crate::other_sources::{Ability, OtherChat};

/// 主機要執行 Agent 的程式去問,而且同一種一次只問一個,可能要等前一個。
const PLAN_TIMEOUT: Duration = Duration::from_secs(60);
/// 主機最多先等那個工具回答一分鐘,之後才可能再去問 Agent。
const OTHER_PLAN_TIMEOUT: Duration = Duration::from_secs(120);
/// 主機一次最多送幾個 byte 的內容;只要 Context 用量,不要內容,而主機不收零。
const LEAST_BYTES: i64 = 1;

/// 一種 Agent 的方案用量。
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct PlanUsage {
    /// 主機讀到這份用量的時間,UTC 的 RFC 3339;開啟整合之後還沒有資料時是空的。
    pub read_at: Option<String>,
    /// 主機沒辦法更新它了:這次查詢失敗,給的是同一個帳號上次的值;Antigravity 是整合已經關掉。假的也可能是一陣子以前讀的,看 `read_at`。
    pub is_last_known: bool,
    /// 重設時間已經過的不在裡面;空的是主機現在沒有數字,不是用量為零。
    pub limits: Vec<UsageLimit>,
    /// 用的是哪個帳號;主機不知道時是空的。
    pub account: Option<PlanAccount>,
}

/// 一個週期的額度用了多少。
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct UsageLimit {
    pub period: UsagePeriod,
    /// 只有額度依模型分開算的 Agent 才有。
    pub models: Option<ModelGroup>,
    /// 0 到 100,可能有小數。
    pub used_percentage: f64,
    /// UTC 的 RFC 3339;主機不知道時是空的。
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UsagePeriod {
    FiveHours,
    Week,
    Month,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModelGroup {
    Gemini,
    /// Google 以外的模型。
    ThirdParty,
}

/// 方案屬於誰,是個人資料:不要寫進記錄。同一種 Agent、這個值相同而且 `workspace` 有值,就是同一個方案。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PlanAccount {
    pub email: String,
    /// 工作區或組織的名稱;沒有或主機不知道時是空的,這時同一個 email 可能是個人與團隊兩個方案,額度也相同才是同一個。
    pub workspace: Option<String>,
}

impl PlanAccount {
    fn of(email: Option<String>, workspace: Option<String>) -> Option<Self> {
        let email = email.filter(|email| !email.is_empty())?;
        Some(PlanAccount { email, workspace })
    }
}

impl std::fmt::Debug for PlanAccount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PlanAccount").finish_non_exhaustive()
    }
}

/// 一個聊天最近一則回覆之後的 Context 用量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContextUsage {
    pub tokens: u64,
    /// 主機不確定這個模型的上限時是空的,這時不要換算成百分比。
    pub limit: Option<u64>,
    /// 收到的時間,這台裝置的時鐘;每次都是重新讀的。
    pub received_at: SystemTime,
}

impl ContextUsage {
    fn of(context: TranscriptContext) -> Option<Self> {
        Some(ContextUsage {
            tokens: u64::try_from(context.tokens).ok()?,
            limit: context.limit.and_then(|limit| u64::try_from(limit).ok()),
            received_at: SystemTime::now(),
        })
    }
}

fn limit(models: Option<ModelGroup>, period: PlanUsagePeriod) -> Option<UsageLimit> {
    Some(UsageLimit {
        period: match period.kind {
            PlanUsagePeriodKind::FiveHour => UsagePeriod::FiveHours,
            PlanUsagePeriodKind::Week => UsagePeriod::Week,
            PlanUsagePeriodKind::Month => UsagePeriod::Month,
            PlanUsagePeriodKind::Unrecognized => return None,
        },
        models,
        used_percentage: period.used_percentage,
        resets_at: period.resets_at,
    })
}

impl PlanUsage {
    fn of_account(read_at: Option<String>, stale: Option<bool>, periods: Vec<PlanUsagePeriod>, account: Option<PlanAccount>) -> Self {
        PlanUsage {
            read_at,
            is_last_known: stale == Some(true),
            limits: periods.into_iter().filter_map(|period| limit(None, period)).collect(),
            account,
        }
    }
}

/// 主機可以現在去問的 Agent;其他的沒有這種介面。
#[derive(Clone, Copy)]
enum Asked {
    Claude,
    Codex,
}

impl Asked {
    fn of(kind: &AgentKind) -> Option<Self> {
        match kind.as_str() {
            "claude" => Some(Asked::Claude),
            "codex" => Some(Asked::Codex),
            _ => None,
        }
    }

    /// 帳號與額度都沒有時一併給主機說的原因。
    async fn plan(self, host: &Host, chat: Option<&OtherChat>, refresh: bool) -> Result<(PlanUsage, Option<PlanUsageUnavailableReason>), Error> {
        let refresh = refresh.then_some(true);
        let (needs, within) = match chat {
            Some(_) => (Capability::OtherUsage, OTHER_PLAN_TIMEOUT),
            None => (Capability::Usage, PLAN_TIMEOUT),
        };
        let pane_id = chat.map(|chat| chat.id.0.clone());
        let ask = |request_id| match self {
            Asked::Claude => ClientMessage::UsageClaude(UsageClaude { request_id, refresh, pane_id }),
            Asked::Codex => ClientMessage::UsageCodex(UsageCodex { request_id, refresh, pane_id }),
        };
        Ok(match host.read_within(within, needs, Error::HostTooOld, ask).await? {
            ServerMessage::UsageClaudeResult(read) => {
                let account = PlanAccount::of(read.account_email, read.account_workspace);
                (
                    PlanUsage::of_account(read.captured_at, read.stale, read.periods, account),
                    read.unavailable_reason,
                )
            }
            ServerMessage::UsageCodexResult(read) => {
                let account = PlanAccount::of(read.account_email, read.account_workspace);
                (
                    PlanUsage::of_account(Some(read.captured_at), read.stale, read.periods, account),
                    read.unavailable_reason,
                )
            }
            _ => return Err(Error::ConnectionFailed),
        })
    }
}

pub(crate) async fn plan(host: &Host, kind: &AgentKind, refresh: bool) -> Result<PlanUsage, Error> {
    host.require(Capability::Usage)?;
    match Asked::of(kind) {
        Some(asked) => asked.plan(host, None, refresh).await.map(|(usage, _)| usage),
        None if kind.as_str() == "agy" => antigravity(host).await,
        None => Err(Error::UsageUnsupported),
    }
}

/// 沒有用量可說時,帳號與額度都沒有。
pub(crate) async fn plan_of_other(host: &Host, chat: &OtherChat, refresh: bool) -> Result<PlanUsage, Error> {
    host.require(Capability::OtherUsage)?;
    chat.require_source()?;
    let asked = chat.kind.as_ref().and_then(Asked::of).ok_or(Error::UsageUnsupported)?;
    let (usage, why_none) = asked.plan(host, Some(chat), refresh).await?;
    if usage.account.is_none() && usage.limits.is_empty() {
        return Err(match why_none {
            Some(PlanUsageUnavailableReason::AccountUnknown) => Error::UsageAccountUnknown,
            _ => Error::UsageUnavailable,
        });
    }
    Ok(usage)
}

/// Antigravity 沒有可以問的介面,主機給的是 Agent 執行時由整合存下的。
async fn antigravity(host: &Host) -> Result<PlanUsage, Error> {
    let ask = |request_id| ClientMessage::UsageAntigravity(UsageAntigravity { request_id });
    let ServerMessage::UsageAntigravityResult(result) = host.read_within(PLAN_TIMEOUT, Capability::Usage, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    if result.captured_at.is_none() && !result.wrapper_active {
        return Err(if result.antigravity_found {
            Error::UsageNotEnabled
        } else {
            Error::AgentNotInstalled
        });
    }
    let limits = result.periods.into_iter().filter_map(|period| {
        let models = match period.group {
            AntigravityModelGroup::Gemini => ModelGroup::Gemini,
            AntigravityModelGroup::ThirdParty => ModelGroup::ThirdParty,
            AntigravityModelGroup::Unrecognized => return None,
        };
        let period = PlanUsagePeriod {
            kind: period.kind,
            used_percentage: period.used_percentage,
            resets_at: period.resets_at,
        };
        limit(Some(models), period)
    });
    Ok(PlanUsage {
        limits: limits.collect(),
        is_last_known: !result.wrapper_active,
        read_at: result.captured_at,
        account: None,
    })
}

pub(crate) async fn context(host: &Host, chat: &Chat) -> Result<Option<ContextUsage>, Error> {
    host.require(Capability::Usage)?;
    let conversation = chat.conversation.as_ref().ok_or(Error::ConversationUnavailable)?;
    let record = conversation::locate_record(host, conversation).await?;
    let open = |request_id, stream_id| {
        ClientMessage::TranscriptFollow(TranscriptFollow {
            request_id,
            stream_id,
            path: record.path,
            from: record.size,
            limit: LEAST_BYTES,
        })
    };
    let close = |request_id, stream_id| ClientMessage::TranscriptUnfollow(TranscriptUnfollow { request_id, stream_id });
    let started = match host.open(open, close).await?.0 {
        ServerMessage::TranscriptFollowResult(started) => started,
        ServerMessage::ErrorMessage(error) => return Err(Error::of_host(&error)),
        _ => return Err(Error::ConnectionFailed),
    };
    if started.ended.is_some() {
        return Err(Error::ConversationUnavailable);
    }
    Ok(started.context.and_then(ContextUsage::of))
}

pub(crate) async fn context_of_other(host: &Host, chat: &OtherChat) -> Result<Option<ContextUsage>, Error> {
    host.require(Capability::OtherUsage)?;
    chat.require(Ability::Read)?;
    let conversation = chat.conversation.as_ref().ok_or(Error::ConversationUnavailable)?;
    let progress = conversation::progress(host, conversation).await?;
    Ok(progress.and_then(|progress| progress.context).and_then(ContextUsage::of))
}
