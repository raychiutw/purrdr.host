//! 中繼模式(raychiutw/purrdr.host#219、ADR-0032):主機服務以主機中繼金鑰直接連上中繼服務(不經後台)，
//! 並在那條連線上同時服務最多 3 個 app。沒有中繼配對設定(中繼配對金鑰)就完全不建立任何對外連線。
//! 端對端加密握手(ML-KEM-768 加 Noise NKpsk0，ADR-0027)在 `handshake`;`session::Handshake` 是握手層的介面。

pub mod handshake;
pub mod link;
pub(crate) mod messages;
pub mod pairing;
pub(crate) mod pairing_service;
pub mod pairing_wire;
pub mod published_keys;
pub mod real;
pub mod resume;
pub mod session;
pub mod sessions;
pub mod setup_code;
pub mod supervisor;
pub mod usage;

pub use purrdr_relay_wire::frame;
pub use purrdr_relay_wire::pairing_code;

pub use link::{ConnectError, RelayConnector, RelayLink, WireIn, WireOut};
pub use pairing::{Pairing, PairingStore, RelayKey};
pub use supervisor::{RelayBackend, RelayControl, RelayState, RelayStatus};

/// 中繼模式的執行設定:對外的縫(連中繼服務)與握手層。正式版用預設值(真的後台與中繼服務、主機身分金鑰的握手);
/// `handshake` 只給測試換掉(例如不加密的直通)。
#[derive(Clone, Default)]
pub struct RelayRuntime {
    pub backend: RelayBackend,
    pub handshake: Option<session::Handshake>,
    /// 僅供測試注入:純中繼配對的猜碼限流用的單調時鐘(毫秒),用來驗證延遲遞增與歸零;正式版不設(用開機後經過的真實時間)。
    /// 整合測試是外部 crate,所以得保持 `pub`,但不屬於對外介面。
    #[doc(hidden)]
    pub pairing_clock: Option<PairingClock>,
    /// 僅供測試縮短:隔多久查一次裝置檔(別的行程會改它)。正式版不設:等核准時用 [`pairing_service::OUTCOME_POLL`],
    /// 對照 app 金鑰用 [`supervisor::APP_KEYS_POLL`]。
    #[doc(hidden)]
    pub device_poll: Option<std::time::Duration>,
}

/// 單調時鐘,回傳毫秒。
pub type PairingClock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

impl std::fmt::Debug for RelayRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelayRuntime").finish_non_exhaustive()
    }
}

impl RelayBackend {
    /// 正式版:WebSocket 連中繼服務。
    pub fn real() -> Self {
        RelayBackend {
            connector: std::sync::Arc::new(real::WebSocketConnector::default()),
        }
    }
}

impl Default for RelayBackend {
    fn default() -> Self {
        Self::real()
    }
}
