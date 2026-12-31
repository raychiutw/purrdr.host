//! 識別碼的規則:主機記得多久,與可以多長。

use std::time::Duration;

/// 主機從收到起記得識別碼多久;期間同一個識別碼不會再做一次。
pub const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// 識別碼的長度上限。
pub const MAXIMUM_KEY_LENGTH: usize = 128;
