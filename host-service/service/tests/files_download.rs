//! 主機檔案管理的下載與上傳範圍(raychiutw/purrdr.host#299、ADR-0031):`files.download`、檔案管理情境下的 `folder.upload.*`。
//! 以真正的 WebSocket client 連上主機服務,家目錄、範圍外資料夾與主機服務資料夾都是暫存資料夾。

use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    outside: PathBuf,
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
        let outside = base.join("outside");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.clone()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state),
            },
        )
        .await;
        Fixture {
            _root: root,
            home,
            outside,
            _herdr: herdr,
            service,
        }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        client
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.home.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn download(path: &Path, offset: usize, length: usize, version: Option<&str>) -> Value {
    let mut message = json!({"type": "files.download", "request_id": format!("d{offset}"), "path": text(path), "offset": offset, "length": length});
    if let Some(version) = version {
        message["version"] = json!(version);
    }
    message
}

fn decoded(reply: &Value) -> Vec<u8> {
    STANDARD.decode(reply["bytes"].as_str().unwrap()).unwrap()
}

fn assert_error(reply: &Value, code: &str) {
    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], code, "{reply}");
}

// ---- 下載 ----

#[tokio::test]
async fn a_file_downloads_in_chunks_with_a_version_until_end_of_file() {
    let fixture = Fixture::start().await;
    let file = fixture.write("notes.txt", b"hello world");
    let mut client = fixture.client().await;

    let first = client.request(download(&file, 0, 6, None)).await;
    let version = first["version"].as_str().unwrap().to_owned();
    let last = client.request(download(&file, 6, 6, Some(&version))).await;
    let past_end = client.request(download(&file, 11, 6, Some(&version))).await;

    assert_eq!(first["type"], "files.download.result");
    assert_eq!(decoded(&first), b"hello ");
    assert_eq!((first["size"].as_u64(), first["end_of_file"].as_bool()), (Some(11), Some(false)));
    assert_eq!(decoded(&last), b"world");
    assert_eq!(last["end_of_file"], true);
    assert_eq!(last["version"], first["version"]);
    assert_eq!((past_end["bytes"].as_str(), past_end["end_of_file"].as_bool()), (Some(""), Some(true)));
}

#[tokio::test]
async fn a_file_that_changes_between_chunks_is_a_version_mismatch() {
    let fixture = Fixture::start().await;
    let file = fixture.write("notes.txt", b"hello world");
    let mut client = fixture.client().await;
    let first = client.request(download(&file, 0, 6, None)).await;
    let version = first["version"].as_str().unwrap().to_owned();

    std::fs::write(&file, b"hello brave new world").unwrap();
    let reply = client.request(download(&file, 6, 6, Some(&version))).await;

    assert_error(&reply, "files_version_mismatch");
}

#[tokio::test]
async fn chunks_after_the_first_must_carry_a_version() {
    let fixture = Fixture::start().await;
    let file = fixture.write("notes.txt", b"hello world");
    let mut client = fixture.client().await;

    let reply = client.request(download(&file, 6, 6, None)).await;

    assert_error(&reply, "invalid_message");
}

#[tokio::test]
async fn one_chunk_never_exceeds_the_advertised_chunk_size_however_much_is_asked() {
    let fixture = Fixture::start().await;
    let file = fixture.write("big.bin", &vec![7u8; 3 * 1024 * 1024]);
    let mut client = fixture.client().await;
    let roots = client.request(json!({"type": "files.roots", "request_id": "r"})).await;
    let chunk_limit = roots["limits"]["download_chunk_bytes"].as_u64().unwrap() as usize;

    let reply = client.request(download(&file, 0, 100 * 1024 * 1024, None)).await;

    assert_eq!(decoded(&reply).len(), chunk_limit);
    assert!(chunk_limit <= 64 * 1024 * 1024);
    assert_eq!(reply["end_of_file"], false);
}

#[tokio::test]
async fn a_file_over_the_host_limit_is_too_large() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("huge.bin");
    let mut client = fixture.client().await;
    let roots = client.request(json!({"type": "files.roots", "request_id": "r"})).await;
    let limit = roots["limits"]["file_maximum_bytes"].as_u64().unwrap();
    std::fs::File::create(&file).unwrap().set_len(limit + 1).unwrap();

    let reply = client.request(download(&file, 0, 1024, None)).await;

    assert_error(&reply, "files_too_large");
}

#[tokio::test]
async fn a_folder_is_not_a_file_and_a_missing_path_is_not_found() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join("sub")).unwrap();
    let mut client = fixture.client().await;

    let folder = client.request(download(&fixture.home.join("sub"), 0, 10, None)).await;
    let missing = client.request(download(&fixture.home.join("missing"), 0, 10, None)).await;

    assert_error(&folder, "files_not_file");
    assert_error(&missing, "files_not_found");
}

#[tokio::test]
async fn paths_outside_the_roots_or_excluded_are_refused() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.outside.join("secret.txt"), "secret").unwrap();
    std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
    std::fs::write(fixture.home.join(".ssh").join("id_ed25519"), "key").unwrap();
    let mut client = fixture.client().await;

    let outside = client.request(download(&fixture.outside.join("secret.txt"), 0, 10, None)).await;
    let traversal = client
        .request(download(&fixture.home.join("..").join("outside").join("secret.txt"), 0, 10, None))
        .await;
    let excluded = client.request(download(&fixture.home.join(".ssh").join("id_ed25519"), 0, 10, None)).await;
    let state = client
        .request(download(&fixture.home.join("host-state").join("devices.json"), 0, 10, None))
        .await;

    assert_error(&outside, "files_out_of_scope");
    assert_error(&traversal, "files_out_of_scope");
    assert_error(&excluded, "files_not_found");
    assert_error(&state, "files_not_found");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_pointing_outside_the_roots_is_refused() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.outside.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(fixture.outside.join("secret.txt"), fixture.home.join("link.txt")).unwrap();
    let mut client = fixture.client().await;

    let reply = client.request(download(&fixture.home.join("link.txt"), 0, 10, None)).await;

    assert_error(&reply, "files_out_of_scope");
}

#[tokio::test]
async fn a_read_only_device_can_download() {
    let fixture = Fixture::start().await;
    let file = fixture.write("notes.txt", b"hi");
    let device = fixture.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&fixture.service, Some(&device.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;

    let reply = client.request(download(&file, 0, 10, None)).await;

    assert_eq!(reply["type"], "files.download.result");
}

#[tokio::test]
async fn cancelling_a_download_leaves_nothing_behind_on_the_host() {
    let fixture = Fixture::start().await;
    let file = fixture.write("big.bin", &vec![1u8; 3 * 1024 * 1024]);
    let before = names(&fixture.home);
    let mut client = fixture.client().await;
    client.request(download(&file, 0, 1024 * 1024, None)).await;

    // 取消 = 不再送下一塊並斷線。
    drop(client);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(names(&fixture.home), before);
    let mut again = fixture.client().await;
    let reply = again.request(download(&file, 0, 10, None)).await;
    assert_eq!(reply["type"], "files.download.result");
}

#[tokio::test]
async fn downloads_are_audited_without_content_and_refusals_with_their_code() {
    let fixture = Fixture::start().await;
    let file = fixture.write("notes.txt", b"TOP-SECRET-CONTENT");
    let mut client = fixture.client().await;

    let first = client.request(download(&file, 0, 100, None)).await;
    client.request(download(&fixture.outside.join("secret.txt"), 0, 100, None)).await;

    let audit = fixture.service.audit_log();
    let lines: Vec<Value> = audit.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let actions: Vec<&Value> = lines.iter().filter(|line| line["event"] == "files_action").collect();
    assert_eq!(actions.len(), 2, "{audit}");
    assert_eq!(actions[0]["action"], "download");
    assert_eq!(actions[0]["path"], text(&file));
    assert_eq!(actions[0]["result"], "ok");
    assert_eq!(actions[0]["size"], 18);
    assert_eq!(actions[1]["result"], "files_out_of_scope");
    assert!(!audit.contains("TOP-SECRET-CONTENT"));
    assert!(!audit.contains(first["bytes"].as_str().unwrap()));
}

// ---- 上傳(檔案管理情境) ----

fn upload_start(folder: &Path, name: &str, size: usize) -> Value {
    json!({"type": "folder.upload.start", "request_id": "u1", "folder": text(folder), "name": name, "size": size})
}

fn upload_chunk(offset: usize, bytes: &[u8]) -> Value {
    json!({"type": "folder.upload.chunk", "request_id": format!("c{offset}"), "upload_id": "u1", "offset": offset, "bytes": STANDARD.encode(bytes)})
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn in_file_management_an_upload_outside_the_roots_is_refused_and_writes_nothing() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    client.request(json!({"type": "files.roots", "request_id": "r"})).await;

    let reply = client.request(upload_start(&fixture.outside, "a.txt", 3)).await;

    assert_error(&reply, "files_out_of_scope");
    assert!(names(&fixture.outside).is_empty());
}

#[tokio::test]
async fn in_file_management_an_upload_inside_the_roots_never_overwrites_and_is_audited() {
    let fixture = Fixture::start().await;
    let existing = fixture.write("a.txt", b"original");
    let mut client = fixture.client().await;
    client.request(json!({"type": "files.roots", "request_id": "r"})).await;

    let started = client.request(upload_start(&fixture.home, "a.txt", 5)).await;
    let done = client.request(upload_chunk(0, b"UPLOADED-BYTES")).await;

    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    assert_error(&done, "invalid_message");
    assert_eq!(std::fs::read(&existing).unwrap(), b"original");

    let started = client.request(upload_start(&fixture.home, "a.txt", 5)).await;
    let done = client.request(upload_chunk(0, b"fresh")).await;
    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    assert_eq!(done["renamed"], true, "{done}");
    assert_eq!(std::fs::read(&existing).unwrap(), b"original");
    assert_eq!(std::fs::read(fixture.home.join("a (1).txt")).unwrap(), b"fresh");

    let audit = fixture.service.audit_log();
    let uploads: Vec<Value> = audit
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["action"] == "upload")
        .collect();
    assert!(
        uploads
            .iter()
            .any(|line| line["result"] == "ok" && line["path"] == text(&fixture.home.join("a (1).txt"))),
        "{audit}"
    );
    assert!(!audit.contains("fresh") && !audit.contains("UPLOADED-BYTES"));
}

#[tokio::test]
async fn an_oversized_upload_chunk_is_refused_and_leaves_no_temporary_file() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    client.request(json!({"type": "files.roots", "request_id": "r"})).await;
    let size = 2 * 1024 * 1024;

    client.request(upload_start(&fixture.home, "big.bin", size)).await;
    let reply = client.request(upload_chunk(0, &vec![0u8; 1024 * 1024 + 1])).await;

    assert_error(&reply, "upload_too_large");
    assert_eq!(names(&fixture.home), ["host-state"]);
}

#[tokio::test]
async fn cancelling_an_upload_by_disconnecting_leaves_no_temporary_file() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    client.request(json!({"type": "files.roots", "request_id": "r"})).await;

    client.request(upload_start(&fixture.home, "big.bin", 1000)).await;
    client.request(upload_chunk(0, &[1u8; 100])).await;
    drop(client);

    for _ in 0..50 {
        if names(&fixture.home) == ["host-state"] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("暫存檔沒有被清掉:{:?}", names(&fixture.home));
}

#[tokio::test]
async fn without_files_messages_the_legacy_folder_upload_still_reaches_any_allowed_folder() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    let started = client.request(upload_start(&fixture.outside, "a.txt", 3)).await;
    let done = client.request(upload_chunk(0, b"abc")).await;

    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    assert_eq!(done["type"], "folder.upload.chunk.result");
    assert_eq!(std::fs::read(fixture.outside.join("a.txt")).unwrap(), b"abc");
}
