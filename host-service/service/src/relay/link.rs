//! 中繼模式對外的兩個縫(seam):向後台領憑證、連上中繼服務的 WebSocket。
//! 正式版用 HTTP 與 WebSocket 實作;測試以行程內的假 relay 換掉，不真的連網路。

use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;

use super::pairing::Pairing;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
            ConnectError::Rejected(401) => "relay_unauthorized",
            ConnectError::Rejected(_) => "relay_rejected",
            ConnectError::Network => "relay_unreachable",
        }
    }

    /// 重試也不會很快好的錯誤(額度用完、金鑰被拒):用長間隔重試。
    pub fn is_lasting(&self) -> bool {
        matches!(self, ConnectError::Rejected(429 | 401))
    }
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
    /// 給中繼服務的控制訊息(JSON 文字,例如 `app_keys` 清單,ADR-0032)。
    Text(String),
    /// 協定 ping(WebSocket control frame，中繼服務自動回 pong、不計費)。
    Ping,
    Close,
}

/// 一條連上中繼服務的連線:`incoming` 結束代表斷線。
pub struct RelayLink {
    pub incoming: mpsc::Receiver<WireIn>,
    pub outgoing: mpsc::Sender<WireOut>,
}

/// 以主機中繼金鑰連上中繼服務的 `/v1/host`。
pub trait RelayConnector: Send + Sync {
    fn connect<'a>(&'a self, pairing: &'a Pairing) -> BoxFuture<'a, Result<RelayLink, ConnectError>>;
}
