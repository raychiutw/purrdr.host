//! 移動、複製、改名與上傳遇到同名時取代、保留兩者或略過(ADR-0031)。

use crate::support;
use crate::support::HANG_LIMIT;

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use purrdr_host_service::file_replacement::{Disk, RealDisk, Unfinished};
use purrdr_host_service::file_scope::FileScope;
use purrdr_host_service::files_transfer::{self, Mode, Outcome};
use purrdr_host_service::protocol::{ErrorCode, FileConflictChoice, FileConflictResult};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

pub(crate) struct Fixture {
    _root: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) state: PathBuf,
    _herdr: FakeHerdr,
    service: TestHostService,
}

pub(crate) fn options(home: &Path, state: &Path) -> FileServiceOptions {
    FileServiceOptions {
        transcripts: TranscriptEnvironment {
            home: Some(home.to_owned()),
            ..TranscriptEnvironment::default()
        },
        temporary_directory: None,
        state_directory: Some(state.to_owned()),
    }
}

impl Fixture {
    pub(crate) async fn start() -> Fixture {
        let root = tempfile::tempdir_in(support::test_files_directory()).unwrap();
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let home = PathBuf::from(canonical.strip_prefix(r"\\?\").unwrap_or(&canonical)).join("home");
        let state = home.join("host-state");
        std::fs::create_dir_all(&state).unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = start_file_service(herdr.socket.clone(), options(&home, &state)).await;
        Fixture {
            _root: root,
            home,
            state,
            _herdr: herdr,
            service,
        }
    }

    pub(crate) async fn client(&self) -> (TestClient, Value) {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        assert_eq!(welcome["type"], "welcome");
        (client, welcome)
    }

    fn at(&self, relative: &str) -> PathBuf {
        self.home.join(relative.split('/').filter(|part| *part != ".").collect::<PathBuf>())
    }

    pub(crate) fn write(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.at(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    pub(crate) fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.home.join(relative)).unwrap_or_else(|error| format!("{relative}: {error}"))
    }

    /// 家目錄底下全部檔案與空資料夾的相對路徑,不含主機服務資料夾與走訪途中被刪掉的。
    pub(crate) fn tree(&self) -> Vec<String> {
        fn unless_gone<T>(result: std::io::Result<T>) -> Option<T> {
            match result {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                result => Some(result.unwrap()),
            }
        }
        fn walk(base: &Path, directory: &Path, found: &mut Vec<String>) {
            let Some(entries) = unless_gone(std::fs::read_dir(directory)) else { return };
            let children: Vec<_> = entries.filter_map(unless_gone).map(|entry| entry.path()).collect();
            if children.is_empty() {
                found.push(format!("{}/", relative(base, directory)));
            }
            for child in children {
                if child.ends_with("host-state") {
                    continue;
                }
                let Some(metadata) = unless_gone(std::fs::symlink_metadata(&child)) else {
                    continue;
                };
                if metadata.is_dir() {
                    walk(base, &child, found);
                } else {
                    found.push(relative(base, &child));
                }
            }
        }
        fn relative(base: &Path, path: &Path) -> String {
            path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/")
        }
        let mut found = Vec::new();
        walk(&self.home, &self.home, &mut found);
        found.sort();
        found
    }

    fn on(&self, disk: &dyn Disk, mode: Mode, source: &Path, folder: &Path) -> Outcome {
        let scope = FileScope::load(&self.state, Some(&self.home));
        let mut outcomes = files_transfer::transfer_on(&scope, mode, &[text(source)], &text(folder), Some(FileConflictChoice::Replace), disk);
        outcomes.remove(0)
    }
}

pub(crate) fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(crate) async fn eventually(condition: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "等不到");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn batch(kind: &str, paths: &[&Path], destination: &Path, choice: &str) -> Value {
    json!({"type": kind, "request_id": "q1", "paths": paths.iter().map(|path| text(path)).collect::<Vec<_>>(),
        "destination_directory": text(destination), "on_conflict": choice})
}

fn rename(path: &Path, new_name: &str, choice: &str) -> Value {
    json!({"type": "files.rename", "request_id": "q1", "path": text(path), "new_name": new_name, "on_conflict": choice})
}

pub(crate) async fn upload(client: &mut TestClient, folder: &Path, name: &str, contents: &str, choice: Option<&str>) -> Value {
    let mut start = json!({"type": "folder.upload.start", "request_id": format!("u-{name}"), "folder": text(folder), "name": name, "size": contents.len()});
    if let Some(choice) = choice {
        start["on_conflict"] = json!(choice);
    }
    let started = client.request(start).await;
    if started["type"] == "error" || started.get("conflict").is_some() {
        return started;
    }
    client
        .request(
            json!({"type": "folder.upload.chunk", "request_id": format!("c-{name}"), "upload_id": started["upload_id"], "offset": 0,
            "bytes": BASE64.encode(contents)}),
        )
        .await
}

#[tokio::test]
async fn the_choice_is_announced() {
    let fixture = Fixture::start().await;
    let (_client, welcome) = fixture.client().await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("file_conflicts")), "{welcome}");
}

#[tokio::test]
async fn the_shared_cases_hold() {
    let cases: Value = serde_json::from_str(include_str!("../../../protocol/file-conflict-cases.json")).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let fixture = Fixture::start().await;
        let files = |field: &str| -> Vec<(String, String)> {
            let files = case[field].as_object().unwrap();
            files
                .iter()
                .map(|(path, contents)| (path.clone(), contents.as_str().unwrap().to_owned()))
                .collect()
        };
        for (path, contents) in files("files") {
            fixture.write(&path, &contents);
        }
        let at = |field: &str| fixture.at(case[field].as_str().unwrap());
        let choice = case["on_conflict"].as_str();
        let with_choice = |mut request: Value| {
            if let Some(choice) = choice {
                request["on_conflict"] = json!(choice);
            }
            request
        };
        let (mut client, _) = fixture.client().await;
        let (reply, landed) = match case["action"].as_str().unwrap() {
            "rename" => {
                let request = json!({"type": "files.rename", "request_id": "q", "path": text(&at("source")), "new_name": case["new_name"]});
                (client.request(with_choice(request)).await, "new_path")
            }
            "upload" => {
                let (name, contents) = (case["new_name"].as_str().unwrap(), case["content"].as_str().unwrap());
                (upload(&mut client, &at("folder"), name, contents, choice).await, "path")
            }
            action => {
                let kind = format!("files.{action}");
                let request = json!({"type": kind, "request_id": "q", "paths": [text(&at("source"))], "destination_directory": text(&at("folder"))});
                (client.request(with_choice(request)).await["results"][0].take(), "destination_path")
            }
        };
        let expected = &case["expected"];
        let failed = if reply["type"] == "error" { &reply["code"] } else { &reply["error_code"] };
        assert_eq!(
            (failed, &reply["conflict"]),
            (&expected["error_code"], &expected["conflict"]),
            "{} {reply}",
            case["name"]
        );
        let expected_path = expected["path"].as_str().map(|path| text(&fixture.at(path)));
        assert_eq!(reply[landed].as_str().map(str::to_owned), expected_path, "{} {reply}", case["name"]);
        let mut after = files("after");
        after.sort();
        assert_eq!(
            fixture.tree(),
            after.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>(),
            "{}",
            case["name"]
        );
        for (path, contents) in after {
            assert_eq!(fixture.read(&path), contents, "{} {path}", case["name"]);
        }
    }
}

#[tokio::test]
async fn a_moved_or_copied_file_replaces_the_one_that_was_there() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a.txt", "new");
    let folder = fixture.write("dest/a.txt", "old").parent().unwrap().to_owned();
    let (mut client, _) = fixture.client().await;

    let copied = client.request(batch("files.copy", &[&source], &folder, "replace")).await;
    assert_eq!(
        copied["results"],
        json!([{"path": text(&source), "ok": true, "destination_path": text(&folder.join("a.txt")), "conflict": "replaced"}])
    );
    assert_eq!((fixture.read("a.txt").as_str(), fixture.read("dest/a.txt").as_str()), ("new", "new"));

    std::fs::write(&source, "newer").unwrap();
    let moved = client.request(batch("files.move", &[&source], &folder, "replace")).await;
    assert_eq!(moved["results"][0]["conflict"], "replaced", "{moved}");
    assert_eq!(fixture.read("dest/a.txt"), "newer");
    assert_eq!(fixture.tree(), ["dest/a.txt"]);
}

#[tokio::test]
async fn a_replaced_folder_is_swapped_whole_and_never_merged() {
    for kind in ["files.move", "files.copy"] {
        let fixture = Fixture::start().await;
        let source = fixture.write("docs/new.txt", "new").parent().unwrap().to_owned();
        fixture.write("dest/docs/old.txt", "old");
        let (mut client, _) = fixture.client().await;

        let reply = client.request(batch(kind, &[&source], &fixture.home.join("dest"), "replace")).await;

        assert_eq!(reply["results"][0]["conflict"], "replaced", "{kind} {reply}");
        let kept: &[&str] = if kind == "files.move" { &[] } else { &["docs/new.txt"] };
        assert_eq!(fixture.tree(), [&["dest/docs/new.txt"], kept].concat(), "{kind}");
    }
}

#[tokio::test]
async fn a_file_and_a_folder_never_replace_each_other() {
    let fixture = Fixture::start().await;
    let file = fixture.write("a", "file");
    let folder = fixture.write("b/x.txt", "folder").parent().unwrap().to_owned();
    fixture.write("dest/a/inside.txt", "folder");
    fixture.write("dest/b", "file");
    let before = fixture.tree();
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(batch(kind, &[&file, &folder], &destination, "replace")).await;
        for item in reply["results"].as_array().unwrap() {
            assert_eq!((&item["ok"], &item["error_code"]), (&json!(false), &json!("files_kind_mismatch")), "{kind}");
        }
    }
    let uploaded = upload(&mut client, &destination, "a", "upload", Some("replace")).await;
    assert_eq!(uploaded["code"], "files_kind_mismatch", "{uploaded}");
    assert_eq!(fixture.tree(), before);
}

#[tokio::test]
async fn keeping_both_gives_the_new_one_the_next_number() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a.txt", "new");
    fixture.write("dest/a.txt", "old");
    fixture.write("dest/a (1).txt", "older");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let copied = client.request(batch("files.copy", &[&source], &destination, "keep_both")).await;
    assert_eq!(copied["results"][0]["conflict"], "kept_both", "{copied}");
    assert_eq!(copied["results"][0]["destination_path"], text(&destination.join("a (2).txt")));

    let beside = client.request(batch("files.copy", &[&source], &fixture.home, "keep_both")).await;
    assert_eq!(beside["results"][0]["destination_path"], text(&fixture.home.join("a (1).txt")), "{beside}");

    let other = fixture.write("dest/b.txt", "b");
    let renamed = client.request(rename(&other, "a.txt", "keep_both")).await;
    assert_eq!(
        (&renamed["new_path"], &renamed["conflict"]),
        (&json!(text(&destination.join("a (3).txt"))), &json!("kept_both")),
        "{renamed}"
    );

    let uploaded = upload(&mut client, &destination, "a.txt", "upload", Some("keep_both")).await;
    assert_eq!((&uploaded["renamed"], &uploaded["conflict"]), (&json!(true), &json!("kept_both")), "{uploaded}");
    assert_eq!(fixture.read("dest/a (4).txt"), "upload");
    assert_eq!((fixture.read("dest/a.txt").as_str(), fixture.read("dest/a (1).txt").as_str()), ("old", "older"));
}

#[tokio::test]
async fn skipping_leaves_both_sides_alone_and_the_rest_of_the_batch_goes_on() {
    let fixture = Fixture::start().await;
    let taken = fixture.write("a.txt", "new");
    let free = fixture.write("b.txt", "b");
    let old = fixture.write("dest/a.txt", "old");
    let missing = fixture.home.join("gone.txt");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let reply = client.request(batch("files.move", &[&taken, &missing, &free], &destination, "skip")).await;
    assert_eq!(
        reply["results"],
        json!([
            {"path": text(&taken), "ok": true, "conflict": "skipped"},
            {"path": text(&missing), "ok": false, "error_code": "files_not_found"},
            {"path": text(&free), "ok": true, "destination_path": text(&destination.join("b.txt"))},
        ])
    );
    let renamed = client.request(rename(&old, "b.txt", "skip")).await;
    assert_eq!(
        (&renamed["new_path"], &renamed["conflict"]),
        (&json!(text(&old)), &json!("skipped")),
        "{renamed}"
    );
    let uploaded = upload(&mut client, &destination, "a.txt", "upload", Some("skip")).await;
    assert_eq!(
        (&uploaded["type"], &uploaded["conflict"]),
        (&json!("folder.upload.start.result"), &json!("skipped"))
    );
    assert_eq!(fixture.tree(), ["a.txt", "dest/a.txt", "dest/b.txt"]);
    assert_eq!((fixture.read("a.txt").as_str(), fixture.read("dest/a.txt").as_str()), ("new", "old"));
}

#[tokio::test]
async fn an_upload_is_skipped_or_replaces_by_what_is_there_when_it_is_complete() {
    let fixture = Fixture::start().await;
    fixture.write("dest/a.txt", "old");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let replaced = upload(&mut client, &destination, "a.txt", "new", Some("replace")).await;
    assert_eq!(
        (&replaced["path"], &replaced["conflict"]),
        (&json!(text(&destination.join("a.txt"))), &json!("replaced")),
        "{replaced}"
    );
    assert_eq!(fixture.read("dest/a.txt"), "new");
    let fresh = upload(&mut client, &destination, "b.txt", "b", Some("replace")).await;
    assert!(fresh.get("conflict").is_none(), "{fresh}");

    let start = json!({"type": "folder.upload.start", "request_id": "late", "folder": text(&destination), "name": "c.txt", "size": 1, "on_conflict": "skip"});
    assert!(client.request(start).await.get("conflict").is_none());
    fixture.write("dest/c.txt", "someone else");
    let late = client
        .request(json!({"type": "folder.upload.chunk", "request_id": "late-1", "upload_id": "late", "offset": 0, "bytes": BASE64.encode("c")}))
        .await;
    assert_eq!((late.get("path"), &late["conflict"]), (None, &json!("skipped")), "{late}");
    assert_eq!(fixture.read("dest/c.txt"), "someone else");
    assert_eq!(fixture.tree(), ["dest/a.txt", "dest/b.txt", "dest/c.txt"]);
}

#[tokio::test]
async fn an_upload_that_does_not_finish_leaves_the_old_file() {
    let fixture = Fixture::start().await;
    fixture.write("dest/a.txt", "old");
    let destination = fixture.home.join("dest");
    let start = json!({"type": "folder.upload.start", "request_id": "u", "folder": text(&destination), "name": "a.txt", "size": 9, "on_conflict": "replace"});
    let chunk = |bytes: &str| json!({"type": "folder.upload.chunk", "request_id": "c", "upload_id": "u", "offset": 0, "bytes": BASE64.encode(bytes)});

    let (mut client, _) = fixture.client().await;
    client.request(start.clone()).await;
    let too_long = client.request(chunk("0123456789")).await;
    assert_eq!(too_long["code"], "invalid_message", "{too_long}");

    client.request(start).await;
    client.request(chunk("half")).await;
    drop(client);
    eventually(|| fixture.tree() == ["dest/a.txt"]).await;
    assert_eq!(fixture.read("dest/a.txt"), "old");
}

#[tokio::test]
async fn a_renamed_item_takes_the_place_of_the_other() {
    let fixture = Fixture::start().await;
    let file = fixture.write("a.txt", "a");
    fixture.write("b.txt", "b");
    let folder = fixture.write("one/new.txt", "n").parent().unwrap().to_owned();
    fixture.write("two/old.txt", "o");
    let (mut client, _) = fixture.client().await;

    for (from, to) in [(&file, "b.txt"), (&folder, "two")] {
        let reply = client.request(rename(from, to, "replace")).await;
        assert_eq!(
            (&reply["new_path"], &reply["conflict"]),
            (&json!(text(&fixture.home.join(to))), &json!("replaced")),
            "{reply}"
        );
    }
    assert_eq!(fixture.tree(), ["b.txt", "two/new.txt"]);
    assert_eq!(fixture.read("b.txt"), "a");
}

#[tokio::test]
async fn nothing_replaces_itself_the_folder_it_is_in_or_an_allowed_root() {
    let fixture = Fixture::start().await;
    let file = fixture.write("a.txt", "a");
    let inner = fixture.write("same/same/deep.txt", "d").parent().unwrap().to_owned();
    let home_named = fixture.write("work/home/x.txt", "x").parent().unwrap().to_owned();
    let before = fixture.tree();
    let (mut client, _) = fixture.client().await;

    for choice in ["replace", "keep_both"] {
        let reply = client.request(batch("files.move", &[&file], &fixture.home, choice)).await;
        assert_eq!(reply["results"][0]["error_code"], "files_out_of_scope", "{choice} {reply}");
        let reply = client.request(rename(&file, "a.txt", choice)).await;
        assert_eq!(reply["code"], "files_out_of_scope", "{choice} {reply}");
    }
    for kind in ["files.move", "files.copy"] {
        let reply = client.request(batch(kind, &[&inner], &fixture.home, "replace")).await;
        assert_eq!(reply["results"][0]["error_code"], "files_out_of_scope", "{kind} {reply}");
    }
    let above = fixture.home.parent().unwrap();
    let scope = FileScope::new(vec![above.to_owned(), fixture.home.clone()], &fixture.state);
    let onto_root = files_transfer::transfer_on(
        &scope,
        Mode::Move,
        &[text(&home_named)],
        &text(above),
        Some(FileConflictChoice::Replace),
        &RealDisk,
    );
    assert_eq!(onto_root[0].error, Some(ErrorCode::FilesOutOfScope), "{onto_root:?}");
    assert_eq!(fixture.tree(), before);
}

#[tokio::test]
async fn a_folder_holding_something_protected_is_not_replaced_and_says_why() {
    let fixture = Fixture::start().await;
    let source = fixture.write("app/new.txt", "n").parent().unwrap().to_owned();
    let secret = fixture.write("dest/app/config/.env", "TOKEN=1");
    let other = fixture.write("dest/other/x.txt", "x").parent().unwrap().to_owned();
    let before = fixture.tree();
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(batch(kind, &[&source], &destination, "replace")).await;
        assert_eq!(reply["results"][0]["error_code"], "files_protected", "{kind} {reply}");
    }
    let renamed = client.request(rename(&other, "app", "replace")).await;
    assert_eq!(renamed["code"], "files_protected", "{renamed}");
    let started = client
        .request(json!({"type": "folder.replace.start", "request_id": "f", "folder": text(&destination), "name": "app"}))
        .await;
    assert_eq!(started["code"], "files_protected", "{started}");
    assert_eq!(std::fs::read_to_string(secret).unwrap(), "TOKEN=1");
    assert_eq!(fixture.tree(), before);
}

struct FullDisk;
impl Disk for FullDisk {
    fn copy(&self, _: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::write(to, "ha")?;
        Err(Error::from(ErrorKind::StorageFull))
    }
}

/// 不能直接對調的檔案系統,換上新的那一步可以失敗。
struct PlainDisk {
    fails_to_put_in_place: bool,
}
impl Disk for PlainDisk {
    fn exchange(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        Err(Error::from(ErrorKind::Unsupported))
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let is_new = from.file_name().unwrap().to_string_lossy().starts_with(".purrdr-replace-");
        if self.fails_to_put_in_place && is_new {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        std::fs::rename(from, to)
    }
}

/// 來源在別的磁碟。
struct TwoDisks {
    source_can_be_removed: bool,
}
impl Disk for TwoDisks {
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if from.parent() != to.parent() {
            return Err(Error::from(ErrorKind::CrossesDevices));
        }
        if !self.source_can_be_removed && !from.parent().unwrap().ends_with("dest") {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        std::fs::rename(from, to)
    }
}

/// 記下每一步;`fails_to_sync` 時改名寫不進磁碟。
struct Watched<'a> {
    fixture: &'a Fixture,
    other_disk: bool,
    fails_to_sync: bool,
    steps: std::cell::RefCell<Vec<String>>,
}
impl<'a> Watched<'a> {
    fn new(fixture: &'a Fixture, other_disk: bool, fails_to_sync: bool) -> Self {
        Watched {
            fixture,
            other_disk,
            fails_to_sync,
            steps: Default::default(),
        }
    }

    fn step(&self, step: &str) {
        let notes = std::fs::read_to_string(self.fixture.state.join("file-replacements.json")).unwrap_or_default();
        let is_recorded = notes.contains("\"swapped\"");
        let has_old = self.fixture.tree().iter().any(|path| path.ends_with("old.txt"));
        self.steps.borrow_mut().push(format!("{step} 已記換上:{is_recorded} 舊的還在:{has_old}"));
    }
}
impl Disk for Watched<'_> {
    fn exchange(&self, left: &Path, right: &Path) -> std::io::Result<()> {
        self.step("換上");
        RealDisk.exchange(left, right)
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if self.other_disk && from.parent() != to.parent() {
            return Err(Error::from(ErrorKind::CrossesDevices));
        }
        std::fs::rename(from, to)
    }
    fn rename_new(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if self.other_disk && from.parent() != to.parent() {
            return Err(Error::from(ErrorKind::CrossesDevices));
        }
        RealDisk.rename_new(from, to)
    }
    fn sync_tree(&self, _: &Path) -> std::io::Result<()> {
        self.step("內容寫進磁碟");
        Ok(())
    }
    fn sync_folder(&self, folder: &Path) -> std::io::Result<()> {
        self.step(&format!("{} 寫進磁碟", folder.file_name().unwrap().to_string_lossy()));
        if self.fails_to_sync { Err(Error::other("io")) } else { Ok(()) }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn everything_is_on_the_disk_before_the_old_one_and_the_source_go() {
    let kept = |step: &str| format!("{step} 已記換上:false 舊的還在:true");
    for (mode, other_disk, expected) in [
        (Mode::Move, false, &["換上", "dest 寫進磁碟"][..]),
        (Mode::Move, true, &["內容寫進磁碟", "換上", "dest 寫進磁碟", "home 寫進磁碟"]),
        (Mode::Copy, false, &["內容寫進磁碟", "換上", "dest 寫進磁碟"]),
    ] {
        let (fixture, source, destination) = with_a_folder_to_replace().await;
        let disk = Watched::new(&fixture, other_disk, false);
        let outcome = fixture.on(&disk, mode, &source, &destination);
        assert_eq!(outcome.conflict, Some(FileConflictResult::Replaced), "{outcome:?}");
        assert_eq!(
            *disk.steps.borrow(),
            expected.iter().map(|step| kept(step)).collect::<Vec<_>>(),
            "{mode:?} {other_disk}"
        );
        assert!(!fixture.tree().contains(&"dest/docs/old.txt".to_owned()));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_old_one_and_the_source_stay_while_the_new_one_may_not_be_on_the_disk() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    fixture.on(&Watched::new(&fixture, true, true), Mode::Move, &source, &destination);
    let left = |name: &str| fixture.tree().iter().filter(|path| path.ends_with(name)).count();
    assert_eq!((left("/old.txt"), left("/new.txt")), (1, 2), "{:?}", fixture.tree());

    Unfinished::under(&fixture.state).tidy();
    assert_eq!(fixture.tree(), ["dest/docs/new.txt"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_disk_that_went_back_to_before_the_swap_loses_nothing_even_if_the_notes_say_swapped() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    fixture.on(&Watched::new(&fixture, true, true), Mode::Move, &source, &destination);
    let hidden = |folder: &Path| -> PathBuf {
        let mut entries = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
        entries
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with(".purrdr-"))
            .unwrap()
    };
    let notes = fixture.state.join("file-replacements.json");
    let said = std::fs::read_to_string(&notes).unwrap().replace("\"swapping\"", "\"swapped\"");
    std::fs::write(&notes, said).unwrap();
    RealDisk.exchange(&hidden(&destination), &destination.join("docs")).unwrap();

    Unfinished::under(&fixture.state).tidy();

    assert_eq!(fixture.tree(), ["dest/docs/old.txt", "docs/new.txt"]);
}

#[tokio::test]
async fn moving_to_another_disk_keeps_the_source_until_the_copy_is_on_the_disk() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a/old.txt", "x");
    std::fs::create_dir(fixture.home.join("dest")).unwrap();
    let destination = fixture.home.join("dest");
    let failing = fixture.on(&Watched::new(&fixture, true, true), Mode::Move, &source, &destination);
    assert!(failing.error.is_some(), "{failing:?}");
    assert_eq!(fixture.tree(), ["a/old.txt", "dest/"]);

    let disk = Watched::new(&fixture, true, false);
    assert_eq!(fixture.on(&disk, Mode::Move, &source, &destination).error, None);
    assert_eq!(disk.steps.borrow().len(), 2);
    assert_eq!(fixture.tree(), ["a/", "dest/old.txt"]);
}

#[tokio::test]
async fn items_of_one_batch_with_the_same_name_do_not_replace_each_other() {
    for kind in ["files.move", "files.copy"] {
        let fixture = Fixture::start().await;
        let [first, second] = ["a", "b"].map(|folder| fixture.write(&format!("{folder}/報告.txt"), folder));
        for old in [None, Some("old")] {
            let destination = fixture.home.join(format!("dest-{}", old.is_some()));
            std::fs::create_dir(&destination).unwrap();
            if let Some(old) = old {
                std::fs::write(destination.join("報告.txt"), old).unwrap();
            }
            fixture.write("a/報告.txt", "a");
            let (mut client, _) = fixture.client().await;
            let reply = client.request(batch(kind, &[&first, &second], &destination, "replace")).await;
            assert_eq!(reply["results"][0]["ok"], true, "{reply}");
            assert_eq!(reply["results"][1]["error_code"], "files_already_exists", "{reply}");
            assert_eq!(std::fs::read_to_string(destination.join("報告.txt")).unwrap(), "a", "{kind}");
            assert_eq!(fixture.read("b/報告.txt"), "b", "{kind}");
        }
    }
}

/// 換上的那一刻行程被結束。
struct Killed {
    exchanges: bool,
    after: bool,
}
impl Killed {
    fn put(&self, act: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
        if self.after {
            act()?;
        }
        std::panic::resume_unwind(Box::new("killed"));
    }
}
impl Disk for Killed {
    fn exchange(&self, left: &Path, right: &Path) -> std::io::Result<()> {
        if !self.exchanges {
            return Err(Error::from(ErrorKind::Unsupported));
        }
        self.put(|| RealDisk.exchange(left, right))
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if from.file_name().unwrap().to_string_lossy().starts_with(".purrdr-replace-") {
            return self.put(|| std::fs::rename(from, to));
        }
        std::fs::rename(from, to)
    }
}

async fn with_a_folder_to_replace() -> (Fixture, PathBuf, PathBuf) {
    let fixture = Fixture::start().await;
    let source = fixture.write("docs/new.txt", "new").parent().unwrap().to_owned();
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    (fixture, source, destination)
}

#[tokio::test]
async fn a_full_disk_leaves_the_old_one_and_nothing_half_written() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let outcome = fixture.on(&FullDisk, Mode::Copy, &source, &destination);
    assert_eq!((outcome.error, outcome.conflict), (Some(ErrorCode::FilesDiskFull), None), "{outcome:?}");
    assert_eq!(fixture.tree(), ["dest/docs/old.txt", "docs/new.txt"]);
}

#[tokio::test]
async fn a_failure_while_putting_the_new_one_in_place_brings_the_old_one_back() {
    for mode in [Mode::Move, Mode::Copy] {
        let (fixture, source, destination) = with_a_folder_to_replace().await;
        let outcome = fixture.on(&PlainDisk { fails_to_put_in_place: true }, mode, &source, &destination);
        assert_eq!(outcome.error, Some(ErrorCode::FilesPermissionDenied), "{mode:?}");
        assert_eq!(fixture.tree(), ["dest/docs/old.txt", "docs/new.txt"], "{mode:?}");

        let outcome = fixture.on(&PlainDisk { fails_to_put_in_place: false }, mode, &source, &destination);
        assert_eq!(outcome.conflict, Some(FileConflictResult::Replaced), "{mode:?} {outcome:?}");
        assert!(!fixture.tree().contains(&"dest/docs/old.txt".to_owned()), "{mode:?}");
        assert_eq!(fixture.read("dest/docs/new.txt"), "new");
    }
}

#[tokio::test]
async fn moving_from_another_disk_replaces_only_once_the_source_can_go() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let file = fixture.write("a.txt", "new");
    fixture.write("dest/a.txt", "old");
    let before = fixture.tree();

    for from in [&source, &file] {
        let outcome = fixture.on(&TwoDisks { source_can_be_removed: false }, Mode::Move, from, &destination);
        assert_eq!(outcome.error, Some(ErrorCode::FilesPermissionDenied), "{outcome:?}");
        assert_eq!(fixture.tree(), before);
        assert_eq!(fixture.read("dest/a.txt"), "old");
    }
    for from in [&source, &file] {
        let outcome = fixture.on(&TwoDisks { source_can_be_removed: true }, Mode::Move, from, &destination);
        assert_eq!(outcome.conflict, Some(FileConflictResult::Replaced), "{outcome:?}");
    }
    assert_eq!(fixture.tree(), ["dest/a.txt", "dest/docs/new.txt"]);
    assert_eq!(fixture.read("dest/a.txt"), "new");
}

#[tokio::test]
async fn a_host_service_killed_midway_puts_things_right_when_it_starts_again() {
    for exchanges in [false, cfg!(unix)] {
        for after in [false, true] {
            for mode in [Mode::Move, Mode::Copy] {
                let (fixture, source, destination) = with_a_folder_to_replace().await;
                let disk = Killed { exchanges, after };
                let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fixture.on(&disk, mode, &source, &destination)));
                assert!(killed.is_err());

                Unfinished::under(&fixture.state).tidy();

                let expected: &[&str] = match (after, mode) {
                    (false, _) => &["dest/docs/old.txt", "docs/new.txt"],
                    (true, Mode::Move) => &["dest/docs/new.txt"],
                    (true, Mode::Copy) => &["dest/docs/new.txt", "docs/new.txt"],
                };
                assert_eq!(fixture.tree(), expected, "exchanges {exchanges}, after {after}, {mode:?}");
            }
        }
    }
}

#[tokio::test]
async fn what_was_left_behind_is_cleaned_up_when_the_service_starts() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let disk = Killed {
        exchanges: false,
        after: false,
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fixture.on(&disk, Mode::Copy, &source, &destination)));
    assert!(!fixture.home.join("dest/docs").exists());

    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let _service = start_file_service(herdr.socket.clone(), options(&fixture.home, &fixture.state)).await;

    eventually(|| fixture.tree() == ["dest/docs/old.txt", "docs/new.txt"]).await;
}

fn kill(fixture: &Fixture, disk: Killed, mode: Mode, source: &Path, destination: &Path) {
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fixture.on(&disk, mode, source, destination)));
    assert!(killed.is_err());
}

/// 換上的那一刻,那個名稱被別的東西用掉。
struct Occupied;
impl Disk for Occupied {
    fn exchange(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        Err(Error::from(ErrorKind::Unsupported))
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if from.file_name().unwrap().to_string_lossy().starts_with(".purrdr-replace-") {
            std::fs::create_dir(to)?;
            std::fs::write(to.join("other.txt"), "other")?;
            return Err(Error::from(ErrorKind::DirectoryNotEmpty));
        }
        std::fs::rename(from, to)
    }
}

#[tokio::test]
async fn the_old_one_is_kept_until_its_place_is_free_however_often_it_is_tried() {
    for mode in [Mode::Move, Mode::Copy] {
        let (fixture, source, destination) = with_a_folder_to_replace().await;
        assert!(fixture.on(&Occupied, mode, &source, &destination).error.is_some());
        for _ in 0..3 {
            Unfinished::under(&fixture.state).tidy();
        }
        assert_eq!(fixture.read("docs/new.txt"), "new", "{mode:?}");
        assert_eq!(fixture.read("dest/docs/other.txt"), "other", "{mode:?}");
        assert!(fixture.tree().iter().any(|path| path.ends_with("/old.txt")), "{mode:?} {:?}", fixture.tree());

        std::fs::remove_dir_all(fixture.home.join("dest/docs")).unwrap();
        Unfinished::under(&fixture.state).tidy();
        assert_eq!(fixture.tree(), ["dest/docs/old.txt", "docs/new.txt"], "{mode:?}");
    }
}

#[tokio::test]
async fn nothing_is_given_up_while_the_disk_is_away() {
    for (mode, exchanges, after) in [
        (Mode::Move, false, false),
        (Mode::Copy, false, false),
        (Mode::Move, false, true),
        (Mode::Move, cfg!(unix), true),
    ] {
        let (fixture, source, destination) = with_a_folder_to_replace().await;
        kill(&fixture, Killed { exchanges, after }, mode, &source, &destination);
        let away = fixture.home.join("away");
        std::fs::rename(&destination, &away).unwrap();
        Unfinished::under(&fixture.state).tidy();
        std::fs::create_dir(&destination).unwrap();
        Unfinished::under(&fixture.state).tidy();
        std::fs::remove_dir(&destination).unwrap();
        std::fs::rename(&away, &destination).unwrap();

        Unfinished::under(&fixture.state).tidy();

        let expected: &[&str] = if after {
            &["dest/docs/new.txt"]
        } else {
            &["dest/docs/old.txt", "docs/new.txt"]
        };
        assert_eq!(fixture.tree(), expected, "{mode:?} exchanges {exchanges} after {after}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_old_one_does_not_come_back_after_the_new_one_was_moved_on() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let disk = Killed { exchanges: true, after: true };
    kill(&fixture, disk, Mode::Copy, &source, &destination);
    std::fs::rename(destination.join("docs"), fixture.home.join("elsewhere")).unwrap();

    Unfinished::under(&fixture.state).tidy();

    assert_eq!(fixture.tree(), ["dest/", "docs/new.txt", "elsewhere/new.txt"]);
}

#[tokio::test]
async fn nothing_is_replaced_when_what_is_being_done_cannot_be_written_down() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let notes = fixture.state.join("file-replacements.json");
    std::fs::create_dir(&notes).unwrap();
    let outcome = fixture.on(&RealDisk, Mode::Move, &source, &destination);
    assert!(outcome.error.is_some(), "{outcome:?}");
    assert_eq!(fixture.tree(), ["dest/docs/old.txt", "docs/new.txt"]);

    std::fs::remove_dir(&notes).unwrap();
    std::fs::write(&notes, "not a list").unwrap();
    let outcome = fixture.on(&RealDisk, Mode::Move, &source, &destination);
    assert_eq!(outcome.conflict, Some(FileConflictResult::Replaced), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(notes.with_extension("unreadable")).unwrap(), "not a list");
}

/// 準備的途中,要被取代的資料夾裡出現了受保護的項目。
struct Protected<'a>(&'a Path);
impl Disk for Protected<'_> {
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::write(self.0.join(".env"), "TOKEN=1")?;
        std::fs::rename(from, to)
    }
}

#[tokio::test]
async fn something_protected_that_turns_up_midway_is_not_replaced() {
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let outcome = fixture.on(&Protected(&destination.join("docs")), Mode::Move, &source, &destination);
    assert_eq!(outcome.error, Some(ErrorCode::FilesProtected), "{outcome:?}");
    assert_eq!(fixture.tree(), ["dest/docs/.env", "dest/docs/old.txt", "docs/new.txt"]);
}

/// 選好的名稱在放上去的前一刻被別人用掉。
struct Taken(std::cell::Cell<bool>);
impl Disk for Taken {
    fn rename_new(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if !self.0.replace(true) {
            std::fs::write(to, "theirs")?;
        }
        RealDisk.rename_new(from, to)
    }
}

#[tokio::test]
async fn a_name_taken_at_the_last_moment_is_never_overwritten() {
    for mode in [Mode::Move, Mode::Copy] {
        let fixture = Fixture::start().await;
        let source = fixture.write("a.txt", "new");
        fixture.write("dest/a.txt", "old");
        let scope = FileScope::load(&fixture.state, Some(&fixture.home));
        let outcomes = files_transfer::transfer_on(
            &scope,
            mode,
            &[text(&source)],
            &text(&fixture.home.join("dest")),
            Some(FileConflictChoice::KeepBoth),
            &Taken(std::cell::Cell::new(false)),
        );
        assert_eq!(outcomes[0].destination, Some(fixture.at("dest/a (2).txt")), "{mode:?} {outcomes:?}");
        let contents = ["dest/a.txt", "dest/a (1).txt", "dest/a (2).txt"].map(|path| fixture.read(path));
        assert_eq!(contents, ["old", "theirs", "new"], "{mode:?}");
    }
}

/// 要取代的在準備時不見了,放上去的前一刻又有了別的。
struct Reappearing(Taken, PathBuf);
impl Disk for Reappearing {
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if from.file_name() == self.1.file_name() {
            std::fs::remove_file(&self.1)?;
        }
        std::fs::rename(from, to)
    }
    fn rename_new(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.0.rename_new(from, to)
    }
}

#[tokio::test]
async fn what_turned_up_at_the_last_moment_is_replaced_knowingly() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a.txt", "new");
    let target = fixture.write("dest/a.txt", "old");
    let disk = Reappearing(Taken(std::cell::Cell::new(false)), target.clone());
    let outcome = fixture.on(&disk, Mode::Move, &source, target.parent().unwrap());
    assert_eq!(outcome.conflict, Some(FileConflictResult::Replaced), "{outcome:?}");
    assert_eq!((fixture.tree(), fixture.read("dest/a.txt").as_str()), (vec!["dest/a.txt".to_owned()], "new"));
}

#[tokio::test]
async fn another_spelling_of_a_name_means_the_same_item() {
    let fixture = Fixture::start().await;
    let folder = fixture.write("work/HOME/x.txt", "x").parent().unwrap().to_owned();
    fixture.write("dest/Notes.txt", "old");
    if !fixture.home.join("dest/notes.txt").exists() {
        return;
    }
    let above = fixture.home.parent().unwrap();
    let scope = FileScope::new(vec![above.to_owned(), fixture.home.clone()], &fixture.state);
    let choice = Some(FileConflictChoice::Replace);
    let onto_root = files_transfer::transfer_on(&scope, Mode::Move, &[text(&folder)], &text(above), choice, &RealDisk);
    assert_eq!(onto_root[0].error, Some(ErrorCode::FilesOutOfScope), "{onto_root:?}");

    let (mut client, _) = fixture.client().await;
    let uploaded = upload(&mut client, &fixture.home.join("dest"), "notes.txt", "new", Some("replace")).await;
    assert_eq!(uploaded["path"], text(&fixture.at("dest/Notes.txt")), "{uploaded}");
    assert_eq!(fixture.read("dest/Notes.txt"), "new");
}

#[cfg(windows)]
#[tokio::test]
async fn a_file_in_use_is_not_replaced() {
    use std::os::windows::fs::OpenOptionsExt;
    let (fixture, source, destination) = with_a_folder_to_replace().await;
    let file = fixture.write("a.txt", "new");
    fixture.write("dest/a.txt", "old");
    let before = fixture.tree();
    let hold = |relative: &str| std::fs::OpenOptions::new().read(true).share_mode(1).open(fixture.home.join(relative)).unwrap();
    let _held = (hold("dest/a.txt"), hold("dest/docs/old.txt"));
    let (mut client, _) = fixture.client().await;

    for kind in ["files.move", "files.copy"] {
        let reply = client.request(batch(kind, &[&file, &source], &destination, "replace")).await;
        assert!(reply["results"].as_array().unwrap().iter().all(|item| item["ok"] == false), "{reply}");
        assert_eq!(fixture.tree(), before, "{kind}");
    }
    let uploaded = upload(&mut client, &destination, "a.txt", "upload", Some("replace")).await;
    assert_eq!(uploaded["type"], "error", "{uploaded}");
    assert_eq!(fixture.tree(), before);
    assert_eq!(fixture.read("dest/a.txt"), "old");
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_in_use_keeps_its_content_for_whoever_has_it_open() {
    use std::io::Read;
    let fixture = Fixture::start().await;
    let file = fixture.write("a.txt", "new");
    let mut open = std::fs::File::open(fixture.write("dest/a.txt", "old")).unwrap();
    let (mut client, _) = fixture.client().await;

    let reply = client.request(batch("files.move", &[&file], &fixture.home.join("dest"), "replace")).await;

    assert_eq!(reply["results"][0]["conflict"], "replaced", "{reply}");
    let mut held = String::new();
    open.read_to_string(&mut held).unwrap();
    assert_eq!((held.as_str(), fixture.read("dest/a.txt").as_str()), ("old", "new"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_replaced_itself_and_what_it_points_to_is_left_alone() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a.txt", "new");
    let pointed = fixture.write("pointed.txt", "pointed");
    let destination = fixture.home.join("dest");
    std::fs::create_dir(&destination).unwrap();
    std::os::unix::fs::symlink(&pointed, destination.join("a.txt")).unwrap();
    let (mut client, _) = fixture.client().await;

    let reply = client.request(batch("files.copy", &[&source], &destination, "replace")).await;

    assert_eq!(reply["results"][0]["conflict"], "replaced", "{reply}");
    assert!(!std::fs::symlink_metadata(destination.join("a.txt")).unwrap().is_symlink());
    assert_eq!((fixture.read("dest/a.txt").as_str(), fixture.read("pointed.txt").as_str()), ("new", "pointed"));
}

#[tokio::test]
async fn an_uploaded_folder_takes_the_place_of_the_old_one_at_once() {
    let fixture = Fixture::start().await;
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;
    let start = |name: &str| json!({"type": "folder.replace.start", "request_id": "f", "folder": text(&destination), "name": name});

    for (name, conflict) in [("docs", Some(&json!("replaced"))), ("fresh", None)] {
        let started = client.request(start(name)).await;
        assert_eq!(started["type"], "folder.replace.start.result", "{started}");
        let staging = PathBuf::from(started["path"].as_str().unwrap());
        client
            .request(json!({"type": "files.mkdir", "request_id": "m", "path": text(&staging.join("sub"))}))
            .await;
        let uploaded = upload(&mut client, &staging.join("sub"), "new.txt", "new", None).await;
        assert_eq!(uploaded["type"], "folder.upload.chunk.result", "{uploaded}");
        assert_eq!(fixture.read("dest/docs/old.txt").starts_with("old"), name == "docs");

        let finish = json!({"type": "folder.replace.finish", "request_id": "g", "path": text(&staging)});
        let finished = client.request(finish.clone()).await;
        assert_eq!(
            (finished["path"].as_str(), finished.get("conflict")),
            (Some(text(&destination.join(name)).as_str()), conflict),
            "{finished}"
        );
        assert_eq!(client.request(finish).await["code"], "files_not_found");
    }
    assert_eq!(fixture.tree(), ["dest/docs/sub/new.txt", "dest/fresh/sub/new.txt"]);
}

#[tokio::test]
async fn an_uploaded_folder_that_is_not_finished_leaves_the_old_one() {
    let fixture = Fixture::start().await;
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    let start = json!({"type": "folder.replace.start", "request_id": "f", "folder": text(&destination), "name": "docs"});

    let (mut client, _) = fixture.client().await;
    let started = client.request(start.clone()).await;
    let staging = PathBuf::from(started["path"].as_str().unwrap());
    client
        .request(json!({"type": "folder.upload.start", "request_id": "u", "folder": text(&staging), "name": "a.txt", "size": 9}))
        .await;
    let busy = client
        .request(json!({"type": "folder.replace.finish", "request_id": "g", "path": text(&staging)}))
        .await;
    assert_eq!(busy["code"], "invalid_message", "{busy}");
    let (mut other, _) = fixture.client().await;
    let not_theirs = other
        .request(json!({"type": "folder.replace.finish", "request_id": "g", "path": text(&staging)}))
        .await;
    assert_eq!(not_theirs["code"], "files_not_found", "{not_theirs}");
    drop(client);
    eventually(|| fixture.tree() == ["dest/docs/old.txt"]).await;
}

#[tokio::test]
async fn an_uploaded_folder_cannot_end_up_where_a_folder_upload_may_not_write() {
    let fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.home.join("app/.git")).unwrap();
    fixture.write("dest/file", "file");
    let (mut client, _) = fixture.client().await;

    for (folder, name, code) in [
        ("app/.git", "hooks", "directory_not_allowed"),
        ("gone", "docs", "directory_not_found"),
        ("dest", "a/b", "invalid_message"),
        ("dest", "file", "files_kind_mismatch"),
    ] {
        let reply = client
            .request(json!({"type": "folder.replace.start", "request_id": "f", "folder": text(&fixture.home.join(folder)), "name": name}))
            .await;
        assert_eq!(reply["code"], code, "{folder}/{name} {reply}");
    }

    let started = client
        .request(json!({"type": "folder.replace.start", "request_id": "f", "folder": text(&fixture.home.join("dest")), "name": ".git"}))
        .await;
    let staging = PathBuf::from(started["path"].as_str().unwrap());
    client
        .request(json!({"type": "files.mkdir", "request_id": "m", "path": text(&staging.join("hooks"))}))
        .await;
    upload(&mut client, &staging.join("hooks"), "pre-commit", "run", None).await;
    let finished = client
        .request(json!({"type": "folder.replace.finish", "request_id": "g", "path": text(&staging)}))
        .await;
    assert_eq!(finished["code"], "directory_not_allowed", "{finished}");
    assert!(!fixture.home.join("dest/.git").exists());
}

#[tokio::test]
async fn what_happened_is_in_the_audit_log() {
    let fixture = Fixture::start().await;
    let source = fixture.write("a.txt", "new");
    let destination = fixture.write("dest/a.txt", "old").parent().unwrap().to_owned();
    let (mut client, _) = fixture.client().await;

    for choice in ["skip", "keep_both", "replace"] {
        client.request(batch("files.copy", &[&source], &destination, choice)).await;
    }

    let log = std::fs::read_to_string(fixture.state.join("logs").join("audit.log")).unwrap();
    let results: Vec<String> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "files_action")
        .map(|event| event["result"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(results, ["skipped", "kept_both", "replaced"]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_upload_that_replaces_a_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start().await;
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;
    let mode = |name: &str| std::fs::metadata(destination.join(name)).unwrap().permissions().mode() & 0o777;

    for (name, permissions) in [("notes.txt", 0o600), ("run.sh", 0o755)] {
        let file = fixture.write(&format!("dest/{name}"), "old");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(permissions)).unwrap();

        let uploaded = upload(&mut client, &destination, name, "new", Some("replace")).await;

        assert_eq!(uploaded["conflict"], "replaced", "{uploaded}");
        assert_eq!((fixture.read(&format!("dest/{name}")).as_str(), mode(name)), ("new", permissions));
    }
}
