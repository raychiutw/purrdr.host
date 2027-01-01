//! 還沒有人說過話的 Bot 群組:成員的對話已經開好,但 `agent.list` 要等它們有過一輪才列出來。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::Value;

use super::calls::{CallFailure, OrcaCalls};
use super::chats::text;
use super::groups::{Room, rooms_of};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct NewGroup {
    id: String,
    /// 聊天室與各個討論串。
    rooms: Vec<Room>,
    /// 代表這個群組的成員:它用的 Agent 與它的對話。
    pub agent: String,
    pub session_id: String,
}

impl NewGroup {
    pub fn has(&self, session_id: &str) -> bool {
        self.rooms.iter().any(|room| room.has(session_id))
    }

    pub fn room(&self) -> Option<&Room> {
        self.rooms.first()
    }

    fn read(group: &Value, agents: &HashMap<String, String>) -> Option<NewGroup> {
        let members = group["members"].as_array()?.iter();
        let mut members = members.filter_map(|member| Some((agents.get(member["botId"].as_str()?)?, text(member, "sessionId")?)));
        let (agent, session_id) = members.next()?;
        Some(NewGroup {
            id: text(group, "id")?,
            rooms: rooms_of(group),
            agent: agent.clone(),
            session_id,
        })
    }
}

/// 已經知道的對話與群組,用來分辨哪些群組是新的。
#[derive(Debug, Clone, Default)]
pub(super) struct Known {
    /// `agent.list` 列出的對話;群組裡有任何一段,就不是新的。
    pub listed: HashSet<String>,
    /// 先前就當成新的列出來的群組。剛貼出第一句話、成員還沒列出來時,它仍要留著。
    pub new_groups: HashSet<String>,
}

impl Known {
    pub fn of(listed: HashSet<String>, new_groups: &[NewGroup]) -> Self {
        Known {
            listed,
            new_groups: new_groups.iter().map(|group| group.id.clone()).collect(),
        }
    }

    fn is_new(&self, group: &Value) -> bool {
        let was_new = || group["id"].as_str().is_some_and(|id| self.new_groups.contains(id));
        let rooms = rooms_of(group);
        let has_listed_member = self.listed.iter().any(|session| rooms.iter().any(|room| room.has(session)));
        (group["latest"].is_null() || was_new()) && !has_listed_member
    }
}

pub(super) async fn read(calls: &OrcaCalls, known: &Known, timeout: Duration) -> Result<Vec<NewGroup>, CallFailure> {
    let list = calls.call_within("bots.groups.list", Value::Null, timeout).await?;
    let groups = list["groups"].as_array().into_iter().flatten();
    let new: Vec<&Value> = groups.filter(|group| known.is_new(group)).collect();
    if new.is_empty() {
        return Ok(Vec::new());
    }
    let list = calls.call_within("bots.list", Value::Null, timeout).await?;
    let bots = list["bots"].as_array().into_iter().flatten();
    let agents = bots.filter_map(|bot| Some((text(bot, "id")?, text(bot, "agent")?))).collect();
    Ok(new.into_iter().filter_map(|group| NewGroup::read(group, &agents)).collect())
}
