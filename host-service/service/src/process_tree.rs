//! 結束登入 Shell 時一併結束它的後代程序(raychiutw/purrdr.host#208、ADR-0010)。
//!
//! 一個 Shell 結束當下的程序樹(Shell 加上它所有的後代)。只殺 Shell 自己的話，前景的長指令、`nohup` 與 `disown` 的工作
//! (不理 SIGHUP、已不歸 Shell 管)會留在主機上。
//!
//! Unix:以**固定參數**的 `ps -axo pid=,ppid=,tty=,lstart=` 取程序表(`tests/no_command_execution.rs` 守門;沒有 `ps` 或失敗就只剩
//! Shell 自己與它的行程群組)，記下 Shell 的後代與還掛在這個 PTY(tty)上的程序。互動式 Shell 開了工作控制，背景工作各自一個
//! 行程群組，所以不能只殺 Shell 的群組;`nohup`／`disown` 的工作在 Shell 結束後會被 init 接手、再也找不到親子關係，因此要在
//! Shell **還活著**時先記下。強制結束前重新取程序表，**pid 與啟動時間(`lstart`)都相同才送 SIGKILL**，已結束而 pid 被別的程序
//! 重用的不會被誤殺。已經離開這個 PTY 的程序(自己 `setsid` 的守護程序)不在範圍內。
//!
//! Windows:ConPTY 的子行程沒有行程群組;完整作法是每個 Shell 配一個 Job Object(`KILL_ON_JOB_CLOSE`)，但那需要 `unsafe` 的
//! Win32 呼叫(工作空間禁用 unsafe)，也沒有可以在開發機(macOS)上驗證的安全封裝，所以 Windows 目前仍只結束 Shell 自己
//! (portable-pty 的 killer,TerminateProcess)。已知限制，見 ADR-0010。

#[cfg(unix)]
use rustix::process::{Pid, Signal};

/// 一個 Shell 結束當下記下的程序樹。
pub(crate) struct ProcessTree {
    #[cfg(unix)]
    shell: Option<u32>,
    /// 後代(pid、啟動時間);不含 Shell 自己。
    #[cfg(unix)]
    descendants: Vec<(u32, String)>,
}

impl ProcessTree {
    /// 還沒記到任何程序。
    pub(crate) fn empty() -> ProcessTree {
        ProcessTree {
            #[cfg(unix)]
            shell: None,
            #[cfg(unix)]
            descendants: Vec::new(),
        }
    }

    /// 併入另一份快照的後代(同 pid 且同啟動時間的不重複)。Shell 還活著時定期記下,結束當下就不必再靠已經看不到的 tty 去找。
    pub(crate) fn absorb(&mut self, other: ProcessTree) {
        #[cfg(unix)]
        for entry in other.descendants {
            if !self.descendants.contains(&entry) {
                self.descendants.push(entry);
            }
        }
        #[cfg(not(unix))]
        let _ = other;
    }

    /// 定期記下的新快照取代舊的;但新的是空的就不動。Shell 剛死、還沒被回收的空檔裡 `ps` 的 tty 已變 `??`、孤兒已被 init 接手,
    /// 快照什麼都找不到,不能拿它蓋掉先前記到的後代。有內容的新快照照舊整份取代,記錄不會一直長大。
    pub(crate) fn replace_unless_empty(&mut self, fresh: ProcessTree) {
        #[cfg(unix)]
        if !fresh.descendants.is_empty() {
            *self = fresh;
        }
        #[cfg(not(unix))]
        let _ = fresh;
    }

    /// 只留下現在還在跑、且啟動時間相同的後代:記錄可能是好一陣子前的,pid 可能已結束甚至被別的程序重用,不能對它們送訊號。
    pub(crate) fn still_running(self) -> ProcessTree {
        #[cfg(unix)]
        {
            self.retain_running_in(&process_table())
        }
        #[cfg(not(unix))]
        self
    }

    #[cfg(unix)]
    fn retain_running_in(mut self, table: &[ProcessEntry]) -> ProcessTree {
        self.descendants
            .retain(|(pid, started)| table.iter().any(|entry| entry.pid == *pid && entry.started == *started));
        self
    }

    /// 去掉 Shell 自己:它已被回收,pid 可能已是別人的,不能再對它或它的行程群組送訊號。
    #[cfg_attr(not(unix), allow(unused_mut))]
    pub(crate) fn without_shell(mut self) -> ProcessTree {
        #[cfg(unix)]
        {
            self.shell = None;
        }
        self
    }

    /// 記下 `pid` 的程序樹;`tty` 是它的 PTY 從端名稱(`ps` 的 tty 欄位格式)。
    pub(crate) fn snapshot(pid: Option<u32>, tty: Option<&str>) -> ProcessTree {
        #[cfg(unix)]
        {
            let table = process_table();
            let mut descendants = pid.map(|root| descendants_of(&table, root)).unwrap_or_default();
            // 已被 init 接手的(子 shell 裡的背景工作、Shell 自己已結束的殘留)沒有親子關係可找，改看它還掛在這個 PTY 上。
            if let Some(tty) = tty.filter(|tty| !tty.is_empty() && *tty != "?" && *tty != "??") {
                for entry in table.iter().filter(|entry| entry.tty == tty) {
                    if Some(entry.pid) != pid && !descendants.iter().any(|(known, _)| *known == entry.pid) {
                        descendants.push((entry.pid, entry.started.clone()));
                    }
                }
            }
            ProcessTree { shell: pid, descendants }
        }
        #[cfg(not(unix))]
        {
            let _ = (pid, tty);
            ProcessTree {}
        }
    }

    /// 溫和的終止:Shell 的行程群組與每個後代都送 SIGHUP(Shell 自己由呼叫端的 killer 送)。
    pub(crate) fn hang_up(&self) {
        #[cfg(unix)]
        {
            if let Some(group) = self.shell.and_then(pid_of) {
                // portable-pty 讓 Shell 成為 session 與行程群組的領頭，群組 id 就是它的 pid。
                let _ = rustix::process::kill_process_group(group, Signal::HUP);
            }
            for (pid, _) in &self.descendants {
                signal(*pid, Signal::HUP);
            }
        }
    }

    /// 強制結束還在的:Shell 與它的行程群組(`shell_unreaped` 為 false 表示已被回收，pid 可能是別人的，就不送)，
    /// 與 pid 和啟動時間都沒變的後代。
    pub(crate) fn kill(&self, shell_unreaped: bool) {
        #[cfg(unix)]
        {
            if shell_unreaped && let Some(pid) = self.shell.and_then(pid_of) {
                let _ = rustix::process::kill_process_group(pid, Signal::KILL);
                let _ = rustix::process::kill_process(pid, Signal::KILL);
            }
            if self.descendants.is_empty() {
                return;
            }
            let table = process_table();
            for (pid, started) in &self.descendants {
                if table.iter().any(|entry| entry.pid == *pid && entry.started == *started) {
                    signal(*pid, Signal::KILL);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = shell_unreaped;
    }
}

#[cfg(unix)]
fn pid_of(pid: u32) -> Option<Pid> {
    Pid::from_raw(i32::try_from(pid).ok()?)
}

#[cfg(unix)]
fn signal(pid: u32, signal: Signal) {
    if let Some(pid) = pid_of(pid) {
        let _ = rustix::process::kill_process(pid, signal);
    }
}

#[cfg(unix)]
struct ProcessEntry {
    pid: u32,
    parent: u32,
    tty: String,
    started: String,
}

/// 目前的程序表(macOS 與 Linux 的 `ps` 都支援這組欄位)。取不到時回空的。
#[cfg(unix)]
fn process_table() -> Vec<ProcessEntry> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,tty=,lstart="])
        // 啟動時間固定用 UTC 與 C locale:兩次快照彼此比對,也和 Claude Code 寫的 `procStart` 同一格式。
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_process_table(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(unix)]
fn parse_process_table(text: &str) -> Vec<ProcessEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let tty = fields.next()?.to_owned();
            let started = fields.collect::<Vec<_>>().join(" ");
            (!started.is_empty()).then_some(ProcessEntry { pid, parent, tty, started })
        })
        .collect()
}

/// 這些 pid 目前的啟動時間(`Tue Dec 22 06:22:39 2026`,UTC、單一空白);不在跑的沒有。
#[cfg(unix)]
pub(crate) fn start_times(pids: &[u32]) -> Option<std::collections::HashMap<u32, String>> {
    let table = process_table();
    // 程序表至少有主機服務自己:空的代表 `ps` 失敗。
    (!table.is_empty()).then(|| {
        table
            .into_iter()
            .filter(|entry| pids.contains(&entry.pid))
            .map(|entry| (entry.pid, entry.started))
            .collect()
    })
}

/// `root` 的所有後代(不含它自己),以 (pid, 啟動時間) 記下。
#[cfg(unix)]
fn descendants_of(table: &[ProcessEntry], root: u32) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for entry in table.iter().filter(|entry| entry.parent == parent && entry.pid != root) {
            if !found.iter().any(|(pid, _)| *pid == entry.pid) {
                found.push((entry.pid, entry.started.clone()));
                frontier.push(entry.pid);
            }
        }
    }
    found
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_process_table_parses_pid_parent_tty_and_start_time() {
        let table = parse_process_table("  501     1 ttys005 Sat Dec  5 15:14:38 2026\n  77   501 ?? Wed Nov 11 19:48:30 2026\nbroken line\n");
        assert_eq!(table.len(), 2);
        assert_eq!((table[0].pid, table[0].parent, table[0].tty.as_str()), (501, 1, "ttys005"));
        assert_eq!(table[0].started, "Sat Dec 5 15:14:38 2026");
    }

    #[test]
    fn descendants_follow_the_parent_links_transitively_but_not_the_root_or_unrelated_processes() {
        let entry = |pid, parent| ProcessEntry {
            pid,
            parent,
            tty: "??".into(),
            started: format!("start-{pid}"),
        };
        let table = [entry(10, 1), entry(11, 10), entry(12, 11), entry(20, 1), entry(21, 20)];
        let mut found: Vec<u32> = descendants_of(&table, 10).into_iter().map(|(pid, _)| pid).collect();
        found.sort_unstable();
        assert_eq!(found, vec![11, 12]);
    }

    fn tree_of(descendants: &[(u32, &str)]) -> ProcessTree {
        ProcessTree {
            shell: Some(1),
            descendants: descendants.iter().map(|(pid, started)| (*pid, (*started).to_owned())).collect(),
        }
    }

    #[test]
    fn an_empty_snapshot_does_not_replace_a_known_tree_but_a_non_empty_one_does() {
        // Shell 已死、還沒被回收的空檔裡 `ps` 看不到任何後代(tty 變 `??`、孤兒已被接手):不能拿這份空的蓋掉先前記到的。
        let mut known = tree_of(&[(11, "a"), (12, "b")]);
        known.replace_unless_empty(tree_of(&[]));
        assert_eq!(known.descendants, vec![(11, "a".to_owned()), (12, "b".to_owned())]);

        known.replace_unless_empty(tree_of(&[(13, "c")]));
        assert_eq!(known.descendants, vec![(13, "c".to_owned())], "有內容的新快照照舊整份取代,記錄不會一直長大");
    }

    #[test]
    fn only_descendants_still_running_with_the_same_start_time_are_kept() {
        // 久沒更新的快照裡,pid 可能已結束、甚至被別的程序重用(啟動時間不同):不能對它們送訊號。
        let entry = |pid, started: &str| ProcessEntry {
            pid,
            parent: 1,
            tty: "??".into(),
            started: started.to_owned(),
        };
        let table = [entry(11, "a"), entry(12, "reused")];
        let kept = tree_of(&[(11, "a"), (12, "b"), (13, "c")]).retain_running_in(&table);
        assert_eq!(kept.descendants, vec![(11, "a".to_owned())]);
    }
}
