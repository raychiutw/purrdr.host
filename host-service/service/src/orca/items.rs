//! Bot「需要你」項目上的問題(raychiutw/purrdr.host#627)。轉成一般的提問,答案是項目上的一則回覆。
//! 回覆的寫法照 Orca 1.4.329:單一題就是選項名稱或自己的話,多題一題一行「題目 → 答案」。

use std::collections::HashSet;
use std::time::SystemTime;

use serde_json::{Value, json};

use super::calls::{CallFailure, OrcaCalls};
use crate::agent_source::{
    ASIDE_REQUEST_PREFIX, ActFailure, ActResult, Answer, Outcome, QuestionReply, RequestContent, RequestEnd, SourceQuestion, SourceQuestionOption,
    SourceRequest,
};
use crate::running_service::unix_millis;
use crate::text_format::hex;

/// Orca 一個項目最多問幾題(`BOT_ITEM_ASK_LIMITS.questions`)。
const MAX_QUESTIONS: usize = 5;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const DOES_NOT_FIT: &str = "the answer does not fit this request";

/// 一個 Bot 還沒回答的項目提問:(擁有它的對話, 提問)。
pub(super) type Asked = Vec<(String, SourceRequest)>;

pub(super) fn is_item(request: &str) -> bool {
    request.starts_with(ASIDE_REQUEST_PREFIX)
}

/// 讀 `bot` 的「需要你」項目。
pub(super) async fn open(calls: &OrcaCalls, bot: &str, limit: std::time::Duration) -> Result<Asked, CallFailure> {
    let params = json!({ "botId": bot, "needsYouOnly": true, "summary": true });
    let list = calls.call_within("bots.items.owner.list", params, limit).await?;
    let items = list["items"].as_array().ok_or(CallFailure::NoAnswer)?;
    let now = unix_millis(SystemTime::now());
    Ok(items.iter().filter_map(|item| asked(bot, item, now)).collect())
}

fn is_snoozed(item: &Value, now: u64) -> bool {
    item["snoozedUntil"].as_u64().is_some_and(|until| until > now)
}

fn asked(bot: &str, item: &Value, now: u64) -> Option<(String, SourceRequest)> {
    if item["status"] != "needs_you" || is_snoozed(item, now) {
        return None;
    }
    let (uid, chat) = (text(&item["uid"])?, text(&item["chat"]["id"])?);
    let question = &item["question"];
    let event = text(&question["eventId"])?;
    let decisions = question["decisions"].as_array()?;
    let header = text(&item["title"]).map(|title| match item["number"].as_u64() {
        Some(number) => format!("#{number} {title}"),
        None => title.to_owned(),
    });
    let questions = decisions.iter().zip(1..).map(|(decision, number)| shown(number, header.clone(), decision));
    let questions = questions.collect::<Option<Vec<_>>>()?;
    let prompts: HashSet<&str> = questions.iter().map(|question| question.question.as_str()).collect();
    if !(1..=MAX_QUESTIONS).contains(&questions.len()) || prompts.len() != questions.len() {
        return None;
    }
    let request = SourceRequest {
        key: format!("{ASIDE_REQUEST_PREFIX}{bot}:{uid}:{event}"),
        revision: questions.len().to_string(),
        content: RequestContent::Question { questions },
    };
    Some((chat.to_owned(), request))
}

fn shown(number: usize, header: Option<String>, decision: &Value) -> Option<SourceQuestion> {
    let mut labels = HashSet::new();
    let options = decision["replies"].as_array().map_or(&[][..], Vec::as_slice).iter().map(|reply| {
        let label = text(&reply["label"]).filter(|label| labels.insert(*label))?;
        Some(SourceQuestionOption {
            id: label.to_owned(),
            label: label.to_owned(),
            description: text(&reply["detail"]).map(str::to_owned),
            preview: None,
            recommended: reply["recommended"] == true,
        })
    });
    Some(SourceQuestion {
        id: format!("q{number}"),
        question: text(&decision["question"])?.to_owned(),
        header,
        options: options.collect::<Option<_>>()?,
        multi_select: decision["multi"] == true,
        allow_other: true,
    })
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

struct Key<'a> {
    bot: &'a str,
    item: &'a str,
    event: &'a str,
}

fn parts(request: &str) -> Option<Key<'_>> {
    let (bot, rest) = request.strip_prefix(ASIDE_REQUEST_PREFIX)?.split_once(':')?;
    let (item, event) = rest.rsplit_once(':')?;
    Some(Key { bot, item, event })
}

/// 送出回覆。結果不明時不重送;`dedupes` 是 Orca 認得 `requestId`。
pub(super) async fn answer(calls: &OrcaCalls, request: &str, revision: &str, answer: &Answer, key: &str, dedupes: bool) -> ActResult {
    let id = parts(request).ok_or(ActFailure::Changed)?;
    let now_open = open(calls, id.bot, super::calls::CALL_TIMEOUT).await.map_err(|_| ActFailure::Unavailable)?;
    let Some((_, now_asked)) = now_open.iter().find(|(_, asked)| asked.key == request) else {
        return Err(match request_end(calls, request).await {
            Some(RequestEnd::AnsweredElsewhere | RequestEnd::AnsweredHere) => ActFailure::AnsweredElsewhere(None),
            // 不回 `Gone`:那會讓主機記成已結束,延後的項目回來後同一題就開不出來。
            Some(RequestEnd::Gone) | None => ActFailure::Changed,
        });
    };
    if now_asked.revision != revision {
        return Err(ActFailure::Changed);
    }
    let text = written(&now_asked.content, answer).ok_or_else(|| ActFailure::Refused(DOES_NOT_FIT.to_owned()))?;
    let mut params = json!({ "botId": id.bot, "item": id.item, "text": text, "questionId": id.event });
    if dedupes {
        params["requestId"] = json!(hex(&<sha2::Sha256 as sha2::Digest>::digest(key)[..16]));
    }
    match calls.call("bots.items.owner.comment", params).await {
        Ok(result) if result["eventId"].is_string() => Ok(Outcome::Confirmed),
        Ok(_) => Ok(Outcome::Accepted),
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) => match code.as_str() {
            "item_changed" => Err(ActFailure::Changed),
            "item_closed" | "not_found" => Err(ActFailure::Gone),
            "method_not_found" | "method_not_supported" | "invalid_argument" | "unauthorized" => Err(ActFailure::Refused(code)),
            _ => Ok(Outcome::Unproven),
        },
        Err(CallFailure::Disconnected | CallFailure::NoAnswer) => Ok(Outcome::Unproven),
    }
}

/// 不在「需要你」清單上的提問是怎麼結束的;還開著或讀不到是 `None`。
pub(super) async fn request_end(calls: &OrcaCalls, request: &str) -> Option<RequestEnd> {
    let id = parts(request)?;
    let params = json!({ "botId": id.bot, "item": id.item, "after": id.event });
    let shown = calls.call("bots.items.owner.show", params).await.ok()?;
    let item = &shown["item"];
    let closed = matches!(item["status"].as_str(), Some("done" | "canceled")) || is_snoozed(item, unix_millis(SystemTime::now()));
    let replaced = item["question"]["eventId"].as_str().is_some_and(|event| event != id.event);
    if closed || replaced {
        return Some(RequestEnd::Gone);
    }
    if item["status"] == "needs_you" {
        return None;
    }
    let mut events = shown["events"].as_array().into_iter().flatten();
    let replied = events.any(|event| event["kind"] == "commented" && event["actor"]["kind"] == "owner");
    Some(if replied { RequestEnd::AnsweredElsewhere } else { RequestEnd::Gone })
}

fn written(asked: &RequestContent, answer: &Answer) -> Option<String> {
    let (RequestContent::Question { questions }, Answer::Questions(replies)) = (asked, answer) else {
        return None;
    };
    let words = questions
        .iter()
        .map(|question| words_of(question, replies.iter().find(|reply| reply.question == question.id)?))
        .collect::<Option<Vec<_>>>()?;
    let written = match words.as_slice() {
        [only] => only.clone(),
        several => {
            let heads: Vec<String> = questions.iter().map(|question| format!("{} →", question_line(&question.question))).collect();
            let lines = heads.iter().zip(several).map(|(head, words)| {
                let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut separator = " ".to_owned();
                // 另一題的開頭比這題長又剛好對得上時,多一個空格讓它對不上。
                while heads
                    .iter()
                    .any(|other| other.len() > head.len() && format!("{head}{separator}{words}").starts_with(other.as_str()))
                {
                    separator.push(' ');
                }
                format!("{head}{separator}{words}")
            });
            lines.collect::<Vec<_>>().join("\n")
        }
    };
    (written.len() <= MAX_TEXT_BYTES).then_some(written)
}

/// 一題的答案:選到的選項照 Agent 給的順序,自己的話接在後面。
fn words_of(question: &SourceQuestion, reply: &QuestionReply) -> Option<String> {
    if reply.options.iter().any(|id| question.options.iter().all(|option| option.id != *id)) {
        return None;
    }
    let chosen = question.options.iter().filter(|option| reply.options.contains(&option.id));
    let chosen = chosen.map(|option| option.label.as_str()).chain(reply.text.as_deref());
    Some(chosen.collect::<Vec<_>>().join(", ")).filter(|words| !words.is_empty())
}

/// Orca 用來認「哪一題」的題目第一行,照它的 `botItemQuestionLine`:拿掉 Markdown 記號的第一個有字的行。
fn question_line(question: &str) -> String {
    question.split('\n').map(plain_line).find(|line| !line.is_empty()).unwrap_or_default()
}

fn plain_line(line: &str) -> String {
    let mut spans: Vec<String> = Vec::new();
    let mut unmarked = String::new();
    let line = line.replace(['\u{1}', '\u{2}'], "");
    let mut parts = line.split('`');
    unmarked.push_str(parts.next().unwrap_or_default());
    while let Some(code) = parts.next() {
        let Some(after) = parts.next() else {
            unmarked.push('`');
            unmarked.push_str(code);
            break;
        };
        unmarked.push_str(&format!("\u{1}{}\u{2}", spans.len()));
        spans.push(code.to_owned());
        unmarked.push_str(after);
    }
    let plain = without_single_emphasis(&without_bold(&without_links(without_marker(unmarked.trim()))));
    let restored = spans
        .iter()
        .enumerate()
        .fold(plain, |plain, (index, code)| plain.replace(&format!("\u{1}{index}\u{2}"), code));
    restored.trim().to_owned()
}

/// 行首的 `#`、`>`、清單記號;後面要有空白或就是整行。
fn without_marker(line: &str) -> &str {
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let length = match line.as_bytes().first() {
        Some(b'#') if hashes <= 6 => hashes,
        Some(b'>' | b'-' | b'*' | b'+') => 1,
        Some(b'0'..=b'9') if matches!(line.as_bytes().get(digits), Some(b'.' | b')')) => digits + 1,
        _ => return line,
    };
    let rest = &line[length..];
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        rest.trim_start()
    } else {
        line
    }
}

/// `[字](網址)` 與 `![字](網址)` 只留字。
fn without_links(line: &str) -> String {
    let mut kept = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let link = rest[open + 1..].split_once(']').and_then(|(label, after)| {
            let (_, after) = after.strip_prefix('(')?.split_once(')')?;
            Some((label, after))
        });
        match link {
            Some((label, after)) => {
                let before = &rest[..open];
                kept.push_str(before.strip_suffix('!').unwrap_or(before));
                kept.push_str(label);
                rest = after;
            }
            None => {
                kept.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    kept.push_str(rest);
    kept
}

/// 成對的 `**` 與 `__`,中間至少一個字。
fn without_bold(line: &str) -> String {
    let mut kept = String::new();
    let mut rest = line;
    while let Some((at, mark)) = ["**", "__"].iter().filter_map(|mark| Some((rest.find(mark)?, *mark))).min() {
        let inside = &rest[at + 2..];
        let end = inside
            .char_indices()
            .skip(1)
            .map(|(index, _)| index)
            .find(|index| inside[*index..].starts_with(mark));
        match end {
            Some(end) => {
                kept.push_str(&rest[..at]);
                kept.push_str(&inside[..end]);
                rest = &inside[end + 2..];
            }
            None => {
                kept.push_str(&rest[..=at]);
                rest = &rest[at + 1..];
            }
        }
    }
    kept.push_str(rest);
    kept
}

/// 單一個 `*` 或 `_` 包住的字:前面不是字母數字或 `*`,後面不是字母數字或 `*`。
fn without_single_emphasis(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let is_mark = |character: char| matches!(character, '*' | '_');
    let is_word = |character: char| character.is_ascii_alphanumeric() || matches!(character, '_' | '*');
    let mut kept = String::new();
    // `free` 是上一次比對用掉的範圍之後;開頭記號的前一個字不能是上一次用掉的。
    let (mut at, mut free) = (0, 0);
    while at < chars.len() {
        let opens = is_mark(chars[at])
            && (at == 0 || (at > free && !is_word(chars[at - 1])))
            && chars.get(at + 1).is_some_and(|next| !is_mark(*next) && !next.is_whitespace());
        let close = opens.then(|| (at + 2..chars.len()).find(|index| is_mark(chars[*index]))).flatten();
        match close.filter(|close| chars.get(close + 1).is_none_or(|next| !is_word(*next))) {
            Some(close) => {
                kept.extend(&chars[at + 1..close]);
                at = close + 1;
                free = at;
            }
            None => {
                kept.push(chars[at]);
                at += 1;
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::question_line;

    /// 期望值是以 Node 執行 Orca 的 `botItemQuestionLine` 得到的。
    #[test]
    fn a_question_is_named_the_way_orca_names_it() {
        for (question, line) in [
            ("**Merge** `now`?", "Merge now?"),
            ("## Which tests?", "Which tests?"),
            ("- Ship it?\nmore", "Ship it?"),
            ("\n\n1) Use [the docs](https://e.x/a) first?", "Use the docs first?"),
            ("*Really* keep `a_b_c` and _this_?", "Really keep a_b_c and this?"),
            ("snake_case_name stays?", "snake_case_name stays?"),
            ("![logo](x.png) __Bold__ or not?", "logo Bold or not?"),
            ("> `**x**` literal?", "**x** literal?"),
            ("合併**前**要審查嗎?", "合併前要審查嗎?"),
            ("#\nReal line", "Real line"),
            ("  -  two  spaces  ", "two  spaces"),
            ("a ** b ** c", "a  b  c"),
            ("`unclosed code", "`unclosed code"),
        ] {
            assert_eq!(question_line(question), line, "{question}");
        }
    }
}
