//! 在終端機問使用者:編號選單、帶預設值的提問與是／否。畫面維持英文。
//! 要不要問由呼叫端以 [`crate::install::non_interactive::asks_questions`] 判斷。

use std::io::{BufRead, Write};

/// 指令的詢問介面。實作只需提供「顯示一段文字」與「顯示提示並讀一行」;
/// 選單、帶預設值的文字／數值與是／否都由預設方法完成，輸入不合法時重問。
pub trait Prompter {
    /// 顯示一段說明文字(結尾自動換行)。
    fn say(&mut self, text: &str);
    /// 顯示提示並讀一行回答(不含換行);輸入已經結束時回 `None`。
    fn read_line(&mut self, prompt: &str) -> Option<String>;

    /// 選單：列出 `items`(從 1 起編號)，空白回答選 `default`(0 起算的索引)，不認得的回答重問;輸入結束回 `None`。
    fn choose(&mut self, items: &[String], default: usize) -> Option<usize> {
        for (index, item) in items.iter().enumerate() {
            self.say(&format!("  {}) {item}", index + 1));
        }
        let prompt = format!("Choose [{}]: ", default + 1);
        loop {
            let answer = self.read_line(&prompt)?;
            let answer = answer.trim();
            if answer.is_empty() {
                return Some(default);
            }
            match answer.parse::<usize>() {
                Ok(number) if (1..=items.len()).contains(&number) => return Some(number - 1),
                _ => self.say(&format!("Enter a number from 1 to {}.", items.len())),
            }
        }
    }

    /// 帶預設值的提問(`label [default]: `):空白回答用預設值，`validate` 不接受就顯示原因並重問;輸入結束回 `None`。
    fn ask_validated<T>(&mut self, label: &str, default: &str, mut validate: impl FnMut(&str) -> Result<T, String>) -> Option<T> {
        let prompt = format!("{label} [{default}]: ");
        loop {
            let answer = self.read_line(&prompt)?;
            let answer = answer.trim();
            match validate(if answer.is_empty() { default } else { answer }) {
                Ok(value) => return Some(value),
                Err(reason) => self.say(&reason),
            }
        }
    }

    /// 是／否(`label (Y/n): `);空白回答用 `default`。
    fn ask_yes_no(&mut self, label: &str, default: bool) -> Option<bool> {
        let prompt = format!("{label} ({}): ", if default { "Y/n" } else { "y/N" });
        loop {
            let answer = self.read_line(&prompt)?;
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => return Some(default),
                "y" | "yes" => return Some(true),
                "n" | "no" => return Some(false),
                _ => self.say("Answer y or n."),
            }
        }
    }
}

/// 從 `input` 讀回答、把畫面寫到 `output`。
pub struct LinePrompter<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
}

impl<'a> LinePrompter<'a> {
    pub fn new(input: &'a mut dyn BufRead, output: &'a mut dyn Write) -> LinePrompter<'a> {
        LinePrompter { input, output }
    }
}

impl Prompter for LinePrompter<'_> {
    fn say(&mut self, text: &str) {
        let _ = writeln!(self.output, "{text}");
    }

    fn read_line(&mut self, prompt: &str) -> Option<String> {
        let _ = write!(self.output, "{prompt}").and_then(|()| self.output.flush());
        let mut answer = String::new();
        match self.input.read_line(&mut answer) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(answer.trim_end_matches(['\r', '\n']).to_owned()),
        }
    }
}

/// 真正的終端機：說明印到 stdout，從 stdin 讀回答。
pub struct TerminalPrompter;

impl Prompter for TerminalPrompter {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn read_line(&mut self, prompt: &str) -> Option<String> {
        LinePrompter::new(&mut std::io::stdin().lock(), &mut std::io::stdout()).read_line(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choose(typed: &str) -> (Option<usize>, String, String) {
        let mut input = typed.as_bytes();
        let mut output = Vec::new();
        let chosen = LinePrompter::new(&mut input, &mut output).choose(&["Phone".to_owned(), "Computer".to_owned()], 1);
        (chosen, String::from_utf8(output).unwrap(), String::from_utf8(input.to_vec()).unwrap())
    }

    #[test]
    fn a_choice_shows_a_numbered_list_and_reads_only_its_own_line() {
        let (chosen, screen, unread) = choose("1\r\nnext\n");

        assert_eq!(chosen, Some(0));
        assert_eq!(screen, "  1) Phone\n  2) Computer\nChoose [2]: ");
        assert_eq!(unread, "next\n");
    }

    #[test]
    fn enter_takes_the_default_and_an_unknown_answer_is_asked_again() {
        assert_eq!(choose("\n").0, Some(1));

        let (chosen, screen, _) = choose("3\n0\nphone\n1\n");

        assert_eq!(chosen, Some(0));
        assert_eq!(screen.matches("Enter a number from 1 to 2.\n").count(), 3);
    }

    #[test]
    fn input_that_ends_chooses_nothing() {
        assert_eq!(choose("").0, None);
        assert_eq!(choose("9\n").0, None);
    }
}
