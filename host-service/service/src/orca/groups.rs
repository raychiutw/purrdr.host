use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::actions::{refused, turned_away};
use super::calls::{CallFailure, OrcaCalls};
use super::mentions::is_addressed;
use crate::agent_source::{AWAITS_ANSWER, ActFailure, ActResult, Outcome};
use crate::text_format::hex;

const EVERYONE: &str = "everyone";
const GROUP_CHANGED: &str = "groupChangedBeforeSend";
const ALREADY_POSTED: &str = "groupMessageIdReused";
const ATTEMPTS: usize = 2;

const PREAMBLE: &str = "You are responding in the shared group ";
const HISTORY_END: &str = "\n</quoted_room_history>\n\n";
const OWN_WORDS: &str = "Original human instruction (room message ";
const LABEL_END: &str = "):\n";
const MENTIONED: &str = " mentioned you with @";

/// 一個群組,或群組裡的一個討論串。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Room {
    group_id: String,
    thread_id: Option<String>,
    revision: Value,
    pub name: String,
    members: Vec<Member>,
    /// 整個群組的成員數,含在別台電腦上的;Orca 沒說時不知道。
    pub member_count: Option<usize>,
    pub takes_posts: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Member {
    bot_id: String,
    session_id: String,
}

impl Room {
    pub fn has(&self, session_id: &str) -> bool {
        self.members.iter().any(|member| member.session_id == session_id)
    }
}

pub(super) async fn rooms(calls: &OrcaCalls) -> Result<Vec<Room>, CallFailure> {
    let list = calls.call("bots.groups.list", Value::Null).await?;
    Ok(list["groups"].as_array().into_iter().flatten().flat_map(rooms_of).collect())
}

/// 群組的聊天室在最前面,接著是各個討論串。
pub(super) fn rooms_of(group: &Value) -> Vec<Room> {
    let (Some(group_id), Some(name)) = (group["id"].as_str(), group["name"].as_str()) else {
        return Vec::new();
    };
    let remote_members = group["remoteMembers"].as_array().map_or(0, Vec::len);
    let member_count = group["members"].as_array().map(|members| members.len() + remote_members);
    let room = |thread_id: Option<&str>, members: &Value| Room {
        group_id: group_id.to_owned(),
        thread_id: thread_id.map(str::to_owned),
        revision: group["revision"].clone(),
        name: name.to_owned(),
        members: members.as_array().into_iter().flatten().filter_map(Member::read).collect(),
        member_count,
        takes_posts: remote_members == 0,
    };
    let threads = group["threads"].as_array().into_iter().flatten();
    let threads = threads.filter_map(|thread| Some(room(Some(thread["id"].as_str()?), &thread["members"])));
    std::iter::once(room(None, &group["members"])).chain(threads).collect()
}

impl Member {
    fn read(member: &Value) -> Option<Member> {
        Some(Member {
            bot_id: member["botId"].as_str()?.to_owned(),
            session_id: member["sessionId"].as_str()?.to_owned(),
        })
    }
}

/// 在這個成員的群組發言;沒有指名時由這個成員回答。
pub(super) async fn post(calls: &OrcaCalls, session_id: &str, text: &str, images: &[String], key: &str, awaits_answer: impl Fn(&str) -> bool) -> ActResult {
    let message_id = message_id(key);
    let bots = calls.call("bots.list", Value::Null).await.map_err(|_| ActFailure::Unavailable)?;
    for _ in 0..ATTEMPTS {
        let rooms = rooms(calls).await.map_err(|_| ActFailure::Unavailable)?;
        let room = rooms.iter().find(|room| room.has(session_id)).ok_or(ActFailure::Changed)?;
        if !room.takes_posts {
            return Err(ActFailure::Unsupported);
        }
        if room.members.iter().any(|member| awaits_answer(&member.session_id)) {
            return refused(AWAITS_ANSWER);
        }
        let text = addressed(text.trim_end(), room, session_id, &bots).ok_or(ActFailure::Changed)?;
        let mut params = json!({ "groupId": room.group_id, "revision": room.revision, "messageId": message_id, "text": text });
        if !images.is_empty() {
            params["images"] = json!(images);
        }
        if let Some(thread_id) = &room.thread_id {
            params["threadId"] = json!(thread_id);
        }
        match calls.call("bots.groups.send", params).await {
            Ok(result) if result["message"]["id"] == message_id.as_str() => return Ok(Outcome::Accepted),
            Err(CallFailure::NotSent) => return Err(ActFailure::Unavailable),
            Err(CallFailure::Refused(code)) if code == GROUP_CHANGED => {}
            Err(CallFailure::Refused(code)) if turned_away(&code) || is_group_refusal(&code) => return refused(&code),
            Ok(_) | Err(CallFailure::Refused(_) | CallFailure::Disconnected | CallFailure::NoAnswer) => return Ok(Outcome::Unproven),
        }
    }
    Err(ActFailure::Changed)
}

/// 群組的拒絕都在貼上去之前;識別碼用過的是先前已經貼了。
fn is_group_refusal(code: &str) -> bool {
    (code.starts_with("group") || code.starts_with("attachment")) && code != ALREADY_POSTED
}

fn addressed(text: &str, room: &Room, session_id: &str, bots: &Value) -> Option<String> {
    let name = |member: &Member| {
        let bot = bots["bots"].as_array()?.iter().find(|bot| bot["id"] == member.bot_id.as_str())?;
        bot["name"].as_str()
    };
    let names: Vec<&str> = room.members.iter().filter_map(name).chain([EVERYONE]).collect();
    if is_addressed(text, &names) {
        return Some(text.to_owned());
    }
    let own = room.members.iter().find(|member| member.session_id == session_id).and_then(name)?;
    Some(format!("{}{text}", asking(own)))
}

/// 主機加上的指名自成一行,後面多一個空格,讀回來時才分得出不是使用者打的。
fn asking(name: &str) -> String {
    format!("@{name} \n")
}

fn message_id(key: &str) -> String {
    let mut bytes = Sha256::digest(key);
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let id = hex(&bytes);
    format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..32])
}

/// Orca 交給成員的訊息裡,群組說明與紀錄之後的部分。
fn after_history(text: &str) -> Option<&str> {
    Some(text.strip_prefix(PREAMBLE)?.split_once(HISTORY_END)?.1)
}

/// 點名這個成員接話的另一個成員;使用者直接說的是 `None`。
pub(super) fn asked_by(text: &str) -> Option<&str> {
    Some(after_history(text)?.lines().next()?.split_once(MENTIONED)?.0)
}

/// 不是使用者說的、Orca 轉進群組的內容。
pub(super) fn passed_on(text: &str) -> Option<&str> {
    Some(after_history(text)?.split_once(LABEL_END)?.1)
}

/// Orca 交給成員的訊息裡,使用者在群組打的那一段。只貼圖片時 Orca 去掉頭尾空白,主機加的指名剩下 `@名稱`,也不是使用者打的。
pub(super) fn own_words(text: &str, has_images: bool) -> Option<&str> {
    let head = text.strip_prefix(PREAMBLE)?;
    let (_, head) = quoted_name(head)?;
    let (name, _) = quoted_name(head.strip_prefix(" as ")?)?;
    let (_, words) = after_history(text)?.strip_prefix(OWN_WORDS)?.split_once(LABEL_END)?;
    let added = asking(&name);
    if has_images && words == added.trim_end() {
        return Some("");
    }
    Some(words.strip_prefix(added.as_str()).unwrap_or(words))
}

fn quoted_name(text: &str) -> Option<(String, &str)> {
    let mut names = serde_json::Deserializer::from_str(text).into_iter::<String>();
    let name = names.next()?.ok()?;
    Some((name, &text[names.byte_offset()..]))
}
