//! 以 client 瀏覽主機上的資料夾。對面是行程內真的主機服務,資料夾是暫存的。

use crate::support;

use std::path::Path;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Error, FolderListing};
use support::relay_host::{RelayHost, Way, within};
use tempfile::TempDir;

use crate::relay_client_new_chat::{herdr_with, snapshot};

async fn host_with_home(home: &Path) -> RelayHost {
    let transcripts = TranscriptEnvironment {
        home: Some(home.to_owned()),
        ..TranscriptEnvironment::default()
    };
    let configure = move |config| HostServiceConfig {
        transcripts: transcripts.clone(),
        ..config
    };
    RelayHost::start_with(herdr_with(snapshot(&[])).await, configure).await
}

fn home_with(folders: &[&str]) -> TempDir {
    let home = tempfile::tempdir().unwrap();
    for folder in folders {
        std::fs::create_dir_all(home.path().join(folder)).unwrap();
    }
    home
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn names(listing: &FolderListing) -> Vec<&str> {
    listing.folders.iter().map(|folder| folder.name.as_str()).collect()
}

async fn folders_are_browsed_from_the_home_folder_down_and_back_up(way: Way) {
    let home = home_with(&["Projects/ledger", "Projects/.hidden", "Music"]);
    std::fs::write(home.path().join("notes.txt"), "不是資料夾").unwrap();
    let host = host_with_home(home.path()).await;
    let connection = host.connect_read_only(way).await;

    let top = within(connection.folders(None)).await.unwrap();
    assert_eq!((top.path.as_str(), top.truncated), (text(home.path()), false));
    assert_eq!(names(&top), ["Music", "Projects"]);
    assert_eq!(top.parent.as_deref(), home.path().parent().map(text));

    let projects = within(connection.folders(Some(&top.folders[1].path))).await.unwrap();
    assert_eq!(names(&projects), [".hidden", "ledger"]);
    assert_eq!(projects.folders[1].path, text(&home.path().join("Projects").join("ledger")));

    let back = within(connection.folders(projects.parent.as_deref())).await.unwrap();
    assert_eq!(back, top);
}

async fn a_folder_with_too_many_folders_says_it_was_shortened(way: Way) {
    let folders: Vec<String> = (0..1001).map(|number| format!("{number:04}")).collect();
    let home = home_with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
    let host = host_with_home(home.path()).await;
    let connection = host.connect(way).await;

    let listing = within(connection.folders(None)).await.unwrap();

    assert_eq!((listing.folders.len(), listing.truncated), (1000, true));
}

async fn a_folder_that_cannot_be_read_says_why(way: Way) {
    let home = home_with(&[".ssh", "locked"]);
    let host = host_with_home(home.path()).await;
    let connection = host.connect(way).await;
    let folder = |name: &str| text(&home.path().join(name)).to_owned();

    for (path, reason) in [
        ("relative".to_owned(), Error::InvalidFolder),
        (folder("missing"), Error::FolderNotFound),
        (folder(".ssh"), Error::FolderNotAllowed),
    ] {
        assert_eq!(within(connection.folders(Some(&path))).await.unwrap_err(), reason, "{path}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = home.path().join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let refused = within(connection.folders(Some(text(&locked)))).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(refused.unwrap_err(), Error::FolderUnreadable);
    }
}

crate::each_way! {
    folders_are_browsed_from_the_home_folder_down_and_back_up
    a_folder_with_too_many_folders_says_it_was_shortened
    a_folder_that_cannot_be_read_says_why
}
