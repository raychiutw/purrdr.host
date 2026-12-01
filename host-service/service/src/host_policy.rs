//! 只能在主機上改的設定(raychiutw/purrdr.host#148):主機服務資料夾裡的 `host-policy.json`。

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

const HOST_POLICY_FILE: &str = "host-policy.json";

#[derive(Debug, Serialize, Deserialize)]
struct HostPolicy {
    /// 允許 Claude 以 `--permission-mode bypassPermissions` 啟動(預設允許)。
    allow_bypass_permissions: bool,
}

/// 是否允許 Claude 的略過權限;沒有檔案時允許，檔案讀不懂時不允許。
pub fn allows_bypass_permissions(state_directory: &Path) -> bool {
    match std::fs::read(state_directory.join(HOST_POLICY_FILE)) {
        Ok(saved) => serde_json::from_slice::<HostPolicy>(&saved).is_ok_and(|policy| policy.allow_bypass_permissions),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// 改 Claude 略過權限的設定(`purrdr bypass-permissions allow|deny`)。
pub fn set_bypass_permissions(state_directory: &Path, allowed: bool) -> io::Result<()> {
    crate::device_store::create_private_directory(state_directory)?;
    let policy = serde_json::to_vec_pretty(&HostPolicy {
        allow_bypass_permissions: allowed,
    })?;
    let temporary = state_directory.join(format!("{HOST_POLICY_FILE}.tmp"));
    crate::device_store::write_private_file(&temporary, &policy)?;
    std::fs::rename(&temporary, state_directory.join(HOST_POLICY_FILE))
}
