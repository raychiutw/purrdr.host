use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::actions::{refused, turned_away};
use super::calls::{CallFailure, OrcaCalls};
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

/// 一個群組,或群組裡的一個討論串。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Room {
    group_id: String,
    thread_id: Option<String>,
    revision: Value,
    pub name: String,
    members: Vec<Member>,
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

fn rooms_of(group: &Value) -> Vec<Room> {
    let (Some(group_id), Some(name)) = (group["id"].as_str(), group["name"].as_str()) else {
        return Vec::new();
    };
    let has_remote_members = group["remoteMembers"].as_array().is_some_and(|members| !members.is_empty());
    let room = |thread_id: Option<&str>, members: &Value| Room {
        group_id: group_id.to_owned(),
        thread_id: thread_id.map(str::to_owned),
        revision: group["revision"].clone(),
        name: name.to_owned(),
        members: members.as_array().into_iter().flatten().filter_map(Member::read).collect(),
        takes_posts: !has_remote_members,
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
pub(super) async fn post(calls: &OrcaCalls, session_id: &str, text: &str, key: &str, awaits_answer: impl Fn(&str) -> bool) -> ActResult {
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
    code.starts_with("group") && code != ALREADY_POSTED
}

fn addressed(text: &str, room: &Room, session_id: &str, bots: &Value) -> Option<String> {
    let name = |member: &Member| {
        let bot = bots["bots"].as_array()?.iter().find(|bot| bot["id"] == member.bot_id.as_str())?;
        bot["name"].as_str()
    };
    let names = room.members.iter().filter_map(name).chain([EVERYONE]);
    if names.into_iter().any(|name| mentions(text, name)) {
        return Some(text.to_owned());
    }
    let own = room.members.iter().find(|member| member.session_id == session_id).and_then(name)?;
    Some(format!("{}{text}", asking(own)))
}

/// 主機加上的指名自成一行,讀回來時才分得出不是使用者打的。
fn asking(name: &str) -> String {
    format!("@{name}\n")
}

/// 照 Orca 認指名的規則;程式碼、引用與引號裡的不算。
fn mentions(text: &str, name: &str) -> bool {
    let mut is_in_fence = false;
    text.lines().any(|line| {
        let start = line.trim_start();
        if start.starts_with("```") || start.starts_with("~~~") {
            is_in_fence = !is_in_fence;
            return false;
        }
        !is_in_fence && !start.starts_with('>') && names_in(&without_quotes(line), name)
    })
}

fn names_in(line: &str, name: &str) -> bool {
    line.match_indices('@').any(|(at, _)| {
        let is_start = line[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric() && !"_.@/=#".contains(before));
        let after = &line[at + 1..];
        let is_named = after.get(..name.len()).is_some_and(|word| word.to_lowercase() == name.to_lowercase());
        is_start && is_named && ends_a_name(&after[name.len()..])
    })
}

fn ends_a_name(rest: &str) -> bool {
    let mut rest = rest.chars();
    match rest.next() {
        None => true,
        Some('.') => rest.next().is_none_or(char::is_whitespace),
        Some(next) => next.is_whitespace() || ",:;!?)，、。：；！？）".contains(next) || is_east_asian(next),
    }
}

fn is_east_asian(character: char) -> bool {
    matches!(character, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

fn without_quotes(line: &str) -> String {
    let mut shown = String::new();
    let mut rest = line;
    while let Some(open) = rest.find(['`', '"', '“']) {
        let quote = rest[open..].chars().next().unwrap_or_default();
        let inside = &rest[open + quote.len_utf8()..];
        let end = if quote == '“' { '”' } else { quote };
        shown.push_str(&rest[..open]);
        shown.push(' ');
        rest = match inside.find(end) {
            Some(close) => &inside[close + end.len_utf8()..],
            None => inside,
        };
    }
    shown + rest
}

fn message_id(key: &str) -> String {
    let mut bytes = Sha256::digest(key);
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let id = hex(&bytes);
    format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..32])
}

/// Orca 交給成員的訊息裡,使用者在群組打的那一段。
pub(super) fn own_words(text: &str) -> Option<&str> {
    let head = text.strip_prefix(PREAMBLE)?;
    let (_, head) = quoted_name(head)?;
    let (name, head) = quoted_name(head.strip_prefix(" as ")?)?;
    let (_, after) = head.split_once(HISTORY_END)?;
    let (handoff, words) = after.split_once(OWN_WORDS)?;
    let (_, words) = words.split_once(LABEL_END)?;
    (handoff.is_empty() || handoff.ends_with("\n\n")).then(|| words.strip_prefix(asking(&name).as_str()).unwrap_or(words))
}

fn quoted_name(text: &str) -> Option<(String, &str)> {
    let mut names = serde_json::Deserializer::from_str(text).into_iter::<String>();
    let name = names.next()?.ok()?;
    Some((name, &text[names.byte_offset()..]))
}
