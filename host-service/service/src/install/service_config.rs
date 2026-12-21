//! `config.json`(主機服務讀取的設定)的讀改寫入口;檔案損毀是錯誤,不當成空設定覆蓋。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub(crate) fn file(state_directory: &Path) -> PathBuf {
    state_directory.join("config.json")
}

fn failure(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", path.display())
}

/// 內容;沒有檔案時是空物件,損毀或不是 JSON 物件時回錯誤。
pub(crate) fn read(state_directory: &Path) -> Result<Map<String, Value>, String> {
    let path = file(state_directory);
    let text = match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(failure(&path, error)),
        Ok(text) => text,
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(config)) => Ok(config),
        Ok(_) => Err(failure(&path, "not a JSON object")),
        Err(error) => Err(failure(&path, error)),
    }
}

/// `https_address`;沒有時 None。
pub(crate) fn https_address(state_directory: &Path) -> Result<Option<String>, String> {
    Ok(read(state_directory)?.get("https_address").and_then(Value::as_str).map(str::to_owned))
}

/// 讀、改、原子寫回;其他欄位不動。
pub(crate) fn update(state_directory: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let mut config = read(state_directory)?;
    change(&mut config);
    let path = file(state_directory);
    let text = serde_json::to_string_pretty(&config).expect("可序列化");
    crate::atomic_file::write_atomically(&path, text.as_bytes()).map_err(|error| failure(&path, error))
}
