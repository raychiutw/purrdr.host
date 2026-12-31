//! 以 client 上傳與下載檔案和資料夾。對面是行程內真的主機服務,兩邊的資料夾都是暫存的。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use purrdr_relay_client::{Capability, Error, RelayQuota, SameName, SameNameOutcome, SkipReason, Transferred};

use crate::relay_client_file_management::{Disk, text};
use crate::support::relay_host::{Way, within};

const ASK: RelayQuota = RelayQuota::Ask;
const CONFIRMED: RelayQuota = RelayQuota::Confirmed;
const MIB: u64 = 1 << 20;

/// 比兩塊多一點,每一塊都不一樣。
fn content() -> Vec<u8> {
    (0..1_200_000_u32).map(|index| (index / 1000) as u8).collect()
}

fn sparse(path: &Path, size: u64) {
    std::fs::File::create(path).unwrap().set_len(size).unwrap();
}

fn inside(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// 傳到一半的檔案都不在了。
async fn becomes_empty(folder: &Path) {
    shrinks_to(folder, 0).await;
}

async fn shrinks_to(folder: &Path, count: usize) {
    within(async {
        while inside(folder).len() > count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

fn skipped<P>(transferred: &Transferred<P>) -> Vec<(&str, SkipReason)> {
    let mut skipped: Vec<_> = transferred.skipped.iter().map(|item| (item.path.as_str(), item.reason)).collect();
    skipped.sort_by_key(|(path, _)| *path);
    skipped
}

async fn a_file_goes_there_and_back_without_replacing_anything(way: Way) {
    let here = Disk::with(&["empty.txt"]);
    let there = Disk::with(&["to/kept.txt"]);
    std::fs::write(here.home.join("photo.png"), content()).unwrap();
    std::fs::write(here.home.join("empty.txt"), "").unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let (photo, to) = (here.home.join("photo.png"), there.path("to"));

    let mut progress = Vec::new();
    let uploaded = within(connection.upload_to(&to, &photo, ASK, None, |at| progress.push((at.done, at.total))))
        .await
        .unwrap();
    let expected = there.home.join("to").join("photo.png");
    assert_eq!((uploaded.path.as_str(), uploaded.same_name), (text(&expected).as_str(), None));
    assert!(std::fs::read(&expected).unwrap() == content());
    assert!(progress.len() > 2 && progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&(1_200_000, 1_200_000)));

    std::fs::write(&expected, "不能覆蓋").unwrap();
    let again = within(connection.upload_to(&to, &photo, ASK, None, |_| ())).await.unwrap();
    assert_eq!(
        (again.path, again.same_name),
        (text(&there.home.join("to").join("photo (1).png")), Some(SameNameOutcome::KeptBoth))
    );
    assert_eq!(std::fs::read_to_string(&expected).unwrap(), "不能覆蓋");
    let empty = within(connection.upload_to(&to, &here.home.join("empty.txt"), ASK, None, |_| ()))
        .await
        .unwrap();
    assert_eq!(std::fs::read(empty.path).unwrap(), b"");
    assert_eq!(inside(&there.home.join("to")), ["empty.txt", "kept.txt", "photo (1).png", "photo.png"]);

    let watcher = host.connect_read_only(way).await;
    let from = text(&there.home.join("to").join("photo (1).png"));
    let mut progress = Vec::new();
    let downloaded = watcher.download_to(&here.outside, &from, ASK, |at| progress.push((at.done, at.total)));
    let downloaded = within(downloaded).await.unwrap();
    assert_eq!((&downloaded.path, downloaded.same_name), (&here.outside.join("photo (1).png"), None));
    assert!(std::fs::read(&downloaded.path).unwrap() == content());
    assert!(progress.len() > 2 && progress.last() == Some(&(1_200_000, 1_200_000)), "{progress:?}");
    std::fs::write(&downloaded.path, "不能覆蓋").unwrap();
    let again = within(watcher.download_to(&here.outside, &from, ASK, |_| ())).await.unwrap();
    assert_eq!(
        (&again.path, again.same_name),
        (&here.outside.join("photo (1) (1).png"), Some(SameNameOutcome::KeptBoth))
    );
    let empty = text(&there.home.join("to").join("empty.txt"));
    let empty = within(watcher.download_to(&here.outside, &empty, ASK, |_| ())).await.unwrap();
    assert_eq!(std::fs::read(empty.path).unwrap(), b"");
    assert_eq!(std::fs::read_to_string(&downloaded.path).unwrap(), "不能覆蓋");
    assert_eq!(inside(&here.outside), ["empty.txt", "photo (1) (1).png", "photo (1).png"]);

    assert_eq!(within(watcher.upload_to(&to, &photo, ASK, None, |_| ())).await, Err(Error::ReadOnly));
}

async fn what_cannot_be_transferred_says_why_and_leaves_nothing(way: Way) {
    let here = Disk::with(&["a.txt", ".env"]);
    let there = Disk::with(&["a.txt"]);
    let host = there.host().await;
    let connection = host.connect(way).await;
    let (a, home) = (here.home.join("a.txt"), text(&there.home));

    for (folder, from, reason) in [
        (text(&there.outside), a.clone(), Error::FileAccessDenied),
        (there.path("nothing"), a.clone(), Error::FolderNotFound),
        ("relative".to_owned(), a.clone(), Error::InvalidFolder),
        (home.clone(), here.home.join(".env"), Error::FileAccessDenied),
        (home.clone(), here.home.join("nothing"), Error::LocalFile),
    ] {
        assert_eq!(
            within(connection.upload_to(&folder, &from, ASK, None, |_| ())).await,
            Err(reason),
            "{folder} {from:?}"
        );
    }
    std::fs::write(there.outside.join("x.txt"), "x").unwrap();
    for (path, reason) in [
        (text(&there.outside.join("x.txt")), Error::OutsideAllowedRoots),
        (there.path("nothing"), Error::FileNotFound),
        ("relative".to_owned(), Error::InvalidFolder),
    ] {
        assert_eq!(within(connection.download_to(&here.outside, &path, ASK, |_| ())).await, Err(reason), "{path}");
    }
    let nowhere = here.outside.join("nowhere");
    assert_eq!(
        within(connection.download_to(&nowhere, &there.path("a.txt"), ASK, |_| ())).await,
        Err(Error::LocalFile)
    );
    assert_eq!(inside(&there.home), ["a.txt"]);
    assert_eq!(inside(&there.outside), ["x.txt"]);
    assert_eq!(inside(&here.outside), Vec::<String>::new());
}

async fn a_folder_goes_there_and_back_and_what_was_left_out_is_listed(way: Way) {
    let here = Disk::with(&["project/src/main.rs", "project/readme.md", "project/.env"]);
    std::fs::create_dir_all(here.home.join("project/empty/deeper")).unwrap();
    let there = Disk::with(&["project/kept.txt"]);
    let host = there.host().await;
    let connection = host.connect(way).await;
    let project = here.home.join("project");
    let home = text(&there.home);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&here.outside, project.join("way-out")).unwrap();

    let mut progress = Vec::new();
    let uploaded = within(connection.upload_to(&home, &project, ASK, None, |at| progress.push((at.done, at.total))))
        .await
        .unwrap();
    assert_eq!(
        (uploaded.path.as_str(), uploaded.same_name),
        (there.path("project (1)").as_str(), Some(SameNameOutcome::KeptBoth))
    );
    let mut expected = vec![(".env", SkipReason::Failed(Error::FileAccessDenied))];
    if cfg!(unix) {
        expected.push(("way-out", SkipReason::Link));
    }
    assert_eq!((skipped(&uploaded), uploaded.renamed.len()), (expected, 0));
    let total = ["project/src/main.rs", "project/readme.md", "project/.env"].map(str::len).iter().sum::<usize>() as u64;
    assert!(progress.is_sorted() && progress.last() == Some(&(total, total)), "{progress:?}");
    let arrived = there.home.join("project (1)");
    assert_eq!(std::fs::read_to_string(arrived.join("src/main.rs")).unwrap(), "project/src/main.rs");
    assert_eq!(inside(&arrived), ["empty", "readme.md", "src"]);
    assert!(arrived.join("empty/deeper").is_dir());
    assert_eq!(inside(&there.home.join("project")), ["kept.txt"], "不混進同名的資料夾");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&arrived, arrived.join("src/loop")).unwrap();
    let from = text(&arrived);
    let downloaded = within(connection.download_to(&here.outside, &from, ASK, |_| ())).await.unwrap();
    assert_eq!((&downloaded.path, downloaded.same_name), (&here.outside.join("project (1)"), None));
    let expected = if cfg!(unix) { vec![("src/loop", SkipReason::Link)] } else { vec![] };
    assert_eq!(skipped(&downloaded), expected);
    assert_eq!(inside(&downloaded.path), ["empty", "readme.md", "src"]);
    assert_eq!(inside(&downloaded.path.join("src")), ["main.rs"]);
    assert_eq!(std::fs::read_to_string(downloaded.path.join("readme.md")).unwrap(), "project/readme.md");
    let again = within(connection.download_to(&here.outside, &from, ASK, |_| ())).await.unwrap();
    assert_eq!(
        (again.path, again.same_name),
        (here.outside.join("project (1) (1)"), Some(SameNameOutcome::KeptBoth))
    );
}

async fn large_files_are_stopped_or_asked_about_before_anything_is_sent(way: Way) {
    let here = Disk::with(&["folder/small.txt"]);
    let there = Disk::with(&["folder/small.txt"]);
    let host = there.host().await;
    let connection = host.connect(way).await;
    let is_relay = way == Way::Relay;
    let limit = if is_relay { 50 * MIB } else { 200 * MIB };
    for disk in [&here, &there] {
        sparse(&disk.home.join("huge.bin"), limit + 1);
        sparse(&disk.home.join("folder").join("large.bin"), 10 * MIB + 1);
    }
    std::fs::create_dir(there.home.join("to")).unwrap();
    let to = there.path("to");

    for quota in [ASK, CONFIRMED] {
        let huge = here.home.join("huge.bin");
        assert_eq!(
            within(connection.upload_to(&to, &huge, quota, None, |_| ())).await,
            Err(Error::TransferTooLarge { size: Some(limit + 1) })
        );
        let huge = there.path("huge.bin");
        let downloaded = within(connection.download_to(&here.outside, &huge, quota, |_| ())).await;
        assert_eq!(downloaded, Err(Error::TransferTooLarge { size: Some(limit + 1) }));
    }
    if is_relay {
        for name in ["folder", "folder/large.bin"] {
            let uploaded = within(connection.upload_to(&to, &here.home.join(name), ASK, None, |_| ())).await;
            assert_eq!(uploaded, Err(Error::RelayQuotaUnconfirmed), "{name}");
            let downloaded = within(connection.download_to(&here.outside, &text(&there.home.join(name)), ASK, |_| ())).await;
            assert_eq!(downloaded, Err(Error::RelayQuotaUnconfirmed), "{name}");
        }
    }
    assert_eq!((inside(&there.home.join("to")).len(), inside(&here.outside).len()), (0, 0));

    let quota = if is_relay { CONFIRMED } else { ASK };
    let too_large = Error::TransferTooLarge { size: Some(limit + 1) };
    assert_eq!(connection.upload_limit(), limit);
    sparse(&here.home.join("folder").join("beyond-attachments.bin"), 25 * MIB + 1);
    sparse(&here.home.join("folder").join("huge.bin"), limit + 1);
    let uploaded = within(connection.upload_to(&to, &here.home.join("folder"), quota, None, |_| ())).await.unwrap();
    assert_eq!(skipped(&uploaded), [("huge.bin", SkipReason::Failed(too_large))]);
    for (name, size) in [("large.bin", 10 * MIB + 1), ("beyond-attachments.bin", 25 * MIB + 1)] {
        assert_eq!(std::fs::metadata(there.home.join("to/folder").join(name)).unwrap().len(), size, "{name}");
    }

    std::fs::rename(there.home.join("huge.bin"), there.home.join("folder").join("huge.bin")).unwrap();
    let folder = text(&there.home.join("folder"));
    let downloaded = within(connection.download_to(&here.outside, &folder, quota, |_| ())).await.unwrap();
    assert_eq!(skipped(&downloaded), [("huge.bin", SkipReason::Failed(too_large))]);
    assert_eq!(inside(&downloaded.path), ["large.bin", "small.txt"]);
}

/// 傳到第一塊就放掉。
async fn cancelled<P>(start: impl AsyncFnOnce(Box<dyn FnMut() + Send>) -> Result<Transferred<P>, Error>) {
    let (arrived, first) = tokio::sync::oneshot::channel();
    let mut arrived = Some(arrived);
    let progress = Box::new(move || {
        if let Some(arrived) = arrived.take() {
            let _ = arrived.send(());
        }
    });
    tokio::select! {
        done = start(progress) => panic!("應該還沒傳完:{:?}", done.err()),
        first = within(first) => first.unwrap(),
    }
}

async fn a_cancelled_or_changed_transfer_leaves_nothing_behind(way: Way) {
    let here = Disk::with(&["small.txt"]);
    let there = Disk::with(&[]);
    std::fs::create_dir(there.home.join("to")).unwrap();
    let large = vec![7; (9 * MIB) as usize];
    let (from, stored) = (here.home.join("large.bin"), there.home.join("large.bin"));
    std::fs::write(&from, &large).unwrap();
    std::fs::write(&stored, &large).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let to = there.path("to");

    for _ in 0..9 {
        cancelled(async |mut progress| connection.upload_to(&to, &from, ASK, None, |_| progress()).await).await;
    }
    becomes_empty(&there.home.join("to")).await;
    let small = within(connection.upload_to(&to, &here.home.join("small.txt"), ASK, None, |_| ()))
        .await
        .unwrap();
    std::fs::remove_file(small.path).unwrap();
    cancelled(async |mut progress| connection.download_to(&here.outside, &text(&stored), ASK, |_| progress()).await).await;
    becomes_empty(&here.outside).await;

    let mut is_first = true;
    let uploaded = within(connection.upload_to(&to, &from, ASK, None, |_| {
        if std::mem::take(&mut is_first) {
            std::fs::write(&from, vec![8; large.len() + 1]).unwrap();
        }
    }));
    assert_eq!(uploaded.await, Err(Error::FileChanged));
    becomes_empty(&there.home.join("to")).await;
    let mut is_first = true;
    let from = text(&stored);
    let downloaded = within(connection.download_to(&here.outside, &from, ASK, |_| {
        if std::mem::take(&mut is_first) {
            std::fs::write(&stored, vec![8; large.len() + 1]).unwrap();
        }
    }));
    assert_eq!(downloaded.await, Err(Error::FileChanged));
    assert_eq!(inside(&here.outside), Vec::<String>::new());
}

async fn an_upload_replaces_keeps_both_or_is_left_out_as_asked(way: Way) {
    use SameNameOutcome::{KeptBoth, NotReplaced, Replaced, Skipped};
    let here = Disk::with(&["a.txt", "folder/new.txt", "folder/inner/deep.txt", "kind/x.txt"]);
    let there = Disk::with(&["folder/old.txt", "kind"]);
    std::fs::write(there.home.join("a.txt"), "old").unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let home = text(&there.home);
    let (a, folder) = (here.home.join("a.txt"), here.home.join("folder"));
    let upload = async |from: &Path, same_name| {
        let uploaded = within(connection.upload_to(&home, from, ASK, Some(same_name), |_| ())).await;
        uploaded.map(|uploaded| (uploaded.path, uploaded.same_name))
    };

    for (from, name) in [(&a, "a.txt"), (&folder, "folder")] {
        assert_eq!(upload(from, SameName::Skip).await, Ok((there.path(name), Some(Skipped))));
    }
    assert_eq!(std::fs::read_to_string(there.home.join("a.txt")).unwrap(), "old");
    assert_eq!(inside(&there.home.join("folder")), ["old.txt"]);

    assert_eq!(upload(&a, SameName::KeepBoth).await, Ok((there.path("a (1).txt"), Some(KeptBoth))));
    assert_eq!(upload(&folder, SameName::KeepBoth).await, Ok((there.path("folder (1)"), Some(KeptBoth))));

    std::fs::write(folder.join(".env"), "TOKEN=1").unwrap();
    let partly = within(connection.upload_to(&home, &folder, ASK, Some(SameName::Replace), |_| ()))
        .await
        .unwrap();
    assert_eq!((partly.path.clone(), partly.same_name), (there.path("folder"), Some(NotReplaced)));
    assert_eq!(skipped(&partly), [(".env", SkipReason::Failed(Error::FileAccessDenied))]);
    assert_eq!(inside(&there.home.join("folder")), ["old.txt"], "少了一個就不換掉原本的");
    std::fs::remove_file(folder.join(".env")).unwrap();

    assert_eq!(upload(&a, SameName::Replace).await, Ok((there.path("a.txt"), Some(Replaced))));
    assert_eq!(std::fs::read_to_string(there.home.join("a.txt")).unwrap(), "a.txt");
    assert_eq!(upload(&folder, SameName::Replace).await, Ok((there.path("folder"), Some(Replaced))));
    assert_eq!(inside(&there.home.join("folder")), ["inner", "new.txt"]);
    assert_eq!(inside(&there.home.join("folder").join("inner")), ["deep.txt"]);
    assert_eq!(upload(&here.home.join("kind"), SameName::Replace).await, Err(Error::DifferentKind));
    shrinks_to(&there.home, 5).await;
    assert_eq!(inside(&there.home), ["a (1).txt", "a.txt", "folder", "folder (1)", "kind"]);

    let watcher = host.connect_read_only(way).await;
    let refused = within(watcher.upload_to(&home, &a, ASK, Some(SameName::Replace), |_| ())).await;
    assert_eq!(refused, Err(Error::ReadOnly));
}

async fn cancelling_a_replacement_leaves_the_old_one(way: Way) {
    let here = Disk::with(&[]);
    let there = Disk::with(&["to/folder/old.txt", "to/large.bin"]);
    let large = here.home.join("large.bin");
    std::fs::create_dir(here.home.join("folder")).unwrap();
    std::fs::write(&large, vec![7; (9 * MIB) as usize]).unwrap();
    std::fs::copy(&large, here.home.join("folder").join("large.bin")).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let to = there.path("to");

    for from in [here.home.join("folder"), large] {
        for _ in 0..9 {
            let start = async |mut progress: Box<dyn FnMut() + Send>| connection.upload_to(&to, &from, ASK, Some(SameName::Replace), |_| progress()).await;
            cancelled(start).await;
        }
    }
    let to = there.home.join("to");
    shrinks_to(&to, 2).await;
    assert_eq!(
        (inside(&to), inside(&to.join("folder"))),
        (vec!["folder".to_owned(), "large.bin".to_owned()], vec!["old.txt".to_owned()])
    );
    assert_eq!(std::fs::read_to_string(to.join("large.bin")).unwrap(), "to/large.bin");
}

async fn a_new_folder_appears_only_when_all_of_it_is_there(way: Way) {
    let here = Disk::with(&["folder/a.txt", "folder/inner/b.txt", "app/.git/hooks/pre-commit", "app/main.rs"]);
    let there = Disk::with(&["kept.txt"]);
    std::fs::write(here.home.join("folder/large.bin"), content()).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    assert!(connection.supports(Capability::WholeFolderUploads));
    let (home, folder) = (text(&there.home), here.home.join("folder"));

    let choices = [None, Some(SameName::KeepBoth), Some(SameName::Skip), Some(SameName::Replace)];
    for (number, same_name) in choices.into_iter().enumerate() {
        let mut told = 0;
        let uploaded = connection.upload_to(&home, &folder, ASK, same_name, |_| {
            told += 1;
            assert!(!there.has("folder"), "還沒傳完就出現了");
        });
        let uploaded = within(uploaded).await.unwrap();
        assert_eq!((uploaded.path, uploaded.same_name), (there.path("folder"), None), "{same_name:?}");
        assert!(told > 3);
        assert_eq!(inside(&there.home.join("folder")), ["a.txt", "inner", "large.bin"]);
        shrinks_to(&there.home, 2).await;
        std::fs::rename(there.home.join("folder"), there.outside.join(number.to_string())).unwrap();
    }

    let uploaded = within(connection.upload_to(&home, &here.home.join("app"), ASK, None, |_| ())).await.unwrap();
    assert_eq!((uploaded.path.as_str(), uploaded.same_name), (there.path("app").as_str(), None));
    assert_eq!(skipped(&uploaded), [(".git/hooks/pre-commit", SkipReason::Failed(Error::FileAccessDenied))]);
    assert_eq!(inside(&there.home.join("app")), [".git", "main.rs"]);
}

async fn a_folder_with_the_same_name_that_turns_up_midway_is_left_alone(way: Way) {
    use SameNameOutcome::{KeptBoth, NotReplaced, Skipped};
    let here = Disk::with(&["folder/a.txt"]);
    let there = Disk::with(&[]);
    std::fs::create_dir(there.home.join("to")).unwrap();
    std::fs::write(here.home.join("folder/large.bin"), content()).unwrap();
    std::fs::create_dir(here.home.join("partly")).unwrap();
    std::fs::write(here.home.join("partly/large.bin"), content()).unwrap();
    std::fs::write(here.home.join("partly/.env"), "TOKEN=1").unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let to = there.home.join("to");

    for (from, same_name, name, outcome) in [
        ("folder", None, "folder (1)", KeptBoth),
        ("folder", Some(SameName::KeepBoth), "folder (1)", KeptBoth),
        ("folder", Some(SameName::Skip), "folder", Skipped),
        ("partly", Some(SameName::Replace), "partly", NotReplaced),
    ] {
        let theirs = to.join(from);
        let (into, source) = (text(&to), here.home.join(from));
        let uploaded = connection.upload_to(&into, &source, ASK, same_name, |_| {
            if !theirs.exists() {
                std::fs::create_dir(&theirs).unwrap();
                std::fs::write(theirs.join("theirs.txt"), "theirs").unwrap();
            }
        });
        let uploaded = within(uploaded).await.unwrap();
        assert_eq!((uploaded.path, uploaded.same_name), (text(&to.join(name)), Some(outcome)), "{same_name:?}");
        assert_eq!(inside(&theirs), ["theirs.txt"], "{same_name:?}");
        shrinks_to(&to, if outcome == KeptBoth { 2 } else { 1 }).await;
        for left in inside(&to) {
            std::fs::remove_dir_all(to.join(left)).unwrap();
        }
    }
}

async fn a_new_folder_that_was_cancelled_leaves_nothing(way: Way) {
    let here = Disk::with(&["folder/a.txt", "folder/inner/b.txt"]);
    let there = Disk::with(&[]);
    std::fs::create_dir(there.home.join("to")).unwrap();
    std::fs::write(here.home.join("folder/large.bin"), vec![7; (9 * MIB) as usize]).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;
    let (to, folder) = (there.path("to"), here.home.join("folder"));

    for same_name in [None, Some(SameName::KeepBoth), Some(SameName::Skip), Some(SameName::Replace)] {
        for _ in 0..3 {
            let mut told = 0;
            let start = async |mut progress: Box<dyn FnMut() + Send>| {
                let telling = |_| {
                    told += 1;
                    if told > 3 {
                        progress();
                    }
                };
                connection.upload_to(&to, &folder, ASK, same_name, telling).await
            };
            cancelled(start).await;
        }
    }
    becomes_empty(&there.home.join("to")).await;
}

async fn a_file_that_changed_while_its_folder_was_going_there_is_left_out(way: Way) {
    let here = Disk::with(&["folder/a.txt", "folder/z.txt"]);
    let there = Disk::with(&[]);
    std::fs::create_dir(there.home.join("to")).unwrap();
    let changing = here.home.join("folder/large.bin");
    std::fs::write(&changing, vec![7; (4 * MIB) as usize]).unwrap();
    let host = there.host().await;
    let connection = host.connect(way).await;

    let mut has_changed = false;
    let (into, source) = (there.path("to"), here.home.join("folder"));
    let uploaded = connection.upload_to(&into, &source, ASK, None, |at| {
        if at.done > MIB && !std::mem::replace(&mut has_changed, true) {
            std::fs::write(&changing, "changed").unwrap();
        }
    });
    let uploaded = within(uploaded).await.unwrap();

    assert_eq!(skipped(&uploaded), [("large.bin", SkipReason::Failed(Error::FileChanged))]);
    assert_eq!(inside(&there.home.join("to/folder")), ["a.txt", "z.txt"]);
    shrinks_to(&there.home.join("to"), 1).await;
}

async fn a_folder_interrupted_by_a_restart_of_the_host_leaves_nothing(way: Way) {
    let here = Disk::with(&["folder/a.txt"]);
    let there = Disk::with(&[]);
    std::fs::create_dir(there.home.join("to")).unwrap();
    for number in 0..6 {
        std::fs::write(here.home.join(format!("folder/{number}.bin")), vec![7; (4 * MIB) as usize]).unwrap();
    }
    let host = there.host().await;
    let connection = Arc::new(host.connect(way).await);
    let (arrived, first) = tokio::sync::oneshot::channel();
    let uploading = tokio::spawn({
        let (connection, to, from) = (connection.clone(), there.path("to"), here.home.join("folder"));
        let mut arrived = Some(arrived);
        async move {
            let progress = |_| {
                if let Some(arrived) = arrived.take() {
                    let _ = arrived.send(());
                }
            };
            connection.upload_to(&to, &from, ASK, None, progress).await
        }
    });
    within(first).await.unwrap();
    let host = host.restart().await;

    assert_eq!(within(uploading).await.unwrap(), Err(Error::UploadFailed));
    becomes_empty(&there.home.join("to")).await;
    let again = within(connection.upload_to(&there.path("to"), &here.home.join("folder"), ASK, None, |_| ())).await;
    assert_eq!(again.unwrap().path, text(&there.home.join("to").join("folder")));
    drop(host);
}

async fn many_uploads_at_once_wait_for_their_turn(way: Way) {
    let names: Vec<String> = (0..12).map(|number| format!("{number:02}.txt")).collect();
    let here = Disk::with(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let there = Disk::with(&["kept.txt"]);
    let host = there.host().await;
    let connection = Arc::new(host.connect(way).await);
    let uploads: Vec<_> = names
        .iter()
        .map(|name| {
            let (connection, to, from) = (connection.clone(), text(&there.home), here.home.join(name));
            tokio::spawn(async move { connection.upload_to(&to, &from, ASK, None, |_| ()).await })
        })
        .collect();
    for upload in uploads {
        within(upload).await.unwrap().unwrap();
    }
    assert_eq!(inside(&there.home).len(), 13);
}

async fn many_replacements_at_once_wait_for_their_turn(way: Way) {
    let folders: Vec<String> = (0..11).map(|number| format!("{number:02}")).collect();
    let files = |name: &str| folders.iter().map(|folder| format!("{folder}/{name}")).collect::<Vec<_>>();
    let (new, old) = (files("new.txt"), files("old.txt"));
    let here = Disk::with(&new.iter().map(String::as_str).collect::<Vec<_>>());
    let there = Disk::with(&old.iter().map(String::as_str).collect::<Vec<_>>());
    let host = there.host().await;
    let connection = Arc::new(host.connect(way).await);
    let uploads: Vec<_> = folders
        .iter()
        .map(|folder| {
            let (connection, to, from) = (connection.clone(), text(&there.home), here.home.join(folder));
            tokio::spawn(async move { connection.upload_to(&to, &from, ASK, Some(SameName::Replace), |_| ()).await })
        })
        .collect();
    for upload in uploads {
        assert_eq!(within(upload).await.unwrap().unwrap().same_name, Some(SameNameOutcome::Replaced));
    }
    for folder in &folders {
        assert_eq!(inside(&there.home.join(folder)), ["new.txt"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_became_large_while_its_folder_was_going_through_the_relay_is_left_out() {
    let here = Disk::with(&[]);
    let there = Disk::with(&["folder/a.txt", "folder/b.bin"]);
    let host = there.host().await;
    let connection = host.connect(Way::Relay).await;
    let mut progress = Vec::new();
    let grown = there.home.join("folder").join("b.bin");
    let folder = text(&there.home.join("folder"));
    let downloaded = connection.download_to(&here.outside, &folder, ASK, |at| {
        if progress.is_empty() {
            sparse(&grown, 10 * MIB + 1);
        }
        progress.push((at.done, at.total));
    });
    let downloaded = within(downloaded).await.unwrap();
    assert_eq!(skipped(&downloaded), [("b.bin", SkipReason::Failed(Error::FileChanged))]);
    assert_eq!(inside(&downloaded.path), ["a.txt"]);
    assert!(progress.is_sorted() && progress.last() == Some(&(24, 24)), "{progress:?}");
}

crate::each_way! {
    a_new_folder_appears_only_when_all_of_it_is_there
    a_folder_with_the_same_name_that_turns_up_midway_is_left_alone
    a_new_folder_that_was_cancelled_leaves_nothing
    a_file_that_changed_while_its_folder_was_going_there_is_left_out
    a_folder_interrupted_by_a_restart_of_the_host_leaves_nothing
    an_upload_replaces_keeps_both_or_is_left_out_as_asked
    cancelling_a_replacement_leaves_the_old_one
    many_uploads_at_once_wait_for_their_turn
    many_replacements_at_once_wait_for_their_turn
    a_file_goes_there_and_back_without_replacing_anything
    what_cannot_be_transferred_says_why_and_leaves_nothing
    a_folder_goes_there_and_back_and_what_was_left_out_is_listed
    large_files_are_stopped_or_asked_about_before_anything_is_sent
    a_cancelled_or_changed_transfer_leaves_nothing_behind
}
