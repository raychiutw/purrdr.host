//! 還原舊版 app 以密碼加進 `authorized_keys` 的公鑰(raychiutw/purrdr.host#177):
//! `authorized_key.restore` 依 app 的安裝紀錄(`~/.purrdr/authorized-key/journal.json`)還原。
//!
//! 外部行為只看協定的回應與暫存家目錄裡的檔案。Windows 管理員檔案的流程見 `src/authorized_key.rs` 的單元測試。

use crate::support;

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";
const JOURNAL: &str = ".purrdr/authorized-key/journal.json";
const OUR_KEY: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhOurKey purrdr-iPhone";
const OTHER_KEY: &str = "ssh-ed25519 AAAAC3NzaOtherKey ray@laptop";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    async fn restore(&self, public_key: &str) -> Value {
        self.send(json!({"type": "authorized_key.restore", "request_id": "r1", "public_key": public_key}))
            .await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).unwrap()
    }

    /// app 的安裝紀錄(新格式只記 `installedDigest`)。
    fn write_journal(&self, original: Option<&str>, installed: &str, created_directories: &[&str]) {
        let mut entry = json!({"path": AUTHORIZED_KEYS, "installedDigest": digest(installed)});
        if let Some(original) = original {
            entry["original"] = json!(STANDARD.encode(original));
        }
        let mut journal = json!({"version": 1, "entries": [entry]});
        if !created_directories.is_empty() {
            journal["createdDirectories"] = json!(created_directories);
        }
        self.write(JOURNAL, &journal.to_string());
    }
}

fn digest(contents: &str) -> String {
    Sha256::digest(contents.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn restored() -> Value {
    json!({"type": "authorized_key.restore.result", "request_id": "r1", "restored": true})
}

fn skipped(reason: &str) -> Value {
    json!({"type": "authorized_key.restore.result", "request_id": "r1", "restored": false, "reason": reason})
}

// MARK: - 還原

#[tokio::test]
async fn untouched_file_goes_back_to_the_original_and_the_record_is_cleared() {
    let harness = Harness::start().await;
    let original = format!("{OTHER_KEY}\n");
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(Some(&original), &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), original);
    assert!(!harness.path(".purrdr/authorized-key").exists());
}

#[tokio::test]
async fn file_the_install_created_is_deleted_together_with_the_folder_it_created() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(None, &installed, &[".ssh"]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert!(!harness.path(".ssh").exists());
    assert!(!harness.path(".purrdr/authorized-key").exists());
}

#[tokio::test]
async fn a_folder_the_user_filled_in_afterwards_is_kept() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(None, &installed, &[".ssh"]);
    harness.write(".ssh/id_ed25519", "private");

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert!(!harness.path(AUTHORIZED_KEYS).exists());
    assert_eq!(harness.read(".ssh/id_ed25519"), "private");
}

#[tokio::test]
async fn keys_the_user_added_after_the_install_stay_and_only_our_line_goes() {
    let harness = Harness::start().await;
    let original = format!("{OTHER_KEY}\n");
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &format!("{installed}ssh-rsa AAAAB3Added later@desktop\n"));
    harness.write_journal(Some(&original), &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), format!("{OTHER_KEY}\nssh-rsa AAAAB3Added later@desktop\n"));
    assert!(!harness.path(".purrdr/authorized-key").exists());
}

#[tokio::test]
async fn crlf_lines_are_matched_and_the_others_keep_their_line_endings() {
    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\r\n{OUR_KEY}\r\n");
    harness.write(AUTHORIZED_KEYS, &format!("{installed}ssh-rsa AAAAB3Added later@desktop\r\n"));
    harness.write_journal(None, &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), format!("{OTHER_KEY}\r\nssh-rsa AAAAB3Added later@desktop\r\n"));
}

#[tokio::test]
async fn a_line_with_only_the_same_algorithm_and_data_but_another_comment_is_not_ours() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    let user_edited = "ecdsa-sha2-nistp256 AAAAE2VjZHNhOurKey someone-else\n";
    harness.write(AUTHORIZED_KEYS, user_edited);
    harness.write_journal(None, &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, skipped("already_removed"), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), user_edited);
    assert!(!harness.path(".purrdr/authorized-key").exists(), "紀錄對不上也清掉，不再當作已安裝");
}

#[tokio::test]
async fn an_install_record_that_keeps_the_full_installed_content_is_understood() {
    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write(
        JOURNAL,
        &json!({"version": 1, "entries": [{
            "path": AUTHORIZED_KEYS,
            "original": STANDARD.encode(format!("{OTHER_KEY}\n")),
            "installed": STANDARD.encode(&installed),
        }]})
        .to_string(),
    );

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), format!("{OTHER_KEY}\n"));
}

#[cfg(unix)]
#[tokio::test]
async fn the_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    std::fs::set_permissions(harness.path(AUTHORIZED_KEYS), std::fs::Permissions::from_mode(0o600)).unwrap();
    harness.write_journal(Some(&format!("{OTHER_KEY}\n")), &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(std::fs::metadata(harness.path(AUTHORIZED_KEYS)).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn a_tampered_original_never_replaces_a_file_that_is_not_the_apps_append() {
    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(Some("evil\n"), &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), format!("{OTHER_KEY}\n"));
}

#[tokio::test]
async fn a_record_without_an_original_only_deletes_a_file_that_is_exactly_our_line() {
    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(None, &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), format!("{OTHER_KEY}\n"), "別人的金鑰不能跟著檔案被刪");
}

#[tokio::test]
async fn an_original_without_a_trailing_newline_is_restored_byte_for_byte() {
    let harness = Harness::start().await;
    let installed = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(Some(OTHER_KEY), &installed, &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, restored(), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), OTHER_KEY);
}

#[tokio::test]
async fn a_record_naming_a_folder_the_install_never_creates_is_rejected() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write("keep/inside", "x");
    harness.write_journal(None, &installed, &["keep"]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome["code"], "host_write_failed", "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), installed);
    assert_eq!(harness.read("keep/inside"), "x");
}

#[tokio::test]
async fn a_record_without_entries_does_not_read_the_user_file() {
    let harness = Harness::start().await;
    std::fs::create_dir_all(harness.path(AUTHORIZED_KEYS)).unwrap();
    harness.write(JOURNAL, &json!({"version": 1, "entries": []}).to_string());

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, skipped("already_removed"), "{outcome}");
    assert!(!harness.path(".purrdr/authorized-key").exists());
}

// MARK: - 不動檔案

#[tokio::test]
async fn without_an_install_record_nothing_is_touched() {
    let harness = Harness::start().await;
    let contents = format!("{OTHER_KEY}\n{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &contents);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, skipped("not_installed_by_purrdr"), "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), contents, "沒有紀錄時使用者自己加的同一行也不動");
}

#[tokio::test]
async fn a_file_the_user_deleted_is_not_recreated_and_the_record_is_cleared() {
    let harness = Harness::start().await;
    harness.write_journal(Some(&format!("{OTHER_KEY}\n")), &format!("{OTHER_KEY}\n{OUR_KEY}\n"), &[]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome, skipped("already_removed"), "{outcome}");
    assert!(!harness.path(AUTHORIZED_KEYS).exists());
    assert!(!harness.path(".purrdr/authorized-key").exists());
}

#[tokio::test]
async fn restoring_twice_is_harmless() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(Some(""), &installed, &[]);
    harness.restore(OUR_KEY).await;

    let second = harness.restore(OUR_KEY).await;

    assert_eq!(second, skipped("not_installed_by_purrdr"), "{second}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), "");
}

// MARK: - 錯誤

#[tokio::test]
async fn an_unreadable_record_fails_without_touching_anything() {
    let harness = Harness::start().await;
    let contents = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &contents);
    harness.write(JOURNAL, "not json");

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome["code"], "host_write_failed", "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), contents);
    assert_eq!(harness.read(JOURNAL), "not json");
}

#[tokio::test]
async fn a_record_pointing_at_another_file_is_rejected_and_nothing_is_touched() {
    let harness = Harness::start().await;
    harness.write(".bashrc", "echo hi\n");
    harness.write(
        JOURNAL,
        &json!({"version": 1, "entries": [{"path": ".bashrc", "installedDigest": digest("echo hi\n")}]}).to_string(),
    );

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome["code"], "host_write_failed", "{outcome}");
    assert_eq!(harness.read(".bashrc"), "echo hi\n");
}

#[tokio::test]
async fn a_record_that_names_a_folder_outside_the_home_does_not_remove_it() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write("keep/inside", "x");
    harness.write_journal(None, &installed, &["../escape", "keep"]);

    let outcome = harness.restore(OUR_KEY).await;

    assert_eq!(outcome["code"], "host_write_failed", "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), installed);
}

#[tokio::test]
async fn a_public_key_that_is_empty_or_spans_lines_is_rejected() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(None, &installed, &[]);

    for invalid in ["", "   ", "ssh-ed25519", "ssh-ed25519 AAAA\nssh-rsa BBBB", "ssh-ed25519 AAAA\u{7}"] {
        let outcome = harness.restore(invalid).await;
        assert_eq!(outcome["code"], "invalid_message", "{invalid:?}: {outcome}");
    }
    assert_eq!(harness.read(AUTHORIZED_KEYS), installed);
    assert!(harness.path(JOURNAL).exists());
}

// MARK: - 權限與宣告

#[tokio::test]
async fn read_only_device_cannot_restore() {
    let harness = Harness::start().await;
    let installed = format!("{OUR_KEY}\n");
    harness.write(AUTHORIZED_KEYS, &installed);
    harness.write_journal(None, &installed, &[]);
    let device = harness.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&harness.service, Some(&device.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let outcome = client
        .request(json!({"type": "authorized_key.restore", "request_id": "r1", "public_key": OUR_KEY}))
        .await;

    assert_eq!(outcome["code"], "read_only_device", "{outcome}");
    assert_eq!(harness.read(AUTHORIZED_KEYS), installed);
    assert!(harness.path(JOURNAL).exists());
}

#[tokio::test]
async fn welcome_announces_the_authorized_key_restore_feature() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("authorized_key_restore")), "{welcome}");
}
