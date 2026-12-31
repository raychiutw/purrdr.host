//! 以 client 在允許的根目錄裡瀏覽與整理檔案。對面是行程內真的主機服務,資料夾是暫存的。

use std::path::{Path, PathBuf};

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Error, FolderContents, ItemOutcome, Placed, SameName, SameNameOutcome};
use tempfile::TempDir;

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};
use crate::support::test_files_directory;

/// 主機允許的家目錄,與旁邊不在範圍裡的資料夾。
pub(crate) struct Disk {
    _root: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) outside: PathBuf,
}

impl Disk {
    pub(crate) fn with(files: &[&str]) -> Disk {
        let root = tempfile::tempdir_in(test_files_directory()).unwrap();
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.trim_start_matches(r"\\?\"));
        let disk = Disk {
            _root: root,
            home: base.join("home"),
            outside: base.join("outside"),
        };
        std::fs::create_dir_all(&disk.home).unwrap();
        std::fs::create_dir_all(&disk.outside).unwrap();
        for file in files {
            let path = disk.home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file).unwrap();
        }
        disk
    }

    pub(crate) async fn host(&self) -> RelayHost {
        let transcripts = TranscriptEnvironment {
            home: Some(self.home.clone()),
            ..TranscriptEnvironment::default()
        };
        let configure = move |config| HostServiceConfig {
            transcripts: transcripts.clone(),
            ..config
        };
        RelayHost::start_with(herdr_with(&[]).await, configure).await
    }

    pub(crate) fn path(&self, name: &str) -> String {
        text(&self.home.join(name))
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.home.join(name).exists()
    }
}

pub(crate) fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn names(contents: &FolderContents) -> Vec<&str> {
    contents.entries.iter().map(|entry| entry.name.as_str()).collect()
}

fn outcomes<T: Clone>(items: &[ItemOutcome<T>]) -> Vec<(&str, Result<T, Error>)> {
    items.iter().map(|item| (item.path.as_str(), item.result.clone())).collect()
}

/// 每一個現在的位置,與遇到同名時怎麼處理了。
fn placed(items: &[ItemOutcome<Placed>]) -> Vec<Result<(String, Option<SameNameOutcome>), Error>> {
    items.iter().map(|item| item.result.clone().map(where_it_is)).collect()
}

fn where_it_is(placed: Placed) -> (String, Option<SameNameOutcome>) {
    (placed.path, placed.same_name)
}

async fn the_allowed_roots_are_browsed_a_page_at_a_time(way: Way) {
    let disk = Disk::with(&["Projects/ledger/main.rs", "notes.txt", ".ssh/id_ed25519"]);
    for number in 0..501 {
        std::fs::create_dir_all(disk.home.join(format!("many/{number:04}"))).unwrap();
    }
    let host = disk.host().await;
    let connection = host.connect_read_only(way).await;

    let allowed = within(connection.allowed_roots()).await.unwrap();
    assert_eq!(allowed.roots.len(), 1);
    assert_eq!((allowed.roots[0].path.clone(), allowed.roots[0].is_default), (text(&disk.home), true));
    assert!(allowed.add_command.contains("file-roots add"), "{}", allowed.add_command);
    assert_eq!((allowed.text_limit, allowed.file_limit), (1 << 20, 1 << 30));

    let top = within(connection.folder_contents(&allowed.roots[0].path)).await.unwrap();
    assert_eq!(names(&top), ["many", "notes.txt", "Projects"], "主機不讓看的不在");
    assert!(top.more.is_none());
    let notes = &top.entries[1];
    assert_eq!((notes.path.clone(), notes.is_folder, notes.size), (disk.path("notes.txt"), false, Some(9)));
    assert!(notes.modified_at.unwrap() > 1_700_000_000_000 && !notes.is_link);
    assert_eq!((top.entries[2].is_folder, top.entries[2].size), (true, None));

    let first = within(connection.folder_contents(&disk.path("many"))).await.unwrap();
    let second = within(connection.more_folder_contents(first.more.as_ref().unwrap())).await.unwrap();
    assert_eq!((first.entries.len(), names(&second), second.more.is_none()), (500, vec!["0500"], true));
    assert_eq!(second.entries[0].path, text(&disk.home.join("many").join("0500")));

    for (path, reason) in [
        ("relative".to_owned(), Error::InvalidFolder),
        (text(&disk.outside), Error::OutsideAllowedRoots),
        (disk.path(".ssh"), Error::FileNotFound),
        (disk.path("nothing"), Error::FileNotFound),
        (disk.path("notes.txt"), Error::NotAFolder),
    ] {
        assert_eq!(within(connection.folder_contents(&path)).await.unwrap_err(), reason, "{path}");
    }
}

async fn folders_are_made_and_things_are_renamed_without_replacing_anything(way: Way) {
    let disk = Disk::with(&["notes.txt", "taken.txt"]);
    let host = disk.host().await;
    let connection = host.connect(way).await;

    let made = within(connection.create_folder(&text(&disk.home), "資料")).await;
    assert_eq!(made, Ok(disk.path("資料")));
    assert!(disk.home.join("資料").is_dir());
    let renamed = within(connection.rename_file(&disk.path("notes.txt"), "筆記.txt", None)).await;
    assert_eq!(renamed.map(where_it_is), Ok((disk.path("筆記.txt"), None)));
    assert!(disk.has("筆記.txt") && !disk.has("notes.txt"));

    let renamed = within(connection.rename_file(&disk.path("筆記.txt"), "taken.txt", None)).await;
    assert_eq!(renamed, Err(Error::FileExists));
    assert_eq!(std::fs::read_to_string(disk.home.join("taken.txt")).unwrap(), "taken.txt");
    let home = text(&disk.home);
    assert_eq!(within(connection.create_folder(&home, "taken.txt")).await, Err(Error::FileExists));
    assert_eq!(within(connection.create_folder(&disk.path("nothing"), "x")).await, Err(Error::FileNotFound));
    assert_eq!(
        within(connection.create_folder(&text(&disk.outside), "x")).await,
        Err(Error::OutsideAllowedRoots)
    );
    assert_eq!(
        within(connection.rename_file(&home, "x", None)).await,
        Err(Error::OutsideAllowedRoots),
        "根目錄本身"
    );
    assert_eq!(within(connection.rename_file("relative", "x", None)).await, Err(Error::InvalidFolder));

    let too_long = "x".repeat(300);
    assert_eq!(within(connection.create_folder(&home, &too_long)).await, Err(Error::InvalidName));
    assert_eq!(within(connection.create_text(&disk.path(&too_long), "x")).await, Err(Error::InvalidName));
    for same_name in [None, Some(SameName::KeepBoth)] {
        let renamed = within(connection.rename_file(&disk.path("taken.txt"), &too_long, same_name)).await;
        assert_eq!(renamed, Err(Error::InvalidName), "{same_name:?}");
    }

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.create_folder(&home, "x")).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.rename_file(&disk.path("taken.txt"), "x", None)).await, Err(Error::ReadOnly));
    assert!(!disk.has("x"));
}

async fn every_item_moved_copied_or_deleted_has_its_own_outcome(way: Way) {
    let disk = Disk::with(&[
        "a.txt",
        "b.txt",
        "to/b.txt",
        "project/src/main.rs",
        "project/readme.md",
        "secret/.ssh/id_ed25519",
    ]);
    let host = disk.host().await;
    let connection = host.connect(way).await;
    let (a, b, project) = (disk.path("a.txt"), disk.path("b.txt"), disk.path("project"));
    let (gone, secret) = (disk.path("gone"), disk.path("secret"));
    let inside = |folder: &str, name: &str| text(&disk.home.join(folder).join(name));

    let moved = within(connection.move_files(&[a.clone(), b.clone(), gone.clone()], &disk.path("to"), None))
        .await
        .unwrap();
    let expected = [Ok((inside("to", "a.txt"), None)), Err(Error::FileExists), Err(Error::FileNotFound)];
    assert_eq!(placed(&moved), expected);
    let asked: Vec<_> = moved.iter().map(|item| item.path.clone()).collect();
    assert_eq!(asked, [a.clone(), b.clone(), gone.clone()]);
    assert!(disk.has("to/a.txt") && !disk.has("a.txt") && disk.has("b.txt"));

    let copied = within(connection.copy_files(std::slice::from_ref(&project), &disk.path("to"), None))
        .await
        .unwrap();
    assert_eq!(placed(&copied), [Ok((inside("to", "project"), None))]);
    assert!(disk.has("to/project/src/main.rs") && disk.has("project/src/main.rs"));
    let into_itself = within(connection.move_files(std::slice::from_ref(&project), &inside("project", "src"), None))
        .await
        .unwrap();
    assert_eq!(into_itself[0].result, Err(Error::OutsideAllowedRoots));

    let counted = within(connection.count_files(&[project.clone(), b.clone(), secret.clone()])).await.unwrap();
    let count = counted[0].result.unwrap();
    assert_eq!((count.files, count.folders), (2, 1));
    let count = counted[1].result.unwrap();
    assert_eq!((count.files, count.folders), (1, 0));
    assert_eq!(counted[2].result, Err(Error::FileAccessDenied), "裡面有主機保護的檔案");
    assert!(disk.has("project/src/main.rs") && disk.has("b.txt"), "還沒有刪除任何東西");

    let watcher = host.connect_read_only(way).await;
    let one = std::slice::from_ref(&b);
    assert_eq!(within(watcher.delete_files(one)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.count_files(one)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.move_files(one, &project, None)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.copy_files(one, &project, None)).await, Err(Error::ReadOnly));
    assert!(disk.has("b.txt"));

    let deleted = within(connection.delete_files(&[project.clone(), b.clone(), secret.clone()])).await.unwrap();
    let expected = [
        (project.as_str(), Ok(())),
        (b.as_str(), Ok(())),
        (secret.as_str(), Err(Error::FileAccessDenied)),
    ];
    assert_eq!(outcomes(&deleted), expected);
    let gone = deleted[2].deleted.unwrap();
    assert_eq!((gone.files, gone.folders, deleted[2].remaining), (0, 0, None), "什麼都沒刪,也沒有數");
    assert_eq!((deleted[0].deleted, deleted[0].remaining), (None, None));
    assert!(!disk.has("project") && !disk.has("b.txt") && disk.has("secret/.ssh/id_ed25519"));
}

async fn a_name_that_is_taken_is_replaced_kept_beside_or_left_as_asked(way: Way) {
    use SameNameOutcome::{KeptBoth, Replaced, Skipped};
    let disk = Disk::with(&[
        "a.txt",
        "folder/new.txt",
        "guarded/x.txt",
        "to/a.txt",
        "to/folder/old.txt",
        "to/guarded/.env",
        "to/kind/x.txt",
        "kind",
    ]);
    let host = disk.host().await;
    let connection = host.connect(way).await;
    let to = disk.path("to");
    let there = |name: &str| text(&disk.home.join("to").join(name));
    let (a, folder) = (disk.path("a.txt"), disk.path("folder"));

    let skipped = within(connection.move_files(std::slice::from_ref(&a), &to, Some(SameName::Skip)))
        .await
        .unwrap();
    assert_eq!(placed(&skipped), [Ok((a.clone(), Some(Skipped)))]);
    assert_eq!(std::fs::read_to_string(there("a.txt")).unwrap(), "to/a.txt");

    let both = within(connection.copy_files(std::slice::from_ref(&a), &to, Some(SameName::KeepBoth)))
        .await
        .unwrap();
    assert_eq!(placed(&both), [Ok((there("a (1).txt"), Some(KeptBoth)))]);

    let items = [a.clone(), folder.clone(), disk.path("guarded"), disk.path("kind")];
    let replaced = within(connection.copy_files(&items, &to, Some(SameName::Replace))).await.unwrap();
    let expected = [
        Ok((there("a.txt"), Some(Replaced))),
        Ok((there("folder"), Some(Replaced))),
        Err(Error::HoldsProtected),
        Err(Error::DifferentKind),
    ];
    assert_eq!(placed(&replaced), expected);
    assert_eq!(std::fs::read_to_string(there("a.txt")).unwrap(), "a.txt");
    assert!(disk.has("to/folder/new.txt") && !disk.has("to/folder/old.txt"));
    assert!(disk.has("to/guarded/.env") && disk.has("to/kind/x.txt"));

    let renamed = within(connection.rename_file(&there("a (1).txt"), "a.txt", Some(SameName::Replace))).await;
    assert_eq!(renamed.map(where_it_is), Ok((there("a.txt"), Some(Replaced))));
    assert!(!disk.has("to/a (1).txt"));
    let itself = within(connection.rename_file(&there("a.txt"), "a.txt", Some(SameName::Replace))).await;
    assert_eq!(itself, Err(Error::OutsideAllowedRoots));

    let watcher = host.connect_read_only(way).await;
    let refused = within(watcher.copy_files(&items, &to, Some(SameName::Replace))).await;
    assert_eq!(refused, Err(Error::ReadOnly));
}

#[cfg(unix)]
async fn a_link_is_marked_and_deleting_it_leaves_what_it_points_to(way: Way) {
    let disk = Disk::with(&["real/kept.txt"]);
    std::os::unix::fs::symlink(disk.home.join("real"), disk.home.join("link")).unwrap();
    std::os::unix::fs::symlink(&disk.outside, disk.home.join("way-out")).unwrap();
    let host = disk.host().await;
    let connection = host.connect(way).await;

    let contents = within(connection.folder_contents(&text(&disk.home))).await.unwrap();
    let about = |entry: &purrdr_relay_client::FileEntry| (entry.name.clone(), entry.is_folder, entry.is_link);
    assert_eq!(
        contents.entries.iter().map(about).collect::<Vec<_>>(),
        [("link".to_owned(), true, true), ("real".to_owned(), true, false)]
    );
    let deleted = within(connection.delete_files(&[disk.path("link")])).await.unwrap();
    assert_eq!(deleted[0].result, Ok(()));
    assert!(!disk.has("link") && disk.has("real/kept.txt"));
}

crate::each_way! {
    the_allowed_roots_are_browsed_a_page_at_a_time
    folders_are_made_and_things_are_renamed_without_replacing_anything
    every_item_moved_copied_or_deleted_has_its_own_outcome
    a_name_that_is_taken_is_replaced_kept_beside_or_left_as_asked
}

#[cfg(unix)]
mod links {
    use super::a_link_is_marked_and_deleting_it_leaves_what_it_points_to;

    crate::each_way! { a_link_is_marked_and_deleting_it_leaves_what_it_points_to }
}
