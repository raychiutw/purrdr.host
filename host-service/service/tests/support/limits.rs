//! 測試用到的時間只有兩種(raychiutw/purrdr.host#474;`wall_clock_guard.rs` 守住)。

use std::time::Duration;

/// 防卡死的上限:行為沒發生時讓測試紅燈,不是在斷言花了多久,所以給得很寬。
pub const HANG_LIMIT: Duration = Duration::from_secs(120);

/// 「這段時間內沒有事情發生」的觀察窗:機器慢只會讓它更容易通過,不會誤判失敗。
pub fn quiet_window(duration: Duration) -> Duration {
    duration
}
