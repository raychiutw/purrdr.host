//! 不是使用者說的話:Orca 轉交的 Agent 訊息、背景回報,與 Orca 自己開始的工作。Orca 有欄位的只看欄位
//! (寄件者 `from`、來源 `memorySource`),不靠訊息文字猜;沒有欄位的只認 Orca 自己寫的固定開頭。
//! 信封裡的主旨與內文依 Orca 給的欄位範圍(UTF-16)取出。

use std::ops::Range;

use serde_json::Value;

use super::groups;
use crate::claude_transcript::{AgentMessage, AgentMessageDirection, AgentMessagePurpose, TranscriptPart};

const BANNER_START: &str = "──── From: ";
const BANNER_END: &str = " ────";
const SUBJECT: &str = "Subject: ";
const PAYLOAD: &str = "[Payload: ";
const TASK_MARKER: &str = "=== TASK ===";
const ORCA_INSTRUCTIONS: [&str; 9] = [
    "[Orca: ",
    "[Reply: ",
    "[Supported action: ",
    "[Inspection only:",
    "[Use only the supported",
    "[This bounded recovery replay",
    "[For your information:",
    "[This answers your request",
    "[This worker was started for item ",
];

const SENT_REQUEST: &str = "sent-session-request";

const ORCA: &str = "Orca";
/// Orca 自己開始的工作(巡視、整理記憶)給 Agent 的指示,journal 沒有欄位標示。
const BACKGROUND_RUNS: [&str; 2] = ["Look around: find what is waiting on your owner", "Tidy-up: tidy your memory"];
const BACKGROUND_RUN: &str = "Orca started this background run.";

pub(super) struct AgentMail {
    direction: AgentMessageDirection,
    items: Vec<AgentMessage>,
}

impl AgentMail {
    /// `None` 是使用者自己的話,或不是給 Agent 的訊息。
    pub fn of_message(body: &Value) -> Option<AgentMail> {
        if body["role"] != "user" {
            return None;
        }
        let text = text_of(body);
        let items = match Self::sent_by_an_agent(body, &text) {
            Some(items) => items,
            None => vec![told_by_orca(body, &text)?],
        };
        Some(AgentMail {
            direction: AgentMessageDirection::Received,
            items,
        })
    }

    fn sent_by_an_agent(body: &Value, text: &str) -> Option<Vec<AgentMessage>> {
        let from = body["from"].as_object()?;
        let senders = from.get("senders").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let orchestration = from.get("orchestration").unwrap_or(&Value::Null);
        Some(match orchestration["message"].as_str() {
            Some("mail-notice") => mails(text, orchestration, senders).unwrap_or_else(|| delivered(text, senders)),
            Some("task") => vec![AgentMessage {
                name: senders.first().and_then(name),
                subject: None,
                body: task(text),
                purpose: None,
            }],
            _ => without_envelopes(text, senders),
        })
    }

    /// 這段對話啟動別的 Agent、交辦或追加交代的紀錄;名稱是收件者。
    pub fn of_creation(body: &Value) -> Option<AgentMail> {
        let recipient = match body["kind"].as_str()? {
            "agent-start" => &body["worker"],
            "agent-handoff" => &body["agent"],
            _ => return None,
        };
        Some(AgentMail {
            direction: AgentMessageDirection::Sent,
            items: vec![AgentMessage {
                name: name(recipient),
                subject: None,
                body: body["task"].as_str()?.to_owned(),
                purpose: None,
            }],
        })
    }

    /// 這段對話用 `orca orchestration send` 寄給另一個聊天的信;Orca 只記用途、收件者與主旨。有欄位讀不懂就是 `None`。
    pub fn of_sent_request(body: &Value) -> Option<AgentMail> {
        let sent = body["sentSessionRequest"].as_object().filter(|_| body["presentation"] == SENT_REQUEST)?;
        let text = |field: &str| sent.get(field).and_then(Value::as_str);
        let purpose = match text("purpose")? {
            "question" => AgentMessagePurpose::Question,
            "handoff" => AgentMessagePurpose::Handoff,
            _ => return None,
        };
        let recipient = text("recipient").filter(|recipient| !recipient.trim().is_empty())?;
        let subject = text("subject")?;
        Some(AgentMail {
            direction: AgentMessageDirection::Sent,
            items: vec![AgentMessage {
                name: Some(recipient.to_owned()),
                subject: (!subject.trim().is_empty()).then(|| subject.to_owned()),
                body: String::new(),
                purpose: Some(purpose),
            }],
        })
    }

    /// 看得懂的 app 拿 `agentMessages`,其他拿內容相同、沒有信封的 `note`。
    pub fn parts(self, agent_messages: bool) -> Vec<TranscriptPart> {
        if agent_messages {
            return vec![TranscriptPart::AgentMessages {
                direction: self.direction,
                items: self.items,
            }];
        }
        let lines = |item: AgentMessage| {
            let lines = [item.name, item.subject, Some(item.body)].into_iter().flatten();
            lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
        };
        let text = self
            .items
            .into_iter()
            .map(lines)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        (!text.is_empty()).then_some(TranscriptPart::Note { text }).into_iter().collect()
    }
}

/// 沒有寄件者、但也不是使用者說的。使用者打的(`typedBy`)與使用者排定的自動化(`origin`)不算。
fn told_by_orca(body: &Value, text: &str) -> Option<AgentMessage> {
    if body["typedBy"].is_object() || body["origin"].is_string() {
        return None;
    }
    let source = &body["memorySource"];
    if !source.is_null() {
        // 1.4.326 沒錄到這個欄位的樣子:字串或帶 `name` 的物件都讀,讀不到就不帶名稱。
        let name = source.as_str().or_else(|| source["name"].as_str());
        return Some(AgentMessage {
            name: name.map(str::to_owned),
            subject: None,
            body: groups::passed_on(text).unwrap_or(text).to_owned(),
            purpose: None,
        });
    }
    if let Some(member) = groups::asked_by(text) {
        return Some(AgentMessage {
            name: Some(member.to_owned()),
            subject: None,
            body: String::new(),
            purpose: None,
        });
    }
    let (title, _) = text.split_once(BACKGROUND_RUN)?;
    BACKGROUND_RUNS.iter().any(|start| title.starts_with(start)).then(|| AgentMessage {
        name: Some(ORCA.to_owned()),
        subject: Some(title.trim().to_owned()),
        body: String::new(),
        purpose: None,
    })
}

fn text_of(body: &Value) -> String {
    let blocks = body["blocks"].as_array().into_iter().flatten();
    let texts = blocks.filter(|block| block["type"] == "text").filter_map(|block| block["text"].as_str());
    texts.collect::<Vec<_>>().join("\n")
}

/// 每封信依欄位範圍取主旨與內文;任何一個範圍缺漏或對不上就整則 `None`。
fn mails(text: &str, orchestration: &Value, senders: &[Value]) -> Option<Vec<AgentMessage>> {
    let mut read_up_to = 0;
    let mut field = |range: &Value| {
        let (start, end) = (range[0].as_u64()?, range[1].as_u64()?);
        if start < read_up_to || end < start {
            return None;
        }
        read_up_to = end;
        text.get(bytes(text, start..end)?)
    };
    let sent = orchestration["messages"].as_array().filter(|sent| !sent.is_empty())?;
    sent.iter()
        .map(|mail| {
            let content = &mail["content"];
            let subject = field(&content["subject"])?;
            let body = match &content["body"] {
                Value::Null => "",
                range => field(range)?,
            };
            if !content["payload"].is_null() {
                field(&content["payload"])?;
            }
            Some(AgentMessage {
                name: sender(senders, mail).and_then(name),
                subject: Some(subject.to_owned()),
                body: body.to_owned(),
                purpose: None,
            })
        })
        .collect()
}

/// UTF-16 範圍換成位元組範圍;超出全文或切在代理對中間是 `None`。
fn bytes(text: &str, range: Range<u64>) -> Option<Range<usize>> {
    let mut units = 0;
    let boundaries = text.chars().map(|character| (character.len_utf16(), character.len_utf8()));
    let (mut at, mut start) = (0, None);
    for (width, length) in boundaries.chain([(0, 0)]) {
        if units == range.start {
            start = Some(at);
        }
        if units == range.end {
            return Some(start?..at);
        }
        units += width as u64;
        at += length;
    }
    None
}

/// 同一個位址有好幾個寄件者時看 `senderIndex`,沒有或對不上就取第一個。
fn sender<'a>(senders: &'a [Value], mail: &Value) -> Option<&'a Value> {
    let at_address = |sender: &&Value| sender["party"]["address"] == mail["from"];
    let indexed = mail["senderIndex"].as_u64().and_then(|index| senders.get(usize::try_from(index).ok()?));
    indexed.filter(at_address).or_else(|| senders.iter().find(at_address))
}

fn name(sender: &Value) -> Option<String> {
    sender["name"].as_str().filter(|name| !name.trim().is_empty()).map(str::to_owned)
}

/// 欄位範圍用不上的信。沒有信封時 Orca 只告訴 Agent 有信、要用什麼指令去看:除了是誰寄的,沒有別的可以說。
fn delivered(text: &str, senders: &[Value]) -> Vec<AgentMessage> {
    if text.lines().any(is_banner) {
        return without_envelopes(text, senders);
    }
    let unknown = |name| AgentMessage {
        name,
        subject: None,
        body: String::new(),
        purpose: None,
    };
    match senders {
        [] => vec![unknown(None)],
        senders => senders.iter().map(|sender| unknown(name(sender))).collect(),
    }
}

fn is_banner(line: &str) -> bool {
    line.starts_with(BANNER_START) && line.ends_with(BANNER_END)
}

/// 欄位範圍用不上時:一個信封一項,拿掉分隔線、任務代碼與回覆指令;沒有信封就整段是內文。
fn without_envelopes(text: &str, senders: &[Value]) -> Vec<AgentMessage> {
    let mut envelopes: Vec<(Option<&str>, Vec<&str>)> = vec![(None, Vec::new())];
    for line in text.lines() {
        if is_banner(line) {
            envelopes.push((Some(line), Vec::new()));
        } else if let Some((_, lines)) = envelopes.last_mut() {
            lines.push(line);
        }
    }
    if envelopes.len() > 1 && envelopes[0].1.iter().all(|line| line.trim().is_empty() || is_orca_instruction(line)) {
        envelopes.remove(0);
    }
    envelopes
        .into_iter()
        .map(|(banner, lines)| {
            let mut lines = lines.into_iter().peekable();
            let subject = banner
                .and_then(|_| lines.next_if(|line| line.starts_with(SUBJECT)))
                .map(|line| line[SUBJECT.len()..].to_owned());
            let kept: Vec<&str> = match banner {
                Some(_) => lines
                    .take_while(|line| !line.starts_with(PAYLOAD))
                    .filter(|line| !is_orca_instruction(line) && !is_separator(line))
                    .collect(),
                None => lines.collect(),
            };
            let named = |sender: &&Value| {
                let address = sender["party"]["address"].as_str().unwrap_or_default();
                banner.is_some_and(|banner| banner.contains(&format!("({address})")) || banner.contains(&format!("From: {address} ")))
            };
            let only = || senders.first().filter(|_| senders.len() == 1);
            AgentMessage {
                name: senders.iter().find(named).or_else(only).and_then(name),
                subject,
                body: kept.join("\n").trim().to_owned(),
                purpose: None,
            }
        })
        .collect()
}

fn is_separator(line: &str) -> bool {
    line.len() > 3 && line.chars().all(|character| character == '─')
}

/// Orca 寫給收件 Agent 的指示行(整行在中括號裡)。
fn is_orca_instruction(line: &str) -> bool {
    line.starts_with('[') && line.ends_with(']') && (line.contains(" orchestration ") || ORCA_INSTRUCTIONS.iter().any(|start| line.starts_with(start)))
}

/// 交辦的任務內容。Orca 的指示(含任務代碼與回覆指令)在任務標記之前;找不到標記時分不出哪些是任務,內容是空的。
fn task(text: &str) -> String {
    let mut lines = text.lines();
    if lines.any(|line| line == TASK_MARKER) {
        let task = lines.take_while(|line| !line.starts_with("</pasted_content"));
        return task.collect::<Vec<_>>().join("\n").trim().to_owned();
    }
    String::new()
}
