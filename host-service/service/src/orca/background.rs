use serde_json::Value;

use super::actions::latest_page;
use super::calls::OrcaCalls;
use crate::agent_source::BackgroundWork;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Agent,
    Shell,
    Other,
}

/// 一段對話還在跑的背景工作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Background {
    /// 這個版本的 Orca 不回報。
    NotReported,
    /// 這次數不出來。
    Unclear,
    Running(Vec<(String, Kind)>),
}

impl Background {
    pub fn of(page: &Value) -> Self {
        match page.get("backgroundTasks") {
            None => Background::NotReported,
            Some(Value::Null) => Background::Running(Vec::new()),
            Some(tasks) => running(tasks).map_or(Background::Unclear, Background::Running),
        }
    }

    pub fn work(&self) -> Option<BackgroundWork> {
        match self {
            Background::Running(running) => Some(count(running.iter())),
            Background::NotReported | Background::Unclear => None,
        }
    }

    /// 在這裡而不在 `after` 裡的;有一邊數不出來就不知道。
    pub fn gone_from(&self, after: &Background) -> Option<BackgroundWork> {
        let (Background::Running(before), Background::Running(after)) = (self, after) else {
            return None;
        };
        Some(count(before.iter().filter(|(id, _)| after.iter().all(|(left, _)| left != id))))
    }

    /// 之後可能不經狀態事件就變了,要再問。
    pub fn may_change(&self) -> bool {
        match self {
            Background::NotReported => false,
            Background::Unclear => true,
            Background::Running(running) => !running.is_empty(),
        }
    }
}

pub(super) async fn read(calls: &OrcaCalls, session_id: &str) -> Background {
    let page = latest_page(calls, session_id, 1).await;
    page.map_or(Background::Unclear, |page| Background::of(&page))
}

/// `None` 是 Orca 說不完整,或有一個不知道還在不在跑。
fn running(tasks: &Value) -> Option<Vec<(String, Kind)>> {
    if tasks["incomplete"] == true {
        return None;
    }
    let live = tasks["children"].as_array()?.iter().filter(|child| child["membership"] == "live");
    let mut running = Vec::new();
    for child in live {
        let kind = match child["kind"].as_str() {
            Some("agent") => Kind::Agent,
            Some("command") => Kind::Shell,
            _ => Kind::Other,
        };
        match child["state"].as_str() {
            Some("idle" | "done" | "blocked") => {}
            Some("unverifiable") => return None,
            _ => running.push((child["id"].as_str()?.to_owned(), kind)),
        }
    }
    Some(running)
}

fn count<'a>(running: impl Iterator<Item = &'a (String, Kind)>) -> BackgroundWork {
    let mut work = BackgroundWork::default();
    for (_, kind) in running {
        *match kind {
            Kind::Agent => &mut work.agents,
            Kind::Shell => &mut work.shells,
            Kind::Other => &mut work.others,
        } += 1;
    }
    work
}
