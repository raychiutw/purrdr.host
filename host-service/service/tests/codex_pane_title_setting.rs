//! Codex 標題帶 thread ID 的設定(raychiutw/purrdr.host#229、ADR-0028):`codex_pane_title.status`／`install`／`restore`。
//! 以真正的 WebSocket client 從協定這一端驗證，外部行為只看回應、隔離家目錄裡的 `config.toml` 與安裝紀錄。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CONFIG: &str = ".codex/config.toml";
const JOURNAL: &str = ".purrdr/codex-pane-title/journal.json";

struct Harness {
    _herdr: FakeHerdr,
    home: TempDir,
    codex_home: Option<TempDir>,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        Self::start_with(false).await
    }

    /// `CODEX_HOME` 指到家目錄以外的資料夾。
    async fn start_with_codex_home() -> Harness {
        Self::start_with(true).await
    }

    async fn start_with(custom_codex_home: bool) -> Harness {
        let home = tempfile::tempdir().unwrap();
        let codex_home = custom_codex_home.then(|| tempfile::tempdir().unwrap());
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            codex_home: codex_home.as_ref().map(|directory| directory.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
        Harness {
            _herdr: herdr,
            home,
            codex_home,
            service,
        }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    async fn send_read_only(&self, message: Value) -> Value {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client.request(message).await
    }

    async fn request(&self, action: &str) -> Value {
        self.send(json!({"type": format!("codex_pane_title.{action}"), "request_id": "r1"})).await
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    fn config_path(&self) -> PathBuf {
        match &self.codex_home {
            Some(directory) => directory.path().join("config.toml"),
            None => self.path(CONFIG),
        }
    }

    /// 寫 `config.toml`(必要時建立 Codex 設定資料夾)。
    fn write_config(&self, contents: &str) {
        let path = self.config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.config_path()).unwrap()
    }

    fn journal(&self) -> Option<Value> {
        std::fs::read_to_string(self.path(JOURNAL))
            .ok()
            .map(|text| serde_json::from_str(&text).unwrap())
    }

    /// 家目錄與 CODEX_HOME 底下所有檔案與資料夾(相對路徑)。
    fn tree(&self) -> Vec<String> {
        let mut entries = Vec::new();
        for root in std::iter::once(self.home.path()).chain(self.codex_home.iter().map(TempDir::path)) {
            if root.exists() {
                collect(root, root, &mut entries);
            }
        }
        entries.sort();
        entries
    }
}

fn collect(root: &std::path::Path, directory: &std::path::Path, entries: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        entries.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        if path.is_dir() {
            collect(root, &path, entries);
        }
    }
}

fn setting(state: &str, installed_by_purrdr: bool, path: &str) -> Value {
    json!({"state": state, "installed_by_purrdr": installed_by_purrdr, "path": path})
}

fn parse(text: &str) -> toml::Table {
    text.parse().unwrap_or_else(|error| panic!("不是合法 TOML:{error}\n{text}"))
}

fn title_items(text: &str) -> Vec<String> {
    parse(text)["tui"]["terminal_title"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_owned())
        .collect()
}

// MARK: - 狀態

#[tokio::test]
async fn status_reports_not_enabled_enabled_and_missing_codex() {
    let harness = Harness::start().await;
    let missing = harness.request("status").await;
    harness.write_config("");
    let empty = harness.request("status").await;
    harness.write_config("[tui]\nterminal_title = [\"project\", \"thread-id\"]\n");
    let enabled = harness.request("status").await;

    assert_eq!(
        missing,
        json!({"type": "codex_pane_title.status.result", "request_id": "r1", "setting": setting("codex_not_found", false, ".codex/config.toml")}),
        "{missing}"
    );
    assert_eq!(empty["setting"], setting("not_enabled", false, ".codex/config.toml"), "{empty}");
    assert_eq!(enabled["setting"], setting("enabled", false, ".codex/config.toml"), "{enabled}");
}

#[tokio::test]
async fn status_is_read_only_changes_nothing_and_reports_a_broken_config_as_unreadable() {
    let harness = Harness::start().await;
    harness.write_config("[tui\nterminal_title = oops");
    let before = harness.tree();

    let reply = harness.send_read_only(json!({"type": "codex_pane_title.status", "request_id": "r1"})).await;

    assert_eq!(reply["type"], "codex_pane_title.status.result", "{reply}");
    assert_eq!(reply["setting"]["state"], "config_unreadable", "{reply}");
    assert_eq!(harness.tree(), before);
    assert_eq!(harness.config(), "[tui\nterminal_title = oops");
}

#[tokio::test]
async fn status_treats_a_title_without_thread_id_in_other_shapes_as_not_enabled() {
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = [\"thread-id-like\", \"project\"]\n");

    let reply = harness.request("status").await;

    assert_eq!(reply["setting"]["state"], "not_enabled", "{reply}");
}

// MARK: - 安裝

#[tokio::test]
async fn install_appends_thread_id_and_keeps_comments_other_keys_and_order() {
    let harness = Harness::start().await;
    let original = "# 我的 Codex 設定\nmodel = \"gpt-5\" # 模型\n\n[tui]\n# 標題項目\nterminal_title = [\"project\", \"spinner\"] # 行尾註解\nnotifications = true\n\n[projects.\"/work\"]\ntrust_level = \"trusted\"\n";
    harness.write_config(original);

    let reply = harness.request("install").await;

    assert_eq!(
        reply,
        json!({"type": "codex_pane_title.install.result", "request_id": "r1", "setting": setting("enabled", true, ".codex/config.toml"), "restart_required": true}),
        "{reply}"
    );
    assert_eq!(
        harness.config(),
        original.replace("[\"project\", \"spinner\"]", "[\"project\", \"spinner\", \"thread-id\"]")
    );
    assert_eq!(
        harness.journal().unwrap(),
        json!({"version": 1, "entries": [{"agent": "codex", "before_state": "not_enabled"}]})
    );
}

#[tokio::test]
async fn install_into_a_multi_line_array_adds_one_line_and_keeps_the_comments() {
    let harness = Harness::start().await;
    let original = "[tui]\nterminal_title = [\n    \"spinner\", # 轉圈\n    \"project\" # 專案\n]\n";
    harness.write_config(original);

    harness.request("install").await;

    assert_eq!(
        harness.config(),
        "[tui]\nterminal_title = [\n    \"spinner\", # 轉圈\n    \"project\", # 專案\n    \"thread-id\",\n]\n"
    );
    assert_eq!(title_items(&harness.config()), ["spinner", "project", "thread-id"]);
}

#[tokio::test]
async fn install_into_an_empty_or_trailing_comma_array_still_parses_to_the_expected_items() {
    for (original, expected) in [
        ("[tui]\nterminal_title = []\n", vec!["thread-id"]),
        ("[tui]\nterminal_title = [\"project\",]\n", vec!["project", "thread-id"]),
        ("tui.terminal_title = [\"project\"]\n", vec!["project", "thread-id"]),
        ("tui = { terminal_title = [\"project\"] }\n", vec!["project", "thread-id"]),
    ] {
        let harness = Harness::start().await;
        harness.write_config(original);

        let reply = harness.request("install").await;

        assert_eq!(reply["type"], "codex_pane_title.install.result", "{original} => {reply}");
        assert_eq!(title_items(&harness.config()), expected, "{original}");
    }
}

#[tokio::test]
async fn without_a_terminal_title_key_install_writes_the_measured_default_plus_thread_id() {
    // 沒有鍵時 Codex 顯示「spinner、project」(實測 0.174.0):只寫 ["thread-id"] 會讓標題少掉使用者原本看到的項目。
    for (original, expected) in [
        ("", "[tui]\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\n"),
        (
            "model = \"x\"",
            "model = \"x\"\n\n[tui]\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\n",
        ),
        (
            "[tui] # 介面\nnotifications = true\n",
            "[tui] # 介面\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\nnotifications = true\n",
        ),
        (
            "[tui.model_availability_nux]\n\"gpt-6.1\" = 1\n",
            "[tui.model_availability_nux]\n\"gpt-6.1\" = 1\n\n[tui]\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\n",
        ),
    ] {
        let harness = Harness::start().await;
        harness.write_config(original);

        let reply = harness.request("install").await;

        assert_eq!(reply["type"], "codex_pane_title.install.result", "{original} => {reply}");
        assert_eq!(harness.config(), expected, "{original}");
    }
}

#[tokio::test]
async fn install_and_restore_keep_a_crlf_file_crlf() {
    for (original, installed) in [
        (
            "model = \"x\"\r\n[tui]\r\nterminal_title = [\"project\"]\r\n",
            "model = \"x\"\r\n[tui]\r\nterminal_title = [\"project\", \"thread-id\"]\r\n",
        ),
        (
            "model = \"x\"\r\n",
            "model = \"x\"\r\n\r\n[tui]\r\nterminal_title = [\"spinner\", \"project\", \"thread-id\"]\r\n",
        ),
        (
            "[tui]\r\nterminal_title = [\r\n  \"project\"\r\n]\r\n",
            "[tui]\r\nterminal_title = [\r\n  \"project\",\r\n  \"thread-id\",\r\n]\r\n",
        ),
    ] {
        let harness = Harness::start().await;
        harness.write_config(original);

        harness.request("install").await;

        assert_eq!(harness.config(), installed, "{original:?}");
        harness.request("restore").await;
        assert_eq!(parse(&harness.config()), {
            let mut expected = parse(original);
            if !expected.contains_key("tui") {
                expected.insert("tui".to_owned(), parse("terminal_title = [\"spinner\", \"project\"]").into());
            }
            expected
        });
    }
}

/// Windows 記事本可能存成帶 BOM 的 UTF-8;真 Codex(0.173.0,Windows 實測)照常讀這種檔案(#240)。
#[tokio::test]
async fn a_utf8_bom_config_is_read_like_codex_does_and_keeps_its_bom() {
    const BOM: &str = "\u{feff}";
    let original = format!("{BOM}# 中文註解\r\n[tui]\r\nterminal_title = [\"project\"]\r\n");
    let harness = Harness::start().await;
    harness.write_config(&format!("{BOM}[tui]\nterminal_title = [\"project\", \"thread-id\"]\n"));
    let enabled = harness.request("status").await;
    harness.write_config(&original);

    harness.request("install").await;
    let installed = harness.config();
    harness.request("restore").await;

    assert_eq!(enabled["setting"]["state"], "enabled", "{enabled}");
    assert_eq!(
        installed,
        format!("{BOM}# 中文註解\r\n[tui]\r\nterminal_title = [\"project\", \"thread-id\"]\r\n")
    );
    assert_eq!(harness.config(), original);
}

/// CP950(Big5)存的設定檔真 Codex 也讀不了(`configLoad`,Windows 實測);主機服務不猜編碼，原封不動(#240)。
#[tokio::test]
async fn a_cp950_config_is_unreadable_and_left_untouched() {
    let big5: &[u8] = b"# \xa4\xa4\xa4\xe5\n[tui]\nterminal_title = [\"project\"]\n";
    let harness = Harness::start().await;
    harness.write_config("");
    std::fs::write(harness.config_path(), big5).unwrap();

    let status = harness.request("status").await;
    let install = harness.request("install").await;

    assert_eq!(status["setting"]["state"], "config_unreadable", "{status}");
    assert_eq!(install["code"], "codex_pane_title_config_unsafe", "{install}");
    assert_eq!(std::fs::read(harness.config_path()).unwrap(), big5);
    assert!(harness.journal().is_none());
}

#[tokio::test]
async fn install_creates_config_toml_when_only_the_codex_folder_exists() {
    let harness = Harness::start().await;
    std::fs::create_dir_all(harness.path(".codex")).unwrap();

    let reply = harness.request("install").await;

    assert_eq!(reply["setting"]["state"], "enabled", "{reply}");
    assert_eq!(title_items(&harness.config()), ["spinner", "project", "thread-id"]);
}

#[tokio::test]
async fn installing_twice_changes_neither_the_config_nor_the_journal() {
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    harness.request("install").await;
    let config = harness.config();
    let journal = harness.journal();
    let modified = std::fs::metadata(harness.config_path()).unwrap().modified().unwrap();

    let second = harness.request("install").await;

    assert_eq!(second["setting"], setting("enabled", true, ".codex/config.toml"), "{second}");
    assert_eq!(harness.config(), config);
    assert_eq!(harness.journal(), journal);
    assert_eq!(
        std::fs::metadata(harness.config_path()).unwrap().modified().unwrap(),
        modified,
        "重複安裝不該重寫檔案"
    );
}

#[tokio::test]
async fn install_honors_codex_home_instead_of_the_default_folder() {
    let harness = Harness::start_with_codex_home().await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");

    let reply = harness.request("install").await;

    assert_eq!(title_items(&harness.config()), ["project", "thread-id"]);
    assert!(!harness.path(".codex").exists(), "不該動預設的 ~/.codex");
    assert!(reply["setting"]["path"].as_str().unwrap().ends_with("config.toml"), "{reply}");
    assert!(harness.journal().is_some());
}

#[tokio::test]
async fn install_fails_without_creating_anything_when_the_codex_folder_is_missing() {
    for harness in [Harness::start().await, Harness::start_with_codex_home().await] {
        if let Some(directory) = &harness.codex_home {
            std::fs::remove_dir_all(directory.path()).unwrap();
        }
        let before = harness.tree();

        let reply = harness.request("install").await;

        assert_eq!(reply["type"], "error", "{reply}");
        assert_eq!(reply["code"], "codex_pane_title_config_not_found", "{reply}");
        assert_eq!(harness.tree(), before, "不該建立任何東西");
        assert!(harness.journal().is_none());
    }
}

#[tokio::test]
async fn install_refuses_configs_it_cannot_change_safely_and_leaves_no_journal() {
    for original in [
        "[tui\nterminal_title = oops",
        "[tui]\nterminal_title = \"project\"\n",
        "tui = \"nope\"\n",
        "[tui]\nterminal_title = [\"project\", 3]\n",
        "tui.notifications = true\n",
        // 字串裡剛好有一行長得像表頭:插進去會改到字串，重新解析比對不符所以不寫。
        "note = '''\n[tui]\n'''\n",
    ] {
        let harness = Harness::start().await;
        harness.write_config(original);

        let reply = harness.request("install").await;

        assert_eq!(reply["type"], "error", "{original} => {reply}");
        assert_eq!(reply["code"], "codex_pane_title_config_unsafe", "{original} => {reply}");
        assert_eq!(harness.config(), original, "設定檔不該被動");
        assert!(harness.journal().is_none(), "失敗不留安裝紀錄:{original}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn install_in_a_read_only_codex_folder_is_permission_denied_without_a_journal() {
    use std::os::unix::fs::PermissionsExt;
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    let folder = harness.path(".codex");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let original = harness.config();

    let reply = harness.request("install").await;

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if reply["type"] != "error" {
        // 以 root 執行時唯讀目錄擋不住，這個情境無法重現。
        return;
    }
    assert_eq!(reply["code"], "codex_pane_title_permission_denied", "{reply}");
    assert_eq!(harness.config(), original);
    assert!(harness.journal().is_none());
    let message = reply["message"].as_str().unwrap();
    assert!(!message.contains(harness.home.path().to_str().unwrap()), "訊息不該含家目錄的真實路徑:{message}");
}

#[tokio::test]
async fn failure_messages_are_safe_summaries() {
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = \"\u{1b}[31mx\u{7}\"\n");

    let reply = harness.request("install").await;

    let message = reply["message"].as_str().unwrap();
    assert!(!message.chars().any(char::is_control), "{message:?}");
    assert!(!message.contains(harness.home.path().to_str().unwrap()), "{message}");
    assert!(message.chars().count() <= 401, "{message}");
}

#[tokio::test]
async fn install_when_the_user_already_has_thread_id_changes_nothing_and_records_it_as_theirs() {
    let harness = Harness::start().await;
    let original = "[tui]\nterminal_title = [\"thread-id\", \"project\"]\n";
    harness.write_config(original);

    let reply = harness.request("install").await;

    assert_eq!(reply["setting"], setting("enabled", false, ".codex/config.toml"), "{reply}");
    assert_eq!(harness.config(), original);
    assert_eq!(
        harness.journal().unwrap(),
        json!({"version": 1, "entries": [{"agent": "codex", "before_state": "enabled"}]})
    );
}

// MARK: - 還原

#[tokio::test]
async fn restore_removes_only_the_item_purrdr_added_and_clears_the_journal() {
    let harness = Harness::start().await;
    let original = "# 設定\n[tui]\nterminal_title = [\"project\", \"spinner\"] # 註解\nnotifications = true\n";
    harness.write_config(original);
    harness.request("install").await;

    let reply = harness.request("restore").await;

    assert_eq!(
        reply,
        json!({"type": "codex_pane_title.restore.result", "request_id": "r1", "restored": true, "setting": setting("not_enabled", false, ".codex/config.toml")}),
        "{reply}"
    );
    assert_eq!(harness.config(), original, "安裝再還原要與原檔逐字相同");
    assert!(harness.journal().is_none(), "紀錄清掉，空資料夾也不留");
    assert!(!harness.path(".purrdr/codex-pane-title").exists());
}

#[tokio::test]
async fn restore_round_trips_multi_line_and_single_item_arrays() {
    for original in [
        "[tui]\nterminal_title = [\n    \"spinner\", # 轉圈\n    \"project\" # 專案\n]\n",
        "[tui]\nterminal_title = [\"project\"]\n",
        "[tui]\nterminal_title = []\n",
        "[tui]\nterminal_title = [\"project\",]\n",
    ] {
        let harness = Harness::start().await;
        harness.write_config(original);
        harness.request("install").await;

        let reply = harness.request("restore").await;

        assert_eq!(reply["restored"], true, "{original} => {reply}");
        assert_eq!(parse(&harness.config()), parse(original), "{original}");
    }
}

#[tokio::test]
async fn restore_keeps_edits_the_user_made_after_the_install() {
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    harness.request("install").await;
    harness.write_config("# 後來加的\n[tui]\nterminal_title = [\"model\", \"project\", \"thread-id\"]\nnotifications = false\n");

    let reply = harness.request("restore").await;

    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(
        harness.config(),
        "# 後來加的\n[tui]\nterminal_title = [\"model\", \"project\"]\nnotifications = false\n"
    );
}

#[tokio::test]
async fn restore_removes_the_last_thread_id_when_the_user_also_has_one_earlier() {
    let harness = Harness::start().await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    harness.request("install").await;
    harness.write_config("[tui]\nterminal_title = [\"thread-id\", \"project\", \"thread-id\"]\n");

    let reply = harness.request("restore").await;

    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(harness.config(), "[tui]\nterminal_title = [\"thread-id\", \"project\"]\n");
}

#[tokio::test]
async fn restore_after_a_key_less_install_leaves_the_default_equivalent_title() {
    let harness = Harness::start().await;
    harness.write_config("model = \"x\"\n");
    harness.request("install").await;

    let reply = harness.request("restore").await;

    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(title_items(&harness.config()), ["spinner", "project"], "與沒有鍵時 Codex 的預設標題相同");
    assert_eq!(parse(&harness.config())["model"].as_str(), Some("x"));
}

#[tokio::test]
async fn restore_does_not_touch_a_thread_id_the_user_set_themselves() {
    let harness = Harness::start().await;
    let original = "[tui]\nterminal_title = [\"project\", \"thread-id\"]\n";
    harness.write_config(original);
    harness.request("install").await;

    let reply = harness.request("restore").await;

    assert_eq!(reply["restored"], false, "{reply}");
    assert_eq!(reply["reason"], "user_configured", "{reply}");
    assert_eq!(reply["setting"], setting("enabled", false, ".codex/config.toml"), "{reply}");
    assert_eq!(harness.config(), original);
    assert!(harness.journal().is_none(), "只清紀錄");
}

#[tokio::test]
async fn restore_without_a_record_or_after_the_user_removed_it_changes_no_file() {
    let harness = Harness::start().await;
    let original = "[tui]\nterminal_title = [\"project\", \"thread-id\"]\n";
    harness.write_config(original);

    let no_record = harness.request("restore").await;

    assert_eq!(
        (no_record["restored"].clone(), no_record["reason"].clone()),
        (json!(false), json!("not_installed_by_purrdr")),
        "{no_record}"
    );
    assert_eq!(harness.config(), original);

    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    harness.request("install").await;
    harness.write_config("[tui]\nterminal_title = [\"project\"]\n");
    let removed = harness.request("restore").await;

    assert_eq!(
        (removed["restored"].clone(), removed["reason"].clone()),
        (json!(false), json!("already_removed")),
        "{removed}"
    );
    assert_eq!(harness.config(), "[tui]\nterminal_title = [\"project\"]\n");
    assert!(harness.journal().is_none());
}

// MARK: - 權限與公告

#[tokio::test]
async fn read_only_device_cannot_install_or_restore_but_can_read_the_status() {
    let harness = Harness::start().await;
    let original = "[tui]\nterminal_title = [\"project\"]\n";
    harness.write_config(original);

    let install = harness.send_read_only(json!({"type": "codex_pane_title.install", "request_id": "r1"})).await;
    let restore = harness.send_read_only(json!({"type": "codex_pane_title.restore", "request_id": "r1"})).await;
    let status = harness.send_read_only(json!({"type": "codex_pane_title.status", "request_id": "r1"})).await;

    assert_eq!(install["code"], "read_only_device", "{install}");
    assert_eq!(restore["code"], "read_only_device", "{restore}");
    assert_eq!(status["type"], "codex_pane_title.status.result", "{status}");
    assert_eq!(harness.config(), original);
    assert!(harness.journal().is_none());
}

#[tokio::test]
async fn welcome_announces_the_codex_pane_title_feature() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("codex_pane_title")), "{welcome}");
}
