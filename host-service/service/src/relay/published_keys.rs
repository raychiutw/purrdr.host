//! 主機服務最近一次推給房間的 app 金鑰清單(只有雜湊),讓 `purrdr pair` 等配對用金鑰到房間後才印 QR(ADR-0032)。
//! 檔案只在連著中繼時存在。

use std::path::Path;
use std::time::{Duration, Instant};

/// 狀態資料夾裡的檔名。
pub const FILE: &str = "relay-published-keys.json";

/// 記下剛推給房間的清單訊息。
pub fn record(state_directory: &Path, message: &str) {
    let _ = crate::atomic_file::write_atomically(&state_directory.join(FILE), message.as_bytes());
}

/// 沒有連著中繼了:移除紀錄。
pub fn clear(state_directory: &Path) {
    let _ = std::fs::remove_file(state_directory.join(FILE));
}

/// 有服務正連著中繼(紀錄存在)。
pub fn exists(state_directory: &Path) -> bool {
    state_directory.join(FILE).exists()
}

/// 等清單含 `key_hash`;`timeout` 內等不到回 false。
pub fn wait_for(state_directory: &Path, key_hash: &str, timeout: Duration, poll: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if std::fs::read_to_string(state_directory.join(FILE)).is_ok_and(|published| published.contains(key_hash)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
}
