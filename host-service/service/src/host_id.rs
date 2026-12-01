//! 主機 ID(raychiutw/purrdr.host#120):主機服務資料夾裡的 `host-id`,第一次啟動產生，之後沿用。
//!
//! 只用來認出同一台主機，與裝置權杖無關，不能拿來登入。

use std::io;
use std::path::Path;

use crate::text_format::hex;

const HOST_ID_FILE: &str = "host-id";
const HOST_ID_BYTES: usize = 16;

/// 讀主機服務資料夾裡的主機 ID;沒有時產生新的並存成只有本人可讀的檔案。
pub fn load_or_create(state_directory: &Path) -> io::Result<String> {
    let path = state_directory.join(HOST_ID_FILE);
    match std::fs::read_to_string(&path) {
        Ok(saved) => return Ok(saved.trim().to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut random = [0u8; HOST_ID_BYTES];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let host_id = hex(&random);
    crate::device_store::create_private_directory(state_directory)?;
    let temporary = state_directory.join(format!("{HOST_ID_FILE}.tmp"));
    crate::device_store::write_private_file(&temporary, host_id.as_bytes())?;
    std::fs::rename(&temporary, &path)?;
    Ok(host_id)
}
