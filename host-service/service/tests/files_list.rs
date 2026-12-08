//! 主機檔案管理 `files.list`(raychiutw/purrdr.host#298、ADR-0031):分頁列出允許根目錄內的資料夾與檔案。
//! 以真正的 WebSocket client 連上主機服務,資料放在暫存位置。

use crate::support;

use std::path::{Path, PathBuf};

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
        // Windows 的 canonicalize 回 `\\?\C:\…`;app 送的是一般寫法。
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.strip_prefix(r"\\?\").unwrap_or(&canonical));
        let home = base.join("home");
        let outside = base.join("outside");
        let state = home.join("host-state");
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

    async fn read_only_client(&self) -> TestClient {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        client
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn names(reply: &Value) -> Vec<String> {
    reply["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

async fn list(client: &mut TestClient, path: &Path) -> Value {
    client.request(json!({"type": "files.list", "request_id": "l1", "path": text(path)})).await
}

#[tokio::test]
async fn lists_folders_and_files_mixed_sorted_ignoring_case() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join("Beta")).unwrap();
    std::fs::write(fixture.home.join("alpha.txt"), "hello").unwrap();
    std::fs::write(fixture.home.join("Charlie.md"), "").unwrap();
    std::fs::create_dir(fixture.home.join("delta")).unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home).await;

    assert_eq!(reply["type"], "files.list.result");
    assert_eq!(reply["request_id"], "l1");
    assert_eq!(reply["path"], text(&fixture.home));
    // 主機服務資料夾 host-state 不列。
    assert_eq!(names(&reply), ["alpha.txt", "Beta", "Charlie.md", "delta"]);
    assert!(reply.get("next_cursor").is_none());
    let alpha = &reply["entries"][0];
    assert_eq!(alpha["is_directory"], false);
    assert_eq!(alpha["size"], 5);
    assert!(alpha["modified_at"].as_i64().unwrap() > 1_000_000_000_000);
    assert!(alpha.get("is_symlink").is_none());
    let beta = &reply["entries"][1];
    assert_eq!(beta["is_directory"], true);
    assert!(beta.get("size").is_none());
}

#[tokio::test]
async fn pages_are_capped_and_the_cursor_walks_every_entry_once() {
    let fixture = Fixture::start().await;
    for index in 0..502 {
        std::fs::write(fixture.home.join(format!("file-{index:04}.txt")), "").unwrap();
    }
    let mut client = fixture.client().await;

    // 沒給 limit、或給超過上限的 limit,都以主機上限(limits.list_page_size)為準。
    let roots = client.request(json!({"type": "files.roots", "request_id": "r1"})).await;
    let cap = roots["limits"]["list_page_size"].as_u64().unwrap() as usize;
    assert!(cap < 502);
    let first = list(&mut client, &fixture.home).await;
    let greedy = client
        .request(json!({"type": "files.list", "request_id": "l2", "path": text(&fixture.home), "limit": 100000}))
        .await;
    assert_eq!(names(&first).len(), cap);
    assert_eq!(names(&greedy).len(), cap);

    let mut seen = names(&first);
    let mut cursor = first["next_cursor"].as_str().map(str::to_owned);
    while let Some(next) = cursor {
        let page = client
            .request(json!({"type": "files.list", "request_id": "l3", "path": text(&fixture.home), "cursor": next}))
            .await;
        assert_eq!(page["type"], "files.list.result");
        seen.extend(names(&page));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    let expected: Vec<String> = (0..502).map(|index| format!("file-{index:04}.txt")).collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn a_small_limit_pages_exactly_and_the_last_page_has_no_cursor() {
    let fixture = Fixture::start().await;
    for name in ["a", "b", "c"] {
        std::fs::write(fixture.home.join(name), "").unwrap();
    }
    let mut client = fixture.client().await;

    let first = client
        .request(json!({"type": "files.list", "request_id": "l1", "path": text(&fixture.home), "limit": 2}))
        .await;
    let second = client
        .request(json!({"type": "files.list", "request_id": "l2", "path": text(&fixture.home), "limit": 2, "cursor": first["next_cursor"]}))
        .await;

    assert_eq!(names(&first), ["a", "b"]);
    assert_eq!(names(&second), ["c"]);
    assert!(second.get("next_cursor").is_none());
}

#[tokio::test]
async fn a_garbage_cursor_is_an_invalid_message() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.list", "request_id": "l1", "path": text(&fixture.home), "cursor": "not-a-cursor!"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "invalid_message");
}

#[tokio::test]
async fn excluded_entries_are_not_listed() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
    std::fs::write(fixture.home.join(".env"), "TOKEN=1").unwrap();
    std::fs::write(fixture.home.join("visible.txt"), "").unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home).await;

    assert_eq!(names(&reply), ["visible.txt"]);
}

#[tokio::test]
async fn an_excluded_folder_looks_exactly_like_a_missing_one() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
    let mut client = fixture.client().await;

    let excluded = list(&mut client, &fixture.home.join(".ssh")).await;
    let state = list(&mut client, &fixture.home.join("host-state")).await;
    let missing = list(&mut client, &fixture.home.join("missing")).await;

    for reply in [&excluded, &state, &missing] {
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["code"], "files_not_found");
    }
    assert_eq!(excluded["message"], missing["message"]);
    assert_eq!(state["message"], missing["message"]);
}

#[cfg(windows)]
#[tokio::test]
async fn excluded_names_match_regardless_of_case_on_windows() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join(".SSH")).unwrap();
    std::fs::write(fixture.home.join("visible.txt"), "").unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home).await;
    let direct = list(&mut client, &fixture.home.join(".ssh")).await;

    assert_eq!(names(&reply), ["visible.txt"]);
    assert_eq!(direct["code"], "files_not_found");
}

#[tokio::test]
async fn a_path_outside_every_root_is_out_of_scope() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.outside).await;
    let dotdot = client
        .request(json!({"type": "files.list", "request_id": "l2", "path": format!("{}/../outside", text(&fixture.home))}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "files_out_of_scope");
    assert_eq!(dotdot["code"], "files_out_of_scope");
}

#[tokio::test]
async fn relative_paths_are_invalid() {
    let fixture = Fixture::start().await;
    let mut client = fixture.client().await;

    let reply = client.request(json!({"type": "files.list", "request_id": "l1", "path": "home/docs"})).await;

    assert_eq!(reply["code"], "invalid_message");
}

#[tokio::test]
async fn a_file_path_is_not_a_directory() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.home.join("notes.md"), "x").unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home.join("notes.md")).await;

    assert_eq!(reply["code"], "files_not_directory");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_resolved_and_escapes_are_refused_or_hidden() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join("real")).unwrap();
    std::fs::write(fixture.home.join("real").join("inner.txt"), "abc").unwrap();
    std::fs::write(fixture.home.join("target.txt"), "twelve bytes").unwrap();
    std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
    std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
    symlink(fixture.home.join("real"), fixture.home.join("alias")).unwrap();
    symlink(fixture.home.join("target.txt"), fixture.home.join("file-link")).unwrap();
    symlink(&fixture.outside, fixture.home.join("escape")).unwrap();
    symlink(fixture.outside.join("secret.txt"), fixture.home.join("escape-file")).unwrap();
    symlink(fixture.home.join(".ssh"), fixture.home.join("to-excluded")).unwrap();
    symlink(fixture.home.join("nowhere"), fixture.home.join("dangling")).unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home).await;
    let through_alias = list(&mut client, &fixture.home.join("alias")).await;
    let through_escape = list(&mut client, &fixture.home.join("escape")).await;

    // 指到範圍外、排除清單、不存在的連結都不列;範圍內的連結以目標判斷並標 is_symlink。
    assert_eq!(names(&reply), ["alias", "file-link", "real", "target.txt"]);
    let entries = reply["entries"].as_array().unwrap();
    assert_eq!(entries[0]["is_directory"], true);
    assert_eq!(entries[0]["is_symlink"], true);
    assert_eq!(entries[1]["is_directory"], false);
    assert_eq!(entries[1]["size"], 12);
    assert_eq!(entries[1]["is_symlink"], true);
    assert!(entries[3].get("is_symlink").is_none());
    assert_eq!(names(&through_alias), ["inner.txt"]);
    assert_eq!(through_escape["type"], "error");
    assert_eq!(through_escape["code"], "files_out_of_scope");
}

#[tokio::test]
async fn a_read_only_device_can_list() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.home.join("a.txt"), "").unwrap();
    let mut client = fixture.read_only_client().await;

    let reply = list(&mut client, &fixture.home).await;

    assert_eq!(reply["type"], "files.list.result");
    assert_eq!(names(&reply), ["a.txt"]);
}

#[tokio::test]
async fn an_empty_folder_lists_nothing() {
    let fixture = Fixture::start().await;
    std::fs::create_dir(fixture.home.join("empty")).unwrap();
    let mut client = fixture.client().await;

    let reply = list(&mut client, &fixture.home.join("empty")).await;

    assert_eq!(reply["entries"], json!([]));
}
