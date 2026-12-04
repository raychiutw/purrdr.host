//! 主機服務不提供任意指令執行、不呼叫 `herdr remote-api-bridge`(ADR-0010):直接連 herdr socket。
//! 例外只有本機的安裝指令(#62)執行 tailscale、launchctl 等固定程式(`install/system.rs`),
//! Pane 終端機(#61)以子行程執行 `herdr terminal session control|observe`(`pane_terminal.rs`),
//! Agent 整合代裝(raychiutw/purrdr.host#169)執行 `herdr integration status|install|uninstall`(`agent_integration.rs`)、
//! 以及推播外掛代裝(raychiutw/purrdr.ios#261)執行 `herdr plugin list|install|uninstall`(`push_plugin.rs`)、
//! Codex 方案用量(raychiutw/purrdr.host#62)執行 `codex app-server`(`codex_usage.rs`)、
//! Claude 方案用量(raychiutw/purrdr.host#141)執行 claude 的 stream-json 控制介面(`claude_cli.rs`)、
//! Antigravity 的 status line 包裝(raychiutw/purrdr.host#142)以 `sh -c` 執行使用者自己設定的原本 status line(`antigravity_statusline.rs`)、
//! authorized_keys 還原(raychiutw/purrdr.host#177)在 Windows 以固定的 `icacls.exe` 參數設定檔案 ACL(`authorized_key.rs`)、
//! Windows 看門狗(raychiutw/purrdr.host#112)以自己的執行檔加固定旗標啟動子程序(`supervisor.rs`)。都是固定的指令，參數不來自 app。
//! 主機橋接(raychiutw/purrdr.host#119)不執行子行程，只把 stdio 接到 127.0.0.1 的主機服務。

use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 5] = ["remote-api-bridge", "std::process::Command", "tokio::process", "Command::new", "process::Stdio"];
/// 可以執行子行程的檔案(相對 `src/`)。
const PROCESS_ALLOWED: [&str; 9] = [
    "agent_integration.rs",
    "antigravity_statusline.rs",
    "authorized_key.rs",
    "claude_cli.rs",
    "codex_usage.rs",
    "install/system.rs",
    "pane_terminal.rs",
    "push_plugin.rs",
    "supervisor.rs",
];

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn source_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn service_source_never_spawns_processes_or_uses_remote_api_bridge() {
    let mut files = Vec::new();
    rust_files(&source_directory(), &mut files);
    assert!(files.len() >= 3, "沒有掃到原始碼，路徑可能錯了");
    for allowed in PROCESS_ALLOWED {
        assert!(source_directory().join(allowed).is_file(), "例外的檔案 {allowed} 不存在，更新 PROCESS_ALLOWED");
    }

    let violations: Vec<String> = files
        .iter()
        .flat_map(|file| {
            let source = std::fs::read_to_string(file).unwrap();
            let allowed = PROCESS_ALLOWED.iter().any(|allowed| file.ends_with(allowed));
            FORBIDDEN
                .iter()
                .filter(|pattern| source.contains(*pattern) && !(allowed && **pattern != "remote-api-bridge"))
                .map(|pattern| format!("{}: {pattern}", file.display()))
                .collect::<Vec<_>>()
        })
        .collect();

    assert!(violations.is_empty(), "{violations:?}");
}

#[test]
fn pane_terminal_only_runs_herdr_terminal_session() {
    let source = std::fs::read_to_string(source_directory().join("pane_terminal.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(herdr.program())"));
    assert!(source.contains(r#"["terminal", "session", if observe { "observe" } else { "control" }"#));
}

#[test]
fn push_plugin_only_runs_fixed_herdr_plugin_commands() {
    let source = std::fs::read_to_string(source_directory().join("push_plugin.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(self.herdr.program())"));
    for subcommand in [
        r#"["plugin", "list", "--plugin", PLUGIN_ID, "--json"]"#,
        r#"["plugin", "install", PLUGIN_SOURCE, "--yes"]"#,
        r#"["plugin", "uninstall", PLUGIN_ID]"#,
        r#"["plugin", "update", PLUGIN_ID, "--yes"]"#,
    ] {
        assert!(source.contains(subcommand), "少了 {subcommand}");
    }
    assert_eq!(
        source.matches(r#"["plugin", "#).count(),
        4,
        "herdr plugin 子指令只能是 list、install、uninstall、update"
    );
}

#[test]
fn websocket_connections_cannot_reach_the_installer() {
    let connection = std::fs::read_to_string(source_directory().join("connection.rs")).unwrap();

    assert!(!connection.contains("install"), "connection.rs 不能用到安裝模組");
}

#[test]
fn codex_usage_only_runs_codex_app_server() {
    let source = std::fs::read_to_string(source_directory().join("codex_usage.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(&program)"));
    assert_eq!(source.matches(".arg(").count(), 1, "唯一的參數是 app-server");
    assert!(source.contains(r#".arg("app-server")"#));
    assert!(source.contains(".args(&cli.program_arguments)"), "其他參數只有測試的假 codex 用的固定參數");
}

#[test]
fn claude_usage_only_runs_the_claude_control_interface_with_fixed_flags() {
    let source = std::fs::read_to_string(source_directory().join("claude_cli.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(&program)"));
    assert_eq!(source.matches(".args(").count(), 2, "參數只有固定的旗標與測試的假 claude 參數");
    assert!(source.contains(".args(&cli.program_arguments)"));
    assert!(source.contains(".args(CONTROL_FLAGS)"));
    for flag in [r#""--setting-sources=""#, r#""--no-session-persistence""#, r#""--strict-mcp-config""#] {
        assert!(source.contains(flag), "少了 {flag}");
    }
    assert!(!source.contains(".arg("), "沒有其他單獨的參數");
}

#[test]
fn supervisor_only_relaunches_its_own_executable() {
    let source = std::fs::read_to_string(source_directory().join("supervisor.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(&self.executable)"));
    assert_eq!(source.matches("std::env::current_exe()").count(), 1, "子程序的執行檔只能來自 current_exe()");
    assert!(
        source.contains(".map(|executable| (directory, executable))"),
        "current_exe() 的結果直接成為子程序的執行檔"
    );
}

#[test]
fn host_bridge_only_relays_bytes_to_the_local_host_service() {
    let source = std::fs::read_to_string(source_directory().join("host_bridge.rs")).unwrap();

    assert_eq!(source.matches("TcpStream::connect").count(), 1, "只能連一個地方");
    assert!(source.contains("SocketAddr::from((Ipv4Addr::LOCALHOST, port))"), "只能連 127.0.0.1");
    assert!(source.contains("TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)"));
}

#[test]
fn antigravity_statusline_only_runs_the_users_own_original_status_line() {
    let source = std::fs::read_to_string(source_directory().join("antigravity_statusline.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 2, "只有 sh(Windows 是 cmd)");
    assert!(source.contains(r#"Command::new("sh")"#));
    assert!(source.contains(r#"Command::new("cmd")"#));
    assert!(source.contains(r#"["-c", command]"#));
    assert!(source.contains(r#"join("original-command")"#), "指令只來自安裝時存下的 original-command");
    let connection = std::fs::read_to_string(source_directory().join("connection.rs")).unwrap();
    assert!(!connection.contains("antigravity_statusline"), "連線收到的訊息碰不到包裝");
}

#[test]
fn antigravity_install_takes_nothing_from_the_app_and_keeps_only_the_users_own_command() {
    let schema: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/host-service.schema.json")).unwrap()).unwrap();
    for message in ["AntigravityUsageInstall", "AntigravityUsageRemove"] {
        let mut fields: Vec<&String> = schema["$defs"][message]["properties"].as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(fields, ["request_id", "type"], "{message} 不收 app 傳來的參數");
    }

    let source = std::fs::read_to_string(source_directory().join("antigravity_usage.rs")).unwrap();
    assert!(source.contains("fn install(&self) ->"), "install 沒有參數");
    assert!(source.contains("ClientMessage::AntigravityUsageInstall(request) => match self.install()"));
    assert_eq!(source.matches(r#""original-command""#).count(), 1, "只有一個地方寫 original-command");
    assert!(
        source.contains("let current_line = status_line(settings.contents());"),
        "原本的指令只取自使用者既有的設定檔"
    );
    assert!(source.contains(".and_then(|_| current_command.clone());"));
    assert!(source.contains("if let Some(command) = &original_command {"));
    assert!(source.contains(r#"write_atomically(&directory.join("original-command"), command.as_bytes())?;"#));
}
