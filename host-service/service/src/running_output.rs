//! 工具執行中的輸出(`conversation.running_output`)。Agent 把它寫在自己的檔案裡,這裡找出是哪一份、只讀最後一段。
//!
//! - Claude Code(2.1.358):背景指令的紀錄有 task id,檔案跑完還在。前景指令的紀錄沒有說是哪一份,跑完就刪掉;
//!   只有整段對話(含子 Agent)正好一個指令在跑、而且它開始之後正好多了一份檔案時才算是它的。
//! - Antigravity(1.6.7):指令轉到背景之後,紀錄才說得出是哪一份。
//! - 其他 Agent 沒有留下執行中的輸出。

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agent_kind::AgentKind;
use crate::claude_transcript::strip_ansi;
use crate::host_files::open_without_following;
use crate::message_text::redact;
use crate::open_work::{Background, OpenWork, WorkflowStanding};
use crate::protocol::RunningOutputState;
use crate::transcript::TranscriptFailure;
use crate::transcript_reads::{is_safe_delegation_id, session_folder, subagents_folder};

const MAXIMUM_TEXT: usize = 64 * 1024;
/// 多讀的開頭:截在機密中間時才認得出來。
const LEAD: u64 = 16 * 1024;
/// 更大的檔案不數行數。
const MAXIMUM_COUNTED: u64 = 16 * 1024 * 1024;
/// 紀錄的時間與檔案系統的時間可能差一點。
const CLOCK_SLACK: Duration = Duration::from_secs(1);
const KEY_BEGIN: &str = "-----BEGIN ";
const KEY_END: &str = "-----END ";

/// 讀過的 Claude Code 對話紀錄。
pub(crate) type OpenWorks = HashMap<PathBuf, OpenWork>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading {
    pub state: RunningOutputState,
    pub output: Option<Output>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Output {
    pub version: String,
    /// 和已知的版本相同時沒有。
    pub content: Option<Content>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Content {
    pub text: String,
    pub is_partial: bool,
    pub line_count: Option<u64>,
    pub total_bytes: u64,
}

impl Reading {
    const UNSUPPORTED: Reading = Reading {
        state: RunningOutputState::Unsupported,
        output: None,
    };
    const FINISHED: Reading = Reading {
        state: RunningOutputState::Finished,
        output: None,
    };

    fn of(output: Option<Output>, has_ended: bool) -> Reading {
        match (output, has_ended) {
            (None, true) => Reading::FINISHED,
            (None, false) => Reading::UNSUPPORTED,
            (output, true) => Reading {
                state: RunningOutputState::Finished,
                output,
            },
            (output, false) => Reading {
                state: RunningOutputState::Running,
                output,
            },
        }
    }
}

pub(crate) fn read(
    agent: AgentKind,
    transcript: &Path,
    call: &str,
    known_version: Option<&str>,
    claude_tasks: Option<&Path>,
    works: &mut OpenWorks,
) -> Result<Reading, TranscriptFailure> {
    match agent {
        AgentKind::Claude => read_claude(transcript, call, known_version, claude_tasks, works),
        AgentKind::Antigravity => read_antigravity(transcript, call, known_version),
        _ => Ok(Reading::UNSUPPORTED),
    }
}

/// 讀到現在的 `transcript`。
pub(crate) fn caught_up<'a>(works: &'a mut OpenWorks, transcript: &Path) -> Result<&'a OpenWork, TranscriptFailure> {
    let work = works.entry(transcript.to_owned()).or_default();
    work.catch_up(transcript)?;
    Ok(work)
}

// MARK: - Claude Code

fn read_claude(
    transcript: &Path,
    call: &str,
    known_version: Option<&str>,
    claude_tasks: Option<&Path>,
    works: &mut OpenWorks,
) -> Result<Reading, TranscriptFailure> {
    let work = caught_up(works, transcript)?;
    let Some(shell) = work.shell(call).cloned() else {
        return Ok(Reading::UNSUPPORTED);
    };
    let session = session_folder(transcript);
    let main = session.with_file_name(format!("{}.jsonl", name_of(&session)));
    let folder = task_folder(&session);
    if let Some(Background { task, output }) = shell.background {
        let has_ended = match work.has_ended(&task) {
            None if main != transcript => caught_up(works, &main)?.has_ended(&task),
            known => known,
        };
        let expected = folder.map(|folder| folder.join(format!("{task}.output")));
        let told = output.filter(|output| expected.as_ref().is_some_and(|expected| output.is_absolute() && output.ends_with(expected)));
        let path = told.or_else(|| Some(claude_tasks?.join(expected?)));
        return Ok(Reading::of(path.and_then(|path| self::output(&path, known_version)), has_ended == Some(true)));
    }
    if shell.has_result {
        return Ok(Reading::FINISHED);
    }
    let (Some(started), Some(folder)) = (shell.started, claude_tasks.zip(folder).map(|(root, folder)| root.join(folder))) else {
        return Ok(Reading::UNSUPPORTED);
    };
    let started = started - CLOCK_SLACK;
    let mut tasks = HashSet::new();
    let mut unanswered = 0;
    let mut is_waiting = false;
    for (path, is_active) in recent_transcripts(&main, started, works)? {
        let work = caught_up(works, &path)?;
        tasks.extend(work.background_tasks().map(|task| format!("{task}.output")));
        if is_active {
            unanswered += work.unanswered().len();
            is_waiting |= path == transcript && work.unanswered().contains(call);
        }
    }
    let found = (is_waiting && unanswered == 1).then(|| only_new_file(&folder, started, &tasks)).flatten();
    Ok(Reading::of(found.and_then(|path| output(&path, known_version)), false))
}

/// 這段對話的輸出放在哪裡:`<專案>/<session>/tasks`。
fn task_folder(session: &Path) -> Option<PathBuf> {
    let project = session.parent()?.file_name()?;
    Some(Path::new(project).join(session.file_name()?).join("tasks"))
}

/// 主對話、還在跑的與 `started` 之後有動靜的子 Agent 的對話紀錄,以及它是不是可能還在跑。
/// 已經結束的也要:它在背景執行的指令,檔案還在。主對話沒有記下的(前景的、子 Agent 自己開的)不知道結束了沒有,當成還在跑。
fn recent_transcripts(main: &Path, started: SystemTime, works: &mut OpenWorks) -> Result<Vec<(PathBuf, bool)>, TranscriptFailure> {
    let work = caught_up(works, main)?;
    let folder = subagents_folder(main);
    let runs = entries(&folder.join("workflows")).map(|run| {
        let is_running = matches!(work.workflow(&name_of(&run)), WorkflowStanding::Running { .. } | WorkflowStanding::Ambiguous);
        (run, is_running)
    });
    let folders: Vec<(PathBuf, bool)> = std::iter::once((folder, true)).chain(runs).collect();
    let mut recent = vec![(main.to_owned(), true)];
    for (folder, is_running) in folders {
        for path in entries(&folder) {
            let name = name_of(&path);
            let Some(agent) = name.strip_prefix("agent-").and_then(|name| name.strip_suffix(".jsonl")) else {
                continue;
            };
            let has_ended = work.has_ended(agent);
            let has_moved = || {
                path.metadata()
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified >= started)
            };
            if has_ended == Some(false) || has_moved() {
                recent.push((path, is_running && has_ended != Some(true)));
            }
        }
    }
    Ok(recent)
}

/// `started` 之後才有、不是 `known` 的那一份;不是正好一份時沒有。
fn only_new_file(folder: &Path, started: SystemTime, known: &HashSet<String>) -> Option<PathBuf> {
    let mut found = entries(folder).filter(|path| {
        let name = name_of(path);
        let is_new = |metadata: Metadata| {
            let born = metadata.created().or_else(|_| metadata.modified());
            is_own_file(&metadata) && born.is_ok_and(|born| born >= started)
        };
        name.ends_with(".output") && !known.contains(&name) && path.symlink_metadata().is_ok_and(is_new)
    });
    let only = found.next()?;
    found.next().is_none().then_some(only)
}

fn entries(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = std::fs::read_dir(folder).into_iter().flatten();
    entries.filter_map(Result::ok).map(|entry| entry.path())
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

// MARK: - Antigravity

/// 呼叫 id 是主機自己編的 `agy-<step>:<第幾個>`,只有第一個呼叫的結果認得出來,就是下一個 step。
fn read_antigravity(transcript: &Path, call: &str, known_version: Option<&str>) -> Result<Reading, TranscriptFailure> {
    let step = call
        .strip_prefix("agy-")
        .and_then(|call| call.strip_suffix(":0"))
        .and_then(|step| step.parse::<u32>().ok());
    let folder = transcript.parent().and_then(Path::parent);
    let conversation = folder.and_then(Path::parent).map(name_of).filter(|id| is_safe_delegation_id(id));
    let (Some(step), Some(folder), Some(conversation)) = (step, folder, conversation) else {
        return Ok(Reading::UNSUPPORTED);
    };
    let step = i64::from(step) + 1;
    let task = format!("{conversation}/task-{step}");
    let (moved, ended) = (format!("running as a background task with task id: {task}"), format!("Task id \"{task}\""));
    let content = std::fs::read(transcript).map_err(|_| TranscriptFailure::Unreadable)?;
    let mut is_told = false;
    let mut has_ended = false;
    let numbered = format!("task-{step}");
    for line in String::from_utf8_lossy(&content).lines().filter(|line| line.contains(&numbered)) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let text = record["content"].as_str().unwrap_or_default();
        match record["type"].as_str() {
            Some("GENERIC") if record["step_index"] == step => is_told |= text.lines().any(|line| line.ends_with(&moved)),
            Some("SYSTEM_MESSAGE") => has_ended |= text.contains(&ended),
            _ => {}
        }
    }
    if !is_told {
        return Ok(Reading::UNSUPPORTED);
    }
    let path = folder.join("tasks").join(format!("{numbered}.log"));
    Ok(Reading::of(output(&path, known_version), has_ended))
}

// MARK: - 讀檔案

#[cfg(unix)]
fn is_own_file(metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.is_file() && metadata.uid() == rustix::process::geteuid().as_raw()
}

#[cfg(not(unix))]
fn is_own_file(metadata: &Metadata) -> bool {
    metadata.is_file()
}

/// 讀不到時沒有。
fn output(path: &Path, known_version: Option<&str>) -> Option<Output> {
    let mut file = open_without_following(path).ok()?;
    let metadata = file.metadata().ok().filter(is_own_file)?;
    let size = metadata.len();
    let changed = metadata.modified().ok()?.duration_since(UNIX_EPOCH).unwrap_or_default();
    let version = format!("{size}-{}", changed.as_nanos());
    if known_version == Some(version.as_str()) {
        return Some(Output { version, content: None });
    }
    let start = size.saturating_sub(MAXIMUM_TEXT as u64 + LEAD);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut end = Vec::new();
    file.by_ref().take(size - start).read_to_end(&mut end).ok()?;
    let (text, is_cut) = last_part(&String::from_utf8_lossy(&end), start > 0);
    let content = Content {
        text,
        is_partial: start > 0 || is_cut,
        line_count: (size <= MAXIMUM_COUNTED).then(|| count_lines(&mut file, size)).flatten(),
        total_bytes: size,
    };
    Some(Output {
        version,
        content: Some(content),
    })
}

/// 去掉控制序列、遮蔽之後,從一行的開頭起最多 `MAXIMUM_TEXT`;第二個值是有沒有再截掉開頭。
fn last_part(text: &str, starts_midway: bool) -> (String, bool) {
    let text = if starts_midway { after_first_line(text) } else { text };
    let text = strip_ansi(text).replace("\r\n", "\n");
    let mut text = text.as_str();
    if starts_midway
        && let Some(end) = text.find(KEY_END)
        && !text[..end].contains(KEY_BEGIN)
    {
        text = text[end..].split_once('\n').map_or("", |(_, rest)| rest);
    }
    let text = redact(text);
    if text.len() <= MAXIMUM_TEXT {
        return (text, false);
    }
    let from = text.ceil_char_boundary(text.len() - MAXIMUM_TEXT);
    if text.as_bytes()[from - 1] == b'\n' {
        return (text[from..].to_owned(), true);
    }
    let end = &text[from..];
    let kept = end.split_once('\n').map(|(_, rest)| rest).filter(|rest| !rest.is_empty());
    (kept.unwrap_or(end).to_owned(), true)
}

/// 整段只有一行時,從第一個不會是機密一部分的字元之後開始。
fn after_first_line(text: &str) -> &str {
    if let Some((_, rest)) = text.split_once('\n').filter(|(_, rest)| !rest.is_empty()) {
        return rest;
    }
    let could_be_secret = |character: char| character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '~' | '+' | '/' | '=');
    text.split_once(|character: char| !could_be_secret(character)).map_or("", |(_, rest)| rest)
}

fn count_lines(file: &mut File, size: u64) -> Option<u64> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut rest = file.take(size);
    let mut buffer = vec![0; 64 * 1024];
    let (mut lines, mut last) = (0, b'\n');
    loop {
        let read = rest.read(&mut buffer).ok()?;
        let Some(&end) = buffer[..read].last() else { break };
        lines += buffer[..read].iter().filter(|byte| **byte == b'\n').count() as u64;
        last = end;
    }
    Some(lines + u64::from(last != b'\n'))
}
