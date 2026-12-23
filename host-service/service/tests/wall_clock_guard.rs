//! 測試不斷言真實經過時間(raychiutw/purrdr.host#474):慢的 CI 機器會誤判。
//!
//! - 防卡死的上限只有一個:`support::limits::HANG_LIMIT`。它只在行為沒發生時讓測試紅燈,不是行為斷言。
//! - 「這段時間內沒有事情發生」的觀察窗寫成 `quiet_window(…)`:機器慢只會讓它更容易通過。
//! - 行為要看的是明確條件:閘門(`FakeHerdr::hold_next`)、注入的時鐘、訊息順序、讀取位元組數。
//! - 暫停時鐘(`start_paused`)的測試函式本體用的是虛擬時間,不掃。
//!
//! 掃描只認得直接寫在呼叫裡的時間與名稱像上限的常數;經其他變數轉手的寫法掃不到,審查時仍要看。

use std::path::{Path, PathBuf};

/// (相對 `tests/` 的檔名, 該行含有的文字, 原因)。逐條附原因,盡量不加。
const ALLOWED: [(&str, &str, &str); 1] = [(
    "support/mod.rs",
    "const BEFORE_HERDR_REQUEST_TIMEOUT",
    "`wait_for_request` 要在主機的 herdr 請求逾時(10 秒)前看到請求,之後的重讀會讓它誤判;拿掉要先讓逾時可注入。",
)];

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
        let trimmed = line.trim_start().trim_start_matches("pub ");
        if let Some((name, rest)) = trimmed.strip_prefix("const ").and_then(|rest| rest.split_once(':'))
            && LIMIT_NAMES.iter().any(|part| name.contains(part))
            && rest.contains("Duration::from")
        {
            found.push((number, "另立等待上限常數,要用 HANG_LIMIT"));
        }
    }
    let lines: Vec<&str> = code.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let indent = &line[..line.len() - line.trim_start().len()];
        if line.trim_start().starts_with("for _ in 0..") {
            let end = format!("{indent}}}");
            if lines[index + 1..].iter().take_while(|body| **body != end).any(|body| body.contains("sleep(")) {
                found.push((index + 1, "以重試次數當等待上限,要用 HANG_LIMIT 的期限"));
            }
        }
    }
    let calls = FIRST_ARGUMENT_CALLS
        .iter()
        .map(|call| (call, true))
        .chain(ANY_ARGUMENT_CALLS.iter().map(|call| (call, false)));
    for (call, first_only) in calls {
        for (offset, _) in code.match_indices(call) {
            // `with_timeout(` 這類產品設定不是測試的等待上限。
            if code[..offset].ends_with(|character: char| character.is_alphanumeric() || character == '_') && first_only {
                continue;
            }
            let given = arguments(&code[offset + call.len()..], first_only);
            if given.contains("Duration::from") && !given.contains("quiet_window(") {
                found.push((line_of(offset), "等待寫死秒數,要用 HANG_LIMIT 或 quiet_window"));
            }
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
        "const STEP_TIMEOUT: Duration = Duration::from_secs(10);",
        "tokio::time::timeout(Duration::from_secs(1), reached).await;",
        "timeout(\n    std::time::Duration::from_secs(1),\n    reached,\n)",
        "client.receive_within(delay + Duration::from_secs(5)).await;",
        "beats.recv_timeout(Duration::from_millis(9)).unwrap();",
        "client.read_for(Duration::from_millis(9)).await;",
        "for _ in 0..50 {\n    tokio::time::sleep(step).await;\n}",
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
        "let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);",
        "// started.elapsed() 只是說明",
        "#[tokio::test(start_paused = true)]\nasync fn paused() {\n    client.read_for(Duration::from_secs(2)).await;\n    started.elapsed();\n}",
    ] {
        assert_eq!(violations(source), vec![], "{source}");
    }
}
