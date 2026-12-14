//! Claude Code session 被分叉後的定位(#340):改讀同專案資料夾裡仍在增長的分叉檔。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::Value;

/// 追分叉的深度上限，防 `forkedFrom` 成環。
const MAX_FORK_DEPTH: usize = 16;
/// 讀分叉檔開頭找 `forkedFrom` 的位元組數。
const FORK_HEAD_BYTES: u64 = 64 * 1024;
/// 開頭快取的總筆數上限，超過就清空。
const MAX_CACHED_HEADS: usize = 4096;

/// 資料夾裡的一個 session 檔。
struct SessionFile {
    session_id: String,
    path: PathBuf,
    modified: SystemTime,
}

/// 某個修改時間下讀到的 `forkedFrom.sessionId`。
struct CachedHead {
    modified: SystemTime,
    forked_from: Option<String>,
}

/// 依檔案路徑快取分叉檔開頭的 `forkedFrom`;每個路徑只留最新修改時間那一筆。
#[derive(Default)]
struct ForkHeadCache {
    heads: HashMap<PathBuf, CachedHead>,
}

impl ForkHeadCache {
    fn get(&self, path: &Path, modified: SystemTime) -> Option<Option<String>> {
        self.heads
            .get(path)
            .filter(|head| head.modified == modified)
            .map(|head| head.forked_from.clone())
    }

    fn insert(&mut self, path: &Path, modified: SystemTime, forked_from: Option<String>) {
        if self.heads.len() >= MAX_CACHED_HEADS && !self.heads.contains_key(path) {
            self.heads.clear();
        }
        self.heads.insert(path.to_owned(), CachedHead { modified, forked_from });
    }
}

fn fork_head_cache() -> &'static Mutex<ForkHeadCache> {
    static CACHE: OnceLock<Mutex<ForkHeadCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 檔案開頭第一個帶 `forkedFrom.sessionId` 的行的值;讀不到或解析不了回 `None`。
fn forked_from_of(path: &Path, modified: SystemTime) -> Option<String> {
    if let Some(cached) = fork_head_cache().lock().ok().and_then(|cache| cache.get(path, modified)) {
        return cached;
    }
    let mut head = Vec::new();
    let read = File::open(path).and_then(|file| file.take(FORK_HEAD_BYTES).read_to_end(&mut head));
    let parent = read.ok().and_then(|_| {
        String::from_utf8_lossy(&head).lines().find_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            value.get("forkedFrom")?.get("sessionId")?.as_str().map(str::to_owned)
        })
    });
    if let Ok(mut cache) = fork_head_cache().lock() {
        cache.insert(path, modified, parent.clone());
    }
    parent
}

/// 在 `located` 所在的專案資料夾找 `forkedFrom` 指向 `session_id`、且比目前檔新的最新分叉，一路追到底。
pub(crate) fn follow_forks(located: &Path, session_id: &str) -> PathBuf {
    let Some(folder) = located.parent() else {
        return located.to_owned();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return located.to_owned();
    };
    let files: Vec<SessionFile> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let session_id = path.file_name()?.to_str()?.strip_suffix(".jsonl")?.to_owned();
            let metadata = entry.metadata().ok().filter(|metadata| metadata.is_file())?;
            Some(SessionFile {
                session_id,
                path,
                modified: metadata.modified().ok()?,
            })
        })
        .collect();
    let mut current_id = session_id.to_owned();
    let mut current_path = located.to_owned();
    let mut current_modified = std::fs::metadata(located).and_then(|metadata| metadata.modified()).ok();
    let mut visited = vec![current_id.clone()];
    for _ in 0..MAX_FORK_DEPTH {
        let newest_fork = files
            .iter()
            .filter(|file| !visited.contains(&file.session_id) && current_modified.is_none_or(|current| file.modified > current))
            .filter(|file| forked_from_of(&file.path, file.modified).as_deref() == Some(current_id.as_str()))
            .max_by_key(|file| file.modified);
        let Some(fork) = newest_fork else {
            break;
        };
        current_id.clone_from(&fork.session_id);
        current_path.clone_from(&fork.path);
        current_modified = Some(fork.modified);
        visited.push(current_id.clone());
    }
    current_path
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn a_path_keeps_only_its_latest_modified_time() {
        let mut cache = ForkHeadCache::default();
        let path = Path::new("session.jsonl");

        for seconds in 1..=5 {
            cache.insert(path, at(seconds), Some("parent".to_owned()));
        }

        assert_eq!(cache.heads.len(), 1);
        assert_eq!(cache.get(path, at(5)), Some(Some("parent".to_owned())));
        assert_eq!(cache.get(path, at(4)), None);
    }

    #[test]
    fn the_cache_is_emptied_when_it_outgrows_its_limit() {
        let mut cache = ForkHeadCache::default();

        for index in 0..=MAX_CACHED_HEADS {
            cache.insert(Path::new(&format!("session-{index}.jsonl")), at(1), None);
        }

        assert_eq!(cache.heads.len(), 1);
    }
}
