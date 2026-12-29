//! 以 client 讀取與處理 You Should Know 註記。對面是行程內真的主機服務,herdr 是假的,外掛的檔案在暫存的家目錄。

use std::path::PathBuf;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Chat, Connection, Error, NoteAction};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

const SESSION: &str = "0b6f3a52-6d5b-4f0e-9a55-2f6f1c1d7e10";

/// 主機的家目錄。
struct Home(TempDir);

impl Home {
    fn store(&self) -> PathBuf {
        self.0.path().join(".claude/plugins/store/cc-plugin-you-should-know_market-abc.json")
    }

    fn holds(&self, store: &str) {
        std::fs::create_dir_all(self.store().parent().unwrap()).unwrap();
        std::fs::write(self.store(), store).unwrap();
    }

    fn shows(&self, view: Value) {
        self.holds(
            &json!({"known": ["舊的"], "looksToSkip": 2, "sessions": [{"id": "other", "x": 1}, {"id": SESSION, "tag": "Heads up", "view": view}]}).to_string(),
        );
    }

    fn content(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.store()).unwrap()).unwrap()
    }
}

async fn host() -> (RelayHost, Home) {
    let home = Home(tempfile::tempdir().unwrap());
    let herdr = herdr_with(&[]).await;
    let agent = |pane: &str, session: Value| json!({"pane_id": pane, "workspace_id": "w1", "tab_id": format!("{pane}-tab"), "agent": "claude", "agent_status": "idle", "agent_session": session});
    let agents = [
        agent("p1", json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": SESSION})),
        agent("p2", json!(null)),
    ];
    herdr.set_reply(
        "session.snapshot",
        json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {"workspaces": [{"workspace_id": "w1", "label": "garden"}], "agents": agents}}}),
    );
    let path = home.0.path().to_owned();
    let configure = move |config| HostServiceConfig {
        transcripts: TranscriptEnvironment {
            home: Some(path.clone()),
            ..TranscriptEnvironment::default()
        },
        ..config
    };
    (RelayHost::start_with(herdr, configure).await, home)
}

async fn chats(connection: &Connection) -> Vec<Chat> {
    within(connection.chats()).await.unwrap()
}

async fn a_note_is_read_and_having_none_is_not_an_error(way: Way) {
    let (host, home) = host().await;
    let connection = host.connect_read_only(way).await;
    let chats = chats(&connection).await;
    let note = async |chat: &Chat| within(connection.note(chat)).await;

    assert_eq!(note(&chats[0]).await, Ok(None), "沒有外掛的檔案");
    for nothing in ["{}", r#"{"sessions": "x"}"#] {
        home.holds(nothing);
        assert_eq!(note(&chats[0]).await, Ok(None), "{nothing}");
    }
    for view in [json!(null), json!({"kind": "later", "line": "x"}), json!({"kind": "offer", "line": ""})] {
        home.shows(view.clone());
        assert_eq!(note(&chats[0]).await, Ok(None), "{view}");
    }

    home.shows(json!({"kind": "offer", "line": "先\u{202e}備份", "explanation": "第一行\n第二行", "shownAt": 1700000000000_i64}));
    let offered = note(&chats[0]).await.unwrap().unwrap();
    assert_eq!((offered.text.as_str(), offered.label.as_deref()), ("先備份", Some("Heads up")));
    assert_eq!(offered.explanation.as_deref(), Some("第一行\n第二行"));
    assert_eq!((offered.is_explained, offered.can_learn_more), (false, true));
    assert_eq!(format!("{offered:?}"), "Note { .. }", "除錯輸出不帶內容");
    assert_eq!(note(&chats[1]).await, Ok(None), "不知道是哪個對話");

    home.shows(json!({"kind": "offer", "line": "先備份", "explanation": " "}));
    let bare = note(&chats[0]).await.unwrap().unwrap();
    assert_eq!((bare.explanation, bare.can_learn_more), (None, false));

    let before = home.content();
    assert_eq!(within(connection.handle_note(&offered, NoteAction::KnewIt)).await, Err(Error::ReadOnly));
    assert_eq!(within(connection.restore_notes()).await, Err(Error::ReadOnly));
    assert_eq!(home.content(), before);

    home.holds("壞了");
    assert_eq!(note(&chats[0]).await, Err(Error::NotesUnreadable));
}

async fn a_note_is_handled_without_touching_anything_else_and_can_be_restored(way: Way) {
    let (host, home) = host().await;
    let connection = host.connect(way).await;
    let chat = chats(&connection).await.remove(0);
    let view = json!({"kind": "offer", "line": "先備份", "explanation": "為什麼", "shownAt": 1700000000000_i64});
    home.shows(view.clone());
    let original = home.content();
    let offered = within(connection.note(&chat)).await.unwrap().unwrap();

    assert_eq!(within(connection.handle_note(&offered, NoteAction::LearnMore)).await, Ok(()));
    let explained = within(connection.note(&chat)).await.unwrap().unwrap();
    assert_eq!((explained.is_explained, explained.can_learn_more), (true, false));
    assert_eq!((explained.text.as_str(), explained.explanation.as_deref()), ("先備份", Some("為什麼")));

    assert_eq!(
        within(connection.handle_note(&offered, NoteAction::Dismiss)).await,
        Err(Error::NoteGone),
        "已經不是那一則"
    );
    assert_eq!(within(connection.handle_note(&explained, NoteAction::Dismiss)).await, Ok(()));
    assert_eq!(within(connection.note(&chat)).await, Ok(None));
    assert_eq!(
        (&home.content()["known"], &home.content()["sessions"][0]),
        (&json!(["舊的"]), &json!({"id": "other", "x": 1}))
    );

    assert_eq!(within(connection.restore_notes()).await, Ok(true));
    assert_eq!(home.content(), original);
    assert_eq!(within(connection.restore_notes()).await, Ok(false), "沒有東西可以復原");
}

async fn a_change_made_elsewhere_after_reading_is_kept(way: Way) {
    let (host, home) = host().await;
    let connection = host.connect(way).await;
    let chat = chats(&connection).await.remove(0);
    home.shows(json!({"kind": "offer", "line": "先備份", "shownAt": 1}));
    let note = within(connection.note(&chat)).await.unwrap().unwrap();

    let mut changed = home.content();
    changed["known"] = json!(["舊的", "別處加的"]);
    home.holds(&changed.to_string());
    assert_eq!(within(connection.handle_note(&note, NoteAction::KnewIt)).await, Ok(()));
    let store = home.content();
    assert_eq!(store["known"], json!(["舊的", "別處加的", "先備份"]));
    assert_eq!((&store["looksToSkip"], store["sessions"][1].get("view")), (&json!(0), None));

    home.shows(json!({"kind": "offer", "line": "換了一則", "shownAt": 2}));
    let before = home.content();
    assert_eq!(within(connection.handle_note(&note, NoteAction::KnewIt)).await, Err(Error::NoteGone));
    assert_eq!(home.content(), before);
}

crate::each_way! {
    a_note_is_read_and_having_none_is_not_an_error
    a_note_is_handled_without_touching_anything_else_and_can_be_restored
    a_change_made_elsewhere_after_reading_is_kept
}
