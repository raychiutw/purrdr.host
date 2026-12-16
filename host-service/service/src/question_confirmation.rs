//! 提問回答送出後，以 Claude 的對話紀錄確認結果(raychiutw/purrdr.host#151、purrdr.ios#ADR-0020):只有對話紀錄出現結果才算數。
//!
//! 實測(raychiutw/purrdr.host#126)結果行約 0.3 秒內出現，所以輪詢到上限為止，等不到就回無法確認。
//! 只讀開啟請求之後新增的內容，以 `tool_use_id` 找結果行;還沒拿到 `tool_use_id` 時改比對題目全文。

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use serde_json::Value;

use crate::agent_requests::{Content, Receipt};
use crate::antigravity_question::StepResult;

/// 輪詢對話紀錄的間隔。
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// 對話紀錄顯示的結果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Confirmation {
    /// 結果與送出的相符(沒有答案的動作:對話紀錄出現沒有答案的結果)。
    Adopted,
    /// 結果的答案和送出的不同，附實際答案(依題目順序)。
    AnsweredElsewhere(Vec<(String, String)>),
    /// 結果沒有答案，而送出的是答案:題目已不在(Esc、被取消)。
    Gone,
    /// 上限內沒看到結果。
    Unconfirmed,
}

/// 對話紀錄裡找到的結果行。
#[derive(Debug)]
enum Found {
    Answers(Vec<(String, String)>),
    NoAnswers,
}

/// 等對話紀錄出現這次提問的結果;`sent_answers` 是送出的各題答案(沒有答案的動作傳 `None`)。
pub(crate) async fn confirm(receipt: Receipt, sent_answers: Option<Vec<(String, String)>>, wait: Duration) -> Confirmation {
    if matches!(receipt.content, Content::CodexQuestion { .. }) {
        return crate::codex_requests::confirm(receipt, sent_answers, wait).await;
    }
    let (questions, terminal_call_step) = match &receipt.content {
        Content::Question { questions, .. } => (questions, None),
        Content::TerminalQuestion { questions, call_step } => (questions, Some(*call_step)),
        Content::Permission { .. }
        | Content::CodexApproval { .. }
        | Content::CodexQuestion { .. }
        | Content::AntigravityPermission
        | Content::Screen { .. } => {
            return Confirmation::Unconfirmed;
        }
    };
    let question_texts: Vec<String> = questions.iter().map(|question| question.question.clone()).collect();
    let mut scanner = Scanner {
        path: receipt.transcript_path,
        cursor: receipt.transcript_offset,
        tool_use_id: receipt.tool_use_id,
        question_texts: question_texts.clone(),
        terminal_call_step,
    };
    let polling = async {
        loop {
            let (returned, found) = tokio::task::spawn_blocking(move || {
                let found = scanner.poll();
                (scanner, found)
            })
            .await
            .expect("scanning the transcript does not panic");
            scanner = returned;
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    let Ok(found) = tokio::time::timeout(wait, polling).await else {
        return Confirmation::Unconfirmed;
    };
    match (found, sent_answers) {
        (Found::NoAnswers, Some(_)) => Confirmation::Gone,
        (Found::NoAnswers, None) => Confirmation::Adopted,
        (Found::Answers(actual), sent) => {
            let terminal = terminal_call_step.is_some();
            // 送的是「略過」(Esc):結果裡有被略過的題目就是採用了(前幾題可能已經在電腦上答掉)。
            if terminal && sent.is_none() && actual.iter().any(|(_, answer)| answer == SKIPPED) {
                return Confirmation::Adopted;
            }
            let same = sent.as_ref().is_some_and(|sent| as_parts(sent, !terminal) == as_parts(&actual, !terminal));
            if same {
                Confirmation::Adopted
            } else if terminal && is_ambiguous(questions, sent.as_deref().unwrap_or_default(), &actual) {
                Confirmation::Unconfirmed
            } else {
                Confirmation::AnsweredElsewhere(in_question_order(actual, &question_texts))
            }
        }
    }
}

/// Antigravity 對話紀錄裡略過的題目的答案。
const SKIPPED: &str = "User Skipped";

/// 每題的答案拆成逗號分隔的各項再排序，比對時不看順序。`unquote` 是 Claude:含逗號的自訂文字會被加上雙引號，先拿掉。
fn as_parts(answers: &[(String, String)], unquote: bool) -> HashSet<(&str, Vec<String>)> {
    answers
        .iter()
        .map(|(question, answer)| {
            let plain = if unquote { strip_quotes(answer) } else { answer.clone() };
            let mut parts: Vec<String> = plain.split(", ").map(str::to_owned).collect();
            parts.sort_unstable();
            (question.as_str(), parts)
        })
        .collect()
}

/// 拿掉 Claude 加在含逗號文字外的雙引號(只認一項的開頭與結尾)。
fn strip_quotes(answer: &str) -> String {
    let characters: Vec<char> = answer.chars().collect();
    let mut stripped = String::new();
    let mut in_quote = false;
    for (index, character) in characters.iter().enumerate() {
        let at_start = index == 0 || (index >= 2 && characters[index - 2] == ',' && characters[index - 1] == ' ');
        let at_end = index + 1 == characters.len() || characters[index + 1..].starts_with(&[',', ' ']);
        if *character == '"' && !in_quote && at_start {
            in_quote = true;
        } else if *character == '"' && in_quote && at_end {
            in_quote = false;
        } else {
            stripped.push(*character);
        }
    }
    stripped
}

/// Antigravity 沒有引號:自訂文字含 `, ` 時，選項與文字無法切開(選項以外的片段不只一個)，不能據此斷定被別人答掉。
fn is_ambiguous(questions: &[crate::question_request::AskedQuestion], sent: &[(String, String)], actual: &[(String, String)]) -> bool {
    sent.iter().chain(actual).any(|(question, answer)| {
        let labels = questions
            .iter()
            .find(|candidate| &candidate.question == question)
            .map(|candidate| &candidate.labels);
        let outside = answer
            .split(", ")
            .filter(|piece| labels.is_none_or(|labels| !labels.iter().any(|label| label == piece)))
            .count();
        outside >= 2
    })
}

/// 依題目順序排列;題目以外的鍵接在後面。
fn in_question_order(mut answers: Vec<(String, String)>, question_texts: &[String]) -> Vec<(String, String)> {
    answers.sort_by_key(|(question, _)| question_texts.iter().position(|text| text == question).unwrap_or(usize::MAX));
    answers
}

/// 從開啟請求時的位置往後讀對話紀錄，找這次提問的結果行。
struct Scanner {
    path: String,
    cursor: u64,
    tool_use_id: Option<String>,
    question_texts: Vec<String>,
    /// Antigravity 的提問:對話紀錄裡提問那個 step 的序號(結果在下一個 step)。
    terminal_call_step: Option<i64>,
}

impl Scanner {
    /// 讀新增的完整行;找到結果就回傳。讀不到檔案當作還沒有。
    fn poll(&mut self) -> Option<Found> {
        let mut file = File::open(&self.path).ok()?;
        let length = file.metadata().ok()?.len();
        if length < self.cursor {
            self.cursor = 0;
        }
        file.seek(SeekFrom::Start(self.cursor)).ok()?;
        let mut added = Vec::new();
        file.take(length - self.cursor).read_to_end(&mut added).ok()?;
        let complete = added.iter().rposition(|byte| *byte == b'\n').map_or(0, |position| position + 1);
        self.cursor += complete as u64;
        added[..complete]
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .find_map(|line| self.result_in(&line))
    }

    /// Antigravity 的結果:提問的下一個 step(`GENERIC`)，內容是 `A<n>: 答案` 或 `User Skipped`。
    fn terminal_result_in(&self, line: &Value, call_step: i64) -> Option<Found> {
        if line.get("step_index")?.as_i64()? != call_step + 1 || line.get("type")?.as_str()? != "GENERIC" {
            return None;
        }
        Some(match crate::antigravity_question::parse_result(line.get("content")?.as_str()?)? {
            StepResult::Skipped => Found::NoAnswers,
            StepResult::Answers(answers) => Found::Answers(
                answers
                    .into_iter()
                    .filter_map(|(number, answer)| Some((self.question_texts.get(number.checked_sub(1)?)?.clone(), answer)))
                    .collect(),
            ),
        })
    }

    fn result_in(&self, line: &Value) -> Option<Found> {
        if let Some(call_step) = self.terminal_call_step {
            return self.terminal_result_in(line, call_step);
        }
        let blocks = line.pointer("/message/content")?.as_array()?;
        let tool_use_ids: Vec<&str> = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .filter_map(|block| block.get("tool_use_id").and_then(Value::as_str))
            .collect();
        if tool_use_ids.is_empty() {
            return None;
        }
        let result = line.get("toolUseResult");
        let ours = match &self.tool_use_id {
            Some(tool_use_id) => tool_use_ids.contains(&tool_use_id.as_str()),
            None => self.same_questions(result),
        };
        if !ours {
            return None;
        }
        let answers: Vec<(String, String)> = result
            .and_then(|result| result.get("answers"))
            .and_then(Value::as_object)
            .map(|answers| {
                answers
                    .iter()
                    .filter_map(|(question, answer)| Some((question.clone(), answer.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        Some(if answers.is_empty() { Found::NoAnswers } else { Found::Answers(answers) })
    }

    /// 結果裡的題目和這次的題目全文相同。
    fn same_questions(&self, result: Option<&Value>) -> bool {
        let Some(asked) = result.and_then(|result| result.get("questions")).and_then(Value::as_array) else {
            return false;
        };
        let texts: HashSet<&str> = asked.iter().filter_map(|question| question.get("question").and_then(Value::as_str)).collect();
        let expected: HashSet<&str> = self.question_texts.iter().map(String::as_str).collect();
        !expected.is_empty() && texts == expected
    }
}
