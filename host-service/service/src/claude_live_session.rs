//! Claude Code `/branch`(以及 `/resume`、`/clear`)後的 session 對應(raychiutw/purrdr.host#430、ADR-0039)。
//!
//! 這些指令換了 session id 與對話紀錄檔,herdr 的 `agent_session` 卻停在啟動時的那一個。Claude Code 自己在
//! `<設定目錄>/sessions/<pid>.json` 記著目前的 session:以 Pane 前景行程找到那份紀錄,更正快照裡的 `agent_session`。
//!
//! 紀錄格式沒有文件,所以**全部對得上才覆蓋**:pid 相同、`kind` 是 `interactive`、`procStart` 與那個 pid 目前的啟動時間
//! 相同(pid 重用)、對話紀錄檔存在。任何一項讀不到或看不懂就維持 herdr 的值。同目錄的 `*.key` 不讀。
//! Windows 讀不到啟動時間與前景行程,不更正。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::claude_usage::{is_valid_session_id, read_json_file};
use crate::herdr_client::{HerdrClient, HerdrFailure};
use crate::transcript::{TranscriptEnvironment, locate_claude_original};

/// 一次快照裡整個查詢的上限。
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
/// 查詢失敗或逾時之後,多久內不再查。
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// 寫進 `agent_session.source`。
const SOURCE: &str = "purrdr:claude-session";

/// herdr 連不上、不認得 `pane.process_info` 或逾時:整次放棄並退避。
struct Unavailable;

/// 紀錄的 session 和 herdr 報的不同的一個 Pane,還要驗行程啟動時間與對話紀錄。
struct Candidate {
    pane_id: String,
    cwd: String,
    pid: u32,
    started: String,
    session_id: String,
}

pub(crate) struct ClaudeSessionLookup {
    pub(crate) herdr: HerdrClient,
    pub(crate) environment: Arc<TranscriptEnvironment>,
    pub(crate) failed_at: Arc<Mutex<Option<Instant>>>,
}

impl ClaudeSessionLookup {
    pub(crate) async fn correct(self, snapshot: &mut Value) {
        if !cfg!(unix) || self.failed_at.lock().unwrap().is_some_and(|failed| failed.elapsed() < RETRY_AFTER) {
            return;
        }
        // 沒有 session 紀錄(舊版 Claude Code、沒裝)就不向 herdr 問行程。
        let Some(directory) = self.sessions_directory().filter(|directory| directory.is_dir()) else {
            return;
        };
        match tokio::time::timeout(LOOKUP_TIMEOUT, self.corrections(&directory, snapshot)).await {
            Ok(Ok(corrections)) => {
                *self.failed_at.lock().unwrap() = None;
                apply(snapshot, &corrections);
            }
            _ => *self.failed_at.lock().unwrap() = Some(Instant::now()),
        }
    }

    fn sessions_directory(&self) -> Option<PathBuf> {
        let environment = &self.environment;
        let config = environment
            .claude_config_dir
            .clone()
            .or_else(|| environment.home.as_ref().map(|home| home.join(".claude")))?;
        Some(config.join("sessions"))
    }

    /// 要改的 (pane_id, 新 session id)。
    async fn corrections(&self, directory: &std::path::Path, snapshot: &Value) -> Result<HashMap<String, String>, Unavailable> {
        let mut candidates = Vec::new();
        for agent in snapshot["snapshot"]["agents"].as_array().into_iter().flatten() {
            if agent["agent"] != "claude" || agent["agent_session"]["kind"] != "id" {
                continue;
            }
            let (Some(pane_id), Some(current)) = (agent["pane_id"].as_str(), agent["agent_session"]["value"].as_str()) else {
                continue;
            };
            let Some((pid, record)) = self.record_of(directory, pane_id).await? else {
                continue;
            };
            let (Some(session_id), Some(started)) = (record["sessionId"].as_str(), record["procStart"].as_str()) else {
                continue;
            };
            if session_id != current && is_valid_session_id(session_id) {
                candidates.push(Candidate {
                    pane_id: pane_id.to_owned(),
                    cwd: agent["cwd"].as_str().unwrap_or_default().to_owned(),
                    pid,
                    started: started.to_owned(),
                    session_id: session_id.to_owned(),
                });
            }
        }
        if candidates.is_empty() {
            return Ok(HashMap::new());
        }
        // `ps` 與找檔案是阻塞的;只有紀錄和 herdr 不同時才做。
        let environment = self.environment.clone();
        tokio::task::spawn_blocking(move || {
            let pids: Vec<u32> = candidates.iter().map(|candidate| candidate.pid).collect();
            let started = start_times(&pids);
            candidates
                .into_iter()
                .filter(|candidate| same_start(candidate, &started))
                .filter(|candidate| locate_claude_original(&environment, &candidate.session_id, &candidate.cwd).is_file())
                .map(|candidate| (candidate.pane_id, candidate.session_id))
                .collect()
        })
        .await
        .map_err(|_| Unavailable)
    }

    /// Pane 前景行程裡第一個有互動 session 紀錄的(行程群組的帶頭者優先);帶頭者沒有紀錄而其他行程有多個時分不出來。
    async fn record_of(&self, directory: &std::path::Path, pane_id: &str) -> Result<Option<(u32, Value)>, Unavailable> {
        let result = match self.herdr.request("pane.process_info", json!({"pane_id": pane_id})).await {
            Ok(result) => result,
            // 這個 Pane 剛關掉之類:只跳過它。
            Err(failure @ HerdrFailure::Herdr { .. }) if !failure.is_unknown_method("pane.process_info") => return Ok(None),
            Err(_) => return Err(Unavailable),
        };
        let info = &result["process_info"];
        let leader = info["foreground_process_group_id"].as_u64();
        let mut records: Vec<(u32, Value)> = info["foreground_processes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|process| u32::try_from(process["pid"].as_u64()?).ok())
            .filter_map(|pid| {
                let record = read_json_file(&directory.join(format!("{pid}.json")))?;
                (record["pid"] == pid && record["kind"] == "interactive").then_some((pid, record))
            })
            .collect();
        let chosen = records.iter().position(|(pid, _)| Some(u64::from(*pid)) == leader);
        Ok(match chosen {
            Some(index) => Some(records.swap_remove(index)),
            None if records.len() == 1 => records.pop(),
            None => None,
        })
    }
}

#[cfg(unix)]
fn start_times(pids: &[u32]) -> HashMap<u32, String> {
    crate::process_tree::start_times(pids)
}

#[cfg(not(unix))]
fn start_times(_pids: &[u32]) -> HashMap<u32, String> {
    HashMap::new()
}

/// 紀錄的啟動時間就是這個 pid 現在的行程。macOS 寫的是 `ps` 的文字;全是數字時(Linux)是 `/proc/<pid>/stat` 的 starttime。
fn same_start(candidate: &Candidate, started: &HashMap<u32, String>) -> bool {
    let recorded = candidate.started.split_whitespace().collect::<Vec<_>>().join(" ");
    if !recorded.is_empty() && recorded.bytes().all(|byte| byte.is_ascii_digit()) {
        return std::fs::read_to_string(format!("/proc/{}/stat", candidate.pid))
            .ok()
            .and_then(|stat| stat_start_time(&stat).map(|time| time == recorded))
            .unwrap_or(false);
    }
    started.get(&candidate.pid).is_some_and(|actual| *actual == recorded)
}

/// `/proc/<pid>/stat` 的第 22 欄;第 2 欄(程式名)可能含空白與括號,從最後一個 `)` 之後數起。
fn stat_start_time(stat: &str) -> Option<&str> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)
}

/// 把新的 session 寫進 `agents` 與 `panes`。
fn apply(snapshot: &mut Value, corrections: &HashMap<String, String>) {
    for list in ["agents", "panes"] {
        for entry in snapshot["snapshot"][list].as_array_mut().into_iter().flatten() {
            let Some(session_id) = entry["pane_id"].as_str().and_then(|pane_id| corrections.get(pane_id)) else {
                continue;
            };
            if entry["agent_session"].is_object() {
                entry["agent_session"] = json!({"source": SOURCE, "agent": "claude", "kind": "id", "value": session_id});
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proc_stat_start_time_is_the_twenty_second_field_even_with_parentheses_in_the_name() {
        let fields: Vec<String> = (3..=30).map(|field| field.to_string()).collect();
        let stat = format!("123 (a) b) {}", fields.join(" "));

        assert_eq!(stat_start_time(&stat), Some("22"));
    }
}
