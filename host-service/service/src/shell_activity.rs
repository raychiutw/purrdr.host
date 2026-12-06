//! 純終端機(shell)Pane 的工作中／閒置(raychiutw/purrdr.host#203)。
//!
//! herdr 只替有 Agent 的 Pane 回報狀態。這裡定期對沒有 Agent 的 Pane 問 herdr `pane.process_info`:
//! shell 是自己程序群組的組長(herdr 0.9.5 實測，`fixtures/herdr-0.9.5/pane.process_info.*.ndjson`)，
//! 所以前景程序群組 id 等於 `shell_pid` 是閒置，不相等是有指令在前景(working)。
//! 結果存在記憶體，`agents.list` 讀它補上 `panes[].shell_activity`;指令被看到忙了夠久之後回到 shell，
//! 回報「做完了」讓觀察者沿用既有的 `done` 推播。
//!
//! 查詢量有上限:沒有 shell Pane 時一次都不查;每個檢查週期每個 Pane 最多問一次，且每輪最多 `MAXIMUM_PANES_PER_CHECK` 個
//! (Pane 更多時輪流查)。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::herdr_client::HerdrClient;

/// herdr 查 Pane 前景程序的方法名稱。
const PROCESS_INFO_METHOD: &str = "pane.process_info";
/// 每輪最多問幾個 Pane。
pub(crate) const MAXIMUM_PANES_PER_CHECK: usize = 32;
/// 連續被看到忙幾輪才算「跑了一陣子的指令」:回到 shell 時才推播;一閃而過的(像 `ls`)不推。
/// 預設每 5 秒一輪，所以要忙超過約 10 秒。
pub(crate) const MINIMUM_BUSY_CHECKS: u32 = 3;

/// 各 shell Pane 目前的活動;複製後共用同一份。
#[derive(Clone, Default)]
pub(crate) struct ShellActivity {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    panes: HashMap<String, PaneActivity>,
    /// 下一輪從第幾個 Pane 開始查(Pane 超過上限時輪流)。
    cursor: usize,
}

#[derive(Clone, Copy)]
struct PaneActivity {
    working: bool,
    /// 連續被看到忙的輪數。
    busy_checks: u32,
    /// 第一次被看到忙的時間。
    busy_since: Instant,
}

/// 一個跑了一陣子的指令結束了(回到 shell)。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FinishedCommand {
    pub pane_id: String,
    /// 從第一次被看到忙到回到 shell 的時間(不含被看到之前的部分)。
    pub busy_for: Duration,
}

impl ShellActivity {
    /// Pane 目前是不是 working;沒查到(還沒查、查不到、不是 shell Pane)是 None。
    pub(crate) fn working(&self, pane_id: &str) -> Option<bool> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .panes
            .get(pane_id)
            .map(|activity| activity.working)
    }

    /// 忘掉所有結果(herdr 連不上時，舊結果不再可信)。
    pub(crate) fn clear(&self) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).panes.clear();
    }

    /// 依 `snapshot`(`session.snapshot` 的 `result`)對每個 shell Pane 查一次前景程序並更新結果;
    /// 回傳這一輪回到 shell 的、忙了夠久的指令。沒有 shell Pane 時不送任何請求。
    pub(crate) async fn check(&self, herdr: &HerdrClient, snapshot: &Value, now: Instant) -> Vec<FinishedCommand> {
        let panes = shell_panes(snapshot);
        let chosen = self.choose(&panes);
        let mut finished = Vec::new();
        for pane_id in chosen {
            let Ok(result) = herdr.request(PROCESS_INFO_METHOD, json!({"pane_id": pane_id})).await else {
                // herdr 不通或不認得這個方法:不猜，也不對剩下的 Pane 重複碰壁。
                break;
            };
            finished.extend(self.record(&pane_id, classify(&result["process_info"]), now));
        }
        finished
    }

    /// 忘掉已不是 shell Pane 的,並挑出這一輪要問的(依 id 排序後輪流，最多 `MAXIMUM_PANES_PER_CHECK` 個)。
    fn choose(&self, panes: &BTreeSet<String>) -> Vec<String> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.panes.retain(|pane_id, _| panes.contains(pane_id));
        if panes.is_empty() {
            return Vec::new();
        }
        let start = inner.cursor % panes.len();
        let chosen: Vec<String> = panes
            .iter()
            .cycle()
            .skip(start)
            .take(panes.len().min(MAXIMUM_PANES_PER_CHECK))
            .cloned()
            .collect();
        inner.cursor = start + chosen.len();
        chosen
    }

    /// 記下一次查詢的結果(None 是看不出來:忘掉這個 Pane 的結果)。
    fn record(&self, pane_id: &str, working: Option<bool>, now: Instant) -> Option<FinishedCommand> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(working) = working else {
            inner.panes.remove(pane_id);
            return None;
        };
        let previous = inner.panes.get(pane_id).copied();
        if working {
            let activity = match previous {
                Some(previous) if previous.working => PaneActivity {
                    busy_checks: previous.busy_checks.saturating_add(1),
                    ..previous
                },
                _ => PaneActivity {
                    working: true,
                    busy_checks: 1,
                    busy_since: now,
                },
            };
            inner.panes.insert(pane_id.to_owned(), activity);
            return None;
        }
        inner.panes.insert(
            pane_id.to_owned(),
            PaneActivity {
                working: false,
                busy_checks: 0,
                busy_since: now,
            },
        );
        previous
            .filter(|previous| previous.working && previous.busy_checks >= MINIMUM_BUSY_CHECKS)
            .map(|previous| FinishedCommand {
                pane_id: pane_id.to_owned(),
                busy_for: now.saturating_duration_since(previous.busy_since),
            })
    }
}

/// snapshot 裡沒有 Agent 的 Pane(純終端機)。herdr 對這種 Pane 省略 `agent`、`agent_status` 為 `unknown`。
fn shell_panes(snapshot: &Value) -> BTreeSet<String> {
    snapshot["snapshot"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pane| pane["agent"].as_str().is_none_or(str::is_empty) && pane["agent_status"].as_str().is_none_or(|status| status == "unknown"))
        .filter_map(|pane| pane["pane_id"].as_str().map(str::to_owned))
        .collect()
}

/// `pane.process_info` 的 `process_info`:前景程序群組不是 shell 自己就是有指令在前景;兩個 id 缺一就看不出來。
fn classify(process_info: &Value) -> Option<bool> {
    let shell = process_info["shell_pid"].as_u64()?;
    let foreground = process_info["foreground_process_group_id"].as_u64()?;
    Some(foreground != shell)
}
