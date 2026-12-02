//! `purrdr-host-service claude-hook`:Claude 的 hook 指令(raychiutw/purrdr.host#128、ADR-0020)。
//! 只對 herdr Pane 內的 session 作用，把事件交給主機服務;任何出錯都放手(結束碼 0、不輸出、不拖慢 Claude)。
//!
//! 外部行為只看子行程的結束碼與輸出，以及主機服務事件日誌的內容(家目錄是暫存資料夾，絕不碰真正的家目錄)。

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use purrdr_host_service::running_service;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::json;
use support::{FakeHerdr, FileServiceOptions, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    /// 主機服務的資料夾在家目錄的預設位置(hook 就在那裡找 `running.json` 與權杖)。
    async fn start() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".purrdr/host-service");
        std::fs::create_dir_all(&state).unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.path().to_owned()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state.clone()),
            },
        )
        .await;
        running_service::write(&state, service.local_addr().port()).unwrap();
        Fixture { home, _herdr: herdr, service }
    }

    fn transcript_path(&self) -> PathBuf {
        self.home.path().join(format!(".claude/projects/-Users-demo-garden/{CLAUDE_SESSION}.jsonl"))
    }

    fn write_transcript(&self) {
        let path = self.transcript_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines = [
            json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-01T08:00:00.000Z", "message": {"role": "user", "content": "你好"}}),
            json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-12-01T08:00:01.000Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "第一批"}]}}),
        ];
        std::fs::write(path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    }

    fn hook_input(&self) -> String {
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": CLAUDE_SESSION,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "cwd": "/Users/demo/garden",
            "tool_name": "Bash",
            "tool_use_id": "toolu_1",
            "tool_input": {"command": "echo 機密內容"}
        })
        .to_string()
    }

    fn journal_events(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(self.home.path().join(".purrdr/host-service/journal")) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "jsonl"))
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap().lines().count())
            .sum()
    }
}

struct HookRun {
    stdout: String,
    stderr: String,
    code: Option<i32>,
    elapsed: Duration,
}

/// 在 herdr Pane 裡(`HERDR_ENV=1`、`HERDR_PANE_ID`)或不在(`herdr_pane: None`)執行 hook;子行程阻塞，所以放到 blocking 執行緒。
async fn run_hook(home: &Path, herdr_pane: Option<&str>, input: String) -> HookRun {
    match herdr_pane {
        Some(pane) => run_hook_with_env(home, &[("HERDR_ENV", "1"), ("HERDR_PANE_ID", pane)], input).await,
        None => run_hook_with_env(home, &[], input).await,
    }
}

/// 只設定指定的 herdr 環境變數(其餘移除)執行 hook。
async fn run_hook_with_env(home: &Path, variables: &[(&str, &str)], input: String) -> HookRun {
    let home = home.to_owned();
    let variables: Vec<(String, String)> = variables.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
    tokio::task::spawn_blocking(move || {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"));
        command
            .arg("claude-hook")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("HERDR_ENV")
            .env_remove("HERDR_PANE_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.envs(variables);
        let started = Instant::now();
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input.as_bytes());
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        HookRun {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: output.status.code(),
            elapsed: started.elapsed(),
        }
    })
    .await
    .unwrap()
}

fn assert_silent_success(run: &HookRun) {
    assert_eq!(run.code, Some(0));
    assert_eq!(run.stdout, "", "不輸出任何東西，Claude 才照常");
    assert_eq!(run.stderr, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn inside_a_herdr_pane_the_event_reaches_the_service_and_the_text_lands_in_the_journal() {
    let fixture = Fixture::start().await;
    fixture.write_transcript();

    let run = run_hook(fixture.home.path(), Some("w1:p6"), fixture.hook_input()).await;

    assert_silent_success(&run);
    assert_eq!(fixture.journal_events(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn outside_herdr_the_hook_does_nothing() {
    let fixture = Fixture::start().await;
    fixture.write_transcript();

    let without_herdr = run_hook(fixture.home.path(), None, fixture.hook_input()).await;
    let empty_pane = run_hook(fixture.home.path(), Some(""), fixture.hook_input()).await;
    let pane_without_marker = run_hook_with_env(fixture.home.path(), &[("HERDR_PANE_ID", "w1:p6")], fixture.hook_input()).await;

    assert_silent_success(&without_herdr);
    assert_silent_success(&empty_pane);
    assert_silent_success(&pane_without_marker);
    assert_eq!(fixture.journal_events(), 0, "herdr 以外的 session 不作用");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_running_service_or_with_unreadable_input_the_hook_still_lets_go() {
    let home = tempfile::tempdir().unwrap();
    let input = json!({"hook_event_name": "Stop", "session_id": CLAUDE_SESSION, "transcript_path": "/x/y.jsonl"}).to_string();

    let no_service = run_hook(home.path(), Some("w1:p6"), input).await;
    let garbage = run_hook(home.path(), Some("w1:p6"), "{not json".to_owned()).await;
    let empty = run_hook(home.path(), Some("w1:p6"), String::new()).await;

    for run in [&no_service, &garbage, &empty] {
        assert_silent_success(run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_event_does_not_make_the_hook_fail() {
    let fixture = Fixture::start().await;
    fixture.write_transcript();
    std::fs::write(fixture.home.path().join(".purrdr/host-service/hook-token"), "stale-token\n").unwrap();

    let run = run_hook(fixture.home.path(), Some("w1:p6"), fixture.hook_input()).await;

    assert_silent_success(&run);
    assert_eq!(fixture.journal_events(), 0);
    drop(fixture.service);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_never_answers_does_not_hold_claude_up() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".purrdr/host-service");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("hook-token"), "token\n").unwrap();
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    running_service::write(&state, silent.local_addr().unwrap().port()).unwrap();
    let accepting = std::thread::spawn(move || {
        let connections: Vec<_> = silent.incoming().take(1).flatten().collect();
        std::thread::sleep(Duration::from_secs(8));
        drop(connections);
    });
    let input = json!({"hook_event_name": "Stop", "session_id": CLAUDE_SESSION, "transcript_path": "/x/y.jsonl"}).to_string();

    let run = run_hook(home.path(), Some("w1:p6"), input).await;

    assert_silent_success(&run);
    assert!(run.elapsed < Duration::from_secs(6), "等了 {:?}", run.elapsed);
    drop(accepting);
}
