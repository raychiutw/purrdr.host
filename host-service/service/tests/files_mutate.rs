//! 主機檔案管理 5/7(raychiutw/purrdr.host#301、ADR-0031):`files.delete`、`files.rename`、`files.mkdir`。
//! 從連線層進:以真正的 WebSocket client 連上主機服務,資料放在暫存位置。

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
                state_directory: Some(state.clone()),
            },
        )
        .await;
        Fixture {
            _root: root,
            home,
            outside,
            state,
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

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

// ---- files.delete ----

#[tokio::test]
async fn delete_removes_a_file_and_a_folder_recursively_and_permanently() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("note.txt");
    let folder = fixture.home.join("project");
    write(&file, "hello");
    write(&folder.join("src").join("a.rs"), "fn main() {}");
    write(&folder.join("b.txt"), "b");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&file), text(&folder)]}))
        .await;

    assert_eq!(reply["type"], "files.delete.result");
    assert_eq!(reply["request_id"], "d1");
    assert_eq!(
        reply["results"],
        json!([{"path": text(&file), "ok": true}, {"path": text(&folder), "ok": true}])
    );
    assert!(!file.exists());
    assert!(!folder.exists());
}

#[tokio::test]
async fn delete_dry_run_reports_counts_and_deletes_nothing() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("project");
    write(&folder.join("src").join("a.rs"), "a");
    write(&folder.join("src").join("deep").join("b.rs"), "b");
    write(&folder.join("c.txt"), "c");
    let single = fixture.home.join("single.txt");
    write(&single, "s");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&folder), text(&single)], "dry_run": true}))
        .await;

    assert_eq!(
        reply["results"],
        json!([
            {"path": text(&folder), "ok": true, "files": 3, "directories": 2},
            {"path": text(&single), "ok": true, "files": 1, "directories": 0}
        ])
    );
    assert!(folder.join("src").join("deep").join("b.rs").exists());
    assert!(single.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn delete_removes_only_the_symlink_and_never_follows_it() {
    let fixture = Fixture::start().await;
    let target = fixture.home.join("target");
    write(&target.join("keep.txt"), "keep");
    let outside_file = fixture.outside.join("precious.txt");
    write(&outside_file, "precious");
    let folder = fixture.home.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(&target, folder.join("inside_link")).unwrap();
    std::os::unix::fs::symlink(&fixture.outside, folder.join("outside_link")).unwrap();
    let direct_link = fixture.home.join("direct_link");
    std::os::unix::fs::symlink(&fixture.outside, &direct_link).unwrap();
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&folder), text(&direct_link)]}))
        .await;

    assert_eq!(reply["results"][0]["ok"], true);
    assert_eq!(reply["results"][1]["ok"], true);
    assert!(!folder.exists());
    assert!(std::fs::symlink_metadata(&direct_link).is_err(), "連結本身被刪");
    assert!(target.join("keep.txt").exists(), "連結指到的資料夾沒被碰");
    assert!(outside_file.exists(), "範圍外的檔案沒被碰");
}

#[tokio::test]
async fn delete_refuses_the_allowed_root_itself() {
    let fixture = Fixture::start().await;
    write(&fixture.home.join("a.txt"), "a");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&fixture.home)], "dry_run": false}))
        .await;

    assert_eq!(
        reply["results"],
        json!([{"path": text(&fixture.home), "ok": false, "error_code": "files_out_of_scope", "deleted": {"files": 0, "directories": 0}}])
    );
    assert!(fixture.home.join("a.txt").exists());
}

/// Windows 會去掉名稱結尾的點,和短檔名一樣是同一個檔案的另一種寫法。
#[cfg(windows)]
#[tokio::test]
async fn a_protected_item_in_another_spelling_is_neither_deleted_nor_renamed() {
    let fixture = Fixture::start().await;
    write(&fixture.home.join(".ssh").join("id"), "secret");
    write(&fixture.home.join(".env"), "TOKEN=1");
    let mut client = fixture.client().await;

    for name in [".ssh.", ".env.", "host-state."] {
        let path = fixture.home.join(name);
        assert!(path.exists(), "{name}");
        for dry_run in [true, false] {
            let reply = client
                .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&path)], "dry_run": dry_run}))
                .await;
            assert_eq!(reply["results"][0]["error_code"], "files_not_found", "{reply}");
        }
        let reply = client
            .request(json!({"type": "files.rename", "request_id": "r1", "path": text(&path), "new_name": "plain"}))
            .await;
        assert_eq!(reply["code"], "files_not_found", "{reply}");
        assert!(path.exists() && !fixture.home.join("plain").exists());
    }
    for name in [".aws.", ".env.local.", ".netrc "] {
        let path = text(&fixture.home.join(name));
        let made = client.request(json!({"type": "files.mkdir", "request_id": "m1", "path": path})).await;
        assert_eq!(made["code"], "files_not_found", "{made}");
        write(&fixture.home.join("notes.txt"), "n");
        let renamed = client
            .request(json!({"type": "files.rename", "request_id": "r2", "path": text(&fixture.home.join("notes.txt")), "new_name": name}))
            .await;
        assert_eq!(renamed["code"], "files_not_found", "{renamed}");
    }
    let root = client
        .request(json!({"type": "files.delete", "request_id": "d2", "paths": [format!("{}.", text(&fixture.home))]}))
        .await;
    assert_eq!(root["results"][0]["error_code"], "files_out_of_scope", "{root}");
}

#[tokio::test]
async fn delete_reports_each_item_of_a_batch_on_its_own() {
    let fixture = Fixture::start().await;
    let good = fixture.home.join("good.txt");
    write(&good, "g");
    let missing = fixture.home.join("missing.txt");
    let outside_file = fixture.outside.join("x.txt");
    write(&outside_file, "x");
    let also_good = fixture.home.join("also.txt");
    write(&also_good, "a");
    let mut client = fixture.client().await;

    let reply = client
        .request(
            json!({"type": "files.delete", "request_id": "d1", "paths": [text(&good), text(&missing), text(&outside_file), "relative/x", text(&also_good)]}),
        )
        .await;

    let results = reply["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(results[0]["ok"], true);
    let nothing = json!({"files": 0, "directories": 0});
    assert_eq!(
        results[1],
        json!({"path": text(&missing), "ok": false, "error_code": "files_not_found", "deleted": nothing})
    );
    assert_eq!(
        results[2],
        json!({"path": text(&outside_file), "ok": false, "error_code": "files_out_of_scope", "deleted": nothing})
    );
    assert_eq!(results[3]["ok"], false);
    assert_eq!(results[4]["ok"], true);
    assert!(!good.exists() && !also_good.exists());
    assert!(outside_file.exists());
}

#[tokio::test]
async fn delete_refuses_excluded_items_as_not_found_and_never_touches_them() {
    let fixture = Fixture::start().await;
    let key = fixture.home.join(".ssh").join("id_ed25519");
    write(&key, "secret");
    let state_file = fixture.state.join("private-note.txt");
    write(&state_file, "{}");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&key), text(&fixture.home.join(".ssh")), text(&fixture.state)]}))
        .await;

    for result in reply["results"].as_array().unwrap() {
        assert_eq!(result["error_code"], "files_not_found", "{result}");
    }
    assert!(key.exists());
    assert!(state_file.exists());
}

#[tokio::test]
async fn delete_refuses_a_folder_that_contains_a_protected_item_and_deletes_nothing_in_it() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("project");
    write(&folder.join("a.txt"), "a");
    write(&folder.join(".env"), "TOKEN=1");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&folder)]}))
        .await;

    assert_eq!(reply["results"][0]["ok"], false);
    assert_eq!(reply["results"][0]["error_code"], "files_permission_denied");
    assert!(folder.join("a.txt").exists());
    assert!(folder.join(".env").exists());
}

fn count(files: usize, directories: usize) -> Value {
    json!({"files": files, "directories": directories})
}

/// 真的還在的檔案與資料夾數,不含自己。
fn left_in(folder: &Path) -> (usize, usize) {
    std::fs::read_dir(folder).unwrap().fold((0, 0), |(files, folders), child| {
        let child = child.unwrap();
        if child.file_type().unwrap().is_dir() {
            let inner = left_in(&child.path());
            (files + inner.0, folders + inner.1 + 1)
        } else {
            (files + 1, folders)
        }
    })
}

/// 讓 `folder/locked/keep.txt` 刪不掉;放掉之後恢復。root 不受限時沒有。
struct Undeletable {
    #[cfg(unix)]
    locked: PathBuf,
    #[cfg(windows)]
    _held: std::fs::File,
}

impl Undeletable {
    fn in_folder(folder: &Path) -> Option<Self> {
        let locked = folder.join("locked");
        write(&locked.join("keep.txt"), "k");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            let held = Undeletable { locked };
            std::fs::File::create(held.locked.join("probe")).is_err().then_some(held)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1).open(locked.join("keep.txt")).unwrap();
            Some(Undeletable { _held })
        }
    }
}

#[cfg(unix)]
impl Drop for Undeletable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.locked, std::fs::Permissions::from_mode(0o755));
    }
}

#[tokio::test]
async fn a_folder_deleted_only_in_part_tells_how_much_is_gone_and_how_much_is_left() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("project");
    for number in 0..20 {
        write(&folder.join(format!("{number}.txt")), "x");
        write(&folder.join(format!("d{number}")).join("deep").join("y.txt"), "y");
    }
    let Some(undeletable) = Undeletable::in_folder(&folder) else { return };
    let good = fixture.home.join("good.txt");
    write(&good, "g");
    let before = left_in(&folder);
    let mut client = fixture.client().await;
    let request = json!({"type": "files.delete", "request_id": "d1", "paths": [text(&folder), text(&good)]});

    let reply = client.request(request.clone()).await;

    let item = &reply["results"][0];
    let left = left_in(&folder);
    assert_eq!(item["ok"], false, "{item}");
    let reason = if cfg!(windows) { "files_in_use" } else { "files_permission_denied" };
    assert_eq!(item["error_code"], reason, "{item}");
    assert_eq!(item["remaining"], count(left.0, left.1), "{item}");
    assert_eq!(item["deleted"], count(before.0 - left.0, before.1 - left.1), "{item}");
    assert_eq!(reply["results"][1], json!({"path": text(&good), "ok": true}));

    drop(undeletable);
    let again = client.request(request).await;
    assert_eq!(again["results"][0], json!({"path": text(&folder), "ok": true}), "再刪一次就接著刪完");
    assert!(!folder.exists());
}

#[tokio::test]
async fn an_item_that_could_not_be_deleted_at_all_says_nothing_is_gone() {
    let fixture = Fixture::start().await;
    let Some(_undeletable) = Undeletable::in_folder(&fixture.home) else { return };
    let guarded = fixture.home.join("guarded");
    write(&guarded.join("a.txt"), "a");
    write(&guarded.join(".env"), "TOKEN=1");
    let mut client = fixture.client().await;
    let paths = [text(&fixture.home.join("locked").join("keep.txt")), text(&guarded)];

    let reply = client.request(json!({"type": "files.delete", "request_id": "d1", "paths": paths})).await;

    let (file, folder) = (&reply["results"][0], &reply["results"][1]);
    assert_eq!((&file["deleted"], &file["remaining"]), (&count(0, 0), &count(1, 0)), "{file}");
    assert_eq!(folder["deleted"], count(0, 0), "{folder}");
    assert_eq!(folder.get("remaining"), None, "裡面有受保護的項目時沒有數完:{folder}");

    let counted = client
        .request(json!({"type": "files.delete", "request_id": "d2", "paths": [text(&guarded)], "dry_run": true}))
        .await;
    assert_eq!(counted["results"][0].get("deleted"), None, "{counted}");
}

#[cfg(unix)]
#[tokio::test]
async fn what_a_link_points_to_is_neither_counted_nor_deleted() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("project");
    for number in 0..3 {
        write(&fixture.outside.join(format!("{number}.txt")), "x");
    }
    let Some(_undeletable) = Undeletable::in_folder(&folder) else { return };
    std::os::unix::fs::symlink(&fixture.outside, folder.join("link")).unwrap();
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&folder)]}))
        .await;

    let item = &reply["results"][0];
    let total = |what: &str| item["deleted"][what].as_u64().unwrap() + item["remaining"][what].as_u64().unwrap();
    assert_eq!((total("files"), total("directories")), (2, 1), "{item}");
    assert_eq!(left_in(&fixture.outside), (3, 0));
}

// ---- files.rename ----

#[tokio::test]
async fn rename_changes_the_name_inside_the_same_folder() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("docs").join("old.txt");
    write(&file, "content");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&file), "new_name": "new.txt"}))
        .await;

    let renamed = fixture.home.join("docs").join("new.txt");
    assert_eq!(reply["type"], "files.rename.result");
    assert_eq!(reply["path"], text(&file));
    assert_eq!(reply["new_path"], text(&renamed));
    assert!(!file.exists());
    assert_eq!(std::fs::read_to_string(renamed).unwrap(), "content");
}

#[tokio::test]
async fn rename_refuses_a_name_that_already_exists_and_overwrites_nothing() {
    let fixture = Fixture::start().await;
    let first = fixture.home.join("a.txt");
    let second = fixture.home.join("b.txt");
    write(&first, "first");
    write(&second, "second");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&first), "new_name": "b.txt"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "files_already_exists");
    assert_eq!(reply["request_id"], "n1");
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
}

#[tokio::test]
async fn rename_rejects_names_that_are_not_a_single_plain_name() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("a.txt");
    write(&file, "a");
    let mut client = fixture.client().await;

    for bad in ["", ".", "..", "x/y", "x\\y", "../escape.txt", "nul\u{0}byte"] {
        let reply = client
            .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&file), "new_name": bad}))
            .await;
        assert_eq!(reply["code"], "invalid_message", "{bad:?}");
    }
    assert!(file.exists());
    assert!(!fixture.outside.join("escape.txt").exists());
}

#[tokio::test]
async fn rename_refuses_missing_out_of_scope_excluded_and_root_paths() {
    let fixture = Fixture::start().await;
    let outside_file = fixture.outside.join("x.txt");
    write(&outside_file, "x");
    let key = fixture.home.join(".ssh").join("id_rsa");
    write(&key, "secret");
    let plain = fixture.home.join("plain.txt");
    write(&plain, "p");
    let mut client = fixture.client().await;

    let cases = [
        (text(&fixture.home.join("missing.txt")), "renamed", "files_not_found"),
        (text(&outside_file), "renamed", "files_out_of_scope"),
        (text(&key), "renamed", "files_not_found"),
        (text(&plain), ".env", "files_not_found"),
        (text(&fixture.home), "renamed", "files_out_of_scope"),
    ];
    for (path, new_name, code) in cases {
        let reply = client
            .request(json!({"type": "files.rename", "request_id": "n1", "path": path, "new_name": new_name}))
            .await;
        assert_eq!(reply["code"], code, "{path} -> {new_name}");
    }
    assert!(outside_file.exists() && key.exists() && plain.exists());
    assert!(!fixture.home.join(".env").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn rename_of_a_symlink_renames_the_link_and_not_its_target() {
    let fixture = Fixture::start().await;
    let target = fixture.home.join("target.txt");
    write(&target, "t");
    let link = fixture.home.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&link), "new_name": "renamed_link"}))
        .await;

    assert_eq!(reply["type"], "files.rename.result");
    assert!(target.exists());
    assert!(std::fs::symlink_metadata(fixture.home.join("renamed_link")).unwrap().file_type().is_symlink());
}

// ---- files.mkdir ----

#[tokio::test]
async fn mkdir_creates_one_folder_whose_parent_exists() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("new-folder");
    let mut client = fixture.client().await;

    let reply = client.request(json!({"type": "files.mkdir", "request_id": "m1", "path": text(&folder)})).await;

    assert_eq!(reply["type"], "files.mkdir.result");
    assert_eq!(reply["path"], text(&folder));
    assert!(folder.is_dir());
}

#[tokio::test]
async fn mkdir_refuses_an_existing_name_of_any_kind() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("exists");
    let file = fixture.home.join("file.txt");
    std::fs::create_dir_all(&folder).unwrap();
    write(&file, "keep");
    let mut client = fixture.client().await;

    for path in [&folder, &file] {
        let reply = client.request(json!({"type": "files.mkdir", "request_id": "m1", "path": text(path)})).await;
        assert_eq!(reply["code"], "files_already_exists", "{path:?}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
}

#[tokio::test]
async fn mkdir_refuses_missing_parent_out_of_scope_and_excluded_locations() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("file.txt");
    write(&file, "f");
    let mut client = fixture.client().await;

    let cases = [
        (text(&fixture.home.join("no").join("parent")), "files_not_found"),
        (text(&fixture.outside.join("sneaky")), "files_out_of_scope"),
        (text(&fixture.home.join(".ssh")), "files_not_found"),
        (text(&fixture.state.join("inside")), "files_not_found"),
        (text(&file.join("child")), "files_not_directory"),
    ];
    for (path, code) in cases {
        let reply = client.request(json!({"type": "files.mkdir", "request_id": "m1", "path": path})).await;
        assert_eq!(reply["code"], code, "{path}");
    }
    assert!(!fixture.outside.join("sneaky").exists());
    assert!(!fixture.home.join(".ssh").exists());
    assert!(!fixture.home.join("no").exists());
}

// ---- 唯讀裝置與稽核 ----

#[tokio::test]
async fn a_read_only_device_cannot_delete_rename_or_mkdir() {
    let fixture = Fixture::start().await;
    let file = fixture.home.join("a.txt");
    write(&file, "a");
    let mut client = fixture.read_only_client().await;

    for request in [
        json!({"type": "files.delete", "request_id": "q", "paths": [text(&file)]}),
        json!({"type": "files.delete", "request_id": "q", "paths": [text(&file)], "dry_run": true}),
        json!({"type": "files.rename", "request_id": "q", "path": text(&file), "new_name": "b.txt"}),
        json!({"type": "files.mkdir", "request_id": "q", "path": text(&fixture.home.join("d"))}),
    ] {
        let reply = client.request(request).await;
        assert_eq!(reply["code"], "read_only_device");
    }
    assert!(file.exists());
    assert!(!fixture.home.join("b.txt").exists() && !fixture.home.join("d").exists());
}

#[tokio::test]
async fn every_delete_rename_and_mkdir_is_audited_without_content() {
    let fixture = Fixture::start().await;
    let doomed = fixture.home.join("doomed.txt");
    let renamed_from = fixture.home.join("from.txt");
    let missing = fixture.home.join("missing.txt");
    write(&doomed, "SECRET-CONTENT-12345");
    write(&renamed_from, "SECRET-CONTENT-67890");
    let mut client = fixture.client().await;

    client
        .request(json!({"type": "files.delete", "request_id": "1", "paths": [text(&doomed), text(&missing)]}))
        .await;
    client
        .request(json!({"type": "files.delete", "request_id": "2", "paths": [text(&renamed_from)], "dry_run": true}))
        .await;
    client
        .request(json!({"type": "files.rename", "request_id": "3", "path": text(&renamed_from), "new_name": "to.txt"}))
        .await;
    client
        .request(json!({"type": "files.rename", "request_id": "4", "path": text(&renamed_from), "new_name": "to2.txt"}))
        .await;
    client
        .request(json!({"type": "files.mkdir", "request_id": "5", "path": text(&fixture.home.join("made"))}))
        .await;
    client
        .request(json!({"type": "files.mkdir", "request_id": "6", "path": text(&fixture.home.join("made"))}))
        .await;

    let events = fixture.audit_events();
    let summary: Vec<(String, String, String)> = events
        .iter()
        .map(|event| {
            (
                event["action"].as_str().unwrap().to_owned(),
                event["path"].as_str().unwrap().to_owned(),
                event["result"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("delete".to_owned(), text(&doomed), "ok".to_owned()),
            ("delete".to_owned(), text(&missing), "files_not_found".to_owned()),
            ("delete_dry_run".to_owned(), text(&renamed_from), "ok".to_owned()),
            ("rename".to_owned(), text(&renamed_from), "ok".to_owned()),
            ("rename".to_owned(), text(&renamed_from), "files_not_found".to_owned()),
            ("mkdir".to_owned(), text(&fixture.home.join("made")), "ok".to_owned()),
            ("mkdir".to_owned(), text(&fixture.home.join("made")), "files_already_exists".to_owned()),
        ]
    );
    assert_eq!(events[3]["destination_path"], text(&fixture.home.join("to.txt")));
    assert!(events.iter().all(|event| event["device_id"].is_string() && event["time"].is_string()));
    let log = std::fs::read_to_string(fixture.state.join("logs").join("audit.log")).unwrap();
    assert!(!log.contains("SECRET-CONTENT"), "稽核不含檔案內容");
}

// ---- 改名不能繞過排除清單(排除項目的上層資料夾) ----

/// 建出含受保護項目的資料夾,回傳(資料夾, 受保護檔案)。
fn protected_tree(home: &Path, folder: &str, protected: &str) -> (PathBuf, PathBuf) {
    let root = home.join(folder);
    let file = root.join(protected);
    write(&file, "SECRET");
    write(&root.join("plain.txt"), "plain");
    (root, file)
}

#[tokio::test]
async fn rename_refuses_the_parent_of_a_protected_item_and_the_secret_stays_unreadable() {
    for (folder, protected, new_name) in [
        (".config", "gh/hosts.yml", "cfg"),
        ("Library", "Keychains/login.keychain", "lib2"),
        (".claude", ".credentials.json", "claude2"),
    ] {
        let fixture = Fixture::start().await;
        let (root, file) = protected_tree(&fixture.home, folder, protected);
        let mut client = fixture.client().await;

        let reply = client
            .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&root), "new_name": new_name}))
            .await;

        assert_eq!(reply["type"], "error", "{folder}");
        assert_eq!(reply["code"], "files_permission_denied", "{folder}");
        assert!(file.exists(), "{folder}");
        assert!(!fixture.home.join(new_name).exists(), "{folder}");
        let renamed_secret = fixture.home.join(new_name).join(protected);
        let read = client
            .request(json!({"type": "files.text.read", "request_id": "r1", "path": text(&renamed_secret)}))
            .await;
        assert_eq!(read["type"], "error", "{folder}");
    }
}

#[tokio::test]
async fn rename_still_works_for_an_ordinary_folder_tree() {
    let fixture = Fixture::start().await;
    let folder = fixture.home.join("project");
    write(&folder.join("src").join("a.rs"), "a");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&folder), "new_name": "renamed"}))
        .await;

    assert_eq!(reply["type"], "files.rename.result");
    assert!(fixture.home.join("renamed").join("src").join("a.rs").exists());
}

#[tokio::test]
async fn rename_refuses_a_new_name_that_would_complete_a_protected_location() {
    let fixture = Fixture::start().await;
    let plant = fixture.home.join("plant");
    write(&plant.join("a"), "a");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&plant), "new_name": ".ssh"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert!(plant.join("a").exists());
    assert!(!fixture.home.join(".ssh").exists());
}

#[tokio::test]
async fn rename_refuses_when_a_descendant_would_land_on_a_protected_location() {
    let fixture = Fixture::start().await;
    let source = fixture.home.join(".local").join("tmp-share");
    write(&source.join("keyrings").join("k"), "k");
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&source), "new_name": "share"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert!(source.join("keyrings").join("k").exists());
    assert!(!fixture.home.join(".local").join("share").exists());
}

// ---- delete 與 symlink 指進排除區 ----

#[cfg(unix)]
#[tokio::test]
async fn delete_of_a_symlink_into_a_protected_folder_removes_only_the_link() {
    let fixture = Fixture::start().await;
    let (secret_folder, secret) = protected_tree(&fixture.home, ".config", "gh/hosts.yml");
    let link = fixture.home.join("shortcut");
    std::os::unix::fs::symlink(secret_folder.join("gh"), &link).unwrap();
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&link)]}))
        .await;

    assert_eq!(reply["results"][0]["ok"], true);
    assert!(secret.exists());
    assert!(std::fs::symlink_metadata(&link).is_err());
}

// ---- 錯誤碼與 move/copy 一致 ----

#[cfg(unix)]
#[tokio::test]
async fn mkdir_rename_and_delete_in_a_read_only_folder_report_permission_denied() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start().await;
    let locked = fixture.home.join("locked");
    write(&locked.join("a.txt"), "a");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let is_unrestricted = std::fs::File::create(locked.join("probe")).is_ok();
    let mut client = fixture.client().await;

    let rename = client
        .request(json!({"type": "files.rename", "request_id": "n1", "path": text(&locked.join("a.txt")), "new_name": "b.txt"}))
        .await;
    let mkdir = client
        .request(json!({"type": "files.mkdir", "request_id": "m1", "path": text(&locked.join("new"))}))
        .await;
    let delete = client
        .request(json!({"type": "files.delete", "request_id": "d1", "paths": [text(&locked.join("a.txt"))]}))
        .await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    if is_unrestricted {
        return; // root 不受權限位元限制,無法重現。
    }
    assert_eq!(rename["code"], "files_permission_denied");
    assert_eq!(mkdir["code"], "files_permission_denied");
    assert_eq!(delete["results"][0]["error_code"], "files_permission_denied");
}
