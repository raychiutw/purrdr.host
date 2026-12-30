//! Antigravity 的背景子 Agent:從對話資料夾列出還在跑的,以及在它自己的介面裡只停一個(raychiutw/purrdr.host#579;實測見 ADR-0037)。
//!
//! 輸入框下方列出還在跑的,往下選一個、打開詳細頁,上面有識別碼。清單上只有名稱而且會自己變,所以不在清單上停:
//! 詳細頁的識別碼對了才送 `shift+k`。同名的就一個一個打開看,不必猜。它開的背景指令會一起停。

use std::path::Path;

use serde_json::Value;

use crate::agent_controls_switch::wait_for;
use crate::agent_pane::Pane;
use crate::background_agents::{Fate, Running};
use crate::claude_composer::is_rule;
use crate::protocol::AgentStopOutcome;
use crate::screen_agents::{clean_lines, indented_lines};
use crate::transcript::TranscriptFailure;
use crate::transcript_reads::is_safe_delegation_id;

const MAXIMUM_STEPS: usize = 100;
/// 一次往上捲幾行。
const MAXIMUM_LINES: usize = 500;

// MARK: - 對話資料夾

/// `<編號>/.system_generated/logs/transcript.jsonl` → `<編號>/.system_generated`。
fn folder(transcript: &Path) -> Result<&Path, TranscriptFailure> {
    transcript.parent().and_then(Path::parent).ok_or(TranscriptFailure::Unreadable)
}

/// 資料夾裡的 `*.json`;沒有這個資料夾是空的。
fn objects(folder: &Path) -> Result<Vec<Value>, TranscriptFailure> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(TranscriptFailure::Unreadable),
    };
    let paths = entries.filter_map(Result::ok).map(|entry| entry.path());
    let files = paths.filter(|path| path.extension().is_some_and(|extension| extension == "json"));
    Ok(files.filter_map(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok()).collect())
}

/// 還在跑的,依啟動順序。
pub(crate) fn running(transcript: &Path) -> Result<Vec<Running>, TranscriptFailure> {
    let folder = folder(transcript)?;
    let mut launched = objects(&folder.join("subagents"))?;
    launched.sort_by_key(|agent| agent["spawnStepIndex"].as_i64());
    let mut running = Vec::new();
    for agent in launched {
        let Some(id) = agent["conversationId"].as_str().filter(|id| is_safe_delegation_id(id)) else {
            continue;
        };
        if fate(transcript, id)? != Some(Fate::Running) {
            continue;
        }
        let about = |field: &str| agent["subagentDescriptor"][field].as_str().map(str::to_owned);
        let name = about("role").unwrap_or_default();
        running.push(Running {
            can_be_told_apart: !name.trim().is_empty(),
            kind: about("typeName"),
            id: id.to_owned(),
            name,
            is_waiting: false,
        });
    }
    Ok(running)
}

/// 停下來時主對話會收到一則系統訊息;之後又交代它事情(它自己的訊息資料夾多一則)就是又在跑了。
pub(crate) fn fate(transcript: &Path, id: &str) -> Result<Option<Fate>, TranscriptFailure> {
    let folder = folder(transcript)?;
    let told = objects(&folder.join("messages"))?;
    let ended = told
        .iter()
        .filter(|message| message["sender"] == "system" && message["sourceMetadata"]["conversationId"] == id)
        .filter_map(|message| {
            let content = message["content"].as_str()?;
            let fate = match () {
                () if content.contains("has been explicitly canceled") => Fate::Killed,
                () if content.contains("has gone idle") => Fate::Ended,
                () => return None,
            };
            Some((time(message)?, fate))
        })
        .max_by(|(one, _), (other, _)| one.cmp(other));
    let Some(brain) = folder.parent().and_then(Path::parent) else {
        return Err(TranscriptFailure::Unreadable);
    };
    let own = objects(&brain.join(id).join(".system_generated").join("messages"))?;
    let is_asked = |message: &&Value| message["sender"].as_str().is_some_and(|sender| sender != "system" && !sender.starts_with(id));
    let asked = own.iter().filter(is_asked).filter_map(time).max();
    Ok(match (ended, asked) {
        (Some((ended, fate)), Some(asked)) if asked <= ended => Some(fate),
        (Some((_, fate)), None) => Some(fate),
        (_, Some(_)) => Some(Fate::Running),
        (None, None) => None,
    })
}

/// `2026-12-29T23:19:58.608787Z` 可以比先後的樣子:小數位數不固定,尾端的 0 會省略。
fn time(message: &Value) -> Option<String> {
    let text = message["timestamp"].as_str()?.strip_suffix('Z')?;
    let (seconds, fraction) = text.split_once('.').unwrap_or((text, ""));
    Some(format!("{seconds}.{fraction:0<9}"))
}

// MARK: - 畫面

/// 輸入框與下面還在跑的清單。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Main {
    has_draft: bool,
    /// 看得到的那幾列去掉游標與圓點;不是子 Agent 的(背景指令)也算一列。
    rows: Vec<String>,
    cursor: Option<usize>,
    above: usize,
    below: usize,
}

fn main_screen(screen: &str) -> Option<Main> {
    let lines = indented_lines(screen);
    let is_prompt = |index: usize| lines[index].starts_with('>') && !lines[index].starts_with("> ●") && is_rule(&lines[index - 1]);
    let prompt = (1..lines.len()).rev().find(|&index| is_prompt(index))?;
    let next_rule = |from: usize| (from..lines.len()).find(|&index| is_rule(&lines[index]));
    let bottom = next_rule(prompt + 1)?;
    let mut main = Main {
        has_draft: lines[prompt + 1..bottom].iter().any(|line| !line.is_empty()) || lines[prompt].len() > 1,
        rows: Vec::new(),
        cursor: None,
        above: 0,
        below: 0,
    };
    let list = next_rule(bottom + 1).map_or(&[][..], |end| &lines[bottom + 1..end]);
    let hidden = |line: &str, arrow: char| line.trim().strip_prefix(arrow)?.trim().strip_suffix(" more")?.parse().ok();
    for line in list {
        if let Some(count) = hidden(line, '↑') {
            main.above = count;
        } else if let Some(count) = hidden(line, '↓') {
            main.below = count;
        } else if let Some((mark, row)) = line.split_once("● ") {
            if mark.starts_with('>') {
                main.cursor = Some(main.rows.len());
            }
            main.rows.push(row.to_owned());
        }
    }
    Some(main)
}

impl Main {
    /// 游標在整份清單的第幾列。
    fn at(&self) -> Option<usize> {
        self.cursor.map(|cursor| self.above + cursor)
    }

    fn is_at_the_end(&self) -> bool {
        match self.cursor {
            Some(cursor) => self.below == 0 && cursor + 1 >= self.rows.len(),
            None => self.rows.is_empty(),
        }
    }
}

/// `Agent(<種類>: <名稱>)`;放不下時名稱以 `...` 截斷。
fn is_row_of(row: &str, agent: &Running) -> bool {
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let wanted = words(&format!("Agent({}: {}", agent.kind.as_deref().unwrap_or_default(), agent.name));
    let row = words(row);
    row.strip_prefix(&wanted).is_some_and(|rest| rest.starts_with(')')) || row.split_once("...").is_some_and(|(start, _)| wanted.starts_with(start))
}

/// 主畫面上看得到的才留下:紀錄可能是關掉之前留下的。清單比畫面長時看不到全部,都留著。
pub(crate) fn keep_shown(screen: &str, running: &mut Vec<Running>) {
    if let Some(main) = main_screen(screen)
        && main.above + main.below == 0
    {
        running.retain(|agent| main.rows.iter().any(|row| is_row_of(row, agent)));
    }
}

/// 一個子 Agent 的詳細頁。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Detail {
    /// 捲到下面時看不到開頭。
    head: Option<Head>,
    /// 開頭在上面幾行。
    above: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Head {
    id: String,
    is_running: bool,
}

/// 不是空行的那幾行,以及最下面的操作提示。
fn lines_and_hints(screen: &str) -> (Vec<String>, String) {
    let lines: Vec<String> = clean_lines(screen).into_iter().filter(|line| !line.is_empty()).collect();
    let hints = lines[lines.len().saturating_sub(4)..].join(" ");
    (lines, hints)
}

/// 有詳細頁開著,不管讀不讀得懂。
fn is_detail_open(screen: &str) -> bool {
    main_screen(screen).is_none() && lines_and_hints(screen).1.contains("esc back")
}

fn detail(screen: &str) -> Option<Detail> {
    let (lines, hints) = lines_and_hints(screen);
    if !hints.contains("shift+k kill") || !hints.contains("esc back") {
        return None;
    }
    let first_line = |line: &String| line.strip_prefix('(')?.strip_suffix(" lines)")?.split_once('–')?.0.parse::<usize>().ok();
    let above = lines.iter().rev().find_map(first_line).map_or(0, |first| first.saturating_sub(1));
    let head = match &lines[..] {
        [title, state, id, ..] if above == 0 && title.starts_with("main › ") => Some(Head {
            id: id
                .strip_prefix("ID: ")?
                .chars()
                .take_while(char::is_ascii)
                .collect::<String>()
                .trim()
                .to_owned(),
            is_running: state.strip_prefix("● ")?.starts_with("running"),
        }),
        _ => None,
    };
    Some(Detail { head, above })
}

pub(crate) async fn stop_one(pane: &mut impl Pane, agent: &Running) -> AgentStopOutcome {
    let Some(main) = pane.screen().await.as_deref().and_then(main_screen) else {
        return AgentStopOutcome::Unsupported;
    };
    if main.has_draft {
        return AgentStopOutcome::InputNotEmpty;
    }
    let outcome = find_and_stop(pane, agent).await;
    leave_list(pane).await;
    outcome
}

async fn find_and_stop(pane: &mut impl Pane, agent: &Running) -> AgentStopOutcome {
    for skipped in 0..MAXIMUM_STEPS {
        leave_list(pane).await;
        match walk_to(pane, agent, skipped).await {
            Some(true) => {}
            Some(false) => return AgentStopOutcome::Gone,
            None => return AgentStopOutcome::Unreadable,
        }
        if !pane.send_keys(&["enter"]).await {
            return AgentStopOutcome::Unreadable;
        }
        let head = read_head(pane).await;
        match head {
            Some(head) if head.id == agent.id && head.is_running => return press_stop(pane, agent).await,
            Some(head) if head.id == agent.id => {
                back(pane).await;
                return AgentStopOutcome::Gone;
            }
            Some(_) if back(pane).await => {}
            _ => {
                back(pane).await;
                return AgentStopOutcome::Unreadable;
            }
        }
    }
    AgentStopOutcome::Unreadable
}

/// 從輸入框一列一列往下走到第 `skipped + 1` 個像是它的;沒有了是 `Some(false)`。
async fn walk_to(pane: &mut impl Pane, agent: &Running, skipped: usize) -> Option<bool> {
    let mut main = wait_for(pane, main_screen).await?;
    let mut seen = 0;
    for _ in 0..MAXIMUM_STEPS {
        if main.cursor.is_some_and(|cursor| is_row_of(&main.rows[cursor], agent)) {
            if seen == skipped {
                return Some(true);
            }
            seen += 1;
        }
        if main.is_at_the_end() {
            return Some(false);
        }
        let next = main.at().map_or(0, |at| at + 1);
        if !pane.send_keys(&["down"]).await {
            return None;
        }
        main = wait_for(pane, |screen| main_screen(screen).filter(|main| main.at() == Some(next))).await?;
    }
    None
}

/// 識別碼在最上面;畫面矮時打開會停在最下面。
async fn read_head(pane: &mut impl Pane) -> Option<Head> {
    let mut shown = wait_for(pane, detail).await?;
    for _ in 0..MAXIMUM_STEPS {
        if shown.head.is_some() || shown.above == 0 {
            break;
        }
        let above = shown.above;
        if !pane.send_keys(&vec!["up"; above.min(MAXIMUM_LINES)]).await {
            return None;
        }
        shown = wait_for(pane, |screen| detail(screen).filter(|detail| detail.above < above)).await?;
    }
    shown.head
}

/// 詳細頁確認過是它。停掉就離開詳細頁;留在詳細頁而且不在跑了,是剛好自己做完。
async fn press_stop(pane: &mut impl Pane, agent: &Running) -> AgentStopOutcome {
    if !pane.send_keys(&["shift+k"]).await {
        return AgentStopOutcome::NotStopped;
    }
    let ended = |screen: &str| match detail(screen) {
        Some(Detail { head: Some(head), .. }) if head.id == agent.id && !head.is_running => Some(AgentStopOutcome::Gone),
        Some(_) => None,
        None => main_screen(screen).map(|_| AgentStopOutcome::Stopped),
    };
    let outcome = wait_for(pane, ended).await.unwrap_or(AgentStopOutcome::NotStopped);
    if outcome != AgentStopOutcome::Stopped {
        back(pane).await;
    }
    outcome
}

/// 詳細頁還開著才按 Esc:在主畫面按會中斷主回合。
async fn back(pane: &mut impl Pane) -> bool {
    if pane.screen().await.is_some_and(|screen| is_detail_open(&screen)) {
        pane.send_keys(&["esc"]).await;
    }
    wait_for(pane, main_screen).await.is_some()
}

/// 把游標退回輸入框,留在清單上的話之後按的鍵會作用在子 Agent 上。
async fn leave_list(pane: &mut impl Pane) {
    for _ in 0..MAXIMUM_STEPS {
        let Some(at) = pane.screen().await.as_deref().and_then(main_screen).and_then(|main| main.at()) else {
            return;
        };
        if !pane.send_keys(&["up"]).await {
            return;
        }
        if wait_for(pane, |screen| main_screen(screen).filter(|main| main.at() != Some(at)))
            .await
            .is_none()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
