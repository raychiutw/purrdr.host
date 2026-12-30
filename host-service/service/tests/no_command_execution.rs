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
//! 登入 Shell(raychiutw/purrdr.host#208、ADR-0010)是主機服務唯一以 PTY(`portable-pty`)持有的子行程:執行**主機使用者自己的登入 Shell**
//! (`login_shell.rs`),要執行什麼只由主機端決定;app 只能送按鍵 bytes，協定沒有任何程式、參數、環境、工作目錄欄位(見下面的守門測試)。
//! 結束登入 Shell 時找出它的後代程序,執行固定參數的 `ps -axo pid=,ppid=,tty=,lstart=`(`process_tree.rs`,見下面的守門測試)。
//! 常駐的 Pane terminal model(raychiutw/purrdr.host#202、ADR-0025)每個 pane 執行唯讀的 `herdr terminal session observe`(`resident_models.rs`,見下面的守門測試)。
//! Codex 即時層(raychiutw/purrdr.host#206)不執行子行程(不在 PROCESS_ALLOWED,絕不自己開 `codex app-server`),
//! 唯一的新連線是 Codex 自己開的共用 daemon control socket,只送握手、查已載入的 thread 與加入(見下面的守門測試)。
//! 代為安裝與啟動 herdr(raychiutw/purrdr.host#432、ADR-0040)執行固定網址下載的 herdr 官方安裝腳本與 `herdr server`
//! (`herdr_setup.rs`,見下面的守門測試);更新只執行 herdr 自己的 `herdr update`(`herdr_update.rs`,#575)。
//! 主機橋接(raychiutw/purrdr.host#119)不執行子行程，只把 stdio 接到 127.0.0.1 的主機服務。

use std::path::{Path, PathBuf};

/// `portable_pty` 系列(`CommandBuilder`、`spawn_command`、`openpty`)不含 `Command::new`，要另外列，否則 PTY 路徑繞得過守門。
const FORBIDDEN: [&str; 9] = [
    "remote-api-bridge",
    "std::process::Command",
    "tokio::process",
    "Command::new",
    "process::Stdio",
    "portable_pty",
    "CommandBuilder",
    "spawn_command",
    "openpty",
];
/// 可以執行子行程的檔案(相對 `src/`)。
const PROCESS_ALLOWED: [&str; 19] = [
    // 只在 Windows 測試編譯:以 cmd 建 junction、查 8.3 短名(#303)。
    "file_scope_windows_tests.rs",
    "agent_integration.rs",
    // 新增聊天的模型清單:以固定的 `agy models` 讀(#413,參數不來自 app)。
    "antigravity_models.rs",
    "antigravity_statusline.rs",
    "authorized_key.rs",
    "claude_cli.rs",
    "codex_usage.rs",
    "herdr_setup.rs",
    "herdr_update.rs",
    "install/system.rs",
    "login_shell.rs",
    "pane_terminal.rs",
    // 只在測試編譯:用 `cat` 扮演 herdr 驗證串流轉接(#408)。
    "pane_terminal_tests.rs",
    "process_tree.rs",
    "push_plugin.rs",
    "resident_models.rs",
    "supervisor.rs",
    // 只在 Windows 測試編譯:重新執行測試執行檔扮演服務(#243)。
    "supervisor_job_tests.rs",
    // 以固定的 `--version` 執行主機找到的 herdr 與 Orca 指令(#509,路徑與參數都不來自 app)。
    "version_command.rs",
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
fn version_command_only_asks_for_the_version() {
    let source = std::fs::read_to_string(source_directory().join("version_command.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert_eq!(source.matches(".arg").count(), 1);
    assert!(source.contains(r#"command.arg("--version").stdin(Stdio::null())"#));
}

#[test]
fn resident_models_only_run_read_only_herdr_terminal_observe() {
    let source = std::fs::read_to_string(source_directory().join("resident_models.rs")).unwrap();

    assert_eq!(source.matches("Command::new(").count(), 1, "只能有一個子行程");
    assert!(source.contains("Command::new(herdr.program())"));
    assert!(source.contains(r#".args(["terminal", "session", "observe", pane_id])"#), "只能是唯讀的 observe");
    assert!(!source.contains(r#""control""#), "常駐 model 不能開 control(會送輸入)");
    assert!(source.contains(".stdin(Stdio::null())"), "observe 不接 stdin");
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

/// 結束 Shell 時找後代程序用的 `ps`:唯一的子行程、固定的程式與參數,沒有任何來自 app 或呼叫者的字串。
#[test]
fn process_tree_only_runs_the_fixed_ps_listing() {
    let source = std::fs::read_to_string(source_directory().join("process_tree.rs")).unwrap();
    let source = source.split("#[cfg(all(test, unix))]").next().unwrap();
    assert_eq!(source.matches("Command::new(").count(), 1);
    assert!(source.contains(r#"Command::new("ps")"#));
    assert_eq!(source.matches(".args(").count(), 1);
    assert!(source.contains(r#".args(["-axo", "pid=,ppid=,tty=,lstart="])"#));
    assert!(source.contains("fn process_table() -> Vec<ProcessEntry>"), "沒有參數的函式:呼叫者給不了字串");
}

/// 登入 Shell 是 PTY 路徑唯一的出口:其他程式碼不能用 PTY(上面的 FORBIDDEN),這個檔案也不能用一般的子行程。
#[test]
fn login_shell_only_runs_the_resolved_login_shell_in_a_pty() {
    let source = std::fs::read_to_string(source_directory().join("login_shell.rs")).unwrap();
    // 只看實作，不看檔尾的單元測試。
    let source = source.split("#[cfg(test)]").next().unwrap();

    assert_eq!(source.matches("CommandBuilder::new(").count(), 1, "只能有一個子行程");
    assert_eq!(source.matches("spawn_command(").count(), 1);
    assert_eq!(source.matches("openpty(").count(), 1);
    assert!(source.contains("CommandBuilder::new(&program.program)"));
    assert_eq!(source.matches("command.args(").count(), 1, "參數只有 Shell 的登入旗標");
    assert!(source.contains("command.args(&program.arguments)"));
    for pattern in ["Command::new", "std::process", "tokio::process", "process::Stdio"] {
        assert!(!source.contains(pattern), "login_shell.rs 不能用一般子行程:{pattern}");
    }
    // 程式只來自主機端設定或主機使用者環境的解析，不來自呼叫者的字串。
    assert!(source.contains("let program = self.inner.program.clone().unwrap_or_else(|| {"));
    assert!(source.contains("let (program, arguments) = resolve_from_process();"));
    assert!(
        source.contains("fn spawn(&self, device_id: &str, columns: usize, rows: usize)"),
        "spawn 只收裝置與格數"
    );
    assert!(
        source.contains("pub fn open(&self, device_id: &str, columns: usize, rows: usize)"),
        "open 沒有程式或指令參數"
    );
    assert_eq!(
        source.matches("command.env(").count(),
        4,
        "環境只有主機端設定的值與固定的 TERM、COLORTERM、SHELL"
    );

    let connection = std::fs::read_to_string(source_directory().join("connection.rs")).unwrap();
    for pattern in ["portable_pty", "CommandBuilder", "spawn_command", "ShellProgram"] {
        assert!(!connection.contains(pattern), "連線收到的訊息碰不到 PTY 與要執行的程式:{pattern}");
    }
}

/// app 對登入 Shell 能送的只有按鍵 bytes 與格數:任何 shell.* 訊息都沒有程式、參數、環境、工作目錄欄位，而且都是寫入類操作(唯讀裝置被拒)。
#[test]
fn login_shell_messages_carry_no_program_arguments_environment_or_directory() {
    let schema: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/host-service.schema.json")).unwrap()).unwrap();
    let expected: [(&str, &[&str], bool); 7] = [
        ("ShellOpen", &["columns", "request_id", "rows", "type"], true),
        ("ShellAttach", &["columns", "request_id", "rows", "shell_id", "type"], true),
        ("ShellDetach", &["shell_id", "type"], true),
        ("ShellInput", &["bytes", "shell_id", "type"], true),
        ("ShellResize", &["columns", "rows", "shell_id", "type"], true),
        ("ShellClose", &["request_id", "shell_id", "type"], true),
        // 只列自己開的 Shell，唯讀裝置沒有可列的，不必擋。
        ("ShellList", &["request_id", "type"], false),
    ];
    for (message, allowed, write) in expected {
        let definition = &schema["$defs"][message];
        let mut fields: Vec<&String> = definition["properties"].as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(fields, allowed, "{message} 只能有這些欄位");
        assert_eq!(definition["x-write"] == true, write, "{message} 的 x-write");
    }
}

/// Codex 即時層(#206)只連 `$CODEX_HOME` 下 daemon 自己開的 control socket,不開 TCP、不啟動程式;
/// 送給 daemon 的 JSON-RPC 只經 `Daemon` 的 `request`／`start`／`notify`／`respond`。即時層本身只握手、查已載入的 thread
/// 與加入;核准與提問(#211,`codex_requests.rs`)多的只有回覆手機的決定,以及把拒絕理由送進同一輪的 `turn/steer`。
#[test]
fn codex_live_only_joins_the_shared_daemon_read_only() {
    let source = std::fs::read_to_string(source_directory().join("codex_live.rs")).unwrap();

    assert_eq!(source.matches("::connect(").count(), 1, "只能有一個連線");
    assert!(source.contains("control_socket::connect(socket)"));
    // 連線本身(#242):unix 是 unix socket,Windows 是 AF_UNIX(包成 TcpStream 只為了 tokio 的讀寫輪詢,不連 TCP)。
    let transport = std::fs::read_to_string(source_directory().join("codex_live/control_socket.rs")).unwrap();
    assert!(transport.contains("tokio::net::UnixStream::connect(path)"));
    assert!(transport.contains("WSASocketW(") && transport.contains("AF_UNIX as i32"));
    assert_eq!(transport.matches("WSASocketW(").count(), 1, "只能建立一個 AF_UNIX socket");
    for pattern in ["TcpStream::connect", "AF_INET", "UdpSocket", "TcpListener"] {
        assert!(!transport.contains(pattern), "control socket 不能有 {pattern}");
    }
    assert!(source.contains(r#"const CONTROL_SOCKET: [&str; 2] = ["app-server-control", "app-server-control.sock"];"#));
    for pattern in ["TcpStream", "UdpSocket", "ureq", "connect_async", "app-server\""] {
        assert!(!source.contains(pattern), "即時層不能有 {pattern}");
    }
    assert_eq!(
        purrdr_host_service::codex_live::CLIENT_METHODS,
        ["initialize", "initialized", "thread/loaded/list", "thread/resume", "turn/steer"]
    );
    // 組帶 method 的 JSON-RPC 訊息只有 start(request 用它)與 notify 兩處,method 都來自參數。
    assert_eq!(source.matches(r#""method": method"#).count(), 2);
    assert_eq!(source.matches(r#""method":"#).count(), 2, "不能另外組帶 method 的訊息");
    assert_eq!(source.matches(r#""result":"#).count(), 1, "回覆 daemon 請求只有 respond 一處");
    let calls: Vec<&str> = [".request(", ".notify("]
        .iter()
        .flat_map(|call| source.split(call).skip(1))
        .map(|rest| rest.split([',', ')']).next().unwrap().trim())
        .filter(|argument| !argument.starts_with("&mut self") && !argument.starts_with("&self"))
        .collect();
    assert!(!calls.is_empty());
    for argument in calls {
        assert!(
            ["INITIALIZE", "INITIALIZED", "LOADED_THREADS", "RESUME"].contains(&argument),
            "送給 daemon 的 method 只能是常數清單裡的:{argument}"
        );
    }
    assert!(!source.contains(".respond(&"), "即時層不回 daemon 的請求");
    assert!(!source.contains(".start(codex_live::"), "即時層不送加入以外的請求");

    let requests = std::fs::read_to_string(source_directory().join("codex_requests.rs")).unwrap();
    for pattern in ["connect(", "UnixStream", "TcpStream", ".request(", ".notify(", r#""method":"#, "app-server\""] {
        assert!(!requests.contains(pattern), "codex_requests.rs 不能有 {pattern}");
    }
    assert_eq!(requests.matches("codex_live::join(").count(), 1, "只經加入規則連 daemon");
    assert_eq!(requests.matches(".start(").count(), 1, "唯一主動送的請求是拒絕理由");
    assert!(requests.contains(".start(codex_live::STEER, params)"));
    assert_eq!(requests.matches(".respond(").count(), 1, "唯一的回覆是裝置的決定");
    assert!(
        requests.contains(r#"daemon.respond(&card.rpc_id, output["result"].clone())"#),
        "回覆的內容只來自裝置回答"
    );
}

/// 代裝 herdr 只能跑官方固定網址的腳本與 `herdr server`,app 的訊息沒有任何可以帶進指令的欄位。
#[test]
fn herdr_setup_only_runs_the_official_installer_and_the_herdr_server() {
    let source = std::fs::read_to_string(source_directory().join("herdr_setup.rs")).unwrap();
    let source = source.split("#[cfg(test)]").next().unwrap();

    assert_eq!(
        source.matches("Command::new(").count(),
        6,
        "sh、powershell、taskkill、systemd-run、herdr、登入 Shell"
    );
    // `shell` 只用來讀使用者的 PATH,指令固定。
    assert!(source.contains(r#".args(["-l", "-c", PRINT_ENVIRONMENT])"#));
    assert!(source.contains(r#"const PRINT_ENVIRONMENT: &str = "/usr/bin/env -0; /usr/bin/printf '__purrdr_env_end__\\0'";"#));
    for program in [r#""/bin/sh""#, r#""powershell.exe""#, r#""taskkill""#, r#""systemd-run""#, "program", "shell"] {
        assert!(source.contains(&format!("Command::new({program})")), "少了 {program}");
    }
    assert_eq!(source.matches("https://").count(), 2);
    assert!(source.contains(r#"const UNIX_INSTALLER_URL: &str = "https://herdr.dev/install.sh";"#));
    assert!(source.contains(r#"const WINDOWS_INSTALLER_URL: &str = "https://herdr.dev/install.ps1";"#));
    assert!(source.contains(r#"arguments.push("server".to_owned());"#));

    let schema: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/host-service.schema.json")).unwrap()).unwrap();
    let update = std::fs::read_to_string(source_directory().join("herdr_update.rs"))
        .unwrap()
        .replace("\r\n", "\n");
    let update = update.split("#[cfg(test)]\nmod tests").next().unwrap();
    assert_eq!(update.matches("Command::new(").count(), 1);
    assert_eq!(update.matches(".arg(").count(), 1);
    assert!(update.contains(".args(self.cli.program_arguments())\n            .arg(\"update\")"));
    assert!(!update.contains("handoff"));
    for message in [
        "HerdrSetup",
        "HerdrSetupStatus",
        "AdeStatus",
        "HerdrUpdateCheck",
        "HerdrUpdate",
        "HerdrUpdateStatus",
    ] {
        let mut fields: Vec<&String> = schema["$defs"][message]["properties"].as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(fields, ["request_id", "type"], "{message} 不收 app 傳來的參數");
    }
}
