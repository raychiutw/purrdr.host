//! `purrdr-host-service [--port <埠>] [--session <herdr session>] [--state-dir <資料夾>]`:執行主機服務。
//! `purrdr-host-service pair | devices | revoke | bypass-permissions …`:管理連線配對與裝置(見 `management`)。
//! `purrdr-host-service --version`:印出版本(一行安裝腳本與 app 的更新提示用，#198)。
//! `purrdr-host-service install [--port <埠>] [--session <herdr session>] [--yes]`、`uninstall`、`status`:安裝(見 `install`)。
//! `purrdr-host-service update [--check] [--yes]`、`version`:更新到最新 Release、顯示版本(見 `update`)。
//! `purrdr-host-service bridge [--port <埠>] [--state-dir <資料夾>]`:SSH 的主機橋接(見 `host_bridge`)。
//! `purrdr-host-service ssh-pair [--state-dir <資料夾>]`:SSH 登入後換裝置權杖(見 `ssh_pairing`)。
//! `purrdr-host-service antigravity-statusline`:Antigravity 的 status line 包裝(見 `antigravity_statusline`)。
//! `purrdr-host-service antigravity-hook`:Antigravity 的 `PreToolUse` hook 指令(見 `antigravity_hook`)。
//! `purrdr-host-service claude-hook`:Claude Code 的 hook 指令(見 `claude_hook`)。
//! `purrdr-host-service help`:印出可用指令。安裝時在 `bin/` 放的別名 `purrdr` 不帶參數時也印這份(#53)。

use std::process::ExitCode;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::install::{self, InstallCommand};
use purrdr_host_service::management;
use purrdr_host_service::{antigravity_hook, antigravity_statusline, claude_hook, host_bridge, ssh_pairing};

/// 可用指令(用別名 `purrdr` 的寫法)。
const HELP: &str = "\
usage: purrdr <command>  (same as purrdr-host-service <command>)

  purrdr pair [--phone | --computer] [--read-only] [--address <https address>] [--wait]
                                                                   add a phone (QR code) or a computer (link to paste); asks which one if you leave it out
  purrdr devices                                                   list paired devices
  purrdr revoke <device id>                                        remove a paired device
  purrdr relay set | remove | status
                                                                   set up Relay Mode (paste the setup code from the app; it is never taken as an argument)
  purrdr orca connect | status | disconnect
                                                                   connect to Orca on this computer (paste the link from `orca pair --mobile --address 127.0.0.1`; it is never taken as an argument)
  purrdr tailscale set [--https-port <port>] [--yes] | off | status
                                                                   serve Purrdr over HTTPS with Tailscale (optional; --json for scripts)
  purrdr https set [<host or IP>[:<port>]] [--listen-port <port> | --public-ca] | remove <address> | off | status | rotate
                                                                   serve Purrdr over HTTPS directly from this computer (self-signed; the QR code or link pins its key); several addresses can be set
  purrdr file-roots list | add <path> | remove <path>              choose which folders the app may manage (default: your home folder)
  purrdr bypass-permissions allow|deny                             allow or block starting Claude with bypassPermissions from the app
  purrdr install [options]                                         install or reinstall (see Install options)
  purrdr status                                                    show the service status
  purrdr update [--check] [--yes]                                  update to the latest release
  purrdr auto-update on|off                                        turn automatic updates on or off
  purrdr version                                                   show the installed version
  purrdr uninstall                                                 remove the host service

Used by the Purrdr app over SSH (not typed by hand):
  purrdr-host-service bridge [--port <port>]                       connect stdin/stdout to the local host service
  purrdr-host-service ssh-pair                                     issue a device token (request JSON on stdin)

Used by Antigravity (set up from the Purrdr app):
  purrdr-host-service antigravity-statusline                       save plan usage, then run your own status line
  purrdr-host-service antigravity-hook                             ask the phone before a command runs (herdr panes only)

Used by Claude Code (set up from the Purrdr app):
  purrdr-host-service claude-hook                                  pass hook events to the host service (herdr panes only)

pair, devices, revoke, relay, file-roots and bypass-permissions also take --state-dir <dir> (default ~/.purrdr/host-service).

Install options (each can also be set with an environment variable; an option wins over the variable):
  --port <port>             local port                    PURRDR_PORT
  --session <name>          herdr session                 PURRDR_SESSION
  --auto-update, --no-auto-update   automatic updates     PURRDR_AUTO_UPDATE=1|0
  --path, --no-path         add bin/ to your PATH         PURRDR_ADD_TO_PATH=1|0
  --yes                     do not ask for confirmation   PURRDR_YES=1
  --json                    print one JSON object, never ask (still needs --yes to agree)
Order of precedence: option > environment variable > previous install > default.

Install never touches Tailscale. After installing, choose how devices connect: purrdr relay set (Relay Mode) and/or purrdr tailscale set (HTTPS over Tailscale), then purrdr pair.

All install options: https://raychiutw.github.io/purrdr/host-service/#install-options
For AI agents:       https://raychiutw.github.io/purrdr/host-service/llms.txt
";

/// 結束訊號之後最多再等這麼久讓 `spawn_blocking` 的工作收尾,之後直接結束程序。
const BLOCKING_TASK_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// 命令列要做的事;只在 `main` 解析一次。
enum Subcommand {
    Bridge,
    AntigravityStatusline,
    AntigravityHook,
    ClaudeHook,
    SshPair,
    Help,
    /// 只打別名 `purrdr`:人在問怎麼用。
    AliasUsage,
    Version,
    Install(Result<InstallCommand, String>),
    Tailscale,
    Https,
    Management,
    Service,
}

impl Subcommand {
    fn parse(arguments: &[String], invoked_as_alias: bool) -> Subcommand {
        match arguments {
            [command, ..] if command == "bridge" => Subcommand::Bridge,
            [command, ..] if command == "antigravity-statusline" => Subcommand::AntigravityStatusline,
            [command, ..] if command == "antigravity-hook" => Subcommand::AntigravityHook,
            [command, ..] if command == "claude-hook" => Subcommand::ClaudeHook,
            [command, ..] if command == "ssh-pair" => Subcommand::SshPair,
            [command, ..] if command == "tailscale" => Subcommand::Tailscale,
            [command, ..] if command == "https" => Subcommand::Https,
            [command] if matches!(command.as_str(), "help" | "--help" | "-h") => Subcommand::Help,
            // 自動啟動以完整名稱不帶參數啟動服務。
            [] if invoked_as_alias => Subcommand::AliasUsage,
            [flag] if matches!(flag.as_str(), "--version" | "-V") => Subcommand::Version,
            [command, ..]
                if matches!(
                    command.as_str(),
                    "pair" | "devices" | "revoke" | "relay" | "orca" | "bypass-permissions" | "file-roots"
                ) =>
            {
                Subcommand::Management
            }
            _ => InstallCommand::parse(arguments).map_or(Subcommand::Service, Subcommand::Install),
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let rest = arguments.get(1..).unwrap_or_default();
    // app 經 SSH 執行的兩個子命令與 agy 的 status line 與 Claude 的 hook 不進 tokio runtime:橋接結束時不能等卡在讀 stdin 的執行緒。
    match Subcommand::parse(&arguments, invoked_as_command_alias()) {
        Subcommand::Bridge => host_bridge::run(rest, Platform::current(), &SocketEnvironment::from_process()),
        Subcommand::AntigravityStatusline => antigravity_statusline::run_from_process(),
        Subcommand::AntigravityHook => antigravity_hook::run_from_process(),
        Subcommand::ClaudeHook => claude_hook::run_from_process(),
        Subcommand::SshPair => ssh_pairing::run(rest, Platform::current(), &SocketEnvironment::from_process()),
        Subcommand::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Subcommand::AliasUsage => {
            eprint!("{HELP}");
            ExitCode::from(2)
        }
        Subcommand::Version => {
            println!("purrdr-host-service {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Subcommand::Tailscale => purrdr_host_service::tailscale::command::run(rest),
        Subcommand::Https => purrdr_host_service::https::command::run(rest),
        Subcommand::Management => purrdr_host_service::shutdown::run_with_grace(async { run_management(&arguments) }, BLOCKING_TASK_GRACE),
        Subcommand::Install(Err(message)) => {
            purrdr_host_service::shutdown::run_with_grace(async { install::report_invalid_arguments(&arguments, &message) }, BLOCKING_TASK_GRACE)
        }
        Subcommand::Install(Ok(command)) => purrdr_host_service::shutdown::run_with_grace(install::run_command(command), BLOCKING_TASK_GRACE),
        Subcommand::Service => purrdr_host_service::shutdown::run_with_grace(purrdr_host_service::run_service(&arguments), BLOCKING_TASK_GRACE),
    }
}

/// 以 `bin/` 的別名 `purrdr` 執行(symlink 保留 argv[0] 的名稱)。
fn invoked_as_command_alias() -> bool {
    std::env::args_os()
        .next()
        .and_then(|program| std::path::Path::new(&program).file_stem().map(|stem| stem == "purrdr"))
        .unwrap_or(false)
}

/// `pair` 與 `relay set` 的配對畫面(ADR-0032),輸入一行一行讀。
fn run_screen(arguments: &[String], in_terminal: bool) -> ExitCode {
    use std::io::{BufReader, IsTerminal, Read};
    let stdin = std::io::stdin();
    let is_relay_set = arguments.first().is_some_and(|command| command == "relay");
    let input: Box<dyn std::io::BufRead + Send> = if is_relay_set && stdin.is_terminal() {
        // 互動執行:提示貼上設定碼並關掉回顯(捲動紀錄不留設定碼),之後的輸入仍從終端機讀。
        eprint!("Paste the setup code from the app (it will not be shown), then press Enter: ");
        let pasted = purrdr_host_service::terminal_input::read_hidden_line();
        eprintln!();
        match pasted {
            Ok(pasted) => Box::new(BufReader::new(std::io::Cursor::new(pasted.into_bytes()).chain(stdin))),
            Err(_) => {
                eprintln!("cannot read the setup code from the terminal");
                return ExitCode::from(2);
            }
        }
    } else {
        Box::new(BufReader::new(stdin))
    };
    let mut stdout = std::io::stdout();
    match management::run_screen(
        arguments,
        Platform::current(),
        &SocketEnvironment::from_process(),
        in_terminal,
        input,
        &mut stdout,
        std::time::Duration::from_millis(500),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            wait_for_enter_if_asked(arguments);
            ExitCode::from(2)
        }
    }
}

fn run_with_pasted_link(arguments: &[String]) -> Result<String, String> {
    eprint!("Paste the link from `orca pair --mobile --address 127.0.0.1` (it will not be shown), then press Enter: ");
    let pasted = purrdr_host_service::terminal_input::read_hidden_line();
    eprintln!();
    let pasted = pasted.map_err(|_| "cannot read the pairing link from the terminal".to_owned())?;
    management::run_with_input(
        arguments,
        Platform::current(),
        &SocketEnvironment::from_process(),
        SystemTime::now(),
        &mut pasted.as_bytes(),
    )
}

fn run_management(arguments: &[String]) -> ExitCode {
    use std::io::IsTerminal;
    let environment = SocketEnvironment::from_process();
    let in_terminal = install::non_interactive::asks_questions(
        false,
        false,
        |name| std::env::var(name).ok(),
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    );
    if management::is_screen_command(arguments, in_terminal) {
        return run_screen(arguments, in_terminal);
    }
    let result = if purrdr_host_service::orca::command::reads_link(arguments) && std::io::stdin().is_terminal() {
        run_with_pasted_link(arguments)
    } else {
        management::run(arguments, Platform::current(), &environment, SystemTime::now())
    };
    match result {
        Ok(output) => {
            print!("{output}");
            wait_for_enter_if_asked(arguments);
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            wait_for_enter_if_asked(arguments);
            ExitCode::from(2)
        }
    }
}

/// `pair --wait`:herdr 的 popup 在指令結束時就關掉，成功或失敗都等使用者按 Enter,讓配對畫面或錯誤留在畫面上。
fn wait_for_enter_if_asked(arguments: &[String]) {
    use std::io::Write as _;
    if management::waits_for_enter(arguments) {
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}
