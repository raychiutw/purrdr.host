//! 0.56.0 開發版曾在主機服務資料夾存事件日誌(`journal/`、`journal-settings.json`),ADR-0024 起整個移除;啟動時刪掉舊資料。

use std::io::ErrorKind;
use std::path::Path;

use crate::service_log::ServiceLog;

const FOLDER: &str = "journal";
const SETTINGS_FILE: &str = "journal-settings.json";

/// 刪掉舊日誌資料夾與保存設定,各自失敗只記 log。
pub(crate) fn delete(state_directory: &Path, log: &ServiceLog) {
    let results = [
        (FOLDER, std::fs::remove_dir_all(state_directory.join(FOLDER))),
        (SETTINGS_FILE, std::fs::remove_file(state_directory.join(SETTINGS_FILE))),
    ];
    for (name, result) in results {
        if let Err(error) = result
            && error.kind() != ErrorKind::NotFound
        {
            log.record(&format!("old journal data {name} was not deleted: {error}"));
        }
    }
}
