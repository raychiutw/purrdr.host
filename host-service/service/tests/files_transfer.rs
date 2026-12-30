//! 主機檔案管理 `files.move`／`files.copy`(raychiutw/purrdr.host#302、ADR-0031):從連線層進,
//! 以真正的 WebSocket client 連上主機服務,資料放在暫存位置。跨磁碟移動的退化路徑靠注入「rename 失敗」驗證。

use crate::support;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purrdr_host_service::file_scope::FileScope;
use purrdr_host_service::files_transfer::{self, Mode};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::protocol::ErrorCode;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    base: PathBuf,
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
            base,
            home,
            state,
            _herdr: herdr,
            service,
        }
    }

    async fn hello(client: &mut TestClient) {
        let welcome = client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        assert_eq!(welcome["type"], "welcome");
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        Self::hello(&mut client).await;
        client
    }

    async fn read_only_client(&self) -> TestClient {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        Self::hello(&mut client).await;
        client
    }

    /// 在家目錄外另開一個資料夾並加進允許的根目錄(主機上的 `purrdr file-roots add`)。
    fn second_root(&self, name: &str) -> PathBuf {
        let path = self.base.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let home = self.home.to_string_lossy().into_owned();
        let environment = SocketEnvironment {
            home: Some(home.clone()),
            user_profile: Some(home),
            ..SocketEnvironment::default()
        };
        let arguments: Vec<String> = ["file-roots", "add", &text(&path), "--state-dir", &text(&self.state)]
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect();
        management::run(&arguments, Platform::current(), &environment, SystemTime::now()).unwrap();
        path
    }

    fn folder(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn scope(&self) -> FileScope {
        FileScope::load(&self.state, Some(&self.home))
    }

    fn audit_events(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.state.join("logs").join("audit.log")).unwrap_or_default();
        log.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["event"] == "files_action")
            .collect()
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn request(kind: &str, paths: &[&Path], destination: &Path) -> Value {
    json!({"type": kind, "request_id": "q1", "paths": paths.iter().map(|p| text(p)).collect::<Vec<_>>(), "destination_directory": text(destination)})
}

fn names(directory: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

#[tokio::test]
async fn move_puts_a_file_into_the_destination_and_reports_where_it_landed() {
    let fixture = Fixture::start().await;
    let source = fixture.home.join("a.txt");
    std::fs::write(&source, "hello").unwrap();
    let destination = fixture.folder("archive");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.move", &[&source], &destination)).await;

    assert_eq!(reply["type"], "files.move.result");
    assert_eq!(reply["request_id"], "q1");
    assert_eq!(
        reply["results"],
        json!([{"path": text(&source), "ok": true, "destination_path": text(&destination.join("a.txt"))}])
    );
    assert!(!source.exists());
    assert_eq!(std::fs::read_to_string(destination.join("a.txt")).unwrap(), "hello");
}

/// 不分大小寫的檔案系統上,請求的寫法可能和磁碟上的名稱不同。
#[cfg(any(target_os = "macos", windows))]
#[tokio::test]
async fn an_item_asked_for_in_another_spelling_keeps_its_real_name() {
    let fixture = Fixture::start().await;
    let source = fixture.home.join("Report.txt");
    let mut client = fixture.client().await;

    for kind in ["files.copy", "files.move"] {
        std::fs::write(&source, "hello").unwrap();
        let destination = fixture.folder(kind);
        let reply = client.request(request(kind, &[&fixture.home.join("REPORT.TXT")], &destination)).await;
        assert_eq!(reply["results"][0]["destination_path"], json!(text(&destination.join("Report.txt"))), "{reply}");
        assert_eq!(names(&destination), ["Report.txt"]);
    }
    assert!(!source.exists());
}

/// Windows 會去掉名稱結尾的點,和短檔名一樣是同一個檔案的另一種寫法。
#[cfg(windows)]
#[tokio::test]
async fn a_protected_item_in_another_spelling_is_neither_moved_nor_copied() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.folder(".ssh").join("id"), "secret").unwrap();
    std::fs::write(fixture.home.join(".env"), "TOKEN=1").unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    for kind in ["files.copy", "files.move"] {
        let sources = [fixture.home.join(".ssh."), fixture.home.join(".env.")];
        assert!(sources.iter().all(|source| source.exists()));
        let reply = client.request(request(kind, &[&sources[0], &sources[1]], &destination)).await;
        for result in reply["results"].as_array().unwrap() {
            assert_eq!(result["error_code"], "files_not_found", "{reply}");
        }
    }
    assert_eq!(names(&destination), [""; 0]);
    assert!(fixture.home.join(".ssh/id").exists() && fixture.home.join(".env").exists());
}

#[tokio::test]
async fn copy_keeps_the_source_and_recurses_into_folders() {
    let fixture = Fixture::start().await;
    let tree = fixture.folder("tree");
    std::fs::create_dir_all(tree.join("sub/deeper")).unwrap();
    std::fs::write(tree.join("top.txt"), "1").unwrap();
    std::fs::write(tree.join("sub/deeper/leaf.txt"), "2").unwrap();
    std::fs::create_dir(tree.join("empty")).unwrap();
    let destination = fixture.folder("backup");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.copy", &[&tree], &destination)).await;

    assert_eq!(reply["type"], "files.copy.result");
    assert_eq!(reply["results"][0]["ok"], true, "{reply}");
    assert_eq!(std::fs::read_to_string(destination.join("tree/sub/deeper/leaf.txt")).unwrap(), "2");
    assert_eq!(std::fs::read_to_string(destination.join("tree/top.txt")).unwrap(), "1");
    assert!(destination.join("tree/empty").is_dir());
    assert_eq!(std::fs::read_to_string(tree.join("top.txt")).unwrap(), "1");
    assert_eq!(names(&destination), ["tree"], "沒有留下暫存項目");
}

#[tokio::test]
async fn a_same_named_destination_is_refused_and_nothing_is_overwritten_or_merged() {
    let fixture = Fixture::start().await;
    let source = fixture.home.join("a.txt");
    std::fs::write(&source, "new").unwrap();
    let folder = fixture.folder("docs");
    std::fs::write(folder.join("keep.txt"), "k").unwrap();
    let destination = fixture.folder("dest");
    std::fs::write(destination.join("a.txt"), "old").unwrap();
    std::fs::create_dir(destination.join("docs")).unwrap();
    let mut client = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(request(kind, &[&source, &folder], &destination)).await;
        let results = reply["results"].as_array().unwrap();
        assert_eq!(results[0]["error_code"], "files_already_exists", "{kind}");
        assert_eq!(results[1]["error_code"], "files_already_exists", "{kind}");
        assert_eq!(results[0]["ok"], false);
        assert!(results[0].get("destination_path").is_none());
    }
    assert_eq!(std::fs::read_to_string(destination.join("a.txt")).unwrap(), "old");
    assert!(names(&destination.join("docs")).is_empty(), "不合併");
    assert!(source.exists() && folder.join("keep.txt").exists());
}

#[tokio::test]
async fn a_folder_cannot_go_into_itself_or_below_itself() {
    let fixture = Fixture::start().await;
    let tree = fixture.folder("tree");
    let inner = tree.join("inner");
    std::fs::create_dir(&inner).unwrap();
    let mut client = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        for destination in [&tree, &inner] {
            let reply = client.request(request(kind, &[&tree], destination)).await;
            assert_eq!(reply["results"][0]["ok"], false, "{kind}");
            assert_eq!(reply["results"][0]["error_code"], "files_out_of_scope", "{kind}");
        }
    }
    assert_eq!(names(&tree), ["inner"]);
    assert!(names(&inner).is_empty());
}

#[tokio::test]
async fn source_and_destination_must_both_be_inside_an_allowed_root_but_may_be_in_different_roots() {
    let fixture = Fixture::start().await;
    let other = fixture.second_root("other");
    let outside = fixture.base.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "s").unwrap();
    let inside = fixture.home.join("a.txt");
    std::fs::write(&inside, "a").unwrap();
    let mut client = fixture.client().await;

    let into_outside = client.request(request("files.move", &[&inside], &outside)).await;
    let from_outside = client.request(request("files.copy", &[&outside.join("secret.txt")], &fixture.home)).await;
    let across_roots = client.request(request("files.copy", &[&inside], &other)).await;

    assert_eq!(into_outside["results"][0]["error_code"], "files_out_of_scope");
    assert_eq!(from_outside["results"][0]["error_code"], "files_out_of_scope");
    assert!(inside.exists() && !outside.join("a.txt").exists() && !fixture.home.join("secret.txt").exists());
    assert_eq!(across_roots["results"][0]["ok"], true);
    assert!(other.join("a.txt").exists());
}

#[tokio::test]
async fn a_root_itself_cannot_be_moved_or_copied_and_a_missing_or_non_folder_destination_is_reported() {
    let fixture = Fixture::start().await;
    let other = fixture.second_root("other");
    let file = fixture.home.join("f.txt");
    std::fs::write(&file, "x").unwrap();
    let mut client = fixture.client().await;

    let root = client.request(request("files.move", &[&other], &fixture.home)).await;
    let missing = client.request(request("files.copy", &[&file], &fixture.home.join("nope"))).await;
    let not_directory = client.request(request("files.copy", &[&file], &file)).await;
    let absent_source = client.request(request("files.copy", &[&fixture.home.join("ghost")], &fixture.home)).await;

    assert_eq!(root["results"][0]["error_code"], "files_out_of_scope");
    assert_eq!(missing["results"][0]["error_code"], "files_not_found");
    assert_eq!(not_directory["results"][0]["error_code"], "files_not_directory");
    assert_eq!(absent_source["results"][0]["error_code"], "files_not_found");
}

#[tokio::test]
async fn a_batch_reports_each_item_in_request_order_and_one_failure_does_not_stop_the_rest() {
    let fixture = Fixture::start().await;
    let good_one = fixture.home.join("one.txt");
    let good_two = fixture.home.join("two.txt");
    std::fs::write(&good_one, "1").unwrap();
    std::fs::write(&good_two, "2").unwrap();
    let missing = fixture.home.join("missing.txt");
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.move", &[&good_one, &missing, &good_two], &destination)).await;

    let results = reply["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["path"], text(&good_one));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["path"], text(&missing));
    assert_eq!(results[1]["error_code"], "files_not_found");
    assert_eq!(results[2]["ok"], true);
    assert_eq!(names(&destination), ["one.txt", "two.txt"]);
}

#[tokio::test]
async fn excluded_items_look_missing_and_are_left_out_of_a_folder_copy() {
    let fixture = Fixture::start().await;
    std::fs::write(fixture.home.join(".env"), "TOKEN=1").unwrap();
    let project = fixture.folder("project");
    std::fs::write(project.join("main.rs"), "m").unwrap();
    std::fs::write(project.join(".env"), "TOKEN=2").unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    let direct = client.request(request("files.copy", &[&fixture.home.join(".env")], &destination)).await;
    let folder = client.request(request("files.copy", &[&project], &destination)).await;

    assert_eq!(direct["results"][0]["error_code"], "files_not_found");
    assert_eq!(folder["results"][0]["ok"], true);
    assert_eq!(names(&destination.join("project")), ["main.rs"]);
}

#[cfg(unix)]
#[tokio::test]
async fn copying_a_symlink_copies_the_link_itself_and_never_follows_it() {
    let fixture = Fixture::start().await;
    let tree = fixture.folder("tree");
    std::fs::create_dir(tree.join("real")).unwrap();
    std::fs::write(tree.join("real/data.txt"), "d").unwrap();
    std::os::unix::fs::symlink("real", tree.join("alias")).unwrap();
    std::os::unix::fs::symlink("real/data.txt", tree.join("file-alias")).unwrap();
    std::os::unix::fs::symlink("not-there-yet", tree.join("dangling")).unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.copy", &[&tree], &destination)).await;

    assert_eq!(reply["results"][0]["ok"], true, "{reply}");
    let copied = destination.join("tree");
    assert_eq!(std::fs::read_link(copied.join("alias")).unwrap(), PathBuf::from("real"));
    assert_eq!(std::fs::read_link(copied.join("file-alias")).unwrap(), PathBuf::from("real/data.txt"));
    assert_eq!(std::fs::read_link(copied.join("dangling")).unwrap(), PathBuf::from("not-there-yet"));
    assert!(std::fs::symlink_metadata(copied.join("alias")).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[tokio::test]
async fn a_copied_symlink_must_not_end_up_pointing_outside_every_root_and_nothing_is_left_behind() {
    let fixture = Fixture::start().await;
    let outside = fixture.base.join("outside");
    std::fs::create_dir(&outside).unwrap();
    // 連結在樹裡指向根目錄外(絕對)、以及複製到別處後相對路徑會跑出根目錄外。
    let absolute = fixture.folder("absolute");
    std::fs::write(absolute.join("ok.txt"), "o").unwrap();
    std::os::unix::fs::symlink(&outside, absolute.join("escape")).unwrap();
    let deep = fixture.folder("a/b/c");
    std::fs::write(deep.join("ok.txt"), "o").unwrap();
    std::os::unix::fs::symlink("../../../../outside", deep.join("rel")).unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    let first = client.request(request("files.copy", &[&absolute], &destination)).await;
    let second = client.request(request("files.copy", &[&deep], &destination)).await;

    assert_eq!(first["results"][0]["error_code"], "files_out_of_scope", "{first}");
    assert_eq!(second["results"][0]["error_code"], "files_out_of_scope", "{second}");
    assert!(names(&destination).is_empty(), "失敗不留半成品:{:?}", names(&destination));
}

#[cfg(unix)]
#[tokio::test]
async fn copying_a_top_level_symlink_that_points_outside_is_refused_and_moving_it_just_moves_the_link() {
    let fixture = Fixture::start().await;
    let outside = fixture.base.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "s").unwrap();
    let escape = fixture.home.join("escape");
    std::os::unix::fs::symlink(&outside, &escape).unwrap();
    let inner = fixture.home.join("inner");
    std::fs::write(&inner, "i").unwrap();
    let link = fixture.home.join("link");
    std::os::unix::fs::symlink(&inner, &link).unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.client().await;

    let copy_escape = client.request(request("files.copy", &[&escape], &destination)).await;
    let move_link = client.request(request("files.move", &[&link], &destination)).await;

    assert_eq!(copy_escape["results"][0]["error_code"], "files_out_of_scope");
    assert!(std::fs::symlink_metadata(destination.join("escape")).is_err());
    assert_eq!(move_link["results"][0]["ok"], true);
    assert_eq!(std::fs::read_link(destination.join("link")).unwrap(), inner);
    assert_eq!(std::fs::read_to_string(&inner).unwrap(), "i", "連結的目標原封不動");
}

#[tokio::test]
async fn a_read_only_device_is_refused_and_nothing_moves() {
    let fixture = Fixture::start().await;
    let source = fixture.home.join("a.txt");
    std::fs::write(&source, "x").unwrap();
    let destination = fixture.folder("dest");
    let mut client = fixture.read_only_client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(request(kind, &[&source], &destination)).await;
        assert_eq!(reply["type"], "error", "{kind}");
        assert_eq!(reply["code"], "read_only_device", "{kind}");
    }
    assert!(source.exists() && names(&destination).is_empty());
}

#[tokio::test]
async fn every_item_is_audited_with_its_result_and_never_the_content() {
    let fixture = Fixture::start().await;
    let one = fixture.home.join("one.txt");
    std::fs::write(&one, "SECRET-CONTENT").unwrap();
    let two = fixture.home.join("two.txt");
    std::fs::write(&two, "x").unwrap();
    let destination = fixture.folder("dest");
    std::fs::write(destination.join("two.txt"), "already").unwrap();
    let mut client = fixture.client().await;

    client.request(request("files.copy", &[&one, &two], &destination)).await;
    client.request(request("files.move", &[&one], &destination)).await;

    let events = fixture.audit_events();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["action"], "copy");
    assert_eq!(events[0]["path"], text(&one));
    assert_eq!(events[0]["destination_path"], text(&destination.join("one.txt")));
    assert_eq!(events[0]["result"], "ok");
    assert_eq!(events[1]["path"], text(&two));
    assert_eq!(events[1]["result"], "files_already_exists");
    assert_eq!(events[2]["action"], "move");
    assert_eq!(events[2]["result"], "files_already_exists");
    let log = std::fs::read_to_string(fixture.state.join("logs").join("audit.log")).unwrap();
    assert!(!log.contains("SECRET-CONTENT"));
    assert!(events.iter().all(|event| event["device_id"].is_string()));
}

/// 假裝來源與目的在不同磁碟:rename 一律回 CrossesDevices。
fn crossing_devices(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(ErrorKind::CrossesDevices))
}

fn move_with(scope: &FileScope, sources: &[&Path], destination: &Path, rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>) -> Vec<files_transfer::Outcome> {
    let paths: Vec<String> = sources.iter().map(|path| text(path)).collect();
    files_transfer::transfer_with(scope, Mode::Move, &paths, &text(destination), rename)
}

#[tokio::test]
async fn a_move_across_disks_falls_back_to_copy_then_delete() {
    let fixture = Fixture::start().await;
    let tree = fixture.folder("tree");
    std::fs::create_dir(tree.join("sub")).unwrap();
    std::fs::write(tree.join("sub/a.txt"), "a").unwrap();
    let file = fixture.home.join("f.txt");
    std::fs::write(&file, "f").unwrap();
    let destination = fixture.folder("dest");

    let outcomes = move_with(&fixture.scope(), &[&tree, &file], &destination, &crossing_devices);

    assert!(outcomes.iter().all(|outcome| outcome.error.is_none()), "{outcomes:?}");
    assert_eq!(std::fs::read_to_string(destination.join("tree/sub/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(destination.join("f.txt")).unwrap(), "f");
    assert!(!tree.exists() && !file.exists());
    assert_eq!(names(&destination), ["f.txt", "tree"], "沒有留下暫存項目");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_move_across_disks_leaves_the_source_whole_and_no_half_finished_destination() {
    let fixture = Fixture::start().await;
    let outside = fixture.base.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let tree = fixture.folder("tree");
    std::fs::write(tree.join("a.txt"), "a").unwrap();
    std::fs::create_dir(tree.join("z")).unwrap();
    std::fs::write(tree.join("z/b.txt"), "b").unwrap();
    std::os::unix::fs::symlink(&outside, tree.join("z/escape")).unwrap();
    let destination = fixture.folder("dest");

    let outcomes = move_with(&fixture.scope(), &[&tree], &destination, &crossing_devices);

    assert_eq!(outcomes[0].error, Some(ErrorCode::FilesOutOfScope));
    assert!(names(&destination).is_empty(), "{:?}", names(&destination));
    assert_eq!(std::fs::read_to_string(tree.join("z/b.txt")).unwrap(), "b");
    assert!(tree.join("a.txt").exists());
}

#[tokio::test]
async fn a_rename_failure_other_than_crossing_disks_is_reported_without_copying() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("f.txt");
    std::fs::write(&file, "f").unwrap();
    let destination = fixture.folder("dest");
    let denied = |_: &Path, _: &Path| Err(std::io::Error::from(ErrorKind::PermissionDenied));

    let outcomes = move_with(&fixture.scope(), &[&file], &destination, &denied);

    assert_eq!(outcomes[0].error, Some(ErrorCode::FilesPermissionDenied));
    assert!(file.exists() && names(&destination).is_empty());
}

// ---- 搬移不能繞過排除清單 ----

#[tokio::test]
async fn move_refuses_the_parent_of_a_protected_item_and_leaves_it_untouched() {
    for (folder, protected) in [
        (".config", "gh/hosts.yml"),
        ("Library", "Keychains/login.keychain"),
        (".claude", ".credentials.json"),
    ] {
        let fixture = Fixture::start().await;
        let source = fixture.folder(folder);
        let secret = source.join(protected);
        std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
        std::fs::write(&secret, "SECRET").unwrap();
        std::fs::write(source.join("plain.txt"), "p").unwrap();
        let destination = fixture.folder("elsewhere");
        let mut client = fixture.client().await;

        let reply = client.request(request("files.move", &[&source], &destination)).await;

        assert_eq!(reply["results"][0]["ok"], false, "{folder}");
        assert_eq!(reply["results"][0]["error_code"], "files_permission_denied", "{folder}");
        assert!(secret.exists(), "{folder}");
        assert!(source.join("plain.txt").exists(), "{folder}");
        assert!(names(&destination).is_empty(), "{folder}");
        let read = client
            .request(json!({"type": "files.text.read", "request_id": "r", "path": text(&destination.join(folder).join(protected))}))
            .await;
        assert_eq!(read["type"], "error", "{folder}");
    }
}

#[tokio::test]
async fn move_still_works_for_an_ordinary_folder_tree() {
    let fixture = Fixture::start().await;
    let source = fixture.folder("project");
    std::fs::create_dir_all(source.join("src")).unwrap();
    std::fs::write(source.join("src/a.rs"), "a").unwrap();
    let destination = fixture.folder("archive");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.move", &[&source], &destination)).await;

    assert_eq!(reply["results"][0]["ok"], true);
    assert!(destination.join("project/src/a.rs").exists());
}

#[tokio::test]
async fn move_and_copy_refuse_a_destination_that_completes_a_protected_location() {
    let fixture = Fixture::start().await;
    let source = fixture.folder("gh");
    std::fs::write(source.join("a"), "a").unwrap();
    let destination = fixture.folder(".config");
    let mut client = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(request(kind, &[&source], &destination)).await;
        assert_eq!(reply["results"][0]["ok"], false, "{kind}");
        assert!(!destination.join("gh").exists(), "{kind}");
    }
    assert!(source.join("a").exists());
}

#[tokio::test]
async fn move_refuses_when_a_descendant_would_land_on_a_protected_location() {
    let fixture = Fixture::start().await;
    let source = fixture.folder("share");
    std::fs::create_dir_all(source.join("keyrings")).unwrap();
    std::fs::write(source.join("keyrings/k"), "k").unwrap();
    let destination = fixture.folder(".local");
    let mut client = fixture.client().await;

    let reply = client.request(request("files.move", &[&source], &destination)).await;

    assert_eq!(reply["results"][0]["ok"], false);
    assert!(source.join("keyrings/k").exists());
    assert!(!destination.join("share").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn copy_skips_protected_children_and_refuses_a_link_into_the_protected_area() {
    let fixture = Fixture::start().await;
    let source = fixture.folder("project");
    std::fs::write(source.join(".env"), "TOKEN=1").unwrap();
    std::fs::write(source.join("a.txt"), "a").unwrap();
    let destination = fixture.folder("archive");
    let mut client = fixture.client().await;
    let reply = client.request(request("files.copy", &[&source], &destination)).await;
    assert_eq!(reply["results"][0]["ok"], true);
    assert_eq!(names(&destination.join("project")), vec!["a.txt".to_owned()]);

    let secret = fixture.folder(".config").join("gh");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(secret.join("hosts.yml"), "S").unwrap();
    let linked = fixture.folder("linked");
    std::os::unix::fs::symlink(&secret, linked.join("gh")).unwrap();
    let destination2 = fixture.folder("archive2");
    let reply = client.request(request("files.copy", &[&linked], &destination2)).await;
    assert_eq!(reply["results"][0]["ok"], false);
    assert!(names(&destination2).is_empty());
}
