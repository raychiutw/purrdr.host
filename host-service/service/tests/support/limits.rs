//! 測試用到的時間只有兩種(raychiutw/purrdr.host#474;`wall_clock_guard.rs` 守住)。

use std::time::Duration;

/// 防卡死的上限:行為沒發生時讓測試紅燈,不是在斷言花了多久,所以給得很寬。
pub const HANG_LIMIT: Duration = Duration::from_secs(120);

/// 配對時的輪詢間隔(核准結果、給中繼的 app 金鑰):產品是 0.5 到 2 秒,每個配對的測試都要等,所以測試縮短。
pub const APPROVAL_POLL: Duration = Duration::from_millis(50);

/// 「這段時間內沒有事情發生」的觀察窗:機器慢只會讓它更容易通過,不會誤判失敗。
pub fn quiet_window(duration: Duration) -> Duration {
    duration
}
