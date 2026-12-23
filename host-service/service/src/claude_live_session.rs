//! Claude Code `/branch`(以及 `/resume`、`/clear`)後的 session 對應(raychiutw/purrdr.host#430、ADR-0039)。
//!
//! 這些指令換了 session id 與對話紀錄檔,herdr 的 `agent_session` 卻停在啟動時的那一個。Claude Code 自己在
//! `<設定目錄>/sessions/<pid>.json` 記著目前的 session:以 Pane 前景行程找到那份紀錄,更正快照裡的 `agent_session`。
//!
//! 紀錄格式沒有文件,所以**全部對得上才覆蓋**:pid 相同、`kind` 是 `interactive`、`procStart` 與那個 pid 目前的啟動時間
//! 相同(pid 重用)、對話紀錄檔存在。任何一項讀不到或看不懂就維持 herdr 的值。同目錄的 `*.key` 不讀。
//! Windows 讀不到啟動時間與前景行程,不更正。
//!
//! 跨次讀取記著三件事([`ClaudeSessions`]):
//! - **驗過的行程**(pid → 啟動時間):[`VERIFIED_FOR`] 內不再跑 `ps`。失效:紀錄的 `procStart` 改了(pid 換了行程的紀錄)、
//!   pid 不在任何 Pane 的前景、超過 [`VERIFIED_FOR`]。
//! - **上次的更正**:查詢失敗、逾時或退避期間沿用,否則聊天會在新舊 session 之間來回跳。Pane 換了(herdr 回報的
//!   session 和更正當時不同)就不沿用。
//! - **每個 Pane 目前的 session**:更正讓它改變時從 [`ClaudeSessions::changes`] 發一次,事件訂閱轉給 app。
//!   觀察者每幾秒讀一次快照,所以 `/branch` 之後最慢約 6 秒通知;查詢剛失敗時最慢再加 [`RETRY_AFTER`]。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::claude_usage::{is_valid_session_id, read_json_file};
use crate::herdr_client::{HerdrClient, HerdrFailure};
use crate::herdr_snapshot::{HerdrPane, HerdrSession, HerdrSnapshot};
use crate::transcript::{TranscriptEnvironment, locate_claude_original};

/// 一次快照裡整個查詢的上限。
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
/// 查詢失敗或逾時之後,多久內不再查。
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// 驗過啟動時間的行程多久內不重驗。
const VERIFIED_FOR: Duration = Duration::from_secs(30);
/// 寫進 `agent_session.source`。
const SOURCE: &str = "purrdr:claude-session";

/// herdr 連不上、不認得 `pane.process_info`、`ps` 失敗或逾時:整次放棄並退避。
struct Unavailable;

/// 紀錄的 session 和 herdr 報的不同的一個 Pane,還要驗行程啟動時間與對話紀錄。
struct Candidate {
    pane_id: String,
    cwd: String,
    pid: u32,
    started: String,
    /// herdr 報的 session(沿用更正時用它判斷 Pane 換了沒)。
    reported: String,
    session_id: String,
}

/// 一個 Pane 的更正。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Correction {
    reported: String,
    session_id: String,
}

/// 驗過啟動時間的行程。
#[derive(Default)]
struct Verified(HashMap<u32, (String, Instant)>);

impl Verified {
    fn trusts(&self, pid: u32, started: &str, now: Instant) -> bool {
        self.0
            .get(&pid)
            .is_some_and(|(known, at)| known == started && now.duration_since(*at) < VERIFIED_FOR)
    }

    fn remember(&mut self, pid: u32, started: &str, now: Instant) {
        self.0.insert(pid, (started.to_owned(), now));
    }

    fn keep_only(&mut self, pids: &HashSet<u32>) {
        self.0.retain(|pid, _| pids.contains(pid));
    }
}

/// 挑出啟動時間對得上的候選;沒驗過的才問 `probe`(一次問完),問不到是 `None`。
fn verify(
    verified: &mut Verified,
    candidates: Vec<Candidate>,
    now: Instant,
    probe: impl FnOnce(&[u32]) -> Option<HashMap<u32, String>>,
) -> Option<Vec<Candidate>> {
    let unknown: Vec<u32> = candidates
        .iter()
        .filter(|candidate| !verified.trusts(candidate.pid, &candidate.started, now))
        .map(|candidate| candidate.pid)
        .collect();
    let started = if unknown.is_empty() { HashMap::new() } else { probe(&unknown)? };
    Some(
        candidates
            .into_iter()
            .filter(|candidate| {
                if verified.trusts(candidate.pid, &candidate.started, now) {
                    return true;
                }
                let matches = same_start(candidate, &started);
                if matches {
                    verified.remember(candidate.pid, &candidate.started, now);
                }
                matches
            })
            .collect(),
    )
}

#[derive(Default)]
struct Memory {
    failed_at: Option<Instant>,
    verified: Verified,
    /// pane_id → 上次查到的更正。
    corrections: HashMap<String, Correction>,
    /// pane_id → (這次交出去的 session, 是不是更正過的)。
    effective: HashMap<String, (String, bool)>,
    /// 記下過的最新一次快照讀取序號。
    newest: u64,
}

impl Memory {
    /// 把更正寫進快照,回傳 session 因此改變的 Pane。讀取會同時進行([`crate::herdr_state`]),較舊的一次晚做完時
    /// (`found` 是它查到的)不可蓋掉較新的結果,也不重發改變。
    fn publish(&mut self, generation: u64, found: Option<HashMap<String, Correction>>, snapshot: &mut HerdrSnapshot) -> Vec<String> {
        let latest = generation >= self.newest;
        if let Some(found) = found.filter(|_| latest) {
            self.corrections = found;
        }
        apply(snapshot, &self.corrections);
        if !latest {
            return Vec::new();
        }
        self.newest = generation;
        changed(self, snapshot)
    }
}

#[derive(Clone)]
pub(crate) struct ClaudeSessions {
    environment: Arc<TranscriptEnvironment>,
    memory: Arc<Mutex<Memory>>,
    changes: broadcast::Sender<String>,
}

impl ClaudeSessions {
    pub(crate) fn new(environment: TranscriptEnvironment) -> Self {
        ClaudeSessions {
            environment: Arc::new(environment),
            memory: Arc::default(),
            changes: broadcast::channel(64).0,
        }
    }

    /// 更正讓某個 Pane 的 session 改變時收到它的 pane_id。
    pub(crate) fn changes(&self) -> broadcast::Receiver<String> {
        self.changes.subscribe()
    }

    pub(crate) async fn correct(&self, herdr: &HerdrClient, snapshot: &mut HerdrSnapshot, generation: u64) {
        if !cfg!(unix) {
            return;
        }
        // 沒有 session 紀錄(舊版 Claude Code、沒裝)就不向 herdr 問行程。
        let Some(directory) = self.sessions_directory().filter(|directory| directory.is_dir()) else {
            return;
        };
        let backing_off = self.memory().failed_at.is_some_and(|failed| failed.elapsed() < RETRY_AFTER);
        let mut found = None;
        if !backing_off {
            match tokio::time::timeout(LOOKUP_TIMEOUT, self.look_up(herdr, &directory, snapshot)).await {
                Ok(Ok((corrections, foreground))) => {
                    let mut memory = self.memory();
                    memory.failed_at = None;
                    memory.verified.keep_only(&foreground);
                    found = Some(corrections);
                }
                _ => self.memory().failed_at = Some(Instant::now()),
            }
        }
        for pane_id in self.memory().publish(generation, found, snapshot) {
            // 沒有訂閱者時送不出去,不必理會。
            let _ = self.changes.send(pane_id);
        }
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.memory.lock().unwrap()
    }

    fn sessions_directory(&self) -> Option<PathBuf> {
        let environment = &self.environment;
        let config = environment
            .claude_config_dir
            .clone()
            .or_else(|| environment.home.as_ref().map(|home| home.join(".claude")))?;
        Some(config.join("sessions"))
    }

    /// 要更正的 Pane,以及各 Pane 前景裡帶紀錄的 pid。
    async fn look_up(
        &self,
        herdr: &HerdrClient,
        directory: &std::path::Path,
        snapshot: &HerdrSnapshot,
    ) -> Result<(HashMap<String, Correction>, HashSet<u32>), Unavailable> {
        let mut candidates = Vec::new();
        let mut foreground = HashSet::new();
        for (pane_id, reported, agent) in claude_agents(snapshot) {
            let Some((pid, record)) = record_of(herdr, directory, pane_id).await? else {
                continue;
            };
            foreground.insert(pid);
            let (Some(session_id), Some(started)) = (record["sessionId"].as_str(), record["procStart"].as_str()) else {
                continue;
            };
            if session_id != reported && is_valid_session_id(session_id) {
                candidates.push(Candidate {
                    pane_id: pane_id.to_owned(),
                    cwd: agent.cwd.clone().unwrap_or_default(),
                    pid,
                    started: started.to_owned(),
                    reported: reported.to_owned(),
                    session_id: session_id.to_owned(),
                });
            }
        }
        if candidates.is_empty() {
            return Ok((HashMap::new(), foreground));
        }
        // `ps` 與找檔案是阻塞的;只有紀錄和 herdr 不同時才做。
        let environment = self.environment.clone();
        let memory = self.memory.clone();
        let corrections = tokio::task::spawn_blocking(move || {
            let mut verified = std::mem::take(&mut memory.lock().unwrap().verified);
            let trusted = verify(&mut verified, candidates, Instant::now(), start_times);
            memory.lock().unwrap().verified = verified;
            trusted.map(|candidates| {
                candidates
                    .into_iter()
                    .filter(|candidate| locate_claude_original(&environment, &candidate.session_id, &candidate.cwd).is_file())
                    .map(|candidate| {
                        let correction = Correction {
                            reported: candidate.reported,
                            session_id: candidate.session_id,
                        };
                        (candidate.pane_id, correction)
                    })
                    .collect()
            })
        })
        .await
        .map_err(|_| Unavailable)?
        .ok_or(Unavailable)?;
        Ok((corrections, foreground))
    }
}

/// 快照裡以 id 指認 session 的 Claude Agent:(pane_id, session id, 整筆)。
fn claude_agents(snapshot: &HerdrSnapshot) -> impl Iterator<Item = (&str, &str, &HerdrPane)> {
    snapshot
        .agents
        .iter()
        .filter(|agent| agent.agent.as_deref() == Some("claude"))
        .filter(|agent| agent.session.as_ref().is_some_and(|session| session.kind.as_deref() == Some("id")))
        .filter_map(|agent| Some((agent.pane_id.as_deref()?, agent.session_id()?, agent)))
}

/// Pane 前景行程裡第一個有互動 session 紀錄的(行程群組的帶頭者優先);帶頭者沒有紀錄而其他行程有多個時分不出來。
async fn record_of(herdr: &HerdrClient, directory: &std::path::Path, pane_id: &str) -> Result<Option<(u32, Value)>, Unavailable> {
    let result = match herdr.request("pane.process_info", json!({"pane_id": pane_id})).await {
        Ok(result) => result,
        // 這個 Pane 剛關掉之類:只跳過它。
        Err(HerdrFailure::Herdr { code, .. }) if code == "pane_not_found" => return Ok(None),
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

#[cfg(unix)]
fn start_times(pids: &[u32]) -> Option<HashMap<u32, String>> {
    crate::process_tree::start_times(pids)
}

#[cfg(not(unix))]
fn start_times(_pids: &[u32]) -> Option<HashMap<u32, String>> {
    None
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

/// 把更正寫進 `agents` 與 `panes`;Pane 裡 herdr 回報的 session 和查到更正時不同,代表換過了,不寫。
fn apply(snapshot: &mut HerdrSnapshot, corrections: &HashMap<String, Correction>) {
    for entry in snapshot.agents.iter_mut().chain(&mut snapshot.panes) {
        let Some(correction) = entry.pane_id.as_deref().and_then(|pane_id| corrections.get(pane_id)) else {
            continue;
        };
        if entry.session_id() == Some(correction.reported.as_str()) {
            entry.session = Some(HerdrSession {
                source: Some(SOURCE.to_owned()),
                agent: Some("claude".to_owned()),
                kind: Some("id".to_owned()),
                value: Some(correction.session_id.clone()),
            });
        }
    }
}

/// 記下各 Pane 交出去的 session,回傳因為更正而改變的 Pane(herdr 自己換的不算,那有 herdr 的事件)。
fn changed(memory: &mut Memory, snapshot: &HerdrSnapshot) -> Vec<String> {
    let current: HashMap<String, (String, bool)> = claude_agents(snapshot)
        .map(|(pane_id, session, agent)| {
            let corrected = agent.session.as_ref().is_some_and(|session| session.source.as_deref() == Some(SOURCE));
            (pane_id.to_owned(), (session.to_owned(), corrected))
        })
        .collect();
    let previous = std::mem::replace(&mut memory.effective, current);
    memory
        .effective
        .iter()
        .filter(|(pane_id, (session, corrected))| {
            previous
                .get(*pane_id)
                .is_some_and(|(before, was_corrected)| before != session && (*corrected || *was_corrected))
        })
        .map(|(pane_id, _)| pane_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn candidate(started: &str) -> Candidate {
        Candidate {
            pane_id: "w1:p1".to_owned(),
            cwd: String::new(),
            pid: 42,
            started: started.to_owned(),
            reported: "old".to_owned(),
            session_id: "new".to_owned(),
        }
    }

    #[test]
    fn a_verified_process_is_not_probed_again_until_it_changes_or_expires() {
        let probes = Cell::new(0);
        let probe = |actual: &'static str| {
            let probes = &probes;
            move |_: &[u32]| {
                probes.set(probes.get() + 1);
                Some(HashMap::from([(42, actual.to_owned())]))
            }
        };
        let (mut verified, now) = (Verified::default(), Instant::now());
        let mut run = |started: &str, at: Instant, actual: &'static str| {
            verify(&mut verified, vec![candidate(started)], at, probe(actual)).map(|trusted| (trusted.len(), probes.get()))
        };

        assert_eq!(run("Mon A", now, "Mon A"), Some((1, 1)));
        assert_eq!(run("Mon A", now + VERIFIED_FOR / 2, "Mon A"), Some((1, 1)), "快取");
        assert_eq!(run("Tue B", now + VERIFIED_FOR / 2, "Mon A"), Some((0, 2)), "紀錄的啟動時間換了");
        assert_eq!(run("Mon A", now + VERIFIED_FOR * 2, "Tue B"), Some((0, 3)), "過期後重驗");
    }

    #[test]
    fn an_older_read_finishing_late_neither_overrides_nor_announces() {
        let snapshot = || {
            HerdrSnapshot::parse(&json!({"snapshot": {"agents": [{"pane_id": "w1:p1", "agent": "claude", "agent_session": {"kind": "id", "value": "old"}}]}}))
        };
        let found = |session: &str| {
            let correction = Correction {
                reported: "old".to_owned(),
                session_id: session.to_owned(),
            };
            Some(HashMap::from([("w1:p1".to_owned(), correction)]))
        };
        let mut memory = Memory::default();
        memory.publish(1, found("first"), &mut snapshot());
        assert_eq!(memory.publish(3, found("newer"), &mut snapshot()), ["w1:p1"]);

        let mut late = snapshot();
        assert!(memory.publish(2, found("first"), &mut late).is_empty());

        assert_eq!(late.agents[0].session_id(), Some("newer"));
        assert!(memory.publish(4, None, &mut snapshot()).is_empty());
    }

    #[test]
    fn a_failed_probe_is_not_the_same_as_a_mismatch() {
        let trusted = verify(&mut Verified::default(), vec![candidate("Mon A")], Instant::now(), |_| None);

        assert!(trusted.is_none());
    }

    #[test]
    fn the_proc_stat_start_time_is_the_twenty_second_field_even_with_parentheses_in_the_name() {
        let fields: Vec<String> = (3..=30).map(|field| field.to_string()).collect();
        let stat = format!("123 (a) b) {}", fields.join(" "));

        assert_eq!(stat_start_time(&stat), Some("22"));
    }
}
