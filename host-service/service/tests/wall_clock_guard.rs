//! 測試不斷言真實經過時間(raychiutw/purrdr.host#474):慢的 CI 機器會誤判。
//!
//! - 防卡死的上限只有一個:`support::limits::HANG_LIMIT`。它只在行為沒發生時讓測試紅燈,不是行為斷言。
//! - 「這段時間內沒有事情發生」的觀察窗寫成 `quiet_window(…)`:機器慢只會讓它更容易通過。不可拿它等「會發生」的事。
//! - 行為要看的是明確條件:閘門(`FakeHerdr::hold_next`)、注入的時鐘、訊息順序、讀取位元組數。
//! - 暫停時鐘(`start_paused`)的測試函式本體用的是虛擬時間,不掃。
//!
//! 掃描只認得直接寫在呼叫裡的時間與名稱像上限的常數;經其他變數轉手的寫法掃不到,審查時仍要看。

use std::path::{Path, PathBuf};

/// (相對 `tests/` 的檔名, 該行含有的文字, 原因)。逐條附原因,盡量不加。
const ALLOWED: [(&str, &str, &str); 0] = [];

/// 第一個引數是等待上限。
const FIRST_ARGUMENT_CALLS: [&str; 1] = ["timeout("];
/// 引數裡有等待上限。
const ANY_ARGUMENT_CALLS: [&str; 7] = [
    "receive_within(",
    "receive_json_within(",
    "response_within(",
    "closed_within(",
    "recv_timeout(",
    "read_for(",
    "next_message(",
];
const LIMIT_NAMES: [&str; 5] = ["WAIT", "TIMEOUT", "DEADLINE", "LIMIT", "GUARD"];

/// 把 `start_paused` 測試的函式本體換成空行(行號不變);rustfmt 讓頂層函式的結尾 `}` 一定在行首。
fn without_paused_tests(source: &str) -> String {
    let mut kept = String::new();
    let mut paused = false;
    for line in source.lines() {
        if line.starts_with("#[tokio::test") && line.contains("start_paused") {
            paused = true;
        }
        if !paused {
            kept.push_str(line);
        }
        kept.push('\n');
        if paused && line == "}" {
            paused = false;
        }
    }
    kept
}

/// `text` 開頭(左括號之後)到對應右括號的引數;`first_only` 時到第一個頂層逗號。
fn arguments(text: &str, first_only: bool) -> &str {
    let mut depth = 0_usize;
    for (index, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return &text[..index],
            ')' | ']' | '}' => depth -= 1,
            ',' if first_only && depth == 0 => return &text[..index],
            _ => {}
        }
    }
    text
}

/// 所有等待呼叫的 (呼叫, 位置, 引數)。
fn wait_calls(code: &str) -> Vec<(&'static str, usize, &str)> {
    let calls = FIRST_ARGUMENT_CALLS
        .iter()
        .map(|call| (*call, true))
        .chain(ANY_ARGUMENT_CALLS.iter().map(|call| (*call, false)));
    let mut found = Vec::new();
    for (call, first_only) in calls {
        for (offset, _) in code.match_indices(call) {
            // `with_timeout(`、`builder.timeout(` 這類產品設定不是測試的等待上限。
            if first_only && code[..offset].ends_with(|character: char| character.is_alphanumeric() || character == '_' || character == '.') {
                continue;
            }
            found.push((call, offset, arguments(&code[offset + call.len()..], first_only)));
        }
    }
    found
}

/// 常數 `name` 有沒有被拿去等待。
fn waits_on(code: &str, name: &str) -> bool {
    code.contains(&format!("Instant::now() + {name}")) || wait_calls(code).iter().any(|(_, _, given)| given.contains(name))
}

/// 這個呼叫是否要求事情在時限內發生(逾時會讓測試失敗)。
fn expects_something(code: &str, call: &str, offset: usize, given: &str) -> bool {
    match call {
        // 逾時就 panic。
        "receive_within(" | "receive_json_within(" => true,
        // 回 bool:只有 `!` 開頭的斷言是在看「沒有發生」。
        "closed_within(" => {
            let line = code[..offset].rsplit('\n').next().unwrap_or_default();
            !line.contains("assert!(!")
        }
        _ => {
            // 跳過整個呼叫的引數,看結果怎麼被使用。
            let start = offset + call.len() + given.len();
            let mut depth = 0_usize;
            let end = code[start..]
                .char_indices()
                .find(|(_, character)| match character {
                    '(' => {
                        depth += 1;
                        false
                    }
                    ')' if depth > 0 => {
                        depth -= 1;
                        false
                    }
                    ')' => true,
                    _ => false,
                })
                .map_or(code.len(), |(index, _)| start + index + 1);
            let after = code[end..].trim_start();
            let after = after.strip_prefix(".await").unwrap_or(after).trim_start();
            [".unwrap()", ".expect(", ".is_ok()", "?"].iter().any(|used| after.starts_with(used))
        }
    }
}

/// 違規的 (行號, 原因)。
fn violations(source: &str) -> Vec<(usize, &'static str)> {
    let code: String = without_paused_tests(source)
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("//") {
                "\n".to_owned()
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    let line_of = |offset: usize| code[..offset].matches('\n').count() + 1;
    let mut found = Vec::new();
    for (index, line) in code.lines().enumerate() {
        let number = index + 1;
        if line.contains(".elapsed()") {
            found.push((number, "量真實經過時間(.elapsed())"));
        }
        if line.contains("duration_since(") && !line.contains("UNIX_EPOCH") {
            found.push((number, "量兩個時刻的差(duration_since)"));
        }
        if line.contains("Instant::now() +") && line.contains("Duration::from") {
            found.push((number, "期限寫死秒數,要用 HANG_LIMIT"));
        }
        // 名稱像上限的常數:拿來等待的(或 `pub`、可能被別的檔案拿去等)才算;只餵給產品設定的不算。
        let trimmed = line.trim_start();
        let public = trimmed.starts_with("pub ");
        if let Some((name, rest)) = trimmed.trim_start_matches("pub ").strip_prefix("const ").and_then(|rest| rest.split_once(':'))
            && LIMIT_NAMES.iter().any(|part| name.contains(part))
            && rest.contains("Duration::from")
            && (public || waits_on(&code, name))
        {
            found.push((number, "另立等待上限常數,要用 HANG_LIMIT"));
        }
    }
    let lines: Vec<&str> = code.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let indent = &line[..line.len() - line.trim_start().len()];
        let head = line.trim_start();
        if head.starts_with("for ") && [" in 0..", " in 1..", " in (0..", " in (1.."].iter().any(|range| head.contains(range)) {
            let end = format!("{indent}}}");
            if lines[index + 1..].iter().take_while(|body| **body != end).any(|body| body.contains("sleep(")) {
                found.push((index + 1, "以重試次數當等待上限,要用 HANG_LIMIT 的期限"));
            }
        }
    }
    for (call, offset, given) in wait_calls(&code) {
        if given.contains("Duration::from") && !given.contains("quiet_window(") {
            found.push((line_of(offset), "等待寫死秒數,要用 HANG_LIMIT 或 quiet_window"));
        }
        if given.contains("quiet_window(") && expects_something(&code, call, offset, given) {
            found.push((line_of(offset), "quiet_window 只能用來觀察「沒有發生」,不可當正向等待的上限"));
        }
    }
    found.sort_unstable();
    found
}

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") && !path.ends_with("wall_clock_guard.rs") && !path.ends_with("support/limits.rs")
        {
            found.push(path);
        }
    }
}

#[test]
fn tests_do_not_assert_real_elapsed_time() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut paths = Vec::new();
    sources(&root, &mut paths);
    paths.sort();
    let mut all = Vec::new();
    for path in paths {
        let source = std::fs::read_to_string(&path).unwrap();
        let name = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        for (number, reason) in violations(&source) {
            let line = source.lines().nth(number - 1).unwrap_or_default();
            if !ALLOWED.iter().any(|(file, text, _)| *file == name && line.contains(text)) {
                all.push(format!("{name}:{number} {reason}:{}", line.trim()));
            }
        }
    }
    assert!(all.is_empty(), "測試依賴真實經過時間:\n{}", all.join("\n"));
}

#[test]
fn the_scan_finds_each_form() {
    for source in [
        "assert!(started.elapsed() < limit);",
        "let gap = later.duration_since(earlier);",
        "let deadline = Instant::now() + Duration::from_secs(3);",
        "const IDLE_WAIT: Duration = Duration::from_secs(10);\nrecv_timeout(IDLE_WAIT).unwrap();",
        "tokio::time::timeout(Duration::from_secs(1), reached).await;",
        "timeout(\n    std::time::Duration::from_secs(1),\n    reached,\n)",
        "client.receive_within(delay + Duration::from_secs(5)).await;",
        "beats.recv_timeout(Duration::from_millis(9)).unwrap();",
        "client.read_for(Duration::from_millis(9)).await;",
        "for _ in 0..50 {\n    tokio::time::sleep(step).await;\n}",
        "for i in 0..50 {\n    std::thread::sleep(step);\n}",
        "for attempt in 1..=50 {\n    sleep(step).await;\n}",
        "client.receive_within(quiet_window(window)).await;",
        "beats.recv_timeout(quiet_window(window)).unwrap();",
        "tokio::time::timeout(quiet_window(window), reached)\n    .await\n    .expect(\"到了\");",
        "assert!(timeout(quiet_window(window), reached).await.is_ok());",
        "device.response_within(quiet_window(window)).await.unwrap();",
        "assert!(closed_within(&mut stream, quiet_window(window)).await);",
        "const STEP_TIMEOUT: Duration = Duration::from_secs(10);\nlet deadline = Instant::now() + STEP_TIMEOUT;",
        "pub const STEP_LIMIT: Duration = Duration::from_secs(10);",
        "#[tokio::test]\nasync fn real() {\n    a.elapsed();\n}",
    ] {
        assert_eq!(violations(source).len(), 1, "{source}");
    }
}

#[test]
fn the_scan_allows_the_named_limits_quiet_windows_and_paused_tests() {
    for source in [
        "tokio::time::timeout(HANG_LIMIT, reached).await;",
        "let deadline = Instant::now() + HANG_LIMIT;",
        "client.read_for(quiet_window(Duration::from_millis(9))).await;",
        "WebSocketConnector::with_timeout(Duration::from_secs(3));",
        "reqwest::Client::builder().timeout(Duration::from_secs(3));",
        "const IDLE_LIMIT: Duration = Duration::from_secs(60);\nlet options = Options { idle: IDLE_LIMIT };",
        "const HELLO_TIMEOUT: Duration = Duration::from_secs(10);\nclock.advance(HELLO_TIMEOUT);",
        "assert!(!closed_within(&mut stream, quiet_window(window)).await);",
        "assert!(beats.recv_timeout(quiet_window(window)).is_err());",
        "tokio::time::timeout(quiet_window(window), reached).await.unwrap_err();",
        "for case in 0..3 {\n    check(case);\n}",
        "let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);",
        "// started.elapsed() 只是說明",
        "#[tokio::test(start_paused = true)]\nasync fn paused() {\n    client.read_for(Duration::from_secs(2)).await;\n    started.elapsed();\n}",
    ] {
        assert_eq!(violations(source), vec![], "{source}");
    }
}
