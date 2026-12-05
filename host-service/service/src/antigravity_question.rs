//! Antigravity 的提問(`ask_question`,raychiutw/purrdr.host#152、purrdr.ios#ADR-0020 2026-12-02):讀對話紀錄取題目、
//! 比對畫面上的提問框、把回答變成兩段送鍵的計畫。實際送鍵與確認見 `antigravity_flow.rs`。
//!
//! 按鍵規則(Antigravity CLI 1.5.21,#126):單選按數字就選定並前進(最後一題直接送出);多選按數字切換勾選、Enter 送出這題;
//! `Write-in...` 是最後一個選項，按它的數字進入輸入框、打字、Enter。超過 9 個選項數字鍵無效，所以只發「到終端機回答」。

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use crate::protocol::{QuestionAction, QuestionAnswer, QuestionAnswerItem};
use crate::question_request::{AskedQuestion, complete_answers};

/// 數字鍵只到 9:選項更多的題目只發「到終端機回答」。
pub(crate) const MAXIMUM_OPTIONS: usize = 9;
/// 讀對話紀錄檔尾找提問的上限 bytes。
const TAIL_BYTES: u64 = 1 << 20;

/// 對話紀錄裡還沒有結果的提問。
#[derive(Debug)]
pub(crate) struct Pending {
    pub call_step: i64,
    pub questions: Vec<AskedQuestion>,
    /// 有題目的形狀沒驗證過(沒選項、超過 9 個、選項重複):題目照常帶，但只能到終端機回答。
    pub terminal_only: bool,
}

/// 對話紀錄最後一個 step 是 `ask_question` 的呼叫時回它;看不懂題目文字或選項標籤的才回 `None`。
pub(crate) fn pending_in(transcript: &str) -> Option<Pending> {
    let steps: Vec<Value> = transcript.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).collect();
    let last_index = steps.iter().filter_map(|step| step.get("step_index")?.as_i64()).max()?;
    let asking = steps
        .iter()
        .rev()
        .find(|step| step.get("step_index").and_then(Value::as_i64) == Some(last_index))?;
    if asking.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
        return None;
    }
    let call = asking
        .get("tool_calls")?
        .as_array()?
        .iter()
        .find(|call| call.get("name").and_then(Value::as_str) == Some("ask_question"))?;
    let raw = call.get("args").or_else(|| call.get("arguments"))?.get("questions")?;
    let parsed;
    let questions = match raw {
        Value::String(text) => {
            parsed = serde_json::from_str::<Value>(text).ok()?;
            &parsed
        }
        other => other,
    };
    let asked = questions.as_array()?.iter().map(asked_question).collect::<Option<Vec<AskedQuestion>>>()?;
    let terminal_only = asked.iter().any(|question| !is_typeable(&question.labels));
    (!asked.is_empty()).then_some(Pending {
        call_step: last_index,
        questions: asked,
        terminal_only,
    })
}

fn asked_question(entry: &Value) -> Option<AskedQuestion> {
    let labels: Vec<String> = entry
        .get("options")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|option| option.as_str().or_else(|| option.get("label")?.as_str()).map(str::to_owned))
        .collect::<Option<_>>()?;
    Some(AskedQuestion {
        question: entry.get("question")?.as_str()?.to_owned(),
        multi_select: entry.get("is_multi_select").and_then(Value::as_bool).unwrap_or(false),
        labels,
    })
}

/// 數字鍵送得出去的形狀:有選項、不超過 9 個、沒有重複。
fn is_typeable(labels: &[String]) -> bool {
    let distinct: HashSet<&String> = labels.iter().collect();
    !labels.is_empty() && labels.len() <= MAXIMUM_OPTIONS && distinct.len() == labels.len()
}

/// 讀檔尾(最多 1 MiB)裡的提問;檔案讀不到回 `None`。
pub(crate) fn pending_in_file(path: &Path) -> Option<Pending> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // 從中間開始讀時，第一行可能只有半行。
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    pending_in(text)
}

/// 結果 step 的內容:`A<n>: <答案>` 一題一行，略過的題目答案是 `User Skipped`。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StepResult {
    /// (題號從 1 起, 答案)。
    Answers(Vec<(usize, String)>),
    Skipped,
}

/// `GENERIC` 結果 step 的內容(去掉開頭的 `Created At`／`Completed At` 行);看不懂回 `None`。
pub(crate) fn parse_result(content: &str) -> Option<StepResult> {
    let normalized = content.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Created At: ") && !line.starts_with("Completed At: "))
        .collect();
    let answers: Vec<(usize, String)> = lines
        .iter()
        .filter_map(|line| {
            let (number, answer) = line.strip_prefix('A')?.split_once(": ")?;
            Some((number.parse::<usize>().ok()?, answer.to_owned()))
        })
        .collect();
    if answers.is_empty() {
        return None;
    }
    // 每題都是 `A<n>: User Skipped` 才是整個略過;前幾題已答、後面略過時保留各題答案。
    if answers.iter().all(|(_, answer)| answer == "User Skipped") {
        return Some(StepResult::Skipped);
    }
    Some(StepResult::Answers(answers))
}

// MARK: - 畫面

/// 提問框的一個選項。
#[derive(Debug)]
pub(crate) struct BoxOption {
    /// 多選的勾選記號;沒有勾選框(單選)是 `None`。
    pub checked: Option<bool>,
    pub cursor: bool,
}

/// 畫面上找到的提問框。
#[derive(Debug)]
pub(crate) struct QuestionBox {
    /// 依序號排列(第 1 個是序號 1)。
    pub options: Vec<BoxOption>,
    /// 標題以下的畫面文字(去掉所有空白，核對自訂文字用)。
    pub below_squashed: String,
}

const LINE_DECORATION: &[char] = &['│', '┃', '║', '|', '▸', '*'];
const CURSOR_MARKS: &[char] = &['>', '❯', '›', '▸'];

fn squash(text: &str) -> String {
    text.chars().filter(|character| !character.is_whitespace()).collect()
}

fn strip_decoration(line: &str) -> &str {
    line.trim_start_matches(|character: char| character.is_whitespace() || LINE_DECORATION.contains(&character))
}

/// 找 `Question <index>/<total>: <題目>` 標題(題目可能換行，比對時去掉空白)後面的提問框;
/// 只認以 `Question` 開頭的行，對話裡的題目回顯不算。取畫面最下面符合的那個。
pub(crate) fn find_box(screen: &str, index: usize, total: usize, question: &str) -> Option<QuestionBox> {
    let marker = squash(&format!("Question {index}/{total}: {question}"));
    let lines: Vec<&str> = screen.lines().collect();
    (0..lines.len()).rev().find_map(|start| {
        if !strip_decoration(lines[start]).starts_with("Question") {
            return None;
        }
        let mut accumulated = String::new();
        let mut consumed = start;
        for line in &lines[start..] {
            accumulated.push_str(&squash(strip_decoration(line)));
            consumed += 1;
            if accumulated.len() >= marker.len() {
                break;
            }
        }
        accumulated.starts_with(&marker).then(|| parse_box(&lines[consumed..]))
    })
}

fn parse_box(lines: &[&str]) -> QuestionBox {
    let mut options: Vec<BoxOption> = Vec::new();
    for line in lines {
        let text = strip_decoration(line);
        let (cursor, text) = match text.strip_prefix(CURSOR_MARKS) {
            Some(rest) => (true, rest.trim_start()),
            None => (false, text),
        };
        let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
        let Some(rest) = text[digits.len()..].strip_prefix(". ") else {
            continue;
        };
        if digits.parse::<usize>().ok() != Some(options.len() + 1) {
            continue;
        }
        let checked = rest
            .trim_start()
            .strip_prefix('[')
            .and_then(|inside| inside.chars().next())
            .map(|mark| matches!(mark, 'x' | 'X' | '✓' | '✔'));
        options.push(BoxOption { checked, cursor });
    }
    QuestionBox {
        options,
        below_squashed: squash(&lines.join("\n")),
    }
}

// MARK: - 送鍵計畫

/// 送給 herdr 的一批輸入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Input {
    Keys(Vec<String>),
    Text(String),
}

/// 送完一題的選擇後，畫面上應該看到的樣子。
#[derive(Debug, Default, Clone)]
pub(crate) struct Expectation {
    /// 多選:勾選的選項序號(其餘都沒勾)。
    pub checked: Option<Vec<usize>>,
    /// 單選用方向鍵選定:游標在這個序號。
    pub cursor: Option<usize>,
    /// 自訂文字:畫面上看得到。
    pub text: Option<String>,
}

/// 一題的送鍵步驟。
#[derive(Debug, Clone)]
pub(crate) struct QuestionSteps {
    pub question: String,
    pub multi_select: bool,
    /// 開始前游標必須在第一個選項(之後要靠方向鍵移動)。
    pub cursor_starts_first: bool,
    pub selection: Vec<Input>,
    pub expect: Expectation,
    /// 核對後送 Enter(送出這題)。單選的數字鍵自己就會前進，不需要。
    pub confirm: bool,
}

/// 整個提問要做的事。
#[derive(Debug, Clone)]
pub(crate) enum Plan {
    /// 依序作答;最後一題的確認是最後才送的那個 Enter。
    Answer(Vec<QuestionSteps>),
    /// 略過:Esc。
    Skip,
}

/// 已驗過合格的答案(每題非空、選項存在)變成送鍵計畫;自訂文字送不到時回原因。
fn plan_answers(questions: &[AskedQuestion], items: &[QuestionAnswerItem]) -> Result<Plan, String> {
    let total = questions.len();
    let mut steps = Vec::with_capacity(total);
    for (position, (question, item)) in questions.iter().zip(items).enumerate() {
        let is_last = position + 1 == total;
        let write_in = question.labels.len() + 1;
        let chosen: Vec<usize> = item
            .selected
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(|label| question.labels.iter().position(|candidate| candidate == label).map(|index| index + 1))
            .collect();
        let text = item.text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        if text.is_some() && write_in > MAXIMUM_OPTIONS {
            return Err(format!(
                "question {} cannot take a custom text: the write-in option has no number key",
                position + 1
            ));
        }
        let mut selection = Vec::new();
        let mut expect = Expectation::default();
        let confirm;
        let mut cursor_starts_first = false;
        if question.multi_select || text.is_some() {
            let mut keys: Vec<String> = chosen.iter().map(usize::to_string).collect();
            if text.is_some() {
                keys.push(write_in.to_string());
            }
            selection.push(Input::Keys(keys));
            if let Some(text) = &text {
                selection.push(Input::Text(text.clone()));
            }
            expect.checked = question.multi_select.then_some(chosen);
            expect.text = text;
            confirm = true;
        } else {
            let picked = chosen.first().copied().ok_or_else(|| format!("question {} has no answer", position + 1))?;
            if is_last {
                // 單選的數字鍵本身就會送出:改用方向鍵選定，核對後才送 Enter。
                if picked > 1 {
                    selection.push(Input::Keys(vec!["down".to_owned(); picked - 1]));
                }
                expect.cursor = Some(picked);
                cursor_starts_first = true;
                confirm = true;
            } else {
                selection.push(Input::Keys(vec![picked.to_string()]));
                confirm = false;
            }
        }
        steps.push(QuestionSteps {
            question: question.question.clone(),
            multi_select: question.multi_select,
            cursor_starts_first,
            selection,
            expect,
            confirm,
        });
    }
    Ok(Plan::Answer(steps))
}

/// 要執行的計畫與送出的各題答案(略過是空的)。
pub(crate) struct Reply {
    pub plan: Plan,
    pub sent_answers: Vec<(String, String)>,
}

/// 裝置回答 → 送鍵計畫與要和對話紀錄比對的答案;不合格時回原因(請求仍在等)。
pub(crate) fn reply(questions: &[AskedQuestion], answer: &QuestionAnswer) -> Result<Reply, String> {
    match answer.action {
        QuestionAction::Answer => {
            let sent_answers = complete_answers(questions, &answer.answers)?;
            let plan = plan_answers(questions, &answer.answers)?;
            Ok(Reply { plan, sent_answers })
        }
        QuestionAction::Cancel => Ok(Reply {
            plan: Plan::Skip,
            sent_answers: Vec::new(),
        }),
        QuestionAction::Discuss => Err("Antigravity has no discuss option".to_owned()),
        QuestionAction::Unrecognized => Err("action is not recognized".to_owned()),
    }
}
