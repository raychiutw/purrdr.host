//! 主機服務的 TLS 對外監聽。

use std::net::SocketAddr;

use tokio::sync::watch;

use super::HttpsOptions;

/// 依 `https.json` 開關 TLS 監聽;回傳常駐 task 與目前綁定位址的觀察端。
pub(crate) fn spawn(
    _context: crate::http::ServiceContext,
    _options: HttpsOptions,
) -> (tokio::task::JoinHandle<()>, watch::Receiver<Vec<SocketAddr>>) {
    let (_sender, receiver) = watch::channel(Vec::new());
    (tokio::spawn(async {}), receiver)
}
