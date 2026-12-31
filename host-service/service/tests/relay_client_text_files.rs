//! 以 client 讀寫主機的文字檔。對面是行程內真的主機服務,資料夾是暫存的。

use purrdr_relay_client::{Error, TEXT_LIMIT, TextSave};

use crate::relay_client_file_management::{Disk, text};
use crate::support::relay_host::{Way, within};

async fn a_text_file_is_saved_only_over_the_version_that_was_read(way: Way) {
    let disk = Disk::with(&["notes.txt"]);
    let notes = disk.home.join("notes.txt");
    let largest = "\"".repeat(TEXT_LIMIT as usize);
    std::fs::write(&notes, "第一行\r\n第二行").unwrap();
    let host = disk.host().await;
    let connection = host.connect(way).await;

    let file = within(connection.read_text(&text(&notes))).await.unwrap();
    assert_eq!((file.path.as_str(), file.text.as_str()), (text(&notes).as_str(), "第一行\r\n第二行"));

    let saved = within(connection.save_text(&file.path, &largest, &file.version)).await.unwrap();
    let TextSave::Saved(version) = saved else { panic!("{saved:?}") };
    assert!(std::fs::read_to_string(&notes).unwrap() == largest);
    let again = within(connection.read_text(&file.path)).await.unwrap();
    assert!(again.text == largest && again.version == version);

    std::fs::write(&notes, "Agent 改的").unwrap();
    let refused = within(connection.save_text(&file.path, "我改的", &version)).await.unwrap();
    let TextSave::Changed(current) = refused else { panic!("{refused:?}") };
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "Agent 改的", "沒有寫");
    assert_eq!(within(connection.read_text(&file.path)).await.unwrap().version, current);
    let over = within(connection.save_text(&file.path, "我改的", &current)).await.unwrap();
    assert!(matches!(over, TextSave::Saved(_)), "{over:?}");
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "我改的");

    std::fs::remove_file(&notes).unwrap();
    assert_eq!(within(connection.save_text(&file.path, "x", &current)).await, Err(Error::FileNotFound));
    assert!(!notes.exists());
}

async fn a_new_text_file_never_replaces_one(way: Way) {
    let disk = Disk::with(&["taken.txt"]);
    let host = disk.host().await;
    let connection = host.connect(way).await;
    let (new, taken) = (disk.path("新的.txt"), disk.path("taken.txt"));

    let version = within(connection.create_text(&new, "")).await.unwrap();
    assert_eq!(within(connection.read_text(&new)).await.unwrap().version, version);
    assert_eq!(within(connection.create_text(&taken, "x")).await, Err(Error::FileExists));
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "taken.txt");

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.read_text(&new)).await.unwrap().text, "");
    assert_eq!(within(watcher.save_text(&new, "x", &version)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.create_text(&disk.path("y.txt"), "x")).await, Err(Error::ReadOnly));
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "");
}

async fn a_file_that_cannot_be_edited_says_why(way: Way) {
    let disk = Disk::with(&["folder/x", ".ssh/id_ed25519"]);
    std::fs::write(disk.home.join("photo.png"), [0x89, b'P', 0xff, 0x00]).unwrap();
    std::fs::write(disk.home.join("large.txt"), vec![b'a'; TEXT_LIMIT as usize + 1]).unwrap();
    let host = disk.host().await;
    let connection = host.connect(way).await;

    for (path, reason) in [
        (disk.path("photo.png"), Error::NotText),
        (disk.path("large.txt"), Error::TextTooLarge { size: Some(TEXT_LIMIT + 1) }),
        (disk.path("folder"), Error::NotAFile),
        (disk.path("gone.txt"), Error::FileNotFound),
        (disk.path(".ssh/id_ed25519"), Error::FileNotFound),
        (text(&disk.outside.join("x")), Error::OutsideAllowedRoots),
        ("relative".to_owned(), Error::InvalidFolder),
    ] {
        assert_eq!(within(connection.read_text(&path)).await.unwrap_err(), reason, "{path}");
    }
}

crate::each_way! {
    a_text_file_is_saved_only_over_the_version_that_was_read
    a_new_text_file_never_replaces_one
    a_file_that_cannot_be_edited_says_why
}
