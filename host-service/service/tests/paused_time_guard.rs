//! 暫停時鐘(`start_paused`)的測試不能用真的 I/O 連線(TCP 或橋接子行程,#354):
//! runtime 等它時虛擬時間會被瞬間推進,結果取決於作業系統何時送達。這種測試的連線一律用 `TestClient::connect_websocket_in_memory`
//! (或不連線)。逐個 `#[tokio::test…start_paused…]` 的函式本體掃描,經 helper 間接連線的掃不到。

use std::path::Path;

const FORBIDDEN: [&str; 4] = [
    "TestClient::connect(",
    "TestClient::connect_with_token(",
    "TestClient::connect_through_bridge(",
    "TestClient::connect_with_token_in_process(",
];

/// 找出 `start_paused` 測試函式本體裡的違規呼叫:回 (函式名, 呼叫)。
fn violations(source: &str) -> Vec<(String, &'static str)> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(attribute) = rest.find("#[tokio::test") {
        rest = &rest[attribute..];
        let line_end = rest.find('\n').unwrap_or(rest.len());
        let paused = rest[..line_end].contains("start_paused");
        let after = &rest[line_end..];
        let next = after.find("#[tokio::test").or_else(|| after.find("\n#[test]")).unwrap_or(after.len());
        let body = &after[..next];
        if paused {
            let name = body
                .split("fn ")
                .nth(1)
                .and_then(|text| text.split('(').next())
                .unwrap_or("?")
                .trim()
                .to_owned();
            for call in FORBIDDEN {
                if body.contains(call) {
                    found.push((name.clone(), call));
                }
            }
        }
        rest = &rest[line_end..];
    }
    found
}

#[test]
fn paused_time_tests_never_connect_over_real_io() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut all = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") || path.ends_with("paused_time_guard.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for (name, call) in violations(&source) {
            all.push(format!("{}::{name} 呼叫 {call}", path.file_name().unwrap().to_string_lossy()));
        }
    }
    assert!(all.is_empty(), "暫停時鐘的測試用真的 I/O 連線:\n{}", all.join("\n"));
}

#[test]
fn the_scan_finds_a_paused_test_that_connects_and_ignores_the_others() {
    let source = "#[tokio::test(start_paused = true)]\nasync fn paused() {\n    let c = TestClient::connect(&s).await;\n}\n\n#[tokio::test]\nasync fn real_time() {\n    let c = TestClient::connect(&s).await;\n}\n\n#[tokio::test(start_paused = true)]\nasync fn fine() {\n    let c = TestClient::connect_websocket_in_memory(&s).await;\n}\n\n#[tokio::test(start_paused = true)]\nasync fn over_tcp() {\n    let c = TestClient::connect_with_token_in_process(&s, t).await;\n}\n";
    assert_eq!(
        violations(source),
        vec![
            ("paused".to_owned(), "TestClient::connect("),
            ("over_tcp".to_owned(), "TestClient::connect_with_token_in_process(")
        ]
    );
}
