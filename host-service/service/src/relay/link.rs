//! 中繼模式對外的兩個縫(seam):向後台領憑證、連上中繼服務的 WebSocket。
//! 正式版用 HTTP 與 WebSocket 實作;測試以行程內的假 relay 換掉，不真的連網路。

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio::sync::mpsc;

use super::pairing::Pairing;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 後台發的中繼憑證。2 分鐘有效，只在連上中繼服務的那一刻驗證。內容不進 log。
#[derive(Clone)]
pub struct Ticket {
    token: String,
    /// 收到時距離到期還有多久。
    lifetime: Duration,
    /// 後台回的中繼網址(`relayUrl`,已驗證格式);沒有就是還沒開通。
    relay_url: Option<String>,
    /// 後台給了 `relayUrl` 但格式不合,已忽略(供監督者記一筆不含內容的 log)。
    relay_url_ignored: bool,
    /// 後台標註中繼版本太舊;沒有標註或舊後台都是 `None`。
    update_notice: Option<UpdateNotice>,
}

/// 後台標註的「中繼需要更新」:會員帳號裡的中繼服務版本低於最低中繼版本。有最低版本才算需要更新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNotice {
    pub min_relay_version: String,
}

/// 還沒開通的錯誤碼(固定字串);`TicketError::code()` 與監督者共用。
pub const NOT_PROVISIONED_CODE: &str = "relay_not_provisioned";

// 手寫 Debug:憑證內容不能有機會進 log。
impl std::fmt::Debug for Ticket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Ticket").field("lifetime", &self.lifetime).finish_non_exhaustive()
    }
}

impl Ticket {
    pub fn new(token: impl Into<String>, lifetime: Duration) -> Self {
        Ticket {
            token: token.into(),
            lifetime,
            relay_url: None,
            relay_url_ignored: false,
            update_notice: None,
        }
    }

    /// 帶上後台指定的中繼網址(呼叫端要先驗證過格式)。
    pub fn with_relay_url(mut self, relay_url: impl Into<String>) -> Self {
        self.relay_url = Some(relay_url.into());
        self
    }

    /// 標記後台給了不合格式的 `relayUrl`、已忽略。
    pub fn with_relay_url_ignored(mut self) -> Self {
        self.relay_url_ignored = true;
        self
    }

    /// 帶上後台的「中繼需要更新」標註。
    pub fn with_update_notice(mut self, notice: UpdateNotice) -> Self {
        self.update_notice = Some(notice);
        self
    }

    pub fn update_notice(&self) -> Option<&UpdateNotice> {
        self.update_notice.as_ref()
    }

    pub fn relay_url(&self) -> Option<&str> {
        self.relay_url.as_deref()
    }

    pub fn relay_url_ignored(&self) -> bool {
        self.relay_url_ignored
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn lifetime(&self) -> Duration {
        self.lifetime
    }
}

/// 領憑證失敗。前三種是後台的明確錯誤碼(ADR-0019)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketError {
    /// `relay_not_enabled`:這位會員沒有開通 Relay Mode。
    NotEnabled,
    /// `relay_quota_exhausted`:今天的額度用完(到 UTC 0:00)。
    QuotaExhausted,
    /// `relay_pairing_invalid`:配對金鑰不認得或已撤銷。
    PairingInvalid,
    /// `relay_not_bound`:會員還沒綁定 Cloudflare 帳號,等同還沒開通(purrdr.server#ADR-0021)。
    NotProvisioned,
    /// 連不上、逾時、5xx 或看不懂的回應(帶 HTTP 狀態碼,沒有就是連線錯誤)。
    Unavailable(Option<u16>),
}

impl TicketError {
    /// 給狀態與 log 用的錯誤碼(固定字串)。
    pub fn code(&self) -> &'static str {
        match self {
            TicketError::NotEnabled => "relay_not_enabled",
            TicketError::QuotaExhausted => "relay_quota_exhausted",
            TicketError::PairingInvalid => "relay_pairing_invalid",
            TicketError::NotProvisioned => NOT_PROVISIONED_CODE,
            TicketError::Unavailable(_) => "relay_unavailable",
        }
    }

    /// 重試也不會很快好的錯誤(額度、金鑰、沒開通 Relay Mode):用長間隔重試，不打擾後台。
    pub fn is_lasting(&self) -> bool {
        !matches!(self, TicketError::Unavailable(_) | TicketError::NotProvisioned)
    }
}

/// 連上中繼服務失敗:升級被拒(帶 HTTP 狀態碼，例如 401 憑證無效、429 額度用完)或網路錯誤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    Rejected(u16),
    Network,
}

impl ConnectError {
    pub fn code(&self) -> &'static str {
        match self {
            ConnectError::Rejected(429) => "relay_quota_exhausted",
            ConnectError::Rejected(401) => "invalid_relay_ticket",
            ConnectError::Rejected(_) => "relay_rejected",
            ConnectError::Network => "relay_unreachable",
        }
    }

    pub fn is_lasting(&self) -> bool {
        matches!(self, ConnectError::Rejected(429))
    }
}

/// 向後台領憑證。
pub trait TicketSource: Send + Sync {
    fn fetch<'a>(&'a self, pairing: &'a Pairing) -> BoxFuture<'a, Result<Ticket, TicketError>>;
}

/// 中繼服務 WebSocket 上收到的東西(已去掉 WebSocket 本身的框架)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireIn {
    /// 中繼服務的通知(JSON):app 連上或離開、訊息被丟棄。
    Text(String),
    /// 前面接 16 bytes 連線 id 的 app 資料。
    Binary(Vec<u8>),
    /// 協定 pong:對我們送出的協定 ping 的回應。
    Pong,
    /// 對方關閉(帶 close code)。
    Close(Option<u16>),
}

/// 要送給中繼服務的東西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireOut {
    /// 前面接 16 bytes 連線 id 的資料(中繼服務依 id 轉給那條 app 連線)。
    Binary(Vec<u8>),
    /// 協定 ping(WebSocket control frame，中繼服務自動回 pong、不計費)。
    Ping,
    Close,
}

/// 一條連上中繼服務的連線:`incoming` 結束代表斷線。
pub struct RelayLink {
    pub incoming: mpsc::Receiver<WireIn>,
    pub outgoing: mpsc::Sender<WireOut>,
}

/// 以憑證連上中繼服務。
pub trait RelayConnector: Send + Sync {
    fn connect<'a>(&'a self, ticket: &'a Ticket) -> BoxFuture<'a, Result<RelayLink, ConnectError>>;
}
