//! 主機檔案管理 4/7(raychiutw/purrdr.host#300):`files.text.read`／`files.text.write`。
//! 以真正的 WebSocket client 連上主機服務,從連線層驗行為。

use crate::support;

use std::path::{Path, PathBuf};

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

    fn file(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.home.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn audit(&self) -> Vec<Value> {
        std::fs::read_to_string(self.state.join("logs").join("audit.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|event: &Value| event["event"] == "files_action")
            .collect()
    }

    fn roots_cli(&self, arguments: &[&str]) {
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
        management::run(&all, Platform::current(), &environment, std::time::SystemTime::now()).unwrap();
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

async fn read(client: &mut TestClient, path: &Path) -> Value {
    client.request(json!({"type": "files.text.read", "request_id": "r", "path": text(path)})).await
}

async fn write(client: &mut TestClient, path: &Path, body: &str, expected: Option<&str>) -> Value {
    let mut message = json!({"type": "files.text.write", "request_id": "w", "path": text(path), "text": body});
    if let Some(expected) = expected {
        message["expected_version"] = json!(expected);
    }
    client.request(message).await
}

fn temporaries(directory: &Path) -> Vec<String> {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".purrdr-tmp"))
        .collect()
}

#[tokio::test]
async fn reading_a_text_file_returns_its_text_size_and_a_version() {
    let fixture = Fixture::start().await;
    let path = fixture.file("notes/todo.md", "買牛奶 ☕\n".as_bytes());
    let mut client = fixture.client().await;

    let reply = read(&mut client, &path).await;

    assert_eq!(reply["type"], "files.text.read.result");
    assert_eq!(reply["request_id"], "r");
    assert_eq!(reply["path"], text(&path));
    assert_eq!(reply["text"], "買牛奶 ☕\n");
    assert_eq!(reply["size"], "買牛奶 ☕\n".len());
    assert!(!reply["version"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn a_file_of_exactly_one_mebibyte_reads_but_one_byte_more_is_too_large() {
    let fixture = Fixture::start().await;
    let exact = fixture.file("exact.txt", &vec![b'a'; 1024 * 1024]);
    let over = fixture.file("over.txt", &vec![b'a'; 1024 * 1024 + 1]);
    let mut client = fixture.client().await;

    let ok = read(&mut client, &exact).await;
    let too_large = read(&mut client, &over).await;

    assert_eq!(ok["type"], "files.text.read.result");
    assert_eq!(too_large["type"], "error");
    assert_eq!(too_large["code"], "files_too_large");
    assert_eq!(too_large["file_size"], 1024 * 1024 + 1);
    let text = "a".repeat(1024 * 1024 + 2);
    for (path, body, version, size) in [(&exact, text.as_str(), None, text.len()), (&over, "x", Some("v"), 1024 * 1024 + 1)] {
        let refused = write(&mut client, path, body, version).await;
        assert_eq!(
            (&refused["code"], &refused["file_size"]),
            (&json!("files_too_large"), &json!(size)),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn a_file_that_is_not_utf8_is_refused_with_its_own_code() {
    let fixture = Fixture::start().await;
    let path = fixture.file("latin1.txt", &[0x68, 0xe9, 0xff, 0xfe]);
    let mut client = fixture.client().await;

    let reply = read(&mut client, &path).await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "files_not_utf8");
}

#[tokio::test]
async fn reading_a_folder_or_a_missing_file_is_refused() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("folder");
    std::fs::create_dir(&folder).unwrap();
    let mut client = fixture.client().await;

    let folder_reply = read(&mut client, &folder).await;
    let missing = read(&mut client, &fixture.home.join("missing.txt")).await;

    assert_eq!(folder_reply["code"], "files_not_file");
    assert_eq!(missing["code"], "files_not_found");
}

#[tokio::test]
async fn paths_outside_the_roots_or_in_the_exclusion_list_are_refused_for_read_and_write() {
    let fixture = Fixture::start().await;
    let outside = fixture.home.parent().unwrap().join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let env_file = fixture.file(".env", b"TOKEN=1");
    let ssh_key = fixture.file(".ssh/id_ed25519", b"key");
    let state_file = fixture.state.join("device-tokens.json");
    std::fs::write(&state_file, "{}").unwrap();
    let mut client = fixture.client().await;

    assert_eq!(read(&mut client, &outside).await["code"], "files_out_of_scope");
    assert_eq!(write(&mut client, &outside, "x", Some("v")).await["code"], "files_out_of_scope");
    for protected in [&env_file, &ssh_key, &state_file] {
        assert_eq!(read(&mut client, protected).await["code"], "files_not_found", "{protected:?}");
        assert_eq!(write(&mut client, protected, "x", Some("v")).await["code"], "files_not_found", "{protected:?}");
        assert_eq!(write(&mut client, protected, "x", None).await["code"], "files_not_found", "{protected:?}");
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
    assert_eq!(std::fs::read(&env_file).unwrap(), b"TOKEN=1");
}

#[tokio::test]
async fn writing_with_the_current_version_replaces_the_text_and_returns_the_new_version() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"old");
    let mut client = fixture.client().await;
    let version = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();

    let reply = write(&mut client, &path, "新的內容", Some(&version)).await;

    assert_eq!(reply["type"], "files.text.write.result");
    assert_eq!(reply["status"], "written");
    assert_eq!(reply["path"], text(&path));
    assert_eq!(reply["size"], "新的內容".len());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "新的內容");
    let again = read(&mut client, &path).await;
    assert_eq!(again["version"], reply["version"], "寫入回的版本就是之後讀到的版本");
    assert_ne!(reply["version"].as_str().unwrap(), version);
    assert!(temporaries(&fixture.home).is_empty());
}

#[tokio::test]
async fn a_stale_version_does_not_overwrite_and_returns_the_current_version() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"first");
    let mut client = fixture.client().await;
    let stale = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();
    // Agent 同時改了檔案。
    std::fs::write(&path, "agent edit, longer").unwrap();
    let current = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();

    let reply = write(&mut client, &path, "phone edit", Some(&stale)).await;

    assert_eq!(reply["type"], "files.text.write.result");
    assert_eq!(reply["status"], "version_mismatch");
    assert_eq!(reply["version"], current);
    assert_eq!(reply["size"], "agent edit, longer".len());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "agent edit, longer");
    assert!(temporaries(&fixture.home).is_empty());
}

#[tokio::test]
async fn writing_without_a_version_creates_a_new_file_and_refuses_an_existing_one() {
    let fixture = Fixture::start().await;
    let existing = fixture.file("exists.txt", b"keep");
    let fresh = fixture.home.join("fresh.txt");
    let mut client = fixture.client().await;

    let created = write(&mut client, &fresh, "hello", None).await;
    let refused = write(&mut client, &existing, "overwrite", None).await;

    assert_eq!(created["status"], "written");
    assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "hello");
    assert_eq!(refused["type"], "error");
    assert_eq!(refused["code"], "files_already_exists");
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
}

#[tokio::test]
async fn writing_with_a_version_to_a_missing_file_is_not_found_and_creates_nothing() {
    let fixture = Fixture::start().await;
    let missing = fixture.home.join("gone.txt");
    let mut client = fixture.client().await;

    let reply = write(&mut client, &missing, "x", Some("abc")).await;

    assert_eq!(reply["code"], "files_not_found");
    assert!(!missing.exists());
}

#[tokio::test]
async fn a_new_file_needs_an_existing_folder_and_never_creates_parents() {
    let fixture = Fixture::start().await;
    let nested = fixture.home.join("no").join("such").join("dir.txt");
    let mut client = fixture.client().await;

    let reply = write(&mut client, &nested, "x", None).await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "files_not_found");
    assert!(!fixture.home.join("no").exists());
}

#[tokio::test]
async fn writing_text_over_one_mebibyte_is_refused_and_the_file_is_untouched() {
    let fixture = Fixture::start().await;
    let path = fixture.file("big.txt", b"small");
    let mut client = fixture.client().await;
    let version = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();

    let exact = write(&mut client, &path, &"a".repeat(1024 * 1024), Some(&version)).await;
    let current = exact["version"].as_str().unwrap().to_owned();
    let over = write(&mut client, &path, &"a".repeat(1024 * 1024 + 1), Some(&current)).await;

    assert_eq!(exact["status"], "written");
    assert_eq!(over["type"], "error");
    assert_eq!(over["code"], "files_too_large");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 1024 * 1024);
}

#[tokio::test]
async fn writing_to_a_folder_is_refused() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("folder");
    std::fs::create_dir(&folder).unwrap();
    let mut client = fixture.client().await;

    let reply = write(&mut client, &folder, "x", None).await;

    assert!(matches!(reply["code"].as_str(), Some("files_already_exists" | "files_not_file")), "{reply}");
    assert!(folder.is_dir());
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_pointing_outside_the_roots_cannot_be_read_or_written() {
    let fixture = Fixture::start().await;
    let outside = fixture.home.parent().unwrap().join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let link = fixture.home.join("link.txt");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let mut client = fixture.client().await;

    assert_eq!(read(&mut client, &link).await["code"], "files_out_of_scope");
    assert_eq!(write(&mut client, &link, "x", None).await["code"], "files_out_of_scope");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
}

#[tokio::test]
async fn a_read_only_device_can_read_but_not_write() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"original");
    let mut client = fixture.read_only_client().await;

    let reply = read(&mut client, &path).await;
    let refused = write(&mut client, &path, "changed", Some(reply["version"].as_str().unwrap())).await;

    assert_eq!(reply["type"], "files.text.read.result");
    assert_eq!(refused["type"], "error");
    assert_eq!(refused["code"], "read_only_device");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
}

#[tokio::test]
async fn a_dropped_connection_never_leaves_a_half_written_file() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"original");
    let mut client = fixture.client().await;
    let version = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();
    let body = "x".repeat(1024 * 1024);

    // 送出寫入後不等回應就斷線。
    client
        .send(json!({"type": "files.text.write", "request_id": "w", "path": text(&path), "text": body, "expected_version": version}))
        .await;
    drop(client);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let after = std::fs::read(&path).unwrap();
    assert!(
        after == b"original" || after == body.as_bytes(),
        "只能是舊內容或完整的新內容,實際長度 {}",
        after.len()
    );
    assert!(temporaries(&fixture.home).is_empty());
}

#[tokio::test]
async fn writes_are_audited_with_device_path_result_and_size_but_never_the_content() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"old");
    let mut client = fixture.client().await;
    let version = read(&mut client, &path).await["version"].as_str().unwrap().to_owned();

    write(&mut client, &path, "TOP-SECRET-CONTENT", Some(&version)).await;
    write(&mut client, &path, "TOP-SECRET-CONTENT-2", Some(&version)).await;
    write(&mut client, &fixture.home.join(".env"), "TOP-SECRET-CONTENT-3", None).await;

    let events = fixture.audit();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["action"], "text_write");
    assert_eq!(events[0]["path"], text(&path));
    assert_eq!(events[0]["result"], "ok");
    assert_eq!(events[0]["size"], "TOP-SECRET-CONTENT".len());
    assert!(!events[0]["device_id"].as_str().unwrap().is_empty());
    assert_eq!(events[1]["result"], "version_mismatch");
    assert_eq!(events[2]["result"], "files_not_found");
    let raw = std::fs::read_to_string(fixture.state.join("logs").join("audit.log")).unwrap();
    assert!(!raw.contains("TOP-SECRET"), "稽核不含內容");
}

#[tokio::test]
async fn a_read_only_devices_refused_write_is_not_audited_as_a_files_action() {
    let fixture = Fixture::start().await;
    let path = fixture.file("todo.md", b"original");
    let mut client = fixture.read_only_client().await;

    write(&mut client, &path, "changed", Some("v")).await;

    assert!(fixture.audit().is_empty());
}

#[tokio::test]
async fn a_root_added_on_the_host_makes_its_files_writable_without_restarting() {
    let fixture = Fixture::start().await;
    let data = fixture.home.parent().unwrap().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let target = data.join("a.txt");
    let mut client = fixture.client().await;

    let before = write(&mut client, &target, "x", None).await;
    fixture.roots_cli(&["add", &text(&data)]);
    let after = write(&mut client, &target, "x", None).await;

    assert_eq!(before["code"], "files_out_of_scope");
    assert_eq!(after["status"], "written");
}
