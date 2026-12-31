//! 以 client 上傳附件並讀取主機檔案。對面是行程內真的主機服務,herdr 是假的。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Attachment, Delivery, Error, OutgoingMessage, RelayQuota};
use serde_json::json;
use tempfile::TempDir;

use crate::git_changes::snapshot_with_agent_in;
use crate::relay_client_new_chat::sent;
use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};
use crate::support::{recorded, test_files_directory};

/// 主機的暫存目錄與 Agent 的工作資料夾。
struct Folders {
    _root: TempDir,
    temporary: PathBuf,
    project: PathBuf,
}

impl Folders {
    fn new() -> Folders {
        let root = tempfile::tempdir_in(test_files_directory()).unwrap();
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.trim_start_matches(r"\\?\"));
        let (temporary, project) = (base.join("temporary"), base.join("project"));
        std::fs::create_dir_all(&temporary).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        Folders {
            _root: root,
            temporary,
            project,
        }
    }

    async fn host(&self) -> RelayHost {
        let herdr = herdr_with(&[]).await;
        herdr.set_reply("session.snapshot", snapshot_with_agent_in(&self.project));
        herdr.set_reply("agent.prompt", recorded("agent.prompt.ndjson"));
        let temporary = self.temporary.clone();
        let configure = move |config| HostServiceConfig {
            temporary_directory: Some(temporary.clone()),
            ..config
        };
        RelayHost::start_with(herdr, configure).await
    }

    /// 主機允許下載的是 `home` 底下的。
    async fn host_at_home(&self, home: &Path) -> RelayHost {
        let herdr = herdr_with(&[]).await;
        herdr.set_reply("session.snapshot", snapshot_with_agent_in(&self.project));
        std::fs::create_dir_all(home).unwrap();
        let transcripts = TranscriptEnvironment {
            home: Some(home.to_owned()),
            ..TranscriptEnvironment::default()
        };
        let configure = move |config| HostServiceConfig {
            transcripts: transcripts.clone(),
            ..config
        };
        RelayHost::start_with(herdr, configure).await
    }

    fn write(&self, name: &str, content: &[u8]) -> String {
        let path = self.project.join(name);
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }
}

/// 比兩塊多一點,每一塊都不一樣。
fn content() -> Vec<u8> {
    (0..1_200_000_u32).map(|index| (index / 1000) as u8).collect()
}

async fn an_uploaded_file_goes_with_a_message(way: Way) {
    let folders = Folders::new();
    let host = folders.host().await;
    let connection = host.connect(way).await;
    let chat = within(connection.chats()).await.unwrap().remove(0);
    let mut progress = Vec::new();

    let photo = within(connection.upload(&content(), Some("PNG"), |sent| progress.push(sent))).await.unwrap();
    let empty = within(connection.upload(b"", Some("no good"), |_| ())).await.unwrap();

    assert!(std::fs::read(photo.path()).unwrap() == content());
    assert_eq!(Path::new(photo.path()).extension().unwrap(), "png");
    assert_eq!(std::fs::read(empty.path()).unwrap(), b"");
    assert!(
        progress.len() > 2 && progress.is_sorted() && progress.last() == Some(&1_200_000),
        "{progress:?}"
    );
    assert_eq!(host.herdr.count("agent.prompt"), 0, "還沒有送給 Agent");

    let message = OutgoingMessage::to(&chat, "看這個").unwrap().with(&[photo.clone(), empty.clone()]).unwrap();
    assert!(matches!(within(connection.send(&message)).await, Ok(Delivery::Confirmed | Delivery::Sent)));
    let expected = format!("看這個\n{}\n{}", photo.path(), empty.path());
    assert_eq!(sent(&host.herdr, "agent.prompt")[0]["text"], json!(expected));

    let large = vec![7; 25 << 20];
    let (arrived, first) = tokio::sync::oneshot::channel();
    let mut arrived = Some(arrived);
    let progress = |_| {
        if let Some(arrived) = arrived.take() {
            let _ = arrived.send(());
        }
    };
    tokio::select! {
        done = connection.upload(&large, None, progress) => panic!("應該還沒傳完:{done:?}"),
        first = first => first.unwrap(),
    }
    within(connection.upload(b"x", None, |_| ())).await.unwrap();

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.upload(b"x", None, |_| ())).await, Err(Error::ReadOnly));
}

async fn an_upload_that_was_interrupted_is_a_failed_upload_and_nothing_was_sent(way: Way) {
    let folders = Folders::new();
    let host = folders.host().await;
    let connection = std::sync::Arc::new(host.connect(way).await);
    let chunks = std::sync::Arc::new(AtomicUsize::new(0));
    let (arrived, first) = tokio::sync::oneshot::channel();
    let uploading = tokio::spawn({
        let (connection, chunks) = (connection.clone(), chunks.clone());
        let mut arrived = Some(arrived);
        async move {
            let progress = |_| {
                chunks.fetch_add(1, Ordering::SeqCst);
                if let Some(arrived) = arrived.take() {
                    let _ = arrived.send(());
                }
            };
            connection.upload(&vec![7; 25 << 20], None, progress).await
        }
    });
    within(first).await.unwrap();

    let host = host.restart().await;

    let failed: Result<Attachment, Error> = within(uploading).await.unwrap();
    assert_eq!(failed, Err(Error::UploadFailed));
    assert!(chunks.load(Ordering::SeqCst) < 50, "沒有傳完");
    assert_eq!(host.herdr.count("agent.prompt"), 0);
    within(connection.upload(b"x", None, |_| ())).await.unwrap();
}

async fn a_file_is_read_as_it_was_when_it_was_found(way: Way) {
    let folders = Folders::new();
    let path = folders.write("photo.png", &content());
    let host = folders.host().await;
    let connection = host.connect_read_only(way).await;

    let file = within(connection.find_file(&path)).await.unwrap();
    assert_eq!((file.path.as_str(), file.size), (path.as_str(), 1_200_000));
    let mut progress = Vec::new();
    let read = within(connection.read_file(&file, |read| progress.push(read))).await.unwrap();
    assert!(read == content());
    assert!(progress.len() > 2 && progress.last() == Some(&1_200_000), "{progress:?}");

    let mut is_first = true;
    let read = within(connection.read_file(&file, |_| {
        if std::mem::take(&mut is_first) {
            folders.write("photo.png", &vec![0; 1_200_000]);
        }
    }));
    assert!(read.await.unwrap() == content(), "途中被改的仍是同一個版本");

    assert_eq!(within(connection.read_file(&file, |_| ())).await, Err(Error::FileChanged));
    let changed = within(connection.find_file(&path)).await.unwrap();
    assert!(within(connection.read_file(&changed, |_| ())).await.unwrap() == vec![0; 1_200_000]);
}

async fn a_file_the_host_does_not_give_has_its_own_reason(way: Way) {
    let folders = Folders::new();
    let host = folders.host().await;
    let connection = host.connect_read_only(way).await;
    let large = folders.write("large.bin", b"");
    std::fs::File::create(&large).unwrap().set_len(purrdr_relay_client::FILE_LIMIT + 1).unwrap();
    let outside = folders.temporary.join("outside.txt");
    std::fs::write(&outside, "x").unwrap();
    let missing = folders.project.join("missing.txt").to_string_lossy().into_owned();
    let secret = folders.write(".env", b"TOKEN=x");
    let empty = folders.write("empty.txt", b"");
    let folder = folders.project.join("src");
    std::fs::create_dir(&folder).unwrap();

    for (path, expected) in [
        (missing.as_str(), Error::FileNotFound),
        (
            &large,
            Error::FileTooLarge {
                size: Some(purrdr_relay_client::FILE_LIMIT + 1),
            },
        ),
        (&outside.to_string_lossy(), Error::FileNotAllowed),
        (&secret, Error::FileNotAllowed),
        (&folder.to_string_lossy(), Error::NotAFile),
    ] {
        assert_eq!(within(connection.find_file(path)).await, Err(expected), "{path}");
    }
    let found = within(connection.find_file(&empty)).await.unwrap();
    assert_eq!(within(connection.read_file(&found, |_| ())).await, Ok(Vec::new()));
    folders.write("empty.txt", b"x");
    assert_eq!(within(connection.read_file(&found, |_| ())).await, Err(Error::FileChanged));
}

async fn a_picture_too_large_to_show_tells_its_size_and_whether_it_can_be_saved(way: Way) {
    let folders = Folders::new();
    let small = folders.write("small.png", b"png");
    let large = folders.write("large.png", b"");
    let size = purrdr_relay_client::FILE_LIMIT + 1;
    std::fs::File::create(&large).unwrap().set_len(size).unwrap();
    let missing = folders.project.join("missing.png").to_string_lossy().into_owned();
    let secret = folders.write(".env", b"TOKEN=x");
    let here = tempfile::tempdir().unwrap();

    let host = folders.host_at_home(folders.project.parent().unwrap()).await;
    let connection = host.connect_read_only(way).await;
    let found = within(connection.file_details(&large)).await.unwrap();
    assert_eq!((found.size, found.is_readable, found.can_save), (Some(size), false, Some(true)));
    let found = within(connection.file_details(&small)).await.unwrap();
    assert_eq!((found.size, found.is_readable, found.can_save), (Some(3), true, Some(true)));
    let saved = within(connection.download_to(here.path(), &large, RelayQuota::Confirmed, |_| ()))
        .await
        .unwrap();
    assert_eq!(std::fs::metadata(saved.path).unwrap().len(), size);
    assert_eq!(within(connection.file_details(&missing)).await, Err(Error::FileNotFound));
    assert_eq!(within(connection.file_details(&secret)).await, Err(Error::FileNotAllowed));

    let host = folders.host_at_home(&folders.project.with_file_name("elsewhere")).await;
    let connection = host.connect_read_only(way).await;
    let found = within(connection.file_details(&large)).await.unwrap();
    assert_eq!((found.size, found.is_readable, found.can_save), (Some(size), false, Some(false)));
    let refused = within(connection.download_to(here.path(), &large, RelayQuota::Confirmed, |_| ())).await;
    assert_eq!(refused, Err(Error::OutsideAllowedRoots));
}

crate::each_way! {
    an_uploaded_file_goes_with_a_message
    an_upload_that_was_interrupted_is_a_failed_upload_and_nothing_was_sent
    a_file_is_read_as_it_was_when_it_was_found
    a_file_the_host_does_not_give_has_its_own_reason
    a_picture_too_large_to_show_tells_its_size_and_whether_it_can_be_saved
}
