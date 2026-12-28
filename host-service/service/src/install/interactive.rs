//! 互動安裝(raychiutw/purrdr.host#83):安裝前摘要、選單與逐項自訂。畫面維持英文。

use super::settings::{Source, Sourced, on_off, session_name, yes_no};
use super::system::HostSystem;
use super::{InstallError, InstallOptions, InstallPlan, Installed, Installer};
use crate::prompter::Prompter;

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
