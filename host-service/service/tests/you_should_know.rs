//! You Should Know 註記(raychiutw/purrdr.host#167,行為對照 app 的 `YouShouldKnowHost`、purrdr.ios#ADR-0002):
//! 讀最新的 plugin store、加入／移除 `known` 句子(compare-and-swap)、還原。
//!
//! 以真正的 WebSocket client 從協定這一端驗證，外部行為只看回應與暫存家目錄裡的檔案。

use crate::support;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const STORE: &str = ".claude/plugins/store/cc-plugin-you-should-know_market-abc123.json";
const JOURNAL: &str = ".purrdr/you-should-know/journal.json";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let home = tempfile::tempdir().unwrap();
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness { _herdr: herdr, home, service }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client
    }

    async fn send(&self, message: Value) -> Value {
        self.client().await.request(message).await
    }

    async fn send_read_only(&self, message: Value) -> Value {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn read(&self, relative: &str) -> Option<String> {
        std::fs::read_to_string(self.path(relative)).ok()
    }

    fn exists(&self, relative: &str) -> bool {
        self.path(relative).exists()
    }

    fn set_age(&self, relative: &str, seconds_ago: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(self.path(relative)).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago)).unwrap();
    }

    async fn read_store(&self) -> Value {
        self.send(json!({"type": "you_should_know.read", "request_id": "r1"})).await
    }

    /// 目前 store 的版本(經協定讀)。
    async fn version(&self) -> String {
        self.read_store().await["version"].as_str().expect("有 version").to_owned()
    }

    async fn add(&self, sentence: &str, expected_version: &str) -> Value {
        self.send(json!({"type": "you_should_know.add_known", "request_id": "a1", "sentence": sentence, "expected_version": expected_version}))
            .await
    }

    async fn remove(&self, sentence: &str, expected_version: &str) -> Value {
        self.send(json!({"type": "you_should_know.remove_known", "request_id": "d1", "sentence": sentence, "expected_version": expected_version}))
            .await
    }

    async fn knew_it(&self, session: &str, line: &str, shown_at: Option<u64>, expected_version: &str) -> Value {
        let mut message = json!({"type": "you_should_know.knew_it", "request_id": "k1", "session_id": session, "kind": "offer", "line": line, "expected_version": expected_version});
        if let Some(shown_at) = shown_at {
            message["shown_at"] = json!(shown_at);
        }
        self.send(message).await
    }

    fn store_json(&self) -> Value {
        serde_json::from_str(&self.read(STORE).unwrap()).unwrap()
    }

    async fn restore(&self) -> Value {
        self.send(json!({"type": "you_should_know.restore", "request_id": "x1"})).await
    }

    fn known(&self) -> Vec<String> {
        let store: Value = serde_json::from_str(&self.read(STORE).unwrap()).unwrap();
        store["known"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_owned())
            .collect()
    }
}

// MARK: - 讀

#[tokio::test]
async fn read_reports_not_found_without_a_store() {
    let harness = Harness::start().await;

    let reply = harness.read_store().await;

    assert_eq!(reply["type"], "you_should_know.read.result", "{reply}");
    assert_eq!(reply["found"], false, "{reply}");
    assert!(reply.get("store").is_none() && reply.get("version").is_none(), "{reply}");
}

#[tokio::test]
async fn read_returns_the_newest_store_with_its_version() {
    let harness = Harness::start().await;
    harness.write(".claude/plugins/store/cc-plugin-you-should-know_old-111.json", r#"{"known":["舊的"]}"#);
    harness.write(STORE, r#"{"known":["新的"],"sessions":[]}"#);
    harness.write(".claude/plugins/store/other-plugin_x-222.json", r#"{"known":["別的 plugin"]}"#);
    harness.set_age(".claude/plugins/store/cc-plugin-you-should-know_old-111.json", 600);
    harness.set_age(".claude/plugins/store/other-plugin_x-222.json", 0);

    let reply = harness.read_store().await;

    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["store"], r#"{"known":["新的"],"sessions":[]}"#, "{reply}");
    assert_eq!(reply["path"], STORE, "{reply}");
    assert!(!reply["version"].as_str().unwrap().is_empty(), "{reply}");
    assert!(reply.get("unchanged").is_none_or(|unchanged| unchanged == false), "{reply}");
}

#[tokio::test]
async fn read_with_the_current_version_answers_unchanged_without_the_store() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);
    let version = harness.version().await;

    let reply = harness
        .send(json!({"type": "you_should_know.read", "request_id": "r2", "known_version": version}))
        .await;

    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["unchanged"], true, "{reply}");
    assert_eq!(reply["version"], version, "{reply}");
    assert!(reply.get("store").is_none(), "{reply}");
}

#[tokio::test]
async fn read_with_a_stale_version_returns_the_store_again() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);

    let reply = harness
        .send(json!({"type": "you_should_know.read", "request_id": "r2", "known_version": "stale"}))
        .await;

    assert_eq!(reply["store"], r#"{"known":[]}"#, "{reply}");
    assert!(reply.get("unchanged").is_none_or(|unchanged| unchanged == false), "{reply}");
}

#[tokio::test]
async fn read_rejects_a_store_that_is_not_a_json_object() {
    let harness = Harness::start().await;
    harness.write(STORE, "[1,2,3]");

    let reply = harness.read_store().await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "you_should_know_invalid_store", "{reply}");
}

// MARK: - 加入

#[tokio::test]
async fn adding_a_sentence_appends_it_to_known_and_keeps_everything_else() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["既有"],"sessions":[{"id":"s1"}],"typedPastInARow":3,"future":{"a":1}}"#);
    let version = harness.version().await;

    let reply = harness.add("新的一句", &version).await;

    assert_eq!(reply["type"], "you_should_know.add_known.result", "{reply}");
    assert_eq!(reply["changed"], true, "{reply}");
    let store: Value = serde_json::from_str(&harness.read(STORE).unwrap()).unwrap();
    assert_eq!(store["known"], json!(["既有", "新的一句"]));
    assert_eq!(store["sessions"], json!([{"id": "s1"}]));
    assert_eq!(store["typedPastInARow"], 3);
    assert_eq!(store["future"], json!({"a": 1}));
    assert_eq!(reply["version"], harness.version().await, "回的版本就是寫完後再讀到的版本");
    assert_ne!(reply["version"], version);
}

#[tokio::test]
async fn adding_creates_known_when_the_store_has_none() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"sessions":[]}"#);
    let version = harness.version().await;

    harness.add("第一句", &version).await;

    assert_eq!(harness.known(), vec!["第一句"]);
}

#[tokio::test]
async fn adding_against_a_stale_version_is_a_retryable_conflict_and_writes_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["a"]}"#);
    let version = harness.version().await;
    harness.write(STORE, r#"{"known":["a","plugin 剛加的"]}"#);

    let reply = harness.add("新的一句", &version).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "you_should_know_conflict", "{reply}");
    assert_eq!(harness.known(), vec!["a", "plugin 剛加的"]);
    assert!(!harness.exists(".purrdr/you-should-know"), "沒寫入就不留安裝紀錄");
}

#[tokio::test]
async fn adding_a_sentence_already_known_changes_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["Use Tabs"]}"#);
    let version = harness.version().await;

    let reply = harness.add("use tabs", &version).await;

    assert_eq!(reply["changed"], false, "{reply}");
    assert_eq!(reply["version"], version, "{reply}");
    assert_eq!(harness.read(STORE).unwrap(), r#"{"known":["Use Tabs"]}"#);
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn known_keeps_at_most_the_newest_fifty_sentences() {
    let harness = Harness::start().await;
    let existing: Vec<String> = (0..50).map(|index| format!("舊 {index}")).collect();
    harness.write(STORE, &json!({"known": existing}).to_string());
    let version = harness.version().await;

    harness.add("第 51 句", &version).await;

    let known = harness.known();
    assert_eq!(known.len(), 50);
    assert_eq!(known.first().unwrap(), "舊 1");
    assert_eq!(known.last().unwrap(), "第 51 句");
}

#[tokio::test]
async fn adding_without_a_store_says_not_found() {
    let harness = Harness::start().await;

    let reply = harness.add("句子", "whatever").await;

    assert_eq!(reply["code"], "you_should_know_not_found", "{reply}");
}

#[tokio::test]
async fn adding_an_empty_sentence_is_invalid() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);
    let version = harness.version().await;

    let reply = harness.add("   ", &version).await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
}

// MARK: - 移除

#[tokio::test]
async fn removing_a_sentence_takes_it_out_of_known() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["a","B","c"],"keep":true}"#);
    let version = harness.version().await;

    let reply = harness.remove("b", &version).await;

    assert_eq!(reply["type"], "you_should_know.remove_known.result", "{reply}");
    assert_eq!(reply["changed"], true, "{reply}");
    assert_eq!(harness.known(), vec!["a", "c"]);
    assert_eq!(reply["version"], harness.version().await);
}

#[tokio::test]
async fn removing_against_a_stale_version_is_a_retryable_conflict() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["a","b"]}"#);
    let version = harness.version().await;
    harness.write(STORE, r#"{"known":["a","b","c"]}"#);

    let reply = harness.remove("b", &version).await;

    assert_eq!(reply["code"], "you_should_know_conflict", "{reply}");
    assert_eq!(harness.known(), vec!["a", "b", "c"]);
}

#[tokio::test]
async fn removing_a_sentence_that_is_not_known_changes_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["a"]}"#);
    let version = harness.version().await;

    let reply = harness.remove("z", &version).await;

    assert_eq!(reply["changed"], false, "{reply}");
    assert_eq!(harness.read(STORE).unwrap(), r#"{"known":["a"]}"#);
}

// MARK: - 還原

#[tokio::test]
async fn restore_puts_back_the_exact_original_bytes_when_the_plugin_did_not_touch_the_store() {
    let harness = Harness::start().await;
    let original = "{ \"known\" : [ \"a\" ],\n   \"sessions\":[]   }\n";
    harness.write(STORE, original);
    let version = harness.version().await;
    harness.add("Purrdr 加的", &version).await;
    assert_ne!(harness.read(STORE).unwrap(), original);

    let reply = harness.restore().await;

    assert_eq!(reply["type"], "you_should_know.restore.result", "{reply}");
    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(harness.read(STORE).unwrap(), original);
    assert!(!harness.exists(".purrdr/you-should-know"), "還原後移除安裝紀錄");
}

#[tokio::test]
async fn restore_goes_back_to_the_bytes_before_the_first_write_after_several_writes() {
    let harness = Harness::start().await;
    let original = r#"{"known":["a"]}"#;
    harness.write(STORE, original);
    harness.add("一", &harness.version().await).await;
    harness.add("二", &harness.version().await).await;
    harness.remove("一", &harness.version().await).await;

    harness.restore().await;

    assert_eq!(harness.read(STORE).unwrap(), original);
}

#[tokio::test]
async fn restore_after_the_plugin_changed_the_store_only_removes_what_purrdr_added() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["使用者的"],"sessions":[]}"#);
    harness.add("Purrdr 加的", &harness.version().await).await;
    harness.write(STORE, r#"{"known":["使用者的","Purrdr 加的","plugin 後來加的"],"sessions":[{"id":"new"}]}"#);

    let reply = harness.restore().await;

    assert_eq!(reply["restored"], true, "{reply}");
    let store: Value = serde_json::from_str(&harness.read(STORE).unwrap()).unwrap();
    assert_eq!(store["known"], json!(["使用者的", "plugin 後來加的"]));
    assert_eq!(store["sessions"], json!([{"id": "new"}]));
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn a_sentence_that_was_already_known_is_not_removed_on_restore() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["原本就有"]}"#);
    harness.add("原本就有", &harness.version().await).await;
    harness.add("Purrdr 加的", &harness.version().await).await;
    harness.write(STORE, r#"{"known":["原本就有","Purrdr 加的","x"]}"#);

    harness.restore().await;

    assert_eq!(harness.known(), vec!["原本就有", "x"]);
}

#[tokio::test]
async fn restore_without_any_write_does_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);

    let reply = harness.restore().await;

    assert_eq!(reply["restored"], false, "{reply}");
    assert_eq!(harness.read(STORE).unwrap(), r#"{"known":[]}"#);
}

#[tokio::test]
async fn restore_respects_a_store_the_user_deleted() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);
    harness.add("句子", &harness.version().await).await;
    std::fs::remove_file(harness.path(STORE)).unwrap();

    let reply = harness.restore().await;

    assert_eq!(reply["restored"], true, "{reply}");
    assert!(!harness.exists(STORE), "使用者刪掉的不再建立");
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn the_install_journal_uses_the_app_format() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":[]}"#);
    harness.add("句子", &harness.version().await).await;

    let journal: Value = serde_json::from_str(&harness.read(JOURNAL).expect("有安裝紀錄")).unwrap();

    assert_eq!(journal["entries"][0]["path"], STORE);
    assert!(journal["entries"][0]["installedDigest"].as_str().is_some_and(|digest| digest.len() == 64));
    assert!(journal["entries"][0]["original"].is_string());
    let added: Value = serde_json::from_str(&harness.read(".purrdr/you-should-know/added-known.json").unwrap()).unwrap();
    assert_eq!(added, json!(["句子"]));
}

// MARK: - 唯讀裝置

#[tokio::test]
async fn read_only_devices_can_read_but_not_write_or_restore() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"known":["a"]}"#);
    let version = harness.version().await;

    let read = harness.send_read_only(json!({"type": "you_should_know.read", "request_id": "r"})).await;
    let add = harness
        .send_read_only(json!({"type": "you_should_know.add_known", "request_id": "a", "sentence": "x", "expected_version": version}))
        .await;
    let remove = harness
        .send_read_only(json!({"type": "you_should_know.remove_known", "request_id": "d", "sentence": "a", "expected_version": version}))
        .await;
    let restore = harness.send_read_only(json!({"type": "you_should_know.restore", "request_id": "x"})).await;
    let knew_it = harness
        .send_read_only(
            json!({"type": "you_should_know.knew_it", "request_id": "k", "session_id": "s1", "kind": "offer", "line": "x", "expected_version": version}),
        )
        .await;

    assert_eq!(read["type"], "you_should_know.read.result", "{read}");
    for reply in [add, remove, restore, knew_it] {
        assert_eq!(reply["code"], "read_only_device", "{reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), r#"{"known":["a"]}"#);
}

// MARK: - 「早就知道」(knew_it)

const OFFER_STORE: &str = r#"{"known":["舊的"],"typedPastInARow":3,"looksToSkip":2,"other":7,"sessions":[{"id":"s1","tag":"Heads up","view":{"kind":"offer","line":"Use tabs","explanation":"why","shownAt":1000}},{"id":"s2","view":{"kind":"offer","line":"別人的","shownAt":2000}}]}"#;

#[tokio::test]
async fn knew_it_removes_the_view_adds_the_line_and_zeroes_both_counters() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);

    let reply = harness.knew_it("s1", "Use tabs", Some(1000), &harness.version().await).await;

    assert_eq!(reply["type"], "you_should_know.knew_it.result", "{reply}");
    assert_eq!(reply["version"], harness.version().await);
    let store = harness.store_json();
    assert_eq!(store["known"], json!(["舊的", "Use tabs"]));
    assert_eq!(store["typedPastInARow"], 0);
    assert_eq!(store["looksToSkip"], 0);
    assert_eq!(store["other"], 7, "未知的鍵原樣保留");
    assert!(store["sessions"][0].get("view").is_none(), "{store}");
    assert_eq!(store["sessions"][0]["tag"], "Heads up");
    assert_eq!(store["sessions"][1]["view"]["line"], "別人的", "別的 session 不動");
}

#[tokio::test]
async fn knew_it_does_not_invent_counters_the_store_does_not_have() {
    let harness = Harness::start().await;
    harness.write(STORE, r#"{"sessions":[{"id":"s1","view":{"kind":"offer","line":"A"}}]}"#);

    let reply = harness.knew_it("s1", "A", None, &harness.version().await).await;

    assert_eq!(reply["type"], "you_should_know.knew_it.result", "{reply}");
    let store = harness.store_json();
    assert!(store.get("typedPastInARow").is_none() && store.get("looksToSkip").is_none(), "{store}");
    assert_eq!(store["known"], json!(["A"]));
}

#[tokio::test]
async fn knew_it_does_not_duplicate_a_line_that_is_already_known() {
    let harness = Harness::start().await;
    harness.write(
        STORE,
        r#"{"known":["use TABS"],"sessions":[{"id":"s1","view":{"kind":"offer","line":"Use tabs"}}]}"#,
    );

    harness.knew_it("s1", "Use tabs", None, &harness.version().await).await;

    let store = harness.store_json();
    assert_eq!(store["known"], json!(["use TABS"]));
    assert!(store["sessions"][0].get("view").is_none(), "view 仍要移除");
}

#[tokio::test]
async fn knew_it_against_a_stale_version_is_a_retryable_conflict_and_writes_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;
    harness.write(STORE, &OFFER_STORE.replace("\"other\":7", "\"other\":8"));

    let reply = harness.knew_it("s1", "Use tabs", Some(1000), &version).await;

    assert_eq!(reply["code"], "you_should_know_conflict", "{reply}");
    assert_eq!(harness.store_json()["other"], 8);
    assert!(harness.store_json()["sessions"][0].get("view").is_some());
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn knew_it_for_a_note_that_is_no_longer_the_one_shown_is_rejected_without_writing() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;

    let other_time = harness.knew_it("s1", "Use tabs", Some(999), &version).await;
    let other_line = harness.knew_it("s1", "Use spaces", Some(1000), &version).await;
    let other_session = harness.knew_it("nope", "Use tabs", Some(1000), &version).await;
    let other_kind = harness
        .send(json!({"type": "you_should_know.knew_it", "request_id": "k", "session_id": "s1", "kind": "explained", "line": "Use tabs", "shown_at": 1000, "expected_version": version}))
        .await;

    for reply in [other_time, other_line, other_session, other_kind] {
        assert_eq!(reply["code"], "you_should_know_note_changed", "{reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE);
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn knew_it_without_a_store_says_not_found() {
    let harness = Harness::start().await;

    let reply = harness.knew_it("s1", "x", None, "v").await;

    assert_eq!(reply["code"], "you_should_know_not_found", "{reply}");
}

#[tokio::test]
async fn restore_after_knew_it_puts_back_the_original_bytes_when_the_plugin_did_not_touch_the_store() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    harness.knew_it("s1", "Use tabs", Some(1000), &harness.version().await).await;

    let reply = harness.restore().await;

    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE, "view 與計數器也隨位元組換回");
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn restore_after_knew_it_and_a_plugin_change_only_removes_the_line_purrdr_added() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    harness.knew_it("s1", "Use tabs", Some(1000), &harness.version().await).await;
    harness.write(
        STORE,
        r#"{"known":["舊的","Use tabs","plugin 後來加的"],"typedPastInARow":1,"sessions":[{"id":"s3"}]}"#,
    );

    harness.restore().await;

    let store = harness.store_json();
    assert_eq!(store["known"], json!(["舊的", "plugin 後來加的"]));
    assert_eq!(store["typedPastInARow"], 1, "plugin 改過的其他內容不動");
    assert_eq!(store["sessions"], json!([{"id": "s3"}]));
}

#[tokio::test]
async fn restore_after_knew_it_keeps_a_line_that_was_already_known() {
    let harness = Harness::start().await;
    harness.write(
        STORE,
        r#"{"known":["Use tabs"],"sessions":[{"id":"s1","view":{"kind":"offer","line":"Use tabs"}}]}"#,
    );
    harness.knew_it("s1", "Use tabs", None, &harness.version().await).await;
    harness.write(STORE, r#"{"known":["Use tabs","x"],"sessions":[]}"#);

    harness.restore().await;

    assert_eq!(harness.known(), vec!["Use tabs", "x"]);
}

// MARK: - 「略過」(dismiss)與「深入了解」(learn_more)(raychiutw/purrdr.host#172)

impl Harness {
    async fn note_action(&self, action: &str, session: &str, kind: &str, line: &str, shown_at: Option<u64>, expected_version: &str) -> Value {
        let mut message = json!({"type": format!("you_should_know.{action}"), "request_id": "n1", "session_id": session, "kind": kind, "line": line, "expected_version": expected_version});
        if let Some(shown_at) = shown_at {
            message["shown_at"] = json!(shown_at);
        }
        self.send(message).await
    }

    async fn dismiss(&self, session: &str, line: &str, shown_at: Option<u64>, expected_version: &str) -> Value {
        self.note_action("dismiss", session, "offer", line, shown_at, expected_version).await
    }

    async fn learn_more(&self, session: &str, line: &str, shown_at: Option<u64>, expected_version: &str) -> Value {
        self.note_action("learn_more", session, "offer", line, shown_at, expected_version).await
    }
}

fn now_millis() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64
}

#[tokio::test]
async fn dismiss_only_removes_the_view_and_leaves_known_and_counters_alone() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);

    let reply = harness.dismiss("s1", "Use tabs", Some(1000), &harness.version().await).await;

    assert_eq!(reply["type"], "you_should_know.dismiss.result", "{reply}");
    assert_eq!(reply["version"], harness.version().await);
    let store = harness.store_json();
    assert!(store["sessions"][0].get("view").is_none(), "{store}");
    assert_eq!(store["sessions"][0]["tag"], "Heads up");
    assert_eq!(store["known"], json!(["舊的"]), "略過不加入 known");
    assert_eq!(store["typedPastInARow"], 3, "略過不動計數器");
    assert_eq!(store["looksToSkip"], 2);
    assert_eq!(store["other"], 7);
    assert_eq!(store["sessions"][1]["view"]["line"], "別人的", "別的 session 不動");
    assert_eq!(
        harness.read(".purrdr/you-should-know/added-known.json").unwrap(),
        "[]",
        "沒有句子被 Purrdr 加進 known"
    );
}

#[tokio::test]
async fn learn_more_swaps_the_offer_for_an_explained_view_and_leaves_known_and_counters_alone() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let before = now_millis();

    let reply = harness.learn_more("s1", "Use tabs", Some(1000), &harness.version().await).await;

    assert_eq!(reply["type"], "you_should_know.learn_more.result", "{reply}");
    assert_eq!(reply["version"], harness.version().await);
    let after = now_millis();
    let store = harness.store_json();
    let view = &store["sessions"][0]["view"];
    assert_eq!(view["kind"], "explained", "{store}");
    assert_eq!(view["line"], "Use tabs");
    assert_eq!(view["text"], "why", "explanation 成為 text");
    assert_eq!(view["iteration"], 1);
    assert!(view.get("explanation").is_none(), "{view}");
    let shown_at = view["shownAt"].as_u64().expect("shownAt 是毫秒");
    assert!((before..=after).contains(&shown_at), "shownAt 是現在:{shown_at} 不在 {before}..{after}");
    assert_eq!(store["sessions"][0]["tag"], "Heads up");
    assert_eq!(store["known"], json!(["舊的"]));
    assert_eq!(store["typedPastInARow"], 3);
    assert_eq!(store["looksToSkip"], 2);
    assert_eq!(store["sessions"][1]["view"]["line"], "別人的");
}

#[tokio::test]
async fn learn_more_needs_an_offer_that_carries_an_explanation() {
    let harness = Harness::start().await;
    let store = r#"{"sessions":[{"id":"none","view":{"kind":"offer","line":"A","shownAt":1}},{"id":"blank","view":{"kind":"offer","line":"B","explanation":"  \n","shownAt":2}},{"id":"done","view":{"kind":"explained","line":"C","text":"t","shownAt":3}}]}"#;
    harness.write(STORE, store);
    let version = harness.version().await;

    let none = harness.learn_more("none", "A", Some(1), &version).await;
    let blank = harness.learn_more("blank", "B", Some(2), &version).await;
    let explained = harness.note_action("learn_more", "done", "explained", "C", Some(3), &version).await;

    for reply in [none, blank, explained] {
        assert_eq!(reply["code"], "you_should_know_note_changed", "{reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), store);
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn dismiss_works_on_an_explained_view_too() {
    let harness = Harness::start().await;
    harness.write(
        STORE,
        r#"{"sessions":[{"id":"s1","view":{"kind":"explained","line":"C","text":"t","shownAt":3}}]}"#,
    );

    let reply = harness.note_action("dismiss", "s1", "explained", "C", Some(3), &harness.version().await).await;

    assert_eq!(reply["type"], "you_should_know.dismiss.result", "{reply}");
    assert!(harness.store_json()["sessions"][0].get("view").is_none());
}

#[tokio::test]
async fn dismiss_and_learn_more_against_a_stale_version_are_retryable_conflicts_and_write_nothing() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;
    let changed = OFFER_STORE.replace("\"other\":7", "\"other\":8");
    harness.write(STORE, &changed);

    let dismiss = harness.dismiss("s1", "Use tabs", Some(1000), &version).await;
    let learn_more = harness.learn_more("s1", "Use tabs", Some(1000), &version).await;

    for reply in [dismiss, learn_more] {
        assert_eq!(reply["code"], "you_should_know_conflict", "{reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), changed);
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn dismiss_and_learn_more_for_a_note_that_is_no_longer_the_one_shown_are_rejected_without_writing() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;

    for action in ["dismiss", "learn_more"] {
        let other_time = harness.note_action(action, "s1", "offer", "Use tabs", Some(999), &version).await;
        let other_line = harness.note_action(action, "s1", "offer", "Use spaces", Some(1000), &version).await;
        let other_session = harness.note_action(action, "nope", "offer", "Use tabs", Some(1000), &version).await;
        let other_kind = harness.note_action(action, "s1", "explained", "Use tabs", Some(1000), &version).await;
        for reply in [other_time, other_line, other_session, other_kind] {
            assert_eq!(reply["code"], "you_should_know_note_changed", "{action}: {reply}");
        }
    }
    assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE);
    assert!(!harness.exists(".purrdr/you-should-know"));
}

#[tokio::test]
async fn dismiss_and_learn_more_without_a_store_say_not_found() {
    let harness = Harness::start().await;

    let dismiss = harness.dismiss("s1", "x", None, "v").await;
    let learn_more = harness.learn_more("s1", "x", None, "v").await;

    for reply in [dismiss, learn_more] {
        assert_eq!(reply["code"], "you_should_know_not_found", "{reply}");
    }
}

#[tokio::test]
async fn dismiss_and_learn_more_with_a_blank_line_are_invalid_messages() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;

    let dismiss = harness.dismiss("s1", "  ", Some(1000), &version).await;
    let learn_more = harness.learn_more("s1", "", Some(1000), &version).await;

    for reply in [dismiss, learn_more] {
        assert_eq!(reply["code"], "invalid_message", "{reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE);
}

#[tokio::test]
async fn read_only_devices_cannot_dismiss_or_learn_more() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    let version = harness.version().await;

    for action in ["dismiss", "learn_more"] {
        let reply = harness
            .send_read_only(json!({"type": format!("you_should_know.{action}"), "request_id": "k", "session_id": "s1", "kind": "offer", "line": "Use tabs", "shown_at": 1000, "expected_version": version}))
            .await;
        assert_eq!(reply["code"], "read_only_device", "{action}: {reply}");
    }
    assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE);
}

#[tokio::test]
async fn restore_after_dismiss_or_learn_more_puts_back_the_original_bytes() {
    for action in ["dismiss", "learn_more"] {
        let harness = Harness::start().await;
        harness.write(STORE, OFFER_STORE);
        harness
            .note_action(action, "s1", "offer", "Use tabs", Some(1000), &harness.version().await)
            .await;
        assert_ne!(harness.read(STORE).unwrap(), OFFER_STORE, "{action} 有寫入");

        let reply = harness.restore().await;

        assert_eq!(reply["restored"], true, "{action}: {reply}");
        assert_eq!(harness.read(STORE).unwrap(), OFFER_STORE, "{action}");
        assert!(!harness.exists(".purrdr/you-should-know"));
    }
}

#[tokio::test]
async fn restore_after_dismiss_and_a_plugin_change_leaves_the_plugins_store_alone() {
    let harness = Harness::start().await;
    harness.write(STORE, OFFER_STORE);
    harness.dismiss("s1", "Use tabs", Some(1000), &harness.version().await).await;
    let plugin_version = r#"{"known":["舊的","plugin 加的"],"sessions":[{"id":"s3"}]}"#;
    harness.write(STORE, plugin_version);

    harness.restore().await;

    assert_eq!(harness.read(STORE).unwrap(), plugin_version, "略過沒有加過句子，plugin 改過的 store 不動");
    assert!(!harness.exists(".purrdr/you-should-know"));
}
