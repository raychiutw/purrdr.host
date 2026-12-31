//! 上傳整個資料夾時先放在暫存位置,全部完成才出現在正式的位置(ADR-0031)。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::file_conflicts::{Fixture, eventually, options, text, upload};
use crate::git_changes::snapshot_with_agent_in;
use crate::support::{FakeHerdr, TestClient, recorded, start_file_service};

const JOURNAL: &str = "file-replacements.json";

async fn start(client: &mut TestClient, folder: &Path, name: &str, choice: &str) -> Value {
    client
        .request(json!({"type": "folder.replace.start", "request_id": "f", "folder": text(folder), "name": name, "on_conflict": choice}))
        .await
}

async fn staged(client: &mut TestClient, folder: &Path, name: &str, choice: &str) -> PathBuf {
    let started = start(client, folder, name, choice).await;
    assert_eq!(started["type"], "folder.replace.start.result", "{started}");
    PathBuf::from(started["path"].as_str().unwrap())
}

async fn mkdir(client: &mut TestClient, path: &Path) -> Value {
    client.request(json!({"type": "files.mkdir", "request_id": "m", "path": text(path)})).await
}

async fn finish(client: &mut TestClient, stage: &Path, choice: Option<&str>) -> Value {
    let mut finish = json!({"type": "folder.replace.finish", "request_id": "g", "path": text(stage)});
    if let Some(choice) = choice {
        finish["on_conflict"] = json!(choice);
    }
    client.request(finish).await
}

fn landed(reply: &Value) -> (&str, Option<&str>) {
    assert_eq!(reply["type"], "folder.replace.finish.result", "{reply}");
    (reply["path"].as_str().unwrap(), reply["conflict"].as_str())
}

async fn listed(client: &mut TestClient, folder: &Path) -> Vec<String> {
    let files = client.request(json!({"type": "files.list", "request_id": "l", "path": text(folder)})).await;
    let folders = client
        .request(json!({"type": "directory.list", "request_id": "d", "path": text(folder), "include_files": true}))
        .await;
    let names = |entries: &Value| -> Vec<String> {
        let entries = entries.as_array().unwrap_or_else(|| panic!("{files} {folders}"));
        entries.iter().map(|entry| entry["name"].as_str().unwrap().to_owned()).collect()
    };
    let (files, folders) = (names(&files["entries"]), names(&folders["entries"]));
    assert_eq!(files, folders);
    files
}

async fn changed(client: &mut TestClient, project: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for kind in ["git.status", "git.diff"] {
        let reply = client.request(json!({"type": kind, "request_id": "c", "cwd": text(project)})).await;
        let files = reply["files"].as_array().unwrap_or_else(|| panic!("{reply}"));
        let mut paths: Vec<_> = files.iter().map(|file| file["path"].as_str().unwrap().to_owned()).collect();
        paths.sort();
        found.push(paths);
    }
    assert_eq!(found[0], found[1]);
    found.remove(0)
}

#[tokio::test]
async fn staging_every_folder_upload_is_announced() {
    let fixture = Fixture::start().await;
    let (_client, welcome) = fixture.client().await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("folder_upload_staging")), "{welcome}");
}

#[tokio::test]
async fn a_new_folder_is_not_seen_until_all_of_it_is_there() {
    let fixture = Fixture::start().await;
    fixture.write("dest/.purrdr-replace-0123456789abcdef/mine.txt", "mine");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    for choice in ["keep_both", "skip", "replace"] {
        let started = start(&mut client, &destination, choice, choice).await;
        assert_eq!(started.get("conflict"), None, "{started}");
        let stage = PathBuf::from(started["path"].as_str().unwrap());
        assert_eq!(mkdir(&mut client, &stage.join("sub")).await["type"], "files.mkdir.result");
        let uploaded = upload(&mut client, &stage.join("sub"), "new.txt", "new", None).await;
        assert_eq!(uploaded["type"], "folder.upload.chunk.result", "{uploaded}");
        assert!(stage.is_dir() && !destination.join(choice).exists());
        let names = listed(&mut client, &destination).await;
        assert!(names.contains(&".purrdr-replace-0123456789abcdef".to_owned()), "使用者自己的照列:{names:?}");
        assert!(names.iter().all(|name| !stage.ends_with(name) && name != choice), "{names:?}");

        let finished = finish(&mut client, &stage, None).await;
        assert_eq!(landed(&finished), (text(&destination.join(choice)).as_str(), None));
        assert!(!stage.exists());
        assert_eq!(fixture.read(&format!("dest/{choice}/sub/new.txt")), "new");
    }
    assert!(!fixture.state.join(JOURNAL).exists());
}

#[tokio::test]
async fn a_folder_still_on_its_way_is_not_a_change_in_the_project() {
    let fixture = Fixture::start().await;
    fixture.write("garden/.purrdr-replace-0123456789abcdef/mine.txt", "mine");
    let project = fixture.home.join("garden");
    gix::init(&project).unwrap();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot_with_agent_in(&project))]).await;
    let service = start_file_service(herdr.socket.clone(), options(&fixture.home, &fixture.state)).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "h", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    let theirs = ".purrdr-replace-0123456789abcdef/mine.txt";

    let stage = staged(&mut client, &project, "docs", "keep_both").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;
    assert!(stage.join("new.txt").exists());
    assert_eq!(changed(&mut client, &project).await, [theirs]);

    finish(&mut client, &stage, None).await;
    assert_eq!(changed(&mut client, &project).await, [theirs, "docs/new.txt"]);
}

#[tokio::test]
async fn what_was_there_or_turned_up_midway_stays_when_both_are_kept() {
    let fixture = Fixture::start().await;
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let started = start(&mut client, &destination, "docs", "keep_both").await;
    assert_eq!(started["conflict"], "kept_both", "{started}");
    let stage = PathBuf::from(started["path"].as_str().unwrap());
    upload(&mut client, &stage, "new.txt", "new", None).await;
    fixture.write("dest/docs (1)", "這個名稱途中被別的東西用掉");
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("docs (2)")).as_str(), Some("kept_both")));

    let stage = staged(&mut client, &destination, "late", "keep_both").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;
    fixture.write("dest/late/theirs.txt", "theirs");
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("late (1)")).as_str(), Some("kept_both")));

    assert_eq!(
        fixture.tree(),
        [
            "dest/docs (1)",
            "dest/docs (2)/new.txt",
            "dest/docs/old.txt",
            "dest/late (1)/new.txt",
            "dest/late/theirs.txt"
        ]
    );
}

#[tokio::test]
async fn a_folder_that_is_there_or_turned_up_midway_is_skipped() {
    let fixture = Fixture::start().await;
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let started = start(&mut client, &destination, "docs", "skip").await;
    assert_eq!(
        (started["path"].as_str(), started["conflict"].as_str()),
        (Some(text(&destination.join("docs")).as_str()), Some("skipped")),
        "{started}"
    );
    assert_eq!(fixture.tree(), ["dest/docs/old.txt"]);
    assert_eq!(finish(&mut client, &destination.join("docs"), None).await["code"], "files_not_found");

    let stage = staged(&mut client, &destination, "late", "skip").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;
    fixture.write("dest/late/theirs.txt", "theirs");
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("late")).as_str(), Some("skipped")));
    assert_eq!(fixture.tree(), ["dest/docs/old.txt", "dest/late/theirs.txt"]);
}

#[tokio::test]
async fn a_folder_that_is_missing_something_can_be_kept_from_replacing_a_whole_one() {
    let fixture = Fixture::start().await;
    fixture.write("dest/docs/old.txt", "old");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let started = start(&mut client, &destination, "docs", "replace").await;
    assert_eq!(started["conflict"], "replaced", "{started}");
    let stage = PathBuf::from(started["path"].as_str().unwrap());
    upload(&mut client, &stage, "new.txt", "new", None).await;
    let finished = finish(&mut client, &stage, Some("skip")).await;
    assert_eq!(landed(&finished), (text(&destination.join("docs")).as_str(), Some("skipped")));

    let stage = staged(&mut client, &destination, "fresh", "replace").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;
    let finished = finish(&mut client, &stage, Some("skip")).await;
    assert_eq!(landed(&finished), (text(&destination.join("fresh")).as_str(), None));

    let stage = staged(&mut client, &destination, "docs", "replace").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("docs")).as_str(), Some("replaced")));
    assert_eq!(fixture.tree(), ["dest/docs/new.txt", "dest/fresh/new.txt"]);
}

#[tokio::test]
async fn a_disconnected_or_given_up_folder_leaves_nothing() {
    let fixture = Fixture::start().await;
    fixture.write("dest/kept.txt", "kept");
    let destination = fixture.home.join("dest");

    let (mut client, _) = fixture.client().await;
    let stage = staged(&mut client, &destination, "docs", "keep_both").await;
    upload(&mut client, &stage, "done.txt", "done", None).await;
    client
        .request(json!({"type": "folder.upload.start", "request_id": "u", "folder": text(&stage), "name": "half.txt", "size": 9}))
        .await;
    drop(client);
    eventually(|| fixture.tree() == ["dest/kept.txt"]).await;

    let (mut client, _) = fixture.client().await;
    assert_eq!(finish(&mut client, &stage, None).await["code"], "files_not_found");
    let stage = staged(&mut client, &destination, "docs", "skip").await;
    upload(&mut client, &stage, "done.txt", "done", None).await;
    client
        .request(json!({"type": "files.delete", "request_id": "x", "paths": [text(&stage)]}))
        .await;
    assert_eq!(finish(&mut client, &stage, None).await["code"], "files_not_found");
    assert_eq!(fixture.tree(), ["dest/kept.txt"]);
    eventually(|| !fixture.state.join(JOURNAL).exists()).await;
}

#[tokio::test]
async fn what_an_interrupted_host_service_left_is_cleaned_up_and_nothing_else() {
    let fixture = Fixture::start().await;
    fixture.write("dest/.purrdr-replace-0123456789abcdef/mine.txt", "不在紀錄裡的不是主機建立的");
    fixture.write("pointed/theirs.txt", "theirs");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;
    let stage = staged(&mut client, &destination, "docs", "keep_both").await;
    let journal = std::fs::read(fixture.state.join(JOURNAL)).unwrap();
    drop(client);
    eventually(|| !stage.exists() && !fixture.state.join(JOURNAL).exists()).await;

    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("half.txt"), "half").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(fixture.home.join("pointed"), stage.join("link")).unwrap();
    std::fs::write(fixture.state.join(JOURNAL), journal).unwrap();
    fixture.write("dest/docs/theirs.txt", "theirs");

    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let _service = start_file_service(herdr.socket.clone(), options(&fixture.home, &fixture.state)).await;

    eventually(|| !stage.exists() && !fixture.state.join(JOURNAL).exists()).await;
    assert_eq!(
        fixture.tree(),
        ["dest/.purrdr-replace-0123456789abcdef/mine.txt", "dest/docs/theirs.txt", "pointed/theirs.txt"]
    );
}

#[tokio::test]
async fn an_item_that_may_not_be_there_is_refused_by_itself() {
    let fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.home.join("dest")).unwrap();
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let stage = staged(&mut client, &destination, "app", "keep_both").await;
    for folder in [".git", ".git/hooks"] {
        assert_eq!(mkdir(&mut client, &stage.join(folder)).await["type"], "files.mkdir.result", "{folder}");
    }
    let hook = upload(&mut client, &stage.join(".git/hooks"), "pre-commit", "run", None).await;
    assert_eq!(hook["code"], "directory_not_allowed", "{hook}");
    upload(&mut client, &stage, "main.rs", "main", None).await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("app")).as_str(), None));
    assert_eq!(fixture.tree(), ["dest/app/.git/hooks/", "dest/app/main.rs"]);

    let stage = staged(&mut client, &destination, ".git", "keep_both").await;
    assert_eq!(mkdir(&mut client, &stage.join("hooks")).await["type"], "files.mkdir.result");
    let hook = upload(&mut client, &stage.join("hooks"), "pre-commit", "run", None).await;
    assert_eq!(hook["code"], "directory_not_allowed", "看最後的位置:{hook}");
    upload(&mut client, &stage, "HEAD", "ref", None).await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join(".git")).as_str(), None));

    let stage = staged(&mut client, &destination, ".config", "keep_both").await;
    assert_eq!(mkdir(&mut client, &stage.join("gh")).await["code"], "files_not_found", "排除清單裡的位置");
    upload(&mut client, &stage, "app.toml", "app", None).await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join(".config")).as_str(), None));
    assert!(!destination.join(".git/hooks/pre-commit").exists() && !destination.join(".config/gh").exists());
}

#[tokio::test]
async fn a_place_or_a_name_that_cannot_be_used_is_known_before_anything_is_uploaded() {
    let fixture = Fixture::start().await;
    fixture.write("dest/file", "file");
    let destination = fixture.home.join("dest");
    let (mut client, _) = fixture.client().await;

    let too_long = "x".repeat(300);
    for (folder, name, code) in [
        (fixture.home.join("gone"), "docs", "directory_not_found"),
        (fixture.home.parent().unwrap().to_owned(), "docs", "directory_not_allowed"),
        (destination.clone(), "a/b", "invalid_message"),
        (destination.clone(), "..", "invalid_message"),
        (destination.clone(), ".ssh", "directory_not_allowed"),
        (destination.clone(), too_long.as_str(), "invalid_message"),
    ] {
        let reply = start(&mut client, &folder, name, "keep_both").await;
        assert_eq!(reply["code"], code, "{name} {reply}");
        assert_eq!(reply["reason"].as_str(), (name == too_long).then_some("name_not_allowed"), "{reply}");
    }
    let unknown = start(&mut client, &destination, "docs", "from_a_newer_app").await;
    assert_eq!(unknown["code"], "invalid_message", "{unknown}");
    let stage = staged(&mut client, &destination, "file", "keep_both").await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("file (1)")).as_str(), Some("kept_both")));
    let stage = staged(&mut client, &destination, "a..b", "keep_both").await;
    let finished = finish(&mut client, &stage, None).await;
    assert_eq!(landed(&finished), (text(&destination.join("a..b")).as_str(), None));
}

#[tokio::test]
async fn a_folder_that_ends_with_a_file_still_on_its_way_leaves_nothing() {
    let fixture = Fixture::start().await;
    let destination = fixture.home.join("dest");
    std::fs::create_dir(&destination).unwrap();
    let (mut client, _) = fixture.client().await;
    let stage = staged(&mut client, &destination, "docs", "keep_both").await;
    client
        .request(json!({"type": "folder.upload.start", "request_id": "u", "folder": text(&stage), "name": "half.txt", "size": 9}))
        .await;

    assert_eq!(finish(&mut client, &stage, None).await["code"], "invalid_message");

    eventually(|| fixture.tree() == ["dest/"]).await;
    assert_eq!(finish(&mut client, &stage, None).await["code"], "files_not_found");
}

#[tokio::test]
async fn the_folder_around_an_unfinished_one_is_neither_moved_nor_copied_with_it() {
    let fixture = Fixture::start().await;
    fixture.write("work/dest/kept.txt", "kept");
    fixture.write("other/x.txt", "x");
    let (work, other) = (fixture.home.join("work"), fixture.home.join("other"));
    let (mut client, _) = fixture.client().await;
    let stage = staged(&mut client, &work.join("dest"), "docs", "keep_both").await;
    upload(&mut client, &stage, "new.txt", "new", None).await;

    let renamed = client
        .request(json!({"type": "files.rename", "request_id": "r", "path": text(&work), "new_name": "elsewhere"}))
        .await;
    assert_eq!(renamed["code"], "files_in_use", "{renamed}");
    let batch = |kind: &str| json!({"type": kind, "request_id": "b", "paths": [text(&work)], "destination_directory": text(&other)});
    let moved = client.request(batch("files.move")).await;
    assert_eq!(moved["results"][0]["error_code"], "files_in_use", "{moved}");
    let copied = client.request(batch("files.copy")).await;
    assert_eq!(copied["results"][0]["ok"], true, "{copied}");
    assert_eq!(std::fs::read_dir(other.join("work/dest")).unwrap().count(), 1);

    assert_eq!(
        landed(&finish(&mut client, &stage, None).await),
        (text(&work.join("dest").join("docs")).as_str(), None)
    );
    let renamed = client
        .request(json!({"type": "files.rename", "request_id": "r", "path": text(&work), "new_name": "elsewhere"}))
        .await;
    assert_eq!(renamed["type"], "files.rename.result", "{renamed}");
}
