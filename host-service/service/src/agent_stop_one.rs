//! 在 Claude Code 自己的背景工作清單(`/tasks`)裡只停一個子 Agent 或 workflow(實測見 ADR-0037)。
//!
//! 清單會自己變:停了或結束一個,游標就落在下一個。所以不在清單上停,先打開那一個的詳細頁——它固定在同一個子 Agent 上,
//! 結束了也不會換成別的——確認標題與種類都對才按 `x`。不管結果如何都關掉清單,回到原本的畫面。
//!
//! 只在輸入框是空的時候打 `/tasks`(`agent_controls_switch::send_command`),使用者打到一半的字不會動到。

use crate::agent_controls_switch::{WAIT_ATTEMPTS, send_command, wait_for};
use crate::agent_pane::Pane;
use crate::claude_composer::{self, is_rule};
use crate::protocol::{AgentStopOutcome, AgentSwitchReason};
use crate::screen_agents::{clean_lines, indented_lines};

const COMMAND: &str = "/tasks";
/// 清單比畫面長時一次往下一頁;夠看完幾百個。
const MAXIMUM_STEPS: usize = 40;

/// 在畫面上認要停的那一個要看的東西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Agent { name: String, kind: String },
    Workflow { name: String },
}

/// 只停一個之後,畫面上看到的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seen {
    pub outcome: AgentStopOutcome,
    /// 停掉的那一個留下、還在跑的背景指令數;畫面上看不出來時是空的。
    pub commands: Option<i64>,
    /// 沒能切回原本的對話,畫面還停在那一個的。
    pub is_left_on_agent: bool,
}

impl Seen {
    pub fn without_commands(outcome: AgentStopOutcome) -> Self {
        Seen {
            outcome,
            commands: None,
            is_left_on_agent: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    name: String,
    has_cursor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Panel {
    List {
        rows: Vec<Row>,
        has_more: bool,
    },
    Detail {
        title: String,
        about: String,
        can_stop: bool,
    },
    Workflow {
        title: String,
        state: String,
        can_stop: bool,
        goes_back: bool,
    },
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `shown`(可能以 `…` 截斷)是不是 `name`。
pub(crate) fn is_shown_as(shown: &str, name: &str) -> bool {
    let (shown, name) = (words(shown), words(name));
    match shown.strip_suffix('…') {
        Some(start) if !start.is_empty() => name.starts_with(start.trim_end()),
        _ => shown == name,
    }
}

/// 最下面的面板那一段。全螢幕版面以 `▔` 開始、佔到畫面底,沒有輸入框;傳統版面以 `─` 開始,下面仍有輸入框,主回合閒著時沒有。
struct Section {
    lines: Vec<String>,
    /// 看得到上緣;比畫面高時看不到。
    has_top: bool,
    /// 輸入框下面的頁尾;沒有輸入框時是空的。
    footer: Vec<String>,
}

impl Section {
    fn of(screen: &str) -> Self {
        let indented = indented_lines(screen);
        let composer = claude_composer::rows(&indented);
        let above = &indented[..composer.map_or(indented.len(), |(top, _)| top)];
        let is_overline = |line: &String| line.chars().count() >= 10 && line.chars().all(|character| character == '▔');
        let last_rule = || above.iter().rposition(|line| is_rule(line));
        let top = match composer {
            Some(_) => last_rule(),
            None => above.iter().rposition(is_overline).or_else(last_rule),
        };
        Section {
            lines: clean_lines(screen)[top.map_or(0, |top| top + 1)..above.len()].to_vec(),
            has_top: top.is_some(),
            footer: composer.map_or_else(Vec::new, |(_, bottom)| indented[bottom + 1..].to_vec()),
        }
    }

    /// 最後一段(窄畫面會折行)的操作提示,小寫。
    fn hints(&self) -> Vec<String> {
        let last: Vec<&str> = self
            .lines
            .iter()
            .rev()
            .map(String::as_str)
            .skip_while(|line| line.is_empty())
            .take_while(|line| !line.is_empty() && !line.starts_with(['│', '╰']))
            .collect();
        let joined = last.into_iter().rev().collect::<Vec<_>>().join(" ").to_lowercase();
        joined.split('·').map(|hint| hint.trim().to_owned()).collect()
    }
}

/// 清單或詳細頁還開著。主回合在跑而頁尾寫著 Esc 會中斷它時,一定沒有開著。只看操作提示與頁尾:對話裡也可能提到同樣的字。
fn is_open(screen: &str) -> bool {
    let section = Section::of(screen);
    let interrupts = section.footer.iter().any(|line| line.contains("esc to interrupt"));
    let hints = section.hints();
    !interrupts && (hints.iter().any(|hint| hint == "esc to close") || goes_back(&hints))
}

fn is_workflow(hints: &[String]) -> bool {
    hints.iter().any(|hint| hint == "x to stop workflow" || hint == "s to save")
}

/// workflow 的詳細頁,Esc 先回清單。
fn goes_back(hints: &[String]) -> bool {
    is_workflow(hints) && hints.iter().any(|hint| hint == "esc to go back")
}

/// 有面板開著,打的字會被它收走。
fn has_panel(screen: &str) -> bool {
    let hints = Section::of(screen).hints();
    hints.iter().any(|hint| hint.starts_with("esc to ") && !hint.starts_with("esc to interrupt"))
}

fn panel(screen: &str) -> Option<Panel> {
    let section = Section::of(screen);
    if !section.has_top || !is_open(screen) {
        return None;
    }
    let hints = section.hints();
    let lines = section.lines;
    let mut shown = lines.iter().filter(|line| !line.is_empty());
    let title = shown.next()?;
    if hints.iter().any(|hint| hint == "← to go back") {
        return Some(Panel::Detail {
            title: title.clone(),
            about: shown.next()?.clone(),
            can_stop: hints.iter().any(|hint| hint == "x to stop"),
        });
    }
    if is_workflow(&hints) {
        let about = shown.next()?;
        return Some(Panel::Workflow {
            title: title.clone(),
            state: about.rsplit(" · ").next().unwrap_or_default().to_owned(),
            can_stop: hints.iter().any(|hint| hint == "x to stop workflow"),
            goes_back: goes_back(&hints),
        });
    }
    if title != "Background" {
        return None;
    }
    Some(Panel::List {
        rows: lines.iter().filter_map(|line| row(line)).collect(),
        has_more: lines.iter().any(|line| line.starts_with('↓') && line.ends_with("more")),
    })
}

/// `[❯ ]⏺ <名稱>   running · …` 與游標停得到的 `Earlier in this session (N)`。
fn row(line: &str) -> Option<Row> {
    let (has_cursor, rest) = match line.strip_prefix('❯') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, line),
    };
    let name = match rest.strip_prefix('⏺') {
        Some(named) => named.trim().rsplit_once("   ")?.0,
        None if rest.starts_with("Earlier in this session") => "",
        None => return None,
    };
    Some(Row {
        name: name.to_owned(),
        has_cursor,
    })
}

impl Target {
    pub fn agent(name: &str, kind: &str) -> Self {
        Target::Agent {
            name: name.to_owned(),
            kind: kind.to_owned(),
        }
    }

    pub fn workflow(name: &str) -> Self {
        Target::Workflow { name: name.to_owned() }
    }

    fn name(&self) -> &str {
        match self {
            Target::Agent { name, .. } | Target::Workflow { name } => name,
        }
    }

    fn is_named(&self, row: &Row) -> bool {
        !row.name.is_empty() && is_shown_as(&row.name, self.name())
    }

    /// 停之前的最後確認:截斷的標題可能是另一個開頭相同的,不算。
    fn is_titled(&self, title: &str) -> bool {
        words(title) == words(self.name())
    }
}

pub(crate) async fn stop_one(pane: &mut impl Pane, target: &Target) -> AgentStopOutcome {
    if pane.screen().await.is_none_or(|screen| has_panel(&screen)) {
        return AgentStopOutcome::Unreadable;
    }
    if let Err(report) = send_command(pane, COMMAND).await {
        return match report.reason {
            Some(AgentSwitchReason::InputNotEmpty) => AgentStopOutcome::InputNotEmpty,
            _ => AgentStopOutcome::Unreadable,
        };
    }
    let outcome = find_and_stop(pane, target).await;
    close(pane).await;
    outcome
}

async fn find_and_stop(pane: &mut impl Pane, target: &Target) -> AgentStopOutcome {
    let Some(mut shown) = wait_for(pane, panel).await else {
        return AgentStopOutcome::Unreadable;
    };
    let mut has_looked = false;
    for _ in 0..MAXIMUM_STEPS {
        let next = match (&shown, target) {
            (Panel::Detail { title, about, can_stop }, Target::Agent { kind, .. }) if target.is_titled(title) => {
                return match about.split(" · ").position(|part| part == kind) {
                    Some(0) if *can_stop => press_stop(pane, target).await,
                    Some(1..) if !can_stop => AgentStopOutcome::Gone,
                    _ => AgentStopOutcome::Unreadable,
                };
            }
            (Panel::Detail { title, .. }, _) if is_shown_as(title, target.name()) => return AgentStopOutcome::Unreadable,
            (Panel::Detail { .. }, _) => {
                has_looked = true;
                press(pane, &["left"], |next| matches!(next, Panel::List { .. })).await
            }
            (Panel::Workflow { title, can_stop, .. }, Target::Workflow { .. }) if target.is_titled(title) => {
                return if *can_stop { press_stop(pane, target).await } else { AgentStopOutcome::Gone };
            }
            (Panel::Workflow { title, .. }, Target::Workflow { name }) if is_shown_as(title, name) => return AgentStopOutcome::Unreadable,
            (Panel::Workflow { goes_back: false, .. }, _) => return AgentStopOutcome::Gone,
            (Panel::Workflow { .. }, _) => {
                has_looked = true;
                press(pane, &["esc"], |next| matches!(next, Panel::List { .. })).await
            }
            (Panel::List { rows, has_more }, _) => {
                let Some(cursor) = rows.iter().position(|row| row.has_cursor) else {
                    return AgentStopOutcome::Unreadable;
                };
                if rows.iter().filter(|row| words(&row.name) == words(target.name())).count() > 1 {
                    return AgentStopOutcome::Ambiguous;
                }
                let start = if has_looked { cursor + 1 } else { cursor };
                let found = rows.iter().skip(start).position(|row| target.is_named(row)).map(|offset| start + offset);
                match found {
                    Some(found) if found == cursor => press(pane, &["enter"], |next| !matches!(next, Panel::List { .. })).await,
                    Some(found) => {
                        has_looked = false;
                        let on_target =
                            |next: &Panel| matches!(next, Panel::List { rows, .. } if rows.iter().any(|row| row.has_cursor && target.is_named(row)));
                        press(pane, &vec!["down"; found - cursor], on_target).await
                    }
                    None if *has_more => {
                        has_looked = false;
                        press(pane, &vec!["down"; rows.len() - cursor], |next| *next != shown).await
                    }
                    None if !has_looked && rows[..cursor].iter().any(|row| target.is_named(row)) => return AgentStopOutcome::Unreadable,
                    None => return AgentStopOutcome::Gone,
                }
            }
        };
        match next {
            Some(next) => shown = next,
            None => return AgentStopOutcome::Unreadable,
        }
    }
    AgentStopOutcome::Unreadable
}

async fn press(pane: &mut impl Pane, keys: &[&str], arrived: impl Fn(&Panel) -> bool) -> Option<Panel> {
    if !pane.send_keys(keys).await {
        return None;
    }
    wait_for(pane, |screen| panel(screen).filter(&arrived)).await
}

/// 詳細頁確認過是它。離開詳細頁就是停了;子 Agent 留在詳細頁而且不能停了,是剛好自己結束。workflow 停了也留在詳細頁,看它寫的狀態。
async fn press_stop(pane: &mut impl Pane, target: &Target) -> AgentStopOutcome {
    if !pane.send_keys(&["x"]).await {
        return AgentStopOutcome::NotStopped;
    }
    let ended = |screen: &str| match panel(screen) {
        Some(Panel::Detail { can_stop: true, .. }) => None,
        Some(Panel::Detail { .. }) => Some(AgentStopOutcome::Gone),
        Some(Panel::Workflow { can_stop: false, state, .. }) => match state.as_str() {
            "stopped" => Some(AgentStopOutcome::Stopped),
            "done" => Some(AgentStopOutcome::Gone),
            _ => None,
        },
        Some(Panel::Workflow { .. }) => None,
        Some(Panel::List { rows, has_more }) => (!has_more && !rows.iter().any(|row| target.is_named(row))).then_some(AgentStopOutcome::Stopped),
        None => (!is_open(screen) && is_empty_composer(screen)).then_some(AgentStopOutcome::Stopped),
    };
    wait_for(pane, ended).await.unwrap_or(AgentStopOutcome::NotStopped)
}

fn is_empty_composer(screen: &str) -> bool {
    claude_composer::content(screen).is_some_and(|content| content.is_empty())
}

/// 關掉清單;在 workflow 的詳細頁時先回清單。主回合在跑時多按一次 Esc 會中斷它,所以只在認得出還開著時按,而且等夠久才對同一個畫面再按一次。
async fn close(pane: &mut impl Pane) {
    let mut chances = 2;
    let mut may_go_back = true;
    while chances > 0 {
        let settled = wait_for(pane, |screen| (is_open(screen) || is_empty_composer(screen)).then(|| screen.to_owned())).await;
        let Some(open) = settled.filter(|screen| is_open(screen)) else {
            return;
        };
        let is_detail = goes_back(&Section::of(&open).hints());
        if !pane.send_keys(&["esc"]).await {
            return;
        }
        if is_detail && may_go_back {
            may_go_back = false;
        } else {
            chances -= 1;
        }
        for _ in 0..WAIT_ATTEMPTS {
            pane.pause().await;
            let Some(screen) = pane.screen().await else { continue };
            if !is_open(&screen) {
                return;
            }
            if is_detail && !goes_back(&Section::of(&screen).hints()) {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests;
