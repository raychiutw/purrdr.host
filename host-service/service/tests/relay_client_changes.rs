//! 以 client 讀取工作資料夾裡改過的檔案與差異。對面是行程內真的主機服務,herdr 是假的。

use std::path::Path;

use purrdr_relay_client::{Capability, Changes, DiffContent, DiffLine, Diffs, Error, FileChange};

use purrdr_protocol::MAXIMUM_FILE_SIZE;

use crate::git_changes::{garden_repository, snapshot_with_agent_in};
use crate::relay_client_operations::{first_chat, herdr_with};
use crate::support::relay_host::{RelayHost, Way, within};

async fn host_working_in(folder: &Path) -> RelayHost {
    let herdr = herdr_with(&[]).await;
    herdr.set_reply("session.snapshot", snapshot_with_agent_in(folder));
    RelayHost::start(herdr).await
}

fn write(folder: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(folder.join(name), bytes).unwrap();
}

fn listed(changes: &Changes) -> Vec<(&str, &FileChange)> {
    changes.files.iter().map(|file| (file.path.as_str(), &file.change)).collect()
}

fn content<'a>(diffs: &'a Diffs, path: &str) -> &'a DiffContent {
    &diffs.files.iter().find(|file| file.path == path).unwrap().content
}

async fn the_changed_files_are_listed_with_what_happened_to_each(way: Way) {
    let garden = garden_repository();
    let host = host_working_in(garden.path()).await;
    let connection = host.connect_read_only(way).await;
    assert!(connection.supports(Capability::Changes) && connection.supports(Capability::Renames));
    let chat = first_chat(&connection).await;

    let changes = within(connection.changes(&chat)).await.unwrap();

    assert_eq!(changes.branch.as_deref(), Some("main"));
    assert!(!changes.is_incomplete);
    let expected = [
        (".env", &FileChange::Modified),
        ("README.md", &FileChange::Modified),
        ("TODO.md", &FileChange::Added),
        ("logo.png", &FileChange::Modified),
        ("notes.txt", &FileChange::Deleted),
        ("src/garden.rs", &FileChange::Untracked),
    ];
    assert_eq!(listed(&changes), expected);

    write(garden.path(), "diary.txt", b"keep\n");
    let changes = within(connection.changes(&chat)).await.unwrap();
    let renamed = FileChange::Renamed { from: "notes.txt".to_owned() };
    assert_eq!(listed(&changes)[3], ("diary.txt", &renamed));
    assert!(listed(&changes).iter().all(|(path, _)| *path != "notes.txt"), "改名只列一次");
}

async fn a_diff_has_the_line_numbers_of_both_sides_and_says_what_it_leaves_out(way: Way) {
    let garden = garden_repository();
    let host = host_working_in(garden.path()).await;
    let connection = host.connect_read_only(way).await;
    let chat = first_chat(&connection).await;

    let diffs = within(connection.diffs(&chat)).await.unwrap();

    assert!(!diffs.truncated);
    let DiffContent::Hunks(hunks) = content(&diffs, "README.md") else { panic!() };
    let text = str::to_owned;
    let expected = [
        DiffLine::Same {
            before: 1,
            after: 1,
            text: text("# Garden"),
        },
        DiffLine::Same {
            before: 2,
            after: 2,
            text: text(""),
        },
        DiffLine::Removed {
            before: 3,
            text: text("Water daily."),
        },
        DiffLine::Added {
            after: 3,
            text: text("Water twice daily."),
        },
    ];
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].lines, expected);
    assert_eq!(content(&diffs, "logo.png"), &DiffContent::Binary);
    assert_eq!(content(&diffs, ".env"), &DiffContent::Withheld);

    let only = within(connection.diff(&chat, "README.md")).await.unwrap().unwrap();
    assert_eq!(&only.content, content(&diffs, "README.md"));
    assert_eq!(within(connection.diff(&chat, ".gitignore")).await, Ok(None), "沒有改過");

    let readme = std::fs::File::create(garden.path().join("README.md")).unwrap();
    readme.set_len(MAXIMUM_FILE_SIZE + 1).unwrap();
    let large = within(connection.diff(&chat, "README.md")).await.unwrap().unwrap();
    let size = Some(MAXIMUM_FILE_SIZE + 1);
    assert_eq!(large.content, DiffContent::TooLarge { lines: None, size });
}

async fn a_diff_left_out_because_of_the_others_says_how_many_lines_changed(way: Way) {
    let garden = garden_repository();
    let long = format!("{}\n", "x".repeat(1023)).repeat(17 << 10);
    for name in ["A.txt", "README.md"] {
        write(garden.path(), name, long.as_bytes());
    }
    let host = host_working_in(garden.path()).await;
    let connection = host.connect_read_only(way).await;
    let chat = first_chat(&connection).await;

    let diffs = within(connection.diffs(&chat)).await.unwrap();

    assert!(diffs.truncated);
    let DiffContent::TooLarge {
        lines: Some(lines),
        size: None,
    } = content(&diffs, "README.md")
    else {
        panic!("{:?}", content(&diffs, "README.md"))
    };
    assert_eq!((lines.added, lines.removed), (17 << 10, 3));
}

async fn a_diff_larger_than_one_frame_is_still_read(way: Way) {
    let garden = garden_repository();
    write(garden.path(), "long.txt", format!("{}\n", "x".repeat(1023)).repeat(17 << 10).as_bytes());
    let host = host_working_in(garden.path()).await;
    let connection = host.connect_read_only(way).await;
    let chat = first_chat(&connection).await;

    let long = within(connection.diff(&chat, "long.txt")).await.unwrap().unwrap();

    let DiffContent::Hunks(hunks) = long.content else { panic!() };
    assert_eq!(hunks[0].lines.len(), 17 << 10);
}

async fn a_folder_that_is_not_in_a_git_project_has_its_own_reason(way: Way) {
    let folder = tempfile::TempDir::new().unwrap();
    let host = host_working_in(folder.path()).await;
    let connection = host.connect_read_only(way).await;
    let chat = first_chat(&connection).await;

    assert_eq!(within(connection.changes(&chat)).await, Err(Error::NotGitProject));
    assert_eq!(within(connection.diffs(&chat)).await, Err(Error::NotGitProject));
    assert_eq!(within(connection.diff(&chat, "a.txt")).await, Err(Error::NotGitProject));
}

crate::each_way! {
    the_changed_files_are_listed_with_what_happened_to_each
    a_diff_has_the_line_numbers_of_both_sides_and_says_what_it_leaves_out
    a_diff_larger_than_one_frame_is_still_read
    a_diff_left_out_because_of_the_others_says_how_many_lines_changed
    a_folder_that_is_not_in_a_git_project_has_its_own_reason
}
