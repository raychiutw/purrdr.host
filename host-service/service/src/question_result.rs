//! AskUserQuestion 工具結果的結構化答案(raychiutw/purrdr.host#342、purrdr.ios spec #1401、ADR-0024):
//! 結果文字由主機解析,app 只讀 `answers` 與 `outcome`,不比對 Agent 的措辭。
//!
//! 認得兩種措辭(後面都接一句「You can now continue…」):
//! - 舊:`User has answered your questions: "Q"="A", "Q2"="A2". You can now continue with the user's answers in mind.`
//! - 新:`Your questions have been answered: "Q"="A". You can now continue…`
//!
//! 看不懂時 `outcome` 是 `unknown`、不帶 `answers`,並記一筆診斷(只有類別與 Agent 版本,不含內容)。

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use serde_json::Value;

use crate::service_log::ServiceLog;

/// 提問的工具名稱。
pub(crate) const TOOL_NAME: &str = "AskUserQuestion";

/// 一題的答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionAnswer {
    pub question: String,
    /// 所選的選項(多選為多個;沒選任何選項、只有自訂文字時是空陣列)。
    pub selected: Vec<String>,
    /// 使用者自己輸入的文字(不是選項時才有)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
}

/// 這次提問的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QuestionOutcome {
    Answered,
    /// 使用者不想繼續(拒絕這次工具呼叫)。
    Declined,
    /// 使用者想先討論。
    Discuss,
    /// 主機看不懂這份結果。
    Unknown,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Classified {
    pub outcome: Option<QuestionOutcome>,
    pub answers: Option<Vec<QuestionAnswer>>,
}

const ANSWERED_MARKERS: [&str; 2] = ["answered your questions:", "your questions have been answered:"];
const CONTINUE_SENTENCE: &str = ". You can now continue";

/// 單獨看一則工具結果文字(沒有工具呼叫的脈絡):只認提問專屬的措辭(已回答、想先討論)。
/// `structured` 是同一行的 `toolUseResult`(有 `questions` 選項與 `answers` 時用來分辨選項與自訂文字)。
pub(crate) fn classify(text: &str, structured: Option<&Value>, version: Option<&str>) -> Classified {
    // 有結構化的 toolUseResult.answers 就以它為準,完全不看措辭(Claude Code 2.1.348 起新舊措辭的行都帶)。
    if let Some(structured) = structured
        && let Some(pairs) = structured_pairs(structured)
    {
        let questions = structured_questions(structured);
        return Classified {
            outcome: Some(QuestionOutcome::Answered),
            answers: Some(
                pairs
                    .into_iter()
                    .map(|(question, answer)| build_answer(question, &answer, questions.as_deref()))
                    .collect(),
            ),
        };
    }
    let lowered = text.to_lowercase();
    if let Some(marker) = ANSWERED_MARKERS.iter().find_map(|marker| lowered.find(marker).map(|at| at + marker.len())) {
        // 小寫化不改變 ASCII 字元的位元組位置,但非 ASCII 字元可能變長度,所以用字元位置對回原文。
        let rest = rest_after(text, &lowered, marker);
        let questions = structured.and_then(structured_questions);
        let pairs = parse_pairs(rest);
        return match pairs {
            Some(pairs) if !pairs.is_empty() => Classified {
                outcome: Some(QuestionOutcome::Answered),
                answers: Some(
                    pairs
                        .into_iter()
                        .map(|(question, answer)| build_answer(question, &answer, questions.as_deref()))
                        .collect(),
                ),
            },
            _ => {
                note_unknown(version);
                Classified {
                    outcome: Some(QuestionOutcome::Unknown),
                    answers: None,
                }
            }
        };
    }
    if lowered.contains("wants to clarify") {
        return Classified {
            outcome: Some(QuestionOutcome::Discuss),
            answers: None,
        };
    }
    Classified::default()
}

/// 已知這是 AskUserQuestion 的結果(由呼叫 id 對上)但 `classify` 沒認出來:拒絕就是 declined,其他看不懂。
pub(crate) fn classify_known_call(text: &str, is_error: bool, version: Option<&str>) -> QuestionOutcome {
    let lowered = text.to_lowercase();
    if is_error && (lowered.contains("doesn't want to proceed") || lowered.contains("tool use was rejected")) {
        return QuestionOutcome::Declined;
    }
    note_unknown(version);
    QuestionOutcome::Unknown
}

fn rest_after<'a>(text: &'a str, lowered: &str, end_in_lowered: usize) -> &'a str {
    if text.len() == lowered.len() {
        return &text[end_in_lowered..];
    }
    let chars = lowered[..end_in_lowered].chars().count();
    let at = text.char_indices().nth(chars).map_or(text.len(), |(index, _)| index);
    &text[at..]
}

/// `"Q"="A", "Q2"="A2". You can now continue…`。引號可用反斜線跳脫;Claude Code 不一定跳脫,所以
/// 題目只在 `"="` 結束、答案只在接著下一組 `, "…"="` 或結尾句時結束,題目或答案裡的裸引號照樣保留。
fn parse_pairs(rest: &str) -> Option<Vec<(String, String)>> {
    let chars: Vec<char> = rest.chars().collect();
    let mut at = 0;
    let mut pairs = Vec::new();
    loop {
        while chars.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        if chars.get(at) != Some(&'"') {
            break;
        }
        at += 1;
        let (question, next) = read_quoted(&chars, at, Quote::Question)?;
        at = next;
        let (answer, next) = read_quoted(&chars, at, Quote::Answer)?;
        at = next;
        pairs.push((question, answer));
        if chars.get(at) == Some(&',') {
            at += 1;
        } else {
            break;
        }
    }
    (!pairs.is_empty()).then_some(pairs)
}

#[derive(Clone, Copy, PartialEq)]
enum Quote {
    Question,
    Answer,
}

/// 讀一段引號內的字串。題目:結束在 `"="`,回傳位置在 `=` 之後的下一個 `"` 之後(也就是答案內容的起點)。
/// 答案:結束在收尾引號,回傳位置在引號之後。
fn read_quoted(chars: &[char], start: usize, kind: Quote) -> Option<(String, usize)> {
    let mut value = String::new();
    let mut at = start;
    while at < chars.len() {
        let c = chars[at];
        if c == '\\' && at + 1 < chars.len() {
            value.push(match chars[at + 1] {
                'n' => '\n',
                't' => '\t',
                other => other,
            });
            at += 2;
            continue;
        }
        if c == '"' {
            match kind {
                Quote::Question if chars.get(at + 1) == Some(&'=') && chars.get(at + 2) == Some(&'"') => return Some((value, at + 3)),
                Quote::Answer if answer_ends_here(chars, at + 1) => return Some((value, at + 1)),
                _ => {}
            }
        }
        value.push(c);
        at += 1;
    }
    None
}

/// 引號之後:結尾(可有空白)、`. You can now continue…`,或下一組 `, "…"="`。
fn answer_ends_here(chars: &[char], after: usize) -> bool {
    let tail: String = chars[after..].iter().collect();
    let trimmed = tail.trim_end();
    if trimmed.is_empty() || trimmed == "." || tail.starts_with(CONTINUE_SENTENCE) {
        return true;
    }
    tail.strip_prefix(", \"")
        .or_else(|| tail.strip_prefix(",\""))
        .is_some_and(|next| next.contains("\"=\""))
}

struct StructuredQuestion {
    question: String,
    options: Vec<String>,
    /// `multiSelect`;沒寫就不知道。
    multi_select: Option<bool>,
}

/// 同一行的 `toolUseResult.questions`(題目與選項標籤),拿來分辨選項與自訂文字。形狀不符就當沒有。
fn structured_questions(value: &Value) -> Option<Vec<StructuredQuestion>> {
    let questions = value.get("questions")?.as_array()?;
    let parsed: Vec<StructuredQuestion> = questions
        .iter()
        .filter_map(|item| {
            let question = item.get("question")?.as_str()?.to_owned();
            let options = item
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| option.as_str().or_else(|| option.get("label").and_then(Value::as_str)))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let multi_select = item.get("multiSelect").and_then(Value::as_bool);
            Some(StructuredQuestion {
                question,
                options,
                multi_select,
            })
        })
        .collect();
    (!parsed.is_empty()).then_some(parsed)
}

/// `toolUseResult.answers`(完整題目 → 答案字串)。順序依 `questions`,沒對到的題目接在後面(依 key 排序)。
fn structured_pairs(value: &Value) -> Option<Vec<(String, String)>> {
    let answers = value.get("answers")?.as_object()?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    for question in structured_questions(value).unwrap_or_default() {
        if let Some(answer) = answers.get(&question.question).and_then(Value::as_str) {
            pairs.push((question.question, answer.to_owned()));
        }
    }
    for (question, answer) in answers {
        if let Some(answer) = answer.as_str()
            && !pairs.iter().any(|(known, _)| known == question)
        {
            pairs.push((question.clone(), answer.to_owned()));
        }
    }
    (!pairs.is_empty()).then_some(pairs)
}

fn build_answer(question: String, answer: &str, questions: Option<&[StructuredQuestion]>) -> QuestionAnswer {
    let found = questions.and_then(|all| all.iter().find(|candidate| candidate.question == question));
    let (selected, custom) = split_answer(answer, found.map(|found| found.options.as_slice()), found.and_then(|found| found.multi_select));
    QuestionAnswer { question, selected, custom }
}

/// 多選的答案以 `, ` 連接。有選項清單時貪婪比對選項標籤(標籤本身含逗號也行),比不到的是自訂文字;
/// 單選(`multiSelect` 為 false)整段只有一個答案,不切逗號:是標籤就是所選,否則整段是自訂文字。
/// 沒有選項清單時只能依 `, ` 切開,全部當作所選。
fn split_answer(answer: &str, options: Option<&[String]>, multi_select: Option<bool>) -> (Vec<String>, Option<String>) {
    if answer.is_empty() {
        return (Vec::new(), None);
    }
    let Some(options) = options.filter(|options| !options.is_empty()) else {
        return (answer.split(", ").map(str::to_owned).collect(), None);
    };
    if multi_select == Some(false) {
        return if options.iter().any(|option| option == answer) {
            (vec![answer.to_owned()], None)
        } else {
            (Vec::new(), Some(answer.to_owned()))
        };
    }
    let tokens: Vec<&str> = answer.split(", ").collect();
    let mut selected = Vec::new();
    let mut leftovers: Vec<&str> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let matched = (at + 1..=tokens.len())
            .rev()
            .find(|end| options.iter().any(|option| *option == tokens[at..*end].join(", ")));
        match matched {
            Some(end) => {
                selected.push(tokens[at..end].join(", "));
                at = end;
            }
            None => {
                leftovers.push(tokens[at]);
                at += 1;
            }
        }
    }
    let custom = (!leftovers.is_empty()).then(|| leftovers.join(", "));
    (selected, custom)
}

// MARK: - 診斷

static SINK: OnceLock<ServiceLog> = OnceLock::new();
static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// 啟動時接上服務 log(只接一次)。
pub(crate) fn install_diagnostics(log: ServiceLog) {
    let _ = SINK.set(log);
}

/// 看不懂提問結果:同一個 Agent 版本只記一次,只有類別與版本,不含任何內容。
fn note_unknown(version: Option<&str>) {
    let version = version
        .filter(|version| version.len() <= 32 && version.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c)))
        .unwrap_or("unknown");
    let first_time = {
        let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        seen.get_or_insert_with(HashSet::new).insert(version.to_owned())
    };
    if first_time && let Some(log) = SINK.get() {
        log.record(&format!("conversation: unrecognized question result (agent=claude, version={version})"));
    }
}
