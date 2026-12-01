//! Codex 的方案用量(raychiutw/purrdr.host#62):以本機使用者身分執行一次 `codex app-server`,
//! 讀 `account/read`(帳號 email 與工作區，raychiutw/purrdr.host#141)與 `account/rateLimits/read`
//! (與 app 經 SSH 的 `CodexPlanUsageHost` 同一套交談)。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdout, Command};

use crate::plan_usage::{FailedReading, UsageAccount, UsageFailure, UsageSnapshot};
use crate::protocol::{PlanUsagePeriod, PlanUsagePeriodKind};

use ExchangeFailure::{AppServer, Ended};

/// 整段交談的期限(app-server 啟動要載入設定)。
const TIMEOUT: Duration = Duration::from_secs(20);
/// 沒登入 ChatGPT(或用 API key 登入)時錯誤訊息含這段(openai/codex `account_processor.rs`;同 app 的判斷)。
const NOT_SIGNED_IN_FRAGMENT: &str = "authentication required";
/// 週期長度不到一天算 5 小時的週期。
const DAY_MINUTES: f64 = 24.0 * 60.0;

/// Windows:不開 console 視窗(背景執行檔沒有 console)。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 要執行的 codex。
#[derive(Debug, Clone, Default)]
pub struct CodexCli {
    /// `None`:每次執行時才找(codex 可能在主機服務啟動後才安裝)。
    program: Option<PathBuf>,
    /// 執行檔後面固定的參數(測試的假 codex)。
    program_arguments: Vec<String>,
}

impl CodexCli {
    /// 每次執行時才找 codex。
    pub fn search() -> Self {
        CodexCli::default()
    }

    /// 固定的執行檔與參數(測試)。
    pub fn at_path(program: PathBuf, program_arguments: Vec<String>) -> Self {
        CodexCli {
            program: Some(program),
            program_arguments,
        }
    }
}

impl CodexCli {
    /// 要執行的檔案;找不到時 `None`。
    fn program(&self) -> Option<PathBuf> {
        self.program.clone().or_else(|| locate("codex"))
    }
}

/// 依序找 PATH 與常見的安裝位置(自動啟動時 PATH 只有系統目錄)的 `name`;Windows 是 `name.exe`／`name.cmd`。
pub(crate) fn locate(name: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd")]
    } else {
        vec![name.to_owned()]
    };
    search_directories()
        .iter()
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .find(|candidate| candidate.is_file())
}

/// PATH 加上常見的安裝位置:Homebrew、`/usr/local/bin`、`~/.local/bin`、npm 的全域位置、`~/bin`;
/// Windows 是 `%APPDATA%\npm`。
fn search_directories() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut directories: Vec<PathBuf> = variable("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    if cfg!(windows) {
        directories.extend(variable("APPDATA").map(|app_data| Path::new(&app_data).join("npm")));
    } else {
        directories.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
        if let Some(home) = variable("HOME") {
            let home = Path::new(&home);
            directories.extend([home.join(".local/bin"), home.join(".npm-global/bin"), home.join("bin")]);
        }
    }
    directories
}

/// 子程序的 PATH:codex 所在的資料夾優先，再接 PATH 與常見的安裝位置。npm 裝的 codex 是 `#!/usr/bin/env node`,
/// 背景服務的 PATH 只有系統目錄時也要找得到 node(app 經 SSH 時以 `HerdrCommand.pathPrefix` 補)。
pub(crate) fn child_path(program: &Path) -> std::ffi::OsString {
    let directories = program.parent().map(Path::to_path_buf).into_iter().chain(search_directories());
    std::env::join_paths(directories).unwrap_or_default()
}

/// 結束子程序(npm 的 codex 是 node 再啟動原生的 app-server:最上層結束後管線關閉，底下的 app-server 跟著結束)。
fn stop(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

/// 執行一次 `codex app-server`:`initialize` → `initialized` → `account/read` → `account/rateLimits/read`,
/// 讀到回應就結束子程序。
pub(crate) async fn read(cli: &CodexCli) -> Result<UsageSnapshot, FailedReading> {
    let failed = |failure: UsageFailure, account: Option<UsageAccount>| FailedReading { failure, account };
    let program = cli.program().ok_or_else(|| failed(UsageFailure::NotFound, None))?;
    let mut command = Command::new(&program);
    command
        .args(&cli.program_arguments)
        .arg("app-server")
        .env("PATH", child_path(&program))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => failed(UsageFailure::NotFound, None),
        _ => failed(UsageFailure::Failed(format!("cannot start codex: {error}")), None),
    })?;
    let captured_at = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        stop(&mut child);
        return Err(failed(UsageFailure::Failed("cannot talk to codex app-server".to_owned()), None));
    };
    let mut account: Option<UsageAccount> = None;
    let exchange = async {
        let mut lines = BufReader::new(stdout).lines();
        let initialize = json!({"method": "initialize", "id": 0, "params": {"clientInfo": {"name": "purrdr", "title": "Purrdr", "version": "1.0"}}});
        send(&mut stdin, &[initialize]).await?;
        result_for(&mut lines, 0).await?;
        send(&mut stdin, &[json!({"method": "initialized"}), json!({"method": "account/read", "id": 1})]).await?;
        // 舊版 codex 沒有 account/read:讀不到帳號照樣讀用量。
        match result_for(&mut lines, 1).await {
            Ok(result) => account = account_from(&result),
            Err(AppServer(_)) => {}
            Err(Ended) => return Err(Ended),
        }
        send(&mut stdin, &[json!({"method": "account/rateLimits/read", "id": 2})]).await?;
        result_for(&mut lines, 2).await
    };
    let outcome = tokio::time::timeout(TIMEOUT, exchange).await;
    stop(&mut child);
    let result = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(Ended)) => return Err(failed(UsageFailure::Failed("codex app-server ended without an answer".to_owned()), account)),
        Ok(Err(AppServer(failure))) => return Err(failed(failure, account)),
        Err(_) => return Err(failed(UsageFailure::Failed("codex app-server did not answer in time".to_owned()), account)),
    };
    match periods(&result) {
        Some(periods) => Ok(UsageSnapshot { captured_at, periods, account }),
        None => Err(failed(UsageFailure::Failed("cannot read the rate limits codex returned".to_owned()), account)),
    }
}

/// `account/read` 的 ChatGPT 帳號;沒有 email(API key 等)就當作認不出帳號。
fn account_from(result: &Value) -> Option<UsageAccount> {
    let account = &result["account"];
    let text = |key: &str| account[key].as_str().filter(|value| !value.is_empty()).map(str::to_owned);
    let email = text("email")?;
    Some(UsageAccount {
        email: Some(email),
        workspace: text("workspaceName"),
    })
}

/// 交談沒有拿到結果的原因。
enum ExchangeFailure {
    /// 子程序結束或關閉了輸出。
    Ended,
    /// app-server 回報錯誤。
    AppServer(UsageFailure),
}

/// 一行一則 JSON-RPC(不帶 jsonrpc 欄位,同 codex app-server 的 stdio)。
async fn send(stdin: &mut tokio::process::ChildStdin, messages: &[Value]) -> Result<(), ExchangeFailure> {
    let text: String = messages.iter().map(|message| format!("{message}\n")).collect();
    stdin.write_all(text.as_bytes()).await.map_err(|_| Ended)?;
    stdin.flush().await.map_err(|_| Ended)
}

/// 讀到指定 `id` 的回應為止(通知與其他回應略過)。
async fn result_for(lines: &mut Lines<BufReader<ChildStdout>>, id: i64) -> Result<Value, ExchangeFailure> {
    while let Some(line) = lines.next_line().await.map_err(|_| Ended)? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        // 只收回應：通知與 app-server 發出的請求(帶 method,id 可能相同)略過。
        if message.get("method").is_some() || message["id"].as_i64() != Some(id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            let text = error["message"].as_str().unwrap_or_default();
            return Err(AppServer(if text.contains(NOT_SIGNED_IN_FRAGMENT) {
                UsageFailure::NotSignedIn
            } else {
                UsageFailure::Failed(text.to_owned())
            }));
        }
        return Ok(message["result"].clone());
    }
    Err(Ended)
}

/// 多 bucket 時用 Codex 本身的(`codex`);primary／secondary 依週期長度對應 5 小時與每週(同 app 的 `planUsage`)。
fn periods(result: &Value) -> Option<Vec<PlanUsagePeriod>> {
    let snapshot = result["rateLimitsByLimitId"].get("codex").or_else(|| result.get("rateLimits"))?.as_object()?;
    let mut periods: Vec<PlanUsagePeriod> = Vec::new();
    for (key, slot) in [("primary", PlanUsagePeriodKind::FiveHour), ("secondary", PlanUsagePeriodKind::Week)] {
        let Some(used) = snapshot.get(key).and_then(|period| period["usedPercent"].as_f64()) else {
            continue;
        };
        let period = &snapshot[key];
        let kind = match period["windowDurationMins"].as_f64() {
            Some(minutes) if minutes < DAY_MINUTES => PlanUsagePeriodKind::FiveHour,
            Some(_) => PlanUsagePeriodKind::Week,
            None => slot,
        };
        if periods.iter().any(|existing| existing.kind == kind) {
            continue;
        }
        let resets_at = period["resetsAt"]
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64)))
            .map(|time| humantime::format_rfc3339_seconds(time).to_string());
        periods.push(PlanUsagePeriod {
            kind,
            used_percentage: used.clamp(0.0, 100.0),
            resets_at,
        });
    }
    periods.sort_by_key(|period| period.kind != PlanUsagePeriodKind::FiveHour);
    Some(periods)
}
