//! 檔名在主機的系統上不能用時有自己的原因,不當成找不到檔案。

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use serde_json::{Value, json};

use crate::file_conflicts::{Fixture, text};
use crate::support::TestClient;

const REFUSED: (Option<&str>, Option<&str>) = (Some("invalid_message"), Some("name_not_allowed"));

fn why(reply: &Value) -> (Option<&str>, Option<&str>) {
    (reply["code"].as_str(), reply["reason"].as_str())
}

async fn rename(client: &mut TestClient, path: &Path, name: &str, choice: Option<&str>) -> Value {
    let mut request = json!({"type": "files.rename", "request_id": "r", "path": text(path), "new_name": name});
    if let Some(choice) = choice {
        request["on_conflict"] = json!(choice);
    }
    client.request(request).await
}

async fn mkdir(client: &mut TestClient, path: &Path) -> Value {
    client.request(json!({"type": "files.mkdir", "request_id": "m", "path": text(path)})).await
}

async fn save_new(client: &mut TestClient, path: &Path) -> Value {
    client
        .request(json!({"type": "files.text.write", "request_id": "w", "path": text(path), "text": "x"}))
        .await
}

fn child(folder: &Path, name: &str) -> PathBuf {
    PathBuf::from(format!("{}{MAIN_SEPARATOR}{name}", text(folder)))
}

async fn start_upload(client: &mut TestClient, folder: &Path, name: &str) -> Value {
    client
        .request(json!({"type": "folder.upload.start", "request_id": "u", "folder": text(folder), "name": name, "size": 1}))
        .await
}

async fn start_folder(client: &mut TestClient, folder: &Path, name: &str) -> Value {
    client
        .request(json!({"type": "folder.replace.start", "request_id": "f", "folder": text(folder), "name": name, "on_conflict": "keep_both"}))
        .await
}

async fn refused_everywhere(fixture: &Fixture, client: &mut TestClient, name: &str) {
    let file = fixture.home.join("a.txt");
    for choice in [None, Some("keep_both"), Some("replace"), Some("skip")] {
        let reply = rename(client, &file, name, choice).await;
        assert_eq!(why(&reply), REFUSED, "{name:?} {choice:?} {reply}");
    }
    for reply in [
        mkdir(client, &child(&fixture.home, name)).await,
        save_new(client, &child(&fixture.home, name)).await,
        start_upload(client, &fixture.home, name).await,
        start_folder(client, &fixture.home, name).await,
    ] {
        assert_eq!(why(&reply), REFUSED, "{name:?} {reply}");
    }
    assert_eq!(fixture.tree(), ["a.txt"], "{name:?}");
}

#[tokio::test]
async fn a_name_that_is_too_long_has_its_own_reason() {
    let fixture = Fixture::start().await;
    fixture.write("a.txt", "a");
    let (mut client, _) = fixture.client().await;
    refused_everywhere(&fixture, &mut client, &"x".repeat(300)).await;
}

#[tokio::test]
async fn other_problems_are_not_blamed_on_the_name() {
    let fixture = Fixture::start().await;
    fixture.write("a.txt", "a");
    let (mut client, _) = fixture.client().await;

    let missing = fixture.home.join("missing.txt");
    assert_eq!(why(&rename(&mut client, &missing, "b.txt", None).await), (Some("files_not_found"), None));
    let file = fixture.home.join("a.txt");
    assert_eq!(why(&rename(&mut client, &file, "a/b", None).await), (Some("invalid_message"), None));
    assert_eq!(why(&rename(&mut client, &file, ".ssh", None).await), (Some("files_not_found"), None));
    assert_eq!(why(&mkdir(&mut client, Path::new("relative")).await), (Some("invalid_message"), None));
    assert_eq!(why(&save_new(&mut client, Path::new("relative")).await), (Some("invalid_message"), None));
    assert_eq!(
        why(&save_new(&mut client, &missing.join("x.txt")).await),
        (Some("files_not_found"), None),
        "上層資料夾不在"
    );
    for (folder, name) in [
        (fixture.home.as_path(), "a..b"),
        (missing.as_path(), "x.txt"),
        (Path::new("relative"), "x.txt"),
        (&fixture.home, "a/b"),
        (&fixture.home, ".env"),
    ] {
        let reply = start_upload(&mut client, folder, name).await;
        assert_eq!((reply["type"].as_str(), reply["reason"].as_str()), (Some("error"), None), "{reply}");
    }
}

#[tokio::test]
async fn a_control_character_is_the_names_fault() {
    let fixture = Fixture::start().await;
    fixture.write("a.txt", "a");
    let (mut client, _) = fixture.client().await;
    refused_everywhere(&fixture, &mut client, "a\tb").await;
}

#[tokio::test]
async fn a_file_inside_an_uploaded_folder_has_the_same_reason() {
    let fixture = Fixture::start().await;
    let (mut client, _) = fixture.client().await;
    let started = start_folder(&mut client, &fixture.home, "photos").await;
    let stage = PathBuf::from(started["path"].as_str().unwrap());
    let names = if cfg!(windows) { ["CON", "a?b"] } else { ["a\tb", "a\u{7f}b"] };
    for name in names.map(str::to_owned).into_iter().chain(["x".repeat(300)]) {
        let reply = start_upload(&mut client, &stage, &name).await;
        assert_eq!(why(&reply), REFUSED, "{name:?} {reply}");
    }
    let reply = start_upload(&mut client, &stage, "a..b").await;
    assert_eq!(why(&reply), (Some("invalid_message"), None), "{reply}");
}

#[cfg(not(windows))]
#[tokio::test]
async fn a_file_that_already_has_a_control_character_is_not_blamed_on_the_new_name() {
    let fixture = Fixture::start().await;
    fixture.write("a\tb", "a");
    let (mut client, _) = fixture.client().await;
    let file = fixture.home.join("a\tb");
    assert_eq!(why(&rename(&mut client, &file, "ab", None).await), (Some("invalid_message"), None));
    let reply = client
        .request(json!({"type": "files.copy", "request_id": "t", "paths": [text(&file)], "destination_directory": text(&fixture.home)}))
        .await;
    let item = &reply["results"][0];
    assert_eq!(
        (item["error_code"].as_str(), item["error_reason"].as_str()),
        (Some("invalid_message"), None),
        "{reply}"
    );
}

#[cfg(not(windows))]
#[tokio::test]
async fn names_only_windows_refuses_are_fine_elsewhere() {
    let fixture = Fixture::start().await;
    fixture.write("a.txt", "a");
    let (mut client, _) = fixture.client().await;
    for name in ["CON", "a?b", "a:b"] {
        assert_eq!(mkdir(&mut client, &fixture.home.join(name)).await["type"], "files.mkdir.result", "{name}");
    }
}

#[cfg(windows)]
#[tokio::test]
async fn names_windows_refuses_have_their_own_reason() {
    let fixture = Fixture::start().await;
    fixture.write("a.txt", "a");
    let (mut client, _) = fixture.client().await;
    for name in [
        "CON",
        "nul.txt",
        "COM¹",
        "lpt³.txt",
        "conin$",
        "CONOUT$",
        "a?b",
        "a:b",
        "a*b",
        "a<b",
        "a>b",
        "a|b",
        "a\"b",
        "x.",
        "x ",
        "x..",
        "x...",
    ] {
        refused_everywhere(&fixture, &mut client, name).await;
    }
    for kind in ["files.move", "files.copy"] {
        for name in ["CON", "a?b", "a:b"] {
            let reply = client
                .request(json!({"type": kind, "request_id": "t", "paths": [text(&child(&fixture.home, name))], "destination_directory": text(&fixture.home)}))
                .await;
            let item = &reply["results"][0];
            let why = (item["error_code"].as_str(), item["error_reason"].as_str());
            assert_eq!(why, REFUSED, "{kind} {name} {reply}");
        }
    }
}
