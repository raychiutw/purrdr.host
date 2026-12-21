//! 互動安裝(raychiutw/purrdr.host#83):安裝前摘要、選單與逐項自訂。畫面維持英文。

use std::io::{BufRead, Write};

use super::settings::{Source, Sourced, on_off, session_name, yes_no};
use super::system::HostSystem;
use super::{InstallError, InstallOptions, InstallPlan, Installed, Installer};

/// 安裝程式的詢問介面。實作只需提供「顯示一段文字」與「顯示提示並讀一行」;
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

/// 真正的終端機：說明印到 stdout，從 stdin 讀回答。
pub struct TerminalPrompter;

impl Prompter for TerminalPrompter {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn read_line(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        match std::io::stdin().lock().read_line(&mut answer) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(answer.trim_end_matches(['\r', '\n']).to_owned()),
        }
    }
}

const INSTALL: usize = 0;
const CUSTOMIZE: usize = 1;

/// 先顯示摘要與選單，再依選擇安裝、逐項自訂或取消(取消時不改任何東西，回 `InstallError::Declined`)。
pub fn install_interactively<S: HostSystem>(
    installer: &mut Installer<S>,
    mut options: InstallOptions,
    prompter: &mut impl Prompter,
) -> Result<Installed, InstallError> {
    loop {
        let plan = installer.plan(&options)?;
        prompter.say(&summary(&plan));
        let keep = plan.reinstall && options.requested == Default::default();
        let items = [
            if keep {
                "Keep current settings (default)"
            } else {
                "Install with these settings (default)"
            }
            .to_owned(),
            "Customize".to_owned(),
            "Cancel".to_owned(),
        ];
        match prompter.choose(&items, INSTALL) {
            Some(INSTALL) => break,
            Some(CUSTOMIZE) => {
                if customize(&mut options, &plan, prompter).is_none() {
                    return Err(InstallError::Declined);
                }
            }
            _ => return Err(InstallError::Declined),
        }
    }
    installer.install(&options)
}

fn chosen<T>(value: T) -> Sourced<T> {
    Sourced { value, source: Source::Prompt }
}

/// 逐項詢問，把和目前不同的值記進 `options`;輸入中途結束回 `None`。
fn customize(options: &mut InstallOptions, plan: &InstallPlan, prompter: &mut impl Prompter) -> Option<()> {
    let current = &plan.settings;
    prompter.say("Press Enter to keep the value in brackets.");
    let port = prompter.ask_validated("Local port", &current.port.value.to_string(), |text| {
        text.parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| "That is not a port number (1-65535).".to_owned())
    })?;
    let session_default = session_name(&current.herdr_session.value);
    let session = prompter.ask_validated("herdr session", session_default, |text| Ok(text.to_owned()))?;
    let auto_update = prompter.ask_yes_no("Auto update", current.auto_update.value)?;
    let add_to_path = prompter.ask_yes_no("Add to PATH", current.add_to_path.value)?;

    let requested = &mut options.requested;
    if port != current.port.value {
        requested.port = Some(chosen(port));
    }
    if session != session_default {
        requested.herdr_session = Some(chosen(session));
    }
    if auto_update != current.auto_update.value {
        requested.auto_update = Some(chosen(auto_update));
    }
    if add_to_path != current.add_to_path.value {
        requested.add_to_path = Some(chosen(add_to_path));
    }
    Some(())
}

/// 安裝前摘要：本機埠、herdr session、自動更新、加入 PATH。
pub fn summary(plan: &InstallPlan) -> String {
    let settings = &plan.settings;
    let mut lines = vec![
        if plan.reinstall {
            "Purrdr host service is already installed. Settings:"
        } else {
            "Purrdr host service will be installed with these settings:"
        }
        .to_owned(),
        format!("  Local port: {}", settings.port.value),
    ];
    lines.push(format!("  herdr session: {}", session_name(&settings.herdr_session.value)));
    lines.push(format!("  Auto update: {}", on_off(settings.auto_update.value)));
    lines.push(format!("  Add to PATH: {}", yes_no(settings.add_to_path.value)));
    lines.push(String::new());
    lines.join("\n")
}
