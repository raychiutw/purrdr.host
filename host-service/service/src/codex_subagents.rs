//! Codex 的背景 Agent:從對話紀錄列出還在跑的,以及在它自己的介面裡只停一個(實測見 ADR-0037)。
//!
//! 每個子 Agent 是一段自己的對話,有自己的 rollout;`/subagents` 清單的每一列都有對話的識別碼。切到那一段再按 Esc,
//! 只中斷它這一輪,主回合與其他子 Agent 照常;它開的背景指令不會跟著停,所以連同還剩幾個一起回報。
//!
//! 使用者送的訊息會進目前切到的那一段,而子 Agent 那一段不收訊息,所以做完一定切回原本的那一段。

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde_json::Value;

use crate::agent_controls_switch::{WAIT_ATTEMPTS, wait_for};
use crate::agent_pane::Pane;
use crate::agent_stop_one::Seen;
use crate::background_agents::{Fate, Running};
use crate::claude_composer::split_dim;
use crate::legacy_app::parse_version;
use crate::protocol::AgentStopOutcome;
use crate::screen_agents::clean_lines;
use crate::transcript::{TranscriptEnvironment, TranscriptFailure, codex_session_meta, locate_codex};
use crate::transcript_reads::is_safe_delegation_id;

const COMMAND: &str = "/subagents";
/// 實測過的最舊版本;更舊的不列也不停。
const FIRST_VERSION: (u64, u64, u64) = (0, 173, 0);
const ROOT: &str = "/root/";
const MAXIMUM_STEPS: usize = 100;
const ID_LENGTH: usize = 36;

// MARK: - 對話紀錄

/// 開這段對話的 Codex 是不是實測過的版本。
pub(crate) fn is_supported(transcript: &Path) -> bool {
    codex_session_meta(transcript)
        .and_then(|meta| parse_version(meta["cli_version"].as_str()?))
        .is_some_and(|version| version >= FIRST_VERSION)
}

/// 主對話啟動過、自己那一輪還沒結束的,依啟動順序。讀不到自己紀錄的(例如壓縮過的舊紀錄)略過,不影響其他的。
pub(crate) fn running(environment: &TranscriptEnvironment, transcript: &Path) -> Result<Vec<Running>, TranscriptFailure> {
    let mut known = HashSet::new();
    let mut running = Vec::new();
    for line in records(transcript, &["\"SubAgentActivity\""])? {
        let item = &line["payload"]["item"];
        let (Some(id), Some(path)) = (item["agent_thread_id"].as_str(), item["agent_path"].as_str()) else {
            continue;
        };
        if !is_safe_delegation_id(id) || !known.insert(id.to_owned()) || fate(environment, id).ok().flatten() != Some(Fate::Running) {
            continue;
        }
        let meta = locate_codex(environment, id, None).ok().and_then(|rollout| codex_session_meta(&rollout));
        let role = meta.and_then(|meta| meta["source"]["subagent"]["thread_spawn"]["agent_role"].as_str().map(str::to_owned));
        running.push(Running {
            id: id.to_owned(),
            name: path.strip_prefix(ROOT).unwrap_or(path).to_owned(),
            kind: role,
            is_waiting: false,
            can_be_told_apart: true,
        });
    }
    Ok(running)
}

/// 最後一輪怎麼了;還沒有紀錄時是空的。
pub(crate) fn fate(environment: &TranscriptEnvironment, id: &str) -> Result<Option<Fate>, TranscriptFailure> {
    let rollout = match locate_codex(environment, id, None) {
        Ok(rollout) => rollout,
        Err(TranscriptFailure::Absent) => return Ok(None),
        Err(failure) => return Err(failure),
    };
    Ok(records(&rollout, &["\"task_started\"", "\"task_complete\"", "\"turn_aborted\""])?
        .iter()
        .rev()
        .find_map(|record| match record["payload"]["type"].as_str()? {
            "task_started" => Some(Fate::Running),
            "task_complete" => Some(Fate::Ended),
            "turn_aborted" => Some(Fate::Killed),
            _ => None,
        }))
}

/// 含 `markers` 其中一個的那幾行。
fn records(rollout: &Path, markers: &[&str]) -> Result<Vec<Value>, TranscriptFailure> {
    let file = std::fs::File::open(rollout).map_err(|_| TranscriptFailure::Unreadable)?;
    let mut found = Vec::new();
    for line in BufReader::new(file).split(b'\n') {
        let line = line.map_err(|_| TranscriptFailure::Unreadable)?;
        let is_marked = std::str::from_utf8(&line).is_ok_and(|line| markers.iter().any(|marker| line.contains(marker)));
        if is_marked && let Ok(record) = serde_json::from_slice(&line) {
            found.push(record);
        }
    }
    Ok(found)
}

// MARK: - 畫面

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: String,
    /// `Main [default]` 或 `/root/alpha`。
    label: String,
    is_current: bool,
    has_cursor: bool,
}

/// 有清單開著,不管讀不讀得懂。
fn is_menu_open(screen: &str) -> bool {
    clean_lines(screen)
        .iter()
        .rfind(|line| !line.is_empty())
        .is_some_and(|line| line.ends_with("esc back"))
}

/// 打開的 `/subagents` 清單。畫面窄時識別碼會折到下一行。
fn menu(screen: &str) -> Option<Vec<Row>> {
    if !is_menu_open(screen) {
        return None;
    }
    let lines: Vec<String> = clean_lines(screen).into_iter().filter(|line| !line.is_empty()).collect();
    let title = lines.iter().rposition(|line| line == "Subagents")?;
    let mut rows: Vec<Row> = Vec::new();
    for line in &lines[title + 1..lines.len() - 1] {
        if let Some(row) = row(line) {
            rows.push(row);
        } else if let Some(last) = rows.last_mut() {
            last.id.push_str(line);
        }
    }
    let is_whole = |row: &Row| row.id.len() == ID_LENGTH && is_safe_delegation_id(&row.id);
    (!rows.is_empty() && rows.iter().all(is_whole)).then_some(rows)
}

/// `[› ]2. • /root/alpha (current)  <識別碼>`。
fn row(line: &str) -> Option<Row> {
    let unmarked = line.strip_prefix('›').map(str::trim_start);
    let (number, rest) = unmarked.unwrap_or(line).split_once(". • ")?;
    number.parse::<u32>().ok()?;
    let (label, id) = rest.rsplit_once(char::is_whitespace)?;
    let name = label.trim_end().strip_suffix("(current)");
    Some(Row {
        id: id.to_owned(),
        label: name.unwrap_or(label).trim().to_owned(),
        is_current: name.is_some(),
        has_cursor: unmarked.is_some(),
    })
}

/// 畫面最下面的輸入框與它上下的東西。
struct Composer {
    /// 佔位字還在,也就是沒有任何字。
    is_empty: bool,
    content: String,
    /// 緊接在上面的那一段:這一輪的狀態。
    status: String,
    above: Vec<String>,
    /// 下面的狀態列,去掉空白(窄畫面會折在任何地方)。
    footer: String,
}

fn composer(screen: &str) -> Option<Composer> {
    if is_menu_open(screen) {
        return None;
    }
    let (plain, typed) = split_dim(&screen.replace('\r', ""));
    let at = plain.iter().rposition(|line| line.starts_with('›'))?;
    let end = (at..plain.len()).find(|&index| plain[index].is_empty())?;
    let written = |lines: &[String]| {
        let joined = lines.iter().map(|line| line.trim()).collect::<Vec<_>>().join("\n");
        joined.trim_start_matches('›').trim().to_owned()
    };
    let above: Vec<String> = plain[..at].iter().map(|line| line.trim().to_owned()).collect();
    let last = above.iter().rposition(|line| !line.is_empty()).map_or(0, |last| last + 1);
    let first = above[..last].iter().rposition(String::is_empty).map_or(0, |blank| blank + 1);
    let status = above[first..last].join("\n");
    let footer: String = plain[end..].concat().split_whitespace().collect();
    let is_choice = is_numbered(plain[at].trim_start_matches('›')) && !footer.contains('·');
    (!footer.is_empty() && !is_choice).then(|| Composer {
        is_empty: written(&typed[at..end]).is_empty() && !written(&plain[at..end]).is_empty(),
        content: written(&typed[at..end]),
        status,
        footer,
        above,
    })
}

/// `1. Yes, proceed (y)`:要回答的對話框也以 `›` 標出選到的那一個。
fn is_numbered(line: &str) -> bool {
    line.trim_start()
        .split_once(". ")
        .is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Running,
    /// 看得出在跑,但畫面太窄,看不到按 Esc 會不會中斷。
    Unclear,
    Over,
}

impl Composer {
    fn turn(&self) -> Turn {
        match () {
            () if self.status.contains("s • esc to interrupt)") => Turn::Running,
            () if self.status.split_once('(').is_some_and(|(_, time)| time.contains("s • ")) => Turn::Unclear,
            () => Turn::Over,
        }
    }

    /// 現在切到的是不是 `agent`。
    fn is_showing(&self, agent: &Running) -> bool {
        self.is_at(&format!("{ROOT}{}", agent.name))
    }

    /// 現在切到的是不是清單上叫 `label` 的那一段;子 Agent 的路徑在狀態列有反引號。
    fn is_at(&self, label: &str) -> bool {
        let label = if label.starts_with(ROOT) {
            format!("`{label}`")
        } else {
            format!("·{label}")
        };
        self.footer.contains(&label.split_whitespace().collect::<String>())
    }

    /// `1 background terminal running · …`;沒有這一段就是沒有在跑的,有卻讀不出個數是空的。
    fn terminals(&self) -> Option<i64> {
        let status = self.status.replace('\n', " ");
        match status.rsplit_once(" background terminal") {
            Some((before, _)) => before.rsplit(' ').next()?.parse().ok(),
            None => (!status.contains("background")).then_some(0),
        }
    }

    /// 清單的指令出現在提示裡:這一版有這個指令。
    fn offers_the_command(&self) -> bool {
        self.above
            .iter()
            .any(|line| line.trim_start_matches('›').trim().starts_with(&format!("{COMMAND} ")))
    }
}

async fn wait_for_styled<T>(pane: &mut impl Pane, found: impl Fn(&Composer) -> Option<T>) -> Option<T> {
    for attempt in 0..WAIT_ATTEMPTS {
        if attempt > 0 {
            pane.pause().await;
        }
        if let Some(value) = pane.styled_screen().await.as_deref().and_then(composer).as_ref().and_then(&found) {
            return Some(value);
        }
    }
    None
}

/// 打開清單。
async fn open(pane: &mut impl Pane) -> Result<Vec<Row>, AgentStopOutcome> {
    let Some(before) = pane.styled_screen().await.as_deref().and_then(composer) else {
        return Err(AgentStopOutcome::Unsupported);
    };
    if !before.is_empty {
        return Err(AgentStopOutcome::InputNotEmpty);
    }
    if !pane.send_text(COMMAND).await {
        return Err(AgentStopOutcome::Unreadable);
    }
    let typed = wait_for_styled(pane, |composer| {
        let is_ready = composer.content == COMMAND && composer.offers_the_command();
        let is_something_else = !COMMAND.starts_with(&composer.content);
        (is_ready || is_something_else).then_some(is_ready)
    })
    .await;
    if typed != Some(true) {
        let now = pane.styled_screen().await.as_deref().and_then(composer);
        if now.as_ref().is_some_and(|now| now.content.ends_with(COMMAND)) {
            pane.send_keys(&vec!["backspace"; COMMAND.len()]).await;
        }
        return Err(match typed {
            Some(_) => AgentStopOutcome::InputNotEmpty,
            None => AgentStopOutcome::Unsupported,
        });
    }
    if !pane.send_keys(&["enter"]).await {
        return Err(AgentStopOutcome::Unreadable);
    }
    let opened = wait_for(pane, menu).await;
    if opened.is_none() {
        close_menu(pane).await;
    }
    opened.ok_or(AgentStopOutcome::Unreadable)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Made,
    NotListed,
    Lost,
}

/// 把游標移到 `id` 那一列再按 Enter。清單比畫面長時看不到全部,先往下找,到底了再往上。
async fn choose(pane: &mut impl Pane, mut rows: Vec<Row>, id: &str) -> Choice {
    let mut passed = HashSet::new();
    let mut is_going_up = false;
    for _ in 0..MAXIMUM_STEPS {
        let Some(cursor) = rows.iter().position(|row| row.has_cursor) else {
            return Choice::Lost;
        };
        let at = rows[cursor].id.clone();
        let wanted = rows.iter().position(|row| row.id == id);
        if wanted == Some(cursor) {
            return if pane.send_keys(&["enter"]).await { Choice::Made } else { Choice::Lost };
        }
        if wanted.is_none() && !is_going_up && !passed.insert(at.clone()) {
            return Choice::NotListed;
        }
        let up = wanted.map_or(is_going_up, |wanted| wanted < cursor);
        if !pane.send_keys(&[if up { "up" } else { "down" }]).await {
            return Choice::Lost;
        }
        let moved = wait_for(pane, |screen| menu(screen).filter(|rows| rows.iter().any(|row| row.has_cursor && row.id != at))).await;
        match moved {
            Some(moved) => rows = moved,
            None if wanted.is_some() => return Choice::Lost,
            None if is_going_up => return Choice::NotListed,
            None => is_going_up = true,
        }
    }
    Choice::Lost
}

async fn close_menu(pane: &mut impl Pane) {
    if pane.screen().await.is_some_and(|screen| is_menu_open(&screen)) {
        pane.send_keys(&["esc"]).await;
        wait_for(pane, |screen| (!is_menu_open(screen)).then_some(())).await;
    }
}

pub(crate) async fn stop_one(pane: &mut impl Pane, agent: &Running) -> Seen {
    let rows = match open(pane).await {
        Ok(rows) => rows,
        Err(outcome) => return Seen::without_commands(outcome),
    };
    let Some(home) = rows.iter().find(|row| row.is_current).cloned() else {
        close_menu(pane).await;
        return Seen::without_commands(AgentStopOutcome::Unreadable);
    };
    let choice = choose(pane, rows, &agent.id).await;
    let seen = match choice {
        Choice::Made => interrupt(pane, agent).await,
        Choice::NotListed => Seen::without_commands(AgentStopOutcome::Gone),
        Choice::Lost => Seen::without_commands(AgentStopOutcome::Unreadable),
    };
    close_menu(pane).await;
    let is_back = choice == Choice::NotListed || home.id == agent.id || go_back(pane, agent, &home).await;
    Seen {
        is_left_on_agent: !is_back,
        ..seen
    }
}

/// 切到它了才按 Esc,而且只按一次。
async fn interrupt(pane: &mut impl Pane, agent: &Running) -> Seen {
    match turn_of(pane, agent).await {
        Some(Turn::Running) => {}
        Some(Turn::Over) => return Seen::without_commands(AgentStopOutcome::Gone),
        Some(Turn::Unclear) | None => return Seen::without_commands(AgentStopOutcome::Unreadable),
    }
    if !pane.send_keys(&["esc"]).await {
        return Seen::without_commands(AgentStopOutcome::NotStopped);
    }
    let is_over = |composer: &Composer| (composer.is_showing(agent) && composer.turn() == Turn::Over).then_some(());
    if wait_for_styled(pane, is_over).await.is_none() {
        return Seen::without_commands(AgentStopOutcome::NotStopped);
    }
    pane.pause().await;
    Seen {
        commands: wait_for_styled(pane, |composer| composer.is_showing(agent).then(|| composer.terminals()))
            .await
            .flatten(),
        ..Seen::without_commands(AgentStopOutcome::Stopped)
    }
}

/// 切到它之後,它這一輪怎麼了。寫回覆時狀態列會暫時不見,所以畫面在 [`WAIT_ATTEMPTS`] 次讀取之間都沒變才算沒有在跑。
async fn turn_of(pane: &mut impl Pane, agent: &Running) -> Option<Turn> {
    let mut last = None;
    let mut unchanged = 0;
    for attempt in 0..2 * WAIT_ATTEMPTS {
        if attempt > 0 {
            pane.pause().await;
        }
        let shown = pane.styled_screen().await.as_deref().and_then(composer);
        let Some(shown) = shown.filter(|composer| composer.is_showing(agent)) else {
            (last, unchanged) = (None, 0);
            continue;
        };
        let turn = shown.turn();
        if turn == Turn::Running {
            return Some(turn);
        }
        unchanged = if last.as_ref() == Some(&shown.above) { unchanged + 1 } else { 1 };
        if unchanged == WAIT_ATTEMPTS {
            return Some(turn);
        }
        last = Some(shown.above);
    }
    None
}

/// 切回原本的那一段,回有沒有確認切回去了:狀態列寫的是那一段,或清單說現在就在那一段。它在等回答時看不到這兩個,不算切回。
/// 畫面剛好在重畫時會失敗,再試一次。
async fn go_back(pane: &mut impl Pane, agent: &Running, home: &Row) -> bool {
    let is_back = |composer: &Composer| composer.is_at(&home.label).then_some(());
    for _ in 0..2 {
        let place = |composer: &Composer| match composer.is_at(&home.label) {
            true => Some(true),
            false => composer.is_showing(agent).then_some(false),
        };
        if wait_for_styled(pane, place).await == Some(true) {
            return true;
        }
        if let Ok(rows) = open(pane).await {
            if rows.iter().any(|row| row.is_current && row.id == home.id) {
                close_menu(pane).await;
                return true;
            }
            if choose(pane, rows, &home.id).await == Choice::Made && wait_for_styled(pane, is_back).await.is_some() {
                return true;
            }
        }
        close_menu(pane).await;
    }
    wait_for_styled(pane, is_back).await.is_some()
}

#[cfg(test)]
mod tests;
