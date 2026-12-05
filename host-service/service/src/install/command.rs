//! `install`／`uninstall`／`status`／`update`／`version` 子命令：接上真正的系統與終端機。

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use super::interactive::{TerminalPrompter, install_interactively};
use super::location::InstalledService;
use super::non_interactive::{asks_questions, failure_json, install_without_prompting, success_json};
use super::settings::{InstallSettings, RequestedSettings, SettingsError, assume_yes};
use super::system::{CliHostSystem, ProcessHostSystem};
use super::{HostEnvironment, InstallCommand, InstallError, InstallOptions, InstallQuestion, Installer, rerun_install_command, shell_quoted};
use crate::herdr_socket::SocketEnvironment;
use crate::update::{Channel, HttpReleaseSource, UpdateError, UpdateOutcome, Updater};

/// 一行安裝腳本設定的環境變數：重跑安裝的指令(不含選項)。
pub const INSTALL_COMMAND_VARIABLE: &str = "PURRDR_HOST_SERVICE_INSTALL_COMMAND";

/// 執行子命令並回傳結束碼。
pub async fn run_command(command: InstallCommand) -> ExitCode {
    let json = matches!(command, InstallCommand::Install { json: true, .. });
    let environment = match HostEnvironment::from_process() {
        Ok(environment) => environment,
        Err(error) if json => return fail_install_json(&error, "purrdr-host-service install --json", None, ExitCode::FAILURE),
        Err(error) => return fail(&error),
    };
    if let InstallCommand::Update {
        check_only,
        assume_yes,
        channel,
        allow_downgrade,
    } = command
    {
        return run_update(environment, check_only, assume_yes, channel, allow_downgrade);
    }
    if command == InstallCommand::Version {
        return run_version(environment);
    }
    if let InstallCommand::AutoUpdate { enabled } = command {
        return run_auto_update(environment, enabled);
    }
    let source_directory = environment.current_executable.parent().map(|parent| parent.to_path_buf()).unwrap_or_default();
    // 一行安裝腳本傳入重跑用的指令;直接執行時用這支執行檔。
    let rerun_prefix = std::env::var(INSTALL_COMMAND_VARIABLE)
        .ok()
        .filter(|prefix| !prefix.trim().is_empty())
        .unwrap_or_else(|| format!("{} install", shell_quoted(&environment.current_executable, environment.platform)));
    let platform = environment.platform;
    let rerun = rerun_install_command(&rerun_prefix, &command, platform);
    let mut installer = Installer::new(environment, CliHostSystem { json });
    match command {
        InstallCommand::Install { .. } => {
            let environment = |name: &str| std::env::var(name).ok();
            // `--json` 時 stdout 只放最後那個 JSON 物件，人類看的訊息一律走 stderr。
            let fail_install = |error: &InstallError, rerun: &str, settings: Option<&InstallSettings>| {
                if json {
                    fail_install_json(error, rerun, settings, ExitCode::FAILURE)
                } else {
                    // 沒辦法詢問時，中途停止也讓使用者看到已解析到的各項設定與來源。
                    if let Some(settings) = settings {
                        eprintln!("{}\n", settings.summary());
                    }
                    eprintln!("{}", error.explain(rerun));
                    ExitCode::FAILURE
                }
            };
            // 環境變數不合法:重跑指令要先清掉那個變數。
            let fail_invalid_environment = |error: SettingsError| {
                let rerun = error.rerun_without_variable(&rerun, platform);
                fail_install(&InstallError::InvalidEnvironment(error), &rerun, None)
            };
            let requested = match RequestedSettings::resolve(&command, environment) {
                Ok(requested) => requested,
                Err(error) => return fail_invalid_environment(error),
            };
            let assume_yes = match assume_yes(&command, environment) {
                Ok(assume_yes) => assume_yes,
                Err(error) => return fail_invalid_environment(error),
            };
            let options = InstallOptions { requested, source_directory };
            let interactive = asks_questions(assume_yes, json, environment, std::io::stdin().is_terminal(), std::io::stdout().is_terminal());
            let result = if interactive {
                install_interactively(&mut installer, options, &mut TerminalPrompter)
            } else {
                // 不詢問:同意的問題照實印出(--json 時印到 stderr)。
                let announce = |question: &InstallQuestion| {
                    if json {
                        eprintln!("{question}\nContinuing because of --yes.");
                    } else {
                        println!("{question}\nContinuing because of --yes.");
                    }
                };
                install_without_prompting(&mut installer, &options, assume_yes, announce)
            };
            match result {
                Ok(installed) => {
                    for warning in &installed.warnings {
                        eprintln!("warning: {warning}");
                    }
                    if json {
                        println!("{}", success_json(&installed));
                    } else {
                        if !interactive {
                            println!("{}\n", installed.settings_summary());
                        }
                        println!("{installed}");
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    // 需要同意時，重跑指令要帶 --yes(--json 不算同意)。
                    let rerun = match error {
                        InstallError::ConsentRequired { .. } => rerun_install_command(&rerun_prefix, &command.agreeing(), platform),
                        _ => rerun,
                    };
                    fail_install(&error, &rerun, if interactive { None } else { installer.attempted_settings() })
                }
            }
        }
        InstallCommand::Uninstall => match installer.uninstall() {
            Ok(uninstalled) => {
                for warning in &uninstalled.warnings {
                    eprintln!("warning: {warning}");
                }
                println!("Uninstalled.");
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error),
        },
        InstallCommand::Update { .. } | InstallCommand::Version => unreachable!("前面已處理"),
        InstallCommand::AutoUpdate { .. } => unreachable!("前面已處理"),
        InstallCommand::Status => {
            println!("{}", installer.status(&SocketEnvironment::from_process()).await);
            ExitCode::SUCCESS
        }
    }
}

fn updater(environment: HostEnvironment) -> Updater<HttpReleaseSource, InstalledService<ProcessHostSystem>> {
    Updater::new(HttpReleaseSource::from_environment(), InstalledService::new(environment, ProcessHostSystem))
}

/// `version`:已安裝與最新的版本;取不到最新版也照樣成功。
fn run_version(environment: HostEnvironment) -> ExitCode {
    let update_command = format!("{} update", shell_quoted(&environment.current_executable, environment.platform));
    let check = match updater(environment).check() {
        Ok(check) => check,
        Err(error) => return fail_update(&error, &update_command),
    };
    match check.installed {
        Some(installed) => println!("installed: {installed}"),
        None => println!("installed: not installed"),
    }
    match &check.latest {
        Ok(latest) if check.update_available() => println!("latest: {latest} (update available, run: {update_command})"),
        Ok(latest) if check.installed.is_some() => println!("latest: {latest} (up to date)"),
        Ok(latest) => println!("latest: {latest}"),
        Err(UpdateError::Network(message)) => println!("latest: unknown ({message})"),
        Err(error) => println!("latest: unknown ({error})"),
    }
    if check.installed.is_some() {
        println!("channel: {}", check.channel);
    }
    if let Some(auto_update) = check.auto_update {
        println!("auto update: {}", if auto_update { "on" } else { "off" });
        match &check.last_result {
            Some(record) => println!("last check: {}, {}", humantime::format_rfc3339_seconds(record.checked_at), record.result),
            None => println!("last check: never"),
        }
    }
    ExitCode::SUCCESS
}

/// `auto-update on|off`;背景服務下一次檢查時就照新的設定。
fn run_auto_update(environment: HostEnvironment, enabled: bool) -> ExitCode {
    let update_command = format!("{} update", shell_quoted(&environment.current_executable, environment.platform));
    match Installer::new(environment, ProcessHostSystem).set_auto_update(enabled) {
        Ok(()) if enabled => {
            println!("Auto update is on. The host service checks for a new release every day and installs it.");
            ExitCode::SUCCESS
        }
        Ok(()) => {
            println!("Auto update is off. To update by hand, run: {update_command}");
            ExitCode::SUCCESS
        }
        Err(InstallError::NotInstalled) => fail_update(&UpdateError::NotInstalled, &update_command),
        Err(error) => fail(&error),
    }
}

/// `update [--check] [--yes] [--channel stable|beta [--allow-downgrade]]`。
fn run_update(environment: HostEnvironment, check_only: bool, assume_yes: bool, channel: Option<Channel>, allow_downgrade: bool) -> ExitCode {
    let update_command = format!("{} update", shell_quoted(&environment.current_executable, environment.platform));
    let mut rerun = update_command.clone();
    if check_only {
        rerun.push_str(" --check");
    }
    if assume_yes {
        rerun.push_str(" --yes");
    }
    if let Some(channel) = channel {
        rerun.push_str(&format!(" --channel {channel}"));
        if allow_downgrade {
            rerun.push_str(" --allow-downgrade");
        }
        // 沒有 --check 才真的改頻道;--check 只看這個頻道的最新版。
        if !check_only {
            match Installer::new(environment.clone(), ProcessHostSystem).set_channel(channel) {
                Ok(()) => println!("Update channel: {channel}."),
                Err(InstallError::NotInstalled) => return fail_update(&UpdateError::NotInstalled, &rerun),
                Err(error) => return fail(&error),
            }
        }
    }
    let mut updater = updater(environment).with_channel_override(channel);
    let (installed, latest) = match updater.check().and_then(|check| check.versions()) {
        Ok(versions) => versions,
        Err(error) => return fail_update(&error, &rerun),
    };
    let downgrade = allow_downgrade && latest < installed;
    if latest <= installed && !downgrade {
        // `update` 也算一次檢查，經由套用記下結果;`--check` 不記。
        if !check_only && let Err(error) = updater.apply() {
            return fail_update(&error, &rerun);
        }
        println!("Up to date: {installed} (latest release {latest}).");
        if latest < installed {
            println!("{installed} is newer than the latest release of this channel, so it stays until a release catches up.");
            println!("To go back now: {update_command} --channel stable --allow-downgrade");
        }
        return ExitCode::SUCCESS;
    }
    if check_only {
        println!("Update available: {installed} -> {latest}{}", if downgrade { " (downgrade)" } else { "" });
        println!("To update, run: {update_command}");
        return ExitCode::SUCCESS;
    }
    if downgrade {
        println!("This installs an OLDER version ({latest}) than the one you have ({installed}); settings made by the newer version may not be understood.");
    }
    println!("Update the host service from {installed} to {latest}? It restarts, so connected devices reconnect after a moment.");
    let prompt = "Update? [y/N] ";
    let confirmed = if assume_yes {
        println!("{prompt}yes (--yes)");
        true
    } else {
        ask(prompt)
    };
    if !confirmed {
        println!();
        eprintln!("Update cancelled; nothing was changed.");
        return ExitCode::FAILURE;
    }
    match updater.apply_with(allow_downgrade) {
        Ok(UpdateOutcome::Updated { from, to }) => {
            println!("Updated {from} -> {to}. Settings and paired devices were kept.");
            ExitCode::SUCCESS
        }
        Ok(UpdateOutcome::UpToDate { installed, latest }) => {
            println!("Up to date: {installed} (latest release {latest}).");
            ExitCode::SUCCESS
        }
        Err(error) => fail_update(&error, &rerun),
    }
}

fn fail_update(error: &UpdateError, rerun: &str) -> ExitCode {
    eprintln!("{}", error.explain(rerun));
    ExitCode::FAILURE
}

/// `--json` 的失敗:stdout 只印一個 JSON 物件。
fn fail_install_json(error: &InstallError, rerun: &str, settings: Option<&InstallSettings>, code: ExitCode) -> ExitCode {
    println!("{}", failure_json(error, rerun, settings));
    code
}

/// 命令列參數解析失敗(結束碼 2)。`install --json` 時也以 JSON 回報，其他情況印到 stderr。
pub fn report_invalid_arguments(arguments: &[String], message: &str) -> ExitCode {
    if arguments.first().is_some_and(|name| name == "install") && arguments.iter().any(|argument| argument == "--json") {
        return fail_install_json(
            &InstallError::InvalidArguments(message.to_owned()),
            "purrdr-host-service help",
            None,
            ExitCode::from(2),
        );
    }
    eprintln!("{message}");
    ExitCode::from(2)
}

fn fail(error: &InstallError) -> ExitCode {
    eprintln!("{error}");
    ExitCode::FAILURE
}

fn ask(prompt: &str) -> bool {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).is_ok() && matches!(answer.trim(), "y" | "Y" | "yes")
}
