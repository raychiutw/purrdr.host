//! 中繼模式(raychiutw/purrdr.host#219、purrdr.server 的 ADR-0018／ADR-0019):主機服務用中繼配對金鑰向後台領憑證、
//! 連上中繼服務，並在那條連線上同時服務最多 3 個 app。沒有中繼配對設定(中繼配對金鑰)就完全不建立任何對外連線。
//! 端對端加密握手(ML-KEM-768 加 Noise NKpsk0，ADR-0027)在 `handshake`;`session::Handshake` 是握手層的介面。

pub mod frame;
pub mod handshake;
pub mod link;
pub(crate) mod messages;
pub mod pairing;
pub(crate) mod pairing_service;
pub mod pairing_wire;
pub mod real;
pub mod resume;
pub mod session;
pub mod sessions;
pub mod supervisor;

pub use link::{ConnectError, RelayConnector, RelayLink, Ticket, TicketError, TicketSource, UpdateNotice, WireIn, WireOut};
pub use pairing::{Pairing, PairingStore, RelayKey};
pub use supervisor::{RelayBackend, RelayControl, RelayState, RelayStatus};

/// 中繼模式的執行設定:對外的縫(領憑證、連中繼服務)與握手層。正式版用預設值(真的後台與中繼服務、主機身分金鑰的握手);
/// `handshake` 只給測試換掉(例如不加密的直通)。
#[derive(Clone, Default)]
pub struct RelayRuntime {
    pub backend: RelayBackend,
    pub handshake: Option<session::Handshake>,
    /// 僅供測試注入:純中繼配對的猜碼限流用的單調時鐘(毫秒),用來驗證延遲遞增與歸零;正式版不設(用開機後經過的真實時間)。
    /// 整合測試是外部 crate,所以得保持 `pub`,但不屬於對外介面。
    #[doc(hidden)]
    pub pairing_clock: Option<PairingClock>,
}

/// 單調時鐘,回傳毫秒。
pub type PairingClock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

impl std::fmt::Debug for RelayRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelayRuntime").finish_non_exhaustive()
    }
}

impl RelayBackend {
    /// 正式版:HTTP 領憑證、WebSocket 連中繼服務。
    pub fn real() -> Self {
        RelayBackend {
            tickets: std::sync::Arc::new(real::HttpTicketSource),
            connector: std::sync::Arc::new(real::WebSocketConnector::default()),
        }
    }
}

impl Default for RelayBackend {
    fn default() -> Self {
        Self::real()
    }
}
