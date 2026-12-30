//! 資料夾上傳(raychiutw/purrdr.host#174):`folder.upload.start`／`folder.upload.chunk` 把檔案寫進使用者選的任意資料夾。
//! 這是安全邊界:每條拒絕規則(寫入類裝置、存取規則、系統與敏感位置、檔名、大小、symlink)各有一個測試。
//! 以真正的 WebSocket client 連上主機服務，家目錄、暫存目錄與主機服務資料夾都是暫存資料夾。

use crate::support;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use purrdr_host_service::protocol::{MAXIMUM_FILE_CHUNK, MAXIMUM_FILE_SIZE};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

/// 和直接連線時下載的上限相同。
const MAXIMUM_UPLOAD: usize = 200 << 20;

struct Fixture {
    // 只有 Unix 的 symlink 測試讀它;其他平台只是讓暫存資料夾活到測試結束。
    #[cfg_attr(not(unix), allow(dead_code))]
    root: TempDir,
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
            root,
            home,
            state,
            _herdr: herdr,
            service,
        }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
        client
    }

    fn folder(&self, relative: &str) -> PathBuf {
        let folder = self.home.join(relative);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// 資料夾裡的所有檔名(含暫存檔)。
    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn start(folder: &Path, name: &str, size: usize) -> Value {
    start_text("u1", &folder.to_string_lossy(), name, size)
}

fn start_text(request_id: &str, folder: &str, name: &str, size: usize) -> Value {
    json!({"type": "folder.upload.start", "request_id": request_id, "folder": folder, "name": name, "size": size})
}

fn start_gzip(folder: &Path, name: &str, size: usize, transfer_size: usize) -> Value {
    let mut message = start(folder, name, size);
    message["encoding"] = json!("gzip");
    message["transfer_size"] = json!(transfer_size);
    message
}

fn chunk(upload_id: &str, offset: usize, bytes: &[u8]) -> Value {
    json!({"type": "folder.upload.chunk", "request_id": format!("c{offset}"), "upload_id": upload_id, "offset": offset, "bytes": STANDARD.encode(bytes)})
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// 一次上傳完整內容(單塊);回最後一則回應。
async fn upload(client: &mut TestClient, folder: &Path, name: &str, contents: &[u8]) -> Value {
    let started = client.request(start(folder, name, contents.len())).await;
    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    client.request(chunk("u1", 0, contents)).await
}

fn assert_error(reply: &Value, code: &str) {
    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], code, "{reply}");
}

// ---- 成功路徑 ----

#[tokio::test]
async fn upload_writes_the_file_into_the_chosen_folder_and_returns_the_path() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let started = client.request(start(&folder, "notes.txt", 11)).await;
    let first = client.request(chunk("u1", 0, b"hello ")).await;
    let last = client.request(chunk("u1", 6, b"world")).await;

    assert_eq!(started, json!({"type": "folder.upload.start.result", "request_id": "u1", "upload_id": "u1"}));
    assert_eq!(
        first,
        json!({"type": "folder.upload.chunk.result", "request_id": "c0", "upload_id": "u1", "received": 6})
    );
    assert_eq!(last["type"], "folder.upload.chunk.result");
    assert_eq!(last["received"], 11);
    assert_eq!(last["path"], json!(folder.join("notes.txt").to_string_lossy()));
    assert_eq!(last.get("renamed"), None, "沒衝突時不帶 renamed");
    assert_eq!(std::fs::read(folder.join("notes.txt")).unwrap(), b"hello world");
    assert_eq!(Fixture::names(&folder), ["notes.txt"], "暫存檔已換成正式檔");
}

#[tokio::test]
async fn empty_file_is_stored_after_one_empty_chunk() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let reply = upload(&mut client, &folder, "empty.txt", b"").await;

    assert_eq!(reply["path"], json!(folder.join("empty.txt").to_string_lossy()));
    assert!(std::fs::read(folder.join("empty.txt")).unwrap().is_empty());
}

#[tokio::test]
async fn existing_file_is_never_overwritten_and_the_new_one_gets_a_numbered_name() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    std::fs::write(folder.join("report.pdf"), b"original").unwrap();
    let mut client = fixture.client().await;

    let first = upload(&mut client, &folder, "report.pdf", b"second").await;
    let second = upload(&mut client, &folder, "report.pdf", b"third").await;

    assert_eq!(first["path"], json!(folder.join("report (1).pdf").to_string_lossy()));
    assert_eq!(first["renamed"], true);
    assert_eq!(second["path"], json!(folder.join("report (2).pdf").to_string_lossy()));
    assert_eq!(std::fs::read(folder.join("report.pdf")).unwrap(), b"original");
    assert_eq!(std::fs::read(folder.join("report (1).pdf")).unwrap(), b"second");
    assert_eq!(std::fs::read(folder.join("report (2).pdf")).unwrap(), b"third");
}

#[tokio::test]
async fn numbered_name_without_extension_and_for_dotfiles() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    std::fs::write(folder.join("README"), b"x").unwrap();
    std::fs::write(folder.join(".hidden"), b"x").unwrap();
    let mut client = fixture.client().await;

    let plain = upload(&mut client, &folder, "README", b"a").await;
    let hidden = upload(&mut client, &folder, ".hidden", b"b").await;

    assert_eq!(plain["path"], json!(folder.join("README (1)").to_string_lossy()));
    assert_eq!(hidden["path"], json!(folder.join(".hidden (1)").to_string_lossy()));
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_with_the_same_name_is_a_conflict_and_is_not_followed() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let outside = fixture.root.path().join("outside.txt");
    std::os::unix::fs::symlink(&outside, folder.join("link.txt")).unwrap();
    let mut client = fixture.client().await;

    let reply = upload(&mut client, &folder, "link.txt", b"payload").await;

    assert_eq!(reply["path"], json!(folder.join("link (1).txt").to_string_lossy()));
    assert!(!outside.exists(), "不能透過同名 symlink 寫到別處");
}

#[tokio::test]
async fn gzip_transfer_is_decompressed_into_the_stored_file() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let contents = b"compress me ".repeat(500);
    let compressed = gzip(&contents);
    let mut client = fixture.client().await;

    let started = client.request(start_gzip(&folder, "log.txt", contents.len(), compressed.len())).await;
    let reply = client.request(chunk("u1", 0, &compressed)).await;

    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    assert_eq!(reply["received"], compressed.len());
    assert_eq!(reply["path"], json!(folder.join("log.txt").to_string_lossy()));
    assert_eq!(std::fs::read(folder.join("log.txt")).unwrap(), contents);
    assert_eq!(Fixture::names(&folder), ["log.txt"], "解壓用的暫存檔都清掉");
}

#[tokio::test]
async fn upload_in_several_chunks_with_gzip_transfer() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let contents: Vec<u8> = (0..200_000u32).map(|value| (value.wrapping_mul(2654435761) >> 24) as u8).collect();
    let compressed = gzip(&contents);
    let mut client = fixture.client().await;

    client.request(start_gzip(&folder, "data.bin", contents.len(), compressed.len())).await;
    let middle = compressed.len() / 2;
    let first = client.request(chunk("u1", 0, &compressed[..middle])).await;
    let last = client.request(chunk("u1", middle, &compressed[middle..])).await;

    assert_eq!(first["received"], middle);
    assert_eq!(last["path"], json!(folder.join("data.bin").to_string_lossy()));
    assert_eq!(std::fs::read(folder.join("data.bin")).unwrap(), contents);
}

// ---- 唯讀裝置 ----

#[tokio::test]
async fn read_only_device_cannot_upload_and_nothing_is_written() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let read_only = fixture.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    let started = client.request(start(&folder, "notes.txt", 5)).await;
    let chunked = client.request(chunk("u1", 0, b"hello")).await;

    assert_error(&started, "read_only_device");
    assert_error(&chunked, "read_only_device");
    assert!(Fixture::names(&folder).is_empty());
}

// ---- 大小 ----

#[tokio::test]
async fn declared_size_over_the_maximum_is_rejected_before_anything_is_written() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let reply = client.request(start(&folder, "big.bin", MAXIMUM_UPLOAD + 1)).await;

    assert_error(&reply, "upload_too_large");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn transfer_size_over_the_maximum_is_rejected_even_when_the_original_size_is_small() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let reply = client.request(start_gzip(&folder, "big.bin", 10, MAXIMUM_UPLOAD + 1)).await;

    assert_error(&reply, "upload_too_large");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn a_file_up_to_the_maximum_size_is_accepted_and_larger_than_a_chat_attachment() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let contents = vec![7u8; MAXIMUM_FILE_SIZE as usize + 1];
    let compressed = gzip(&contents);
    let mut client = fixture.client().await;

    client.request(start_gzip(&folder, "large.bin", contents.len(), compressed.len())).await;
    let reply = client.request(chunk("u1", 0, &compressed)).await;
    assert_eq!(reply["path"], json!(folder.join("large.bin").to_string_lossy()), "{reply}");
    assert_eq!(std::fs::metadata(folder.join("large.bin")).unwrap().len(), MAXIMUM_FILE_SIZE + 1);

    let reply = client.request(start(&folder, "max.bin", MAXIMUM_UPLOAD)).await;
    assert_eq!(reply["type"], "folder.upload.start.result", "{reply}");
}

#[tokio::test]
async fn gzip_bomb_is_aborted_when_it_grows_past_the_declared_size_and_nothing_is_left_behind() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    // 宣告 1000 bytes、實際解壓 30 MiB(壓縮後只有幾十 KB)。
    let bomb = gzip(&vec![0u8; 30 * 1024 * 1024]);
    assert!(bomb.len() < MAXIMUM_FILE_CHUNK as usize, "測試用的炸彈要夠小，一塊送完");
    let mut client = fixture.client().await;

    let started = client.request(start_gzip(&folder, "bomb.bin", 1000, bomb.len())).await;
    let reply = client.request(chunk("u1", 0, &bomb)).await;

    assert_eq!(started["type"], "folder.upload.start.result", "{started}");
    assert_error(&reply, "upload_too_large");
    assert!(
        Fixture::names(&folder).is_empty(),
        "超限就中止，不留正式檔或暫存檔:{:?}",
        Fixture::names(&folder)
    );
}

#[tokio::test]
async fn gzip_content_smaller_than_the_declared_size_is_rejected() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let compressed = gzip(b"short");
    let mut client = fixture.client().await;

    client.request(start_gzip(&folder, "liar.txt", 1000, compressed.len())).await;
    let reply = client.request(chunk("u1", 0, &compressed)).await;

    assert_error(&reply, "invalid_message");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn corrupt_gzip_is_rejected_and_cleaned_up() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    client.request(start_gzip(&folder, "bad.txt", 10, 12)).await;
    let reply = client.request(chunk("u1", 0, b"not gzip dat")).await;

    assert_error(&reply, "invalid_message");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn identity_transfer_must_match_the_declared_size() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let mut message = start(&folder, "a.txt", 10);
    message["transfer_size"] = json!(11);
    let reply = client.request(message).await;

    assert_error(&reply, "invalid_message");
}

#[tokio::test]
async fn chunk_over_one_mebibyte_offset_gaps_and_unknown_upload_ids_are_rejected() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    client.request(start(&folder, "a.bin", MAXIMUM_FILE_CHUNK as usize + 10)).await;
    let too_big = client.request(chunk("u1", 0, &vec![1u8; MAXIMUM_FILE_CHUNK as usize + 1])).await;
    assert_error(&too_big, "upload_too_large");
    assert!(Fixture::names(&folder).is_empty(), "失敗後這次上傳作廢，暫存檔刪掉");

    client.request(start(&folder, "b.bin", 10)).await;
    let gap = client.request(chunk("u1", 5, b"hello")).await;
    assert_error(&gap, "invalid_message");

    let unknown = client.request(chunk("nope", 0, b"hello")).await;
    assert_error(&unknown, "invalid_message");
}

#[tokio::test]
async fn dropping_the_connection_mid_upload_removes_the_temporary_file() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;
    client.request(start(&folder, "a.bin", 10)).await;
    let partial = client.request(chunk("u1", 0, b"hello")).await;
    assert_eq!(partial["received"], 5);
    assert_eq!(Fixture::names(&folder).len(), 1, "上傳中有一個隱藏暫存檔");

    drop(client);

    // 等明確條件(暫存檔被清掉)成立,不設牆鐘期限:卡住由 CI 的 timeout 擋(#354)。
    while !Fixture::names(&folder).is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---- 資料夾存取規則 ----

#[tokio::test]
async fn missing_folder_is_not_created_and_reports_directory_not_found() {
    let fixture = Fixture::start().await;
    let missing = fixture.home.join("nope");
    let mut client = fixture.client().await;

    let reply = client.request(start(&missing, "a.txt", 1)).await;

    assert_error(&reply, "directory_not_found");
    assert!(!missing.exists(), "不自動建立資料夾");
}

#[tokio::test]
async fn a_file_is_not_a_folder() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("plain.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut client = fixture.client().await;

    let reply = client.request(start(&file, "a.txt", 1)).await;

    assert_error(&reply, "directory_not_found");
}

#[tokio::test]
async fn relative_and_dot_dot_folders_are_invalid() {
    let fixture = Fixture::start().await;
    fixture.folder("Documents");
    let mut client = fixture.client().await;
    let escaping = format!("{}/Documents/../host-state", fixture.home.display());
    let state_before = Fixture::names(&fixture.state);

    let relative = client.request(start_text("r1", "Documents", "a.txt", 1)).await;
    let dots = client.request(start_text("r2", &escaping, "a.txt", 1)).await;

    assert_error(&relative, "invalid_message");
    assert_error(&dots, "invalid_message");
    assert_eq!(Fixture::names(&fixture.state), state_before, "`..` 繞進主機服務資料夾也沒寫進去");
}

#[tokio::test]
async fn folders_on_the_excluded_list_are_refused() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    for sensitive in [".ssh", ".gnupg", ".aws", ".kube", "project/.git/config", ".config/gh", ".env"] {
        let folder = fixture.folder(sensitive);

        let reply = client.request(start(&folder, "a.txt", 1)).await;

        assert_error(&reply, "directory_not_allowed");
        assert!(Fixture::names(&folder).is_empty(), "{sensitive} 不能寫入");
    }
}

#[tokio::test]
async fn subfolders_of_an_excluded_folder_are_refused_too() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder(".ssh/deeper/still");
    let mut client = fixture.client().await;

    let reply = client.request(start(&folder, "a.txt", 1)).await;

    assert_error(&reply, "directory_not_allowed");
}

#[tokio::test]
async fn the_host_service_folder_is_refused() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    let inside = fixture.folder("host-state/devices");
    let state_before = Fixture::names(&fixture.state);

    let state = client.request(start(&fixture.state, "a.txt", 1)).await;
    let nested = client.request(start(&inside, "a.txt", 1)).await;

    assert_error(&state, "directory_not_allowed");
    assert_error(&nested, "directory_not_allowed");
    assert_eq!(Fixture::names(&fixture.state), state_before);
    assert!(Fixture::names(&inside).is_empty());
}

#[tokio::test]
async fn git_hooks_are_refused() {
    let fixture = Fixture::start().await;
    let hooks = fixture.folder("project/.git/hooks");
    let mut client = fixture.client().await;

    let reply = client.request(start(&hooks, "pre-commit", 1)).await;

    assert_error(&reply, "directory_not_allowed");
}

#[cfg(unix)]
#[tokio::test]
async fn system_folders_are_refused() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    for system in ["/", "/etc", "/usr", "/usr/bin", "/bin", "/sbin", "/var", "/Library", "/System"] {
        if !Path::new(system).is_dir() {
            continue;
        }

        let reply = client.request(start_text("s1", system, "purrdr-test-never-written.txt", 1)).await;

        assert_error(&reply, "directory_not_allowed");
        assert!(!Path::new(system).join("purrdr-test-never-written.txt").exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_does_not_exist_under_a_system_folder_is_refused_not_reported_missing() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    let reply = client.request(start_text("s1", "/etc/purrdr-test-does-not-exist", "a.txt", 1)).await;

    assert_error(&reply, "directory_not_allowed");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_system_folders_are_refused() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;
    for system in [r"C:\Windows", r"C:\Windows\System32", r"C:\Program Files", r"C:\"] {
        let reply = client.request(start_text("s1", system, "purrdr-test-never-written.txt", 1)).await;

        assert_error(&reply, "directory_not_allowed");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_folder_is_resolved_before_the_rules_apply() {
    let fixture = Fixture::start().await;
    let ssh = fixture.folder(".ssh");
    let link_to_ssh = fixture.home.join("innocent");
    std::os::unix::fs::symlink(&ssh, &link_to_ssh).unwrap();
    let link_to_state = fixture.home.join("state-link");
    std::os::unix::fs::symlink(&fixture.state, &link_to_state).unwrap();
    let link_to_etc = fixture.home.join("etc-link");
    std::os::unix::fs::symlink("/etc", &link_to_etc).unwrap();
    let mut client = fixture.client().await;
    let state_before = Fixture::names(&fixture.state);

    for link in [&link_to_ssh, &link_to_state, &link_to_etc] {
        let reply = client.request(start(link, "a.txt", 1)).await;

        assert_error(&reply, "directory_not_allowed");
    }
    assert!(Fixture::names(&ssh).is_empty());
    assert_eq!(Fixture::names(&fixture.state), state_before);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_to_a_normal_folder_is_allowed_and_writes_into_the_target() {
    let fixture = Fixture::start().await;
    let target = fixture.folder("Projects/app");
    let link = fixture.home.join("shortcut");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mut client = fixture.client().await;

    let reply = upload(&mut client, &link, "a.txt", b"x").await;

    assert_eq!(std::fs::read(target.join("a.txt")).unwrap(), b"x");
    assert_eq!(reply["path"], json!(target.join("a.txt").to_string_lossy()), "回實際寫入的路徑(已解析 symlink)");
}

#[cfg(unix)]
#[tokio::test]
async fn swapping_the_folder_for_a_symlink_between_start_and_the_last_chunk_is_refused() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let ssh = fixture.folder(".ssh");
    let mut client = fixture.client().await;
    client.request(start(&folder, "a.txt", 10)).await;
    client.request(chunk("u1", 0, b"hello")).await;

    std::fs::rename(&folder, fixture.home.join("Documents-moved")).unwrap();
    std::os::unix::fs::symlink(&ssh, &folder).unwrap();
    let reply = client.request(chunk("u1", 5, b"world")).await;

    assert_error(&reply, "directory_not_allowed");
    assert!(Fixture::names(&ssh).is_empty(), "換成 symlink 後不能寫進去:{:?}", Fixture::names(&ssh));
}

// ---- 檔名 ----

#[tokio::test]
async fn file_names_with_path_separators_or_dot_dot_are_invalid() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;
    for name in ["sub/a.txt", r"sub\a.txt", "../a.txt", "..", ".", "a..b", "", "a\0b", "a\nb", "/etc/passwd"] {
        let reply = client.request(start(&folder, name, 1)).await;

        assert_error(&reply, "invalid_message");
    }
    let too_long = "x".repeat(300);
    assert_error(&client.request(start(&folder, &too_long, 1)).await, "invalid_message");
    assert!(Fixture::names(&folder).is_empty());
    assert!(Fixture::names(&fixture.home).iter().all(|name| name != "a.txt"));
}

#[tokio::test]
async fn sensitive_file_names_are_refused_in_any_folder() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;
    for name in [
        ".env",
        ".ENV",
        ".env.local",
        ".npmrc",
        ".git-credentials",
        ".bashrc",
        ".zshrc",
        ".profile",
        ".zshenv",
        ".gitconfig",
    ] {
        let reply = client.request(start(&folder, name, 1)).await;

        assert_error(&reply, "directory_not_allowed");
    }
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn the_git_config_file_is_refused_inside_dot_git() {
    let fixture = Fixture::start().await;
    let git = fixture.folder("project/.git");
    let mut client = fixture.client().await;

    let reply = client.request(start(&git, "config", 1)).await;

    assert_error(&reply, "directory_not_allowed");
    assert!(Fixture::names(&git).is_empty());
}

#[tokio::test]
async fn declared_content_size_over_the_maximum_is_rejected_even_when_the_transfer_is_tiny() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;

    let reply = client.request(start_gzip(&folder, "big.bin", MAXIMUM_UPLOAD + 1, 50)).await;

    assert_error(&reply, "upload_too_large");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn a_folder_inside_an_excluded_one_is_refused_even_when_it_does_not_exist() {
    let fixture = Fixture::start().await;
    let missing = fixture.home.join(".ssh/not-created-yet");
    let mut client = fixture.client().await;

    let reply = client.request(start(&missing, "a.txt", 1)).await;

    assert_error(&reply, "directory_not_allowed");
    assert!(!fixture.home.join(".ssh").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_named_like_an_excluded_folder_is_refused_even_when_it_points_somewhere_ordinary() {
    let fixture = Fixture::start().await;
    let ordinary = fixture.folder("Documents");
    std::os::unix::fs::symlink(&ordinary, fixture.home.join(".ssh")).unwrap();
    let mut client = fixture.client().await;

    let reply = client.request(start(&fixture.home.join(".ssh"), "a.txt", 1)).await;

    assert_error(&reply, "directory_not_allowed");
    assert!(Fixture::names(&ordinary).is_empty());
}

#[tokio::test]
async fn an_unrecognized_encoding_is_refused_and_nothing_is_written() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;
    let mut message = start(&folder, "a.txt", 5);
    message["encoding"] = json!("zstd");

    let reply = client.request(message).await;

    assert_error(&reply, "invalid_message");
    assert!(Fixture::names(&folder).is_empty());
}

#[tokio::test]
async fn a_new_upload_is_refused_when_too_many_are_in_progress() {
    let fixture = Fixture::start().await;
    let folder = fixture.folder("Documents");
    let mut client = fixture.client().await;
    let mut last = Value::Null;
    for index in 0..20 {
        last = client
            .request(start_text(&format!("u{index}"), &folder.to_string_lossy(), &format!("f{index}.txt"), 10))
            .await;
        if last["type"] == "error" {
            break;
        }
    }

    assert_error(&last, "invalid_message");
}

// ---- 目的資料夾一律限制在允許根目錄內 ----

#[tokio::test]
async fn a_folder_outside_the_allowed_roots_is_refused_even_before_any_files_message() {
    let fixture = Fixture::start().await;
    let outside = fixture.home.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let mut client = fixture.client().await;

    let reply = client.request(start(&outside, "a.txt", 1)).await;

    assert_error(&reply, "directory_not_allowed");
    assert!(Fixture::names(&outside).is_empty());
}

#[tokio::test]
async fn a_folder_added_with_file_roots_add_can_be_uploaded_to() {
    let fixture = Fixture::start().await;
    let extra = fixture.home.parent().unwrap().join("extra");
    std::fs::create_dir_all(&extra).unwrap();
    let home = fixture.home.to_string_lossy().into_owned();
    let environment = purrdr_host_service::herdr_socket::SocketEnvironment {
        home: Some(home.clone()),
        user_profile: Some(home),
        ..purrdr_host_service::herdr_socket::SocketEnvironment::default()
    };
    let arguments: Vec<String> = ["file-roots", "add", &extra.to_string_lossy(), "--state-dir", &fixture.state.to_string_lossy()]
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
    purrdr_host_service::management::run(
        &arguments,
        purrdr_host_service::herdr_socket::Platform::current(),
        &environment,
        std::time::SystemTime::now(),
    )
    .unwrap();
    let mut client = fixture.client().await;

    let reply = upload(&mut client, &extra, "a.txt", b"x").await;

    assert_eq!(reply["type"], "folder.upload.chunk.result", "{reply}");
    assert_eq!(std::fs::read(extra.join("a.txt")).unwrap(), b"x");
}
