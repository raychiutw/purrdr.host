//! Claude 的方案用量(raychiutw/purrdr.host#141,ADR-0023):以本機使用者身分短暫執行 claude 的 stream-json
//! 控制介面(同 Claude Agent SDK),只送 `initialize` 與 `get_usage`,讀到就結束子程序。
//! 關閉設定來源與 hook、不存 session,不送使用者訊息，所以不開對話也不觸發使用者的 hook。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use crate::cli_search::{child_path, locate};
use crate::plan_usage::{FailedReading, UsageAccount, UsageFailure, UsageSnapshot};
use crate::protocol::{PlanUsagePeriod, PlanUsagePeriodKind};

/// 整段交談的期限(claude 啟動要載入設定與登入資訊)。
const TIMEOUT: Duration = Duration::from_secs(25);
/// 固定的旗標：stream-json 控制介面、不讀任何設定來源、關掉 hook 與檔案系統的 MCP、不存 session。
const CONTROL_FLAGS: [&str; 10] = [
    "--output-format",
    "stream-json",
    "--verbose",
    "--input-format",
    "stream-json",
    "--setting-sources=",
    r#"--settings={"disableAllHooks":true}"#,
    "--strict-mcp-config",
    "--no-session-persistence",
    "--permission-mode=default",
];
const INITIALIZE_ID: &str = "purrdr-initialize";
const USAGE_ID: &str = "purrdr-get-usage";

/// Windows:不開 console 視窗(背景執行檔沒有 console)。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 要執行的 claude。
#[derive(Debug, Clone, Default)]
pub struct ClaudeCli {
    /// `None`:每次執行時才找(claude 可能在主機服務啟動後才安裝)。
    program: Option<PathBuf>,
    /// 執行檔後面固定的參數(測試的假 claude)。
    program_arguments: Vec<String>,
}

impl ClaudeCli {
    /// 每次執行時才找 claude。
    pub fn search() -> Self {
        ClaudeCli::default()
    }

    /// 固定的執行檔與參數(測試)。
    pub fn at_path(program: PathBuf, program_arguments: Vec<String>) -> Self {
        ClaudeCli {
            program: Some(program),
            program_arguments,
        }
    }

    fn program(&self) -> Option<PathBuf> {
        self.program.clone().or_else(|| locate("claude"))
    }
}

/// 執行一次 claude 讀方案用量;`home` 是子程序的工作目錄。
pub(crate) async fn read(cli: &ClaudeCli, home: Option<&Path>) -> Result<UsageSnapshot, FailedReading> {
    let failed = |failure: UsageFailure, account: Option<UsageAccount>| FailedReading { failure, account };
    let program = cli.program().ok_or_else(|| failed(UsageFailure::NotFound, None))?;
    let mut command = Command::new(&program);
    command
        .args(&cli.program_arguments)
        .args(CONTROL_FLAGS)
        .env("PATH", child_path(&program))
        .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
        .env("CLAUDE_CODE_AUTO_CONNECT_IDE", "0")
        .env("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = home.filter(|home| home.is_dir()) {
        command.current_dir(home);
    }
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(unix)]
    ensure_user(&mut command, std::env::var_os("USER"));
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => failed(UsageFailure::NotFound, None),
        _ => failed(UsageFailure::Failed(format!("cannot start claude: {error}")), None),
    })?;
    let captured_at = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return Err(failed(UsageFailure::Failed("cannot talk to claude".to_owned()), None));
    };
    let mut account: Option<UsageAccount> = None;
    let exchange = async {
        let mut lines = BufReader::new(stdout).lines();
        let initialized = request(&mut stdin, &mut lines, INITIALIZE_ID, json!({"subtype": "initialize", "hooks": null})).await?;
        account = account_from(&initialized["account"]);
        request(&mut stdin, &mut lines, USAGE_ID, json!({"subtype": "get_usage", "skip_behaviors": true})).await
    };
    let outcome = tokio::time::timeout(TIMEOUT, exchange).await;
    let _ = child.start_kill();
    let usage = match outcome {
        Ok(Ok(usage)) => usage,
        Ok(Err(failure)) => return Err(failed(failure, account)),
        Err(_) => return Err(failed(UsageFailure::Failed("claude did not answer in time".to_owned()), account)),
    };
    // API key、Bedrock、Vertex 等:方案用量不適用。
    if usage["rate_limits_available"].as_bool() != Some(true) {
        return Err(failed(UsageFailure::NotSignedIn, account));
    }
    Ok(UsageSnapshot {
        captured_at,
        periods: periods(&usage["rate_limits"]),
        account,
    })
}

/// macOS 的 claude 靠 `USER` 找鑰匙圈裡的登入資料,精簡環境啟動主機服務時缺了它會被當成未登入(#191):
/// 沒有(或是空的)就補目前帳號名稱,有的話照原樣繼承。
#[cfg(unix)]
pub fn ensure_user(command: &mut Command, inherited: Option<std::ffi::OsString>) {
    if inherited.is_none_or(|user| user.is_empty())
        && let Some(account) = account_name()
    {
        command.env("USER", account);
    }
}

/// 目前有效使用者的帳號名稱(`getpwuid_r`);查不到是 `None`。
#[cfg(unix)]
#[allow(unsafe_code)] // 只有這個函式:呼叫 geteuid 與 getpwuid_r。
fn account_name() -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: passwd 是只含整數與指標的 C 結構,全零是合法值。
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: 三個指標都指向活著的本地變數,長度就是 buffer 的長度。
    let status = unsafe { libc::getpwuid_r(libc::geteuid(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
    if status != 0 || found.is_null() || entry.pw_name.is_null() {
        return None;
    }
    // SAFETY: 成功時 pw_name 指向 buffer 裡以 NUL 結尾的字串,buffer 還活著。
    let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) }.to_bytes().to_vec();
    (!name.is_empty()).then(|| std::ffi::OsString::from_vec(name))
}

/// 送一個控制請求，讀到同一 `request_id` 的控制回應為止(其他輸出略過)。
async fn request(stdin: &mut ChildStdin, lines: &mut Lines<BufReader<ChildStdout>>, request_id: &str, body: Value) -> Result<Value, UsageFailure> {
    let ended = || UsageFailure::Failed("claude ended without an answer".to_owned());
    let message = json!({"type": "control_request", "request_id": request_id, "request": body});
    stdin.write_all(format!("{message}\n").as_bytes()).await.map_err(|_| ended())?;
    stdin.flush().await.map_err(|_| ended())?;
    while let Some(line) = lines.next_line().await.map_err(|_| ended())? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let response = &message["response"];
        if message["type"] != "control_response" || response["request_id"] != request_id {
            continue;
        }
        if response["subtype"] == "success" {
            return Ok(response["response"].clone());
        }
        let reason = response["error"].as_str().unwrap_or("claude reported an error");
        return Err(UsageFailure::Failed(reason.to_owned()));
    }
    Err(ended())
}

/// `initialize` 回的帳號;沒有 email 就當作認不出帳號。工作區取組織名稱。
fn account_from(account: &Value) -> Option<UsageAccount> {
    let text = |key: &str| account[key].as_str().filter(|value| !value.is_empty()).map(str::to_owned);
    let email = text("email")?;
    Some(UsageAccount {
        email: Some(email),
        workspace: text("organization"),
        id: None,
    })
}

/// `rate_limits.five_hour`／`seven_day`(比例已是 0–100);不認得的欄位忽略。
fn periods(rate_limits: &Value) -> Vec<PlanUsagePeriod> {
    [("five_hour", PlanUsagePeriodKind::FiveHour), ("seven_day", PlanUsagePeriodKind::Week)]
        .into_iter()
        .filter_map(|(key, kind)| {
            let window = &rate_limits[key];
            let used = window["utilization"].as_f64().filter(|used| used.is_finite())?;
            Some(PlanUsagePeriod {
                kind,
                used_percentage: used.clamp(0.0, 100.0),
                resets_at: window["resets_at"].as_str().and_then(normalized_time),
            })
        })
        .collect()
}

/// ISO 8601(可帶小數秒與時區位移)轉成 RFC 3339 UTC 到秒;看不懂就是 `None`。
fn normalized_time(text: &str) -> Option<String> {
    let (local, offset_seconds) = split_offset(text)?;
    let local = humantime::parse_rfc3339_weak(local).ok()?;
    let utc = if offset_seconds >= 0 {
        local.checked_sub(Duration::from_secs(offset_seconds.unsigned_abs()))?
    } else {
        local.checked_add(Duration::from_secs(offset_seconds.unsigned_abs()))?
    };
    Some(humantime::format_rfc3339_seconds(utc).to_string())
}

/// 拆出時區:`Z` 或 `±HH:MM`;沒有時區當作 UTC。
fn split_offset(text: &str) -> Option<(&str, i64)> {
    if let Some(local) = text.strip_suffix('Z').or_else(|| text.strip_suffix('z')) {
        return Some((local, 0));
    }
    let time_start = text.find('T')?;
    match text[time_start..].rfind(['+', '-']) {
        Some(relative) => {
            let position = time_start + relative;
            let (local, offset) = text.split_at(position);
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = offset[1..].split_once(':')?;
            let seconds = hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60;
            Some((local, sign * seconds))
        }
        None => Some((text, 0)),
    }
}
