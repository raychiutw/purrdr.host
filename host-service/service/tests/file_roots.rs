//! 主機檔案管理的範圍核心(raychiutw/purrdr.host#297、ADR-0031):`files.roots`、主機上的 `purrdr file-roots` 指令、
//! 其餘 `files.*` 的一致回應與稽核基礎。以真正的 WebSocket client 連上主機服務,資料放在暫存位置。

use crate::support;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purrdr_host_service::audit_log::{AuditEvent, AuditLog};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    state: PathBuf,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        let root = tempfile::tempdir_in(support::test_files_directory()).unwrap();
        // Windows 的 canonicalize 回 `\\?\C:\…`;app 送的是一般寫法。
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.strip_prefix(r"\\?\").unwrap_or(&canonical));
        let home = base.join("home");
        let state = home.join("host-state");
        std::fs::create_dir_all(&state).unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.clone()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state.clone()),
            },
        )
        .await;
        Fixture {
            _root: root,
            home,
            state,
            _herdr: herdr,
            service,
        }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        assert_eq!(welcome["type"], "welcome");
        client
    }

    async fn read_only_client(&self) -> TestClient {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        client
    }

    /// 主機上的 `purrdr file-roots …`(家目錄是這個測試的家目錄)。
    fn cli(&self, arguments: &[&str]) -> Result<String, String> {
        let mut all: Vec<String> = vec!["file-roots".into()];
        all.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        all.push("--state-dir".into());
        all.push(self.state.to_string_lossy().into_owned());
        let home = self.home.to_string_lossy().into_owned();
        let environment = SocketEnvironment {
            home: Some(home.clone()),
            user_profile: Some(home),
            ..SocketEnvironment::default()
        };
        management::run(&all, Platform::current(), &environment, SystemTime::now())
    }

    fn folder(&self, relative: &str) -> PathBuf {
        let path = self.home.parent().unwrap().join(relative);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
}

fn roots_of(reply: &Value) -> Vec<String> {
    reply["roots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|root| root["path"].as_str().unwrap().to_owned())
        .collect()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn files_roots_defaults_to_the_home_directory_with_limits_and_a_setup_command() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    let reply = client.request(json!({"type": "files.roots", "request_id": "r1"})).await;

    assert_eq!(reply["type"], "files.roots.result");
    assert_eq!(reply["request_id"], "r1");
    assert_eq!(reply["roots"], json!([{"path": text(&fixture.home), "is_default": true}]));
    assert!(reply["add_command_example"].as_str().unwrap().starts_with("purrdr file-roots add "));
    let limits = &reply["limits"];
    assert_eq!(limits["text_maximum_bytes"], 1048576);
    for key in ["list_page_size", "download_chunk_bytes", "file_maximum_bytes"] {
        assert!(limits[key].as_u64().unwrap() > 0, "{key}");
    }
}

#[tokio::test]
async fn files_roots_works_for_a_read_only_device() {
    let fixture = Fixture::start().await;
    let mut client = fixture.read_only_client().await;

    let reply = client.request(json!({"type": "files.roots", "request_id": "r1"})).await;

    assert_eq!(reply["type"], "files.roots.result");
}

#[tokio::test]
async fn roots_added_or_removed_on_the_host_show_up_without_restarting() {
    let fixture = Fixture::start().await;
    let data = fixture.folder("data");
    let mut client = fixture.client().await;

    let added = fixture.cli(&["add", &text(&data)]).unwrap();
    let after_add = client.request(json!({"type": "files.roots", "request_id": "r1"})).await;
    fixture.cli(&["remove", &text(&fixture.home)]).unwrap();
    let after_remove = client.request(json!({"type": "files.roots", "request_id": "r2"})).await;

    assert!(added.contains(&text(&data)));
    assert_eq!(roots_of(&after_add), [text(&fixture.home), text(&data)]);
    assert_eq!(after_add["roots"][1]["is_default"], false);
    assert_eq!(roots_of(&after_remove), [text(&data)]);
}

#[tokio::test]
async fn the_protocol_has_no_message_that_changes_the_roots() {
    let fixture = Fixture::start().await;
    let data = fixture.folder("data");
    let mut client = fixture.client().await;

    for attempt in [
        json!({"type": "files.roots.add", "request_id": "r1", "path": text(&data)}),
        json!({"type": "files.roots.set", "request_id": "r2", "roots": [text(&data)]}),
        json!({"type": "files.roots", "request_id": "r3", "add": text(&data)}),
    ] {
        client.request(attempt).await;
    }

    let reply = client.request(json!({"type": "files.roots", "request_id": "r4"})).await;
    assert_eq!(roots_of(&reply), [text(&fixture.home)]);
    assert!(!fixture.state.join("file-roots.json").exists(), "協定訊息不會寫設定檔");
}

#[tokio::test]
async fn the_cli_lists_adds_and_removes_roots() {
    let fixture = Fixture::start().await;
    let data = fixture.folder("data");

    assert_eq!(fixture.cli(&["list"]).unwrap(), format!("{}  (default)\n", text(&fixture.home)));
    fixture.cli(&["add", &text(&data)]).unwrap();
    assert_eq!(
        fixture.cli(&["list"]).unwrap(),
        format!("{}  (default)\n{}\n", text(&fixture.home), text(&data))
    );
    fixture.cli(&["remove", &text(&data)]).unwrap();
    fixture.cli(&["remove", &text(&fixture.home)]).unwrap();
    assert!(fixture.cli(&["list"]).unwrap().starts_with("No allowed roots"));
}

#[tokio::test]
async fn the_cli_refuses_a_root_inside_the_exclusion_list() {
    let fixture = Fixture::start().await;
    let ssh = fixture.home.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();

    let result = fixture.cli(&["add", &text(&ssh)]);

    assert!(result.as_ref().is_err_and(|message| message.contains("protected location")), "{result:?}");
    assert_eq!(fixture.cli(&["list"]).unwrap(), format!("{}  (default)\n", text(&fixture.home)));
    // 主機服務資料夾本身也不行。
    assert!(fixture.cli(&["add", &text(&fixture.state)]).is_err());
}

#[tokio::test]
async fn the_cli_rejects_bad_usage_and_unusable_paths() {
    let fixture = Fixture::start().await;

    assert!(fixture.cli(&[]).is_err());
    assert!(fixture.cli(&["add"]).is_err());
    assert!(fixture.cli(&["add", "relative/path"]).is_err());
    assert!(fixture.cli(&["add", &text(&fixture.home.join("missing"))]).is_err());
    assert!(fixture.cli(&["remove", &text(&fixture.home.join("other"))]).is_err());
}

#[tokio::test]
async fn changing_the_roots_is_audited_without_a_device() {
    let fixture = Fixture::start().await;
    let data = fixture.folder("data");

    fixture.cli(&["add", &text(&data)]).unwrap();
    fixture.cli(&["remove", &text(&data)]).unwrap();

    let log = std::fs::read_to_string(fixture.state.join("logs").join("audit.log")).unwrap();
    let events: Vec<Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(events[0]["event"], "file_roots");
    assert_eq!(events[0]["action"], "added");
    assert_eq!(events[0]["path"], text(&data));
    assert_eq!(events[1]["action"], "removed");
}

/// 其餘 `files.*` 的最小請求(欄位依 schema)。
fn other_files_requests() -> Vec<(&'static str, Value, bool)> {
    vec![
        ("files.list", json!({"type": "files.list", "request_id": "q", "path": "/x"}), false),
        (
            "files.download",
            json!({"type": "files.download", "request_id": "q", "path": "/x", "offset": 0, "length": 1}),
            false,
        ),
        ("files.delete", json!({"type": "files.delete", "request_id": "q", "paths": ["/x"]}), true),
        (
            "files.rename",
            json!({"type": "files.rename", "request_id": "q", "path": "/x", "new_name": "y"}),
            true,
        ),
        ("files.mkdir", json!({"type": "files.mkdir", "request_id": "q", "path": "/x"}), true),
        (
            "files.move",
            json!({"type": "files.move", "request_id": "q", "paths": ["/x"], "destination_directory": "/y"}),
            true,
        ),
        (
            "files.copy",
            json!({"type": "files.copy", "request_id": "q", "paths": ["/x"], "destination_directory": "/y"}),
            true,
        ),
        ("files.text.read", json!({"type": "files.text.read", "request_id": "q", "path": "/x"}), false),
        (
            "files.text.write",
            json!({"type": "files.text.write", "request_id": "q", "path": "/x", "text": "t"}),
            true,
        ),
    ]
}

#[tokio::test]
async fn files_messages_not_implemented_yet_answer_files_unsupported_without_closing_the_connection() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    for (name, request, _) in other_files_requests() {
        if matches!(name, "files.delete" | "files.rename" | "files.mkdir") {
            continue; // #301 已實作,測試在 files_mutate.rs
        }
        let reply = client.request(request).await;
        assert_eq!(reply["type"], "error", "{name}");
        assert_eq!(reply["code"], "files_unsupported", "{name}");
        assert_eq!(reply["request_id"], "q", "{name}");
    }
    let still_alive = client.request(json!({"type": "files.roots", "request_id": "r9"})).await;
    assert_eq!(still_alive["type"], "files.roots.result");
}

#[tokio::test]
async fn a_read_only_device_is_refused_for_every_write_class_files_message_and_nothing_else() {
    let fixture = Fixture::start().await;
    let mut client = fixture.read_only_client().await;

    for (name, request, is_write) in other_files_requests() {
        let reply = client.request(request).await;
        let expected = if is_write { "read_only_device" } else { "files_unsupported" };
        assert_eq!(reply["code"], expected, "{name}");
    }
}

#[tokio::test]
async fn welcome_does_not_declare_file_management_until_every_files_message_works() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;

    let features: Vec<&str> = welcome["features"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!features.contains(&"file_management"), "{features:?}");
}

#[test]
fn the_files_audit_event_carries_who_what_where_and_result_but_no_content() {
    let state = tempfile::tempdir().unwrap();
    let audit = AuditLog::new(state.path());

    audit.record(
        AuditEvent::FilesAction {
            device_id: "d1".into(),
            action: "move",
            path: "/Users/demo/a.txt".into(),
            destination_path: Some("/Users/demo/archive/a.txt".into()),
            result: "files_already_exists".into(),
            size: None,
        },
        SystemTime::now(),
    );

    let log = std::fs::read_to_string(state.path().join("logs").join("audit.log")).unwrap();
    let event: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(event["event"], "files_action");
    assert_eq!(event["device_id"], "d1");
    assert_eq!(event["action"], "move");
    assert_eq!(event["path"], "/Users/demo/a.txt");
    assert_eq!(event["destination_path"], "/Users/demo/archive/a.txt");
    assert_eq!(event["result"], "files_already_exists");
    assert!(event["time"].is_string());
    let mut keys: Vec<&String> = event.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["action", "destination_path", "device_id", "event", "path", "result", "time"],
        "沒有內容欄位"
    );
}

#[test]
fn the_files_messages_have_the_agreed_write_marks_and_no_message_edits_roots() {
    let schema: Value = serde_json::from_str(include_str!("../../../protocol/host-service.schema.json")).unwrap();
    let definitions = &schema["$defs"];
    let mut writes = Vec::new();
    let mut files_types = Vec::new();
    for variant in definitions["ClientMessage"]["oneOf"].as_array().unwrap() {
        let name = variant["$ref"].as_str().unwrap().rsplit('/').next().unwrap();
        let kind = definitions[name]["properties"]["type"]["const"].as_str().unwrap();
        if kind.starts_with("files.") {
            files_types.push(kind.to_owned());
            if definitions[name]["x-write"] == true {
                writes.push(kind.to_owned());
            }
        }
    }
    files_types.sort();
    writes.sort();
    assert_eq!(
        files_types,
        [
            "files.copy",
            "files.delete",
            "files.download",
            "files.list",
            "files.mkdir",
            "files.move",
            "files.rename",
            "files.roots",
            "files.text.read",
            "files.text.write"
        ]
    );
    assert_eq!(
        writes,
        ["files.copy", "files.delete", "files.mkdir", "files.move", "files.rename", "files.text.write"]
    );
}
