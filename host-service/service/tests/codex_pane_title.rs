//! Pane 標題對應(raychiutw/purrdr.host#228、ADR-0028):herdr 在共用 daemon 下把別的 Pane 的 thread 報在這個 Pane 身上,
//! 主機服務改以 Pane 終端機標題裡的 thread ID 前綴對 daemon 已載入的 thread,更正 app 看到的 `agent_session`。
//! 切面:真正的 WebSocket client 連主機服務,herdr 是 `FakeHerdr`,daemon 是只回握手與已載入清單的小型假 server
//! (標題對應只列清單,不加入任何 thread;錄製重播要求固定的連線順序,不適用)。

use crate::support;

use std::path::Path;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::control_socket::{Listener, short_temp_dir};
use support::{FakeHerdr, TestClient, recorded, start_service_without_codex_requests};
use tokio_tungstenite::tungstenite::Message;

// 真 Codex 0.174.0 實測的格式:標題只剩 ID 前 29 字元加 `...`(ADR-0028)。
const FIRST: &str = "01a24b69-760e-7863-93f4-0a548ad51f52";
const SECOND: &str = "01a24b69-d658-78d0-9db1-72dfa61190e5";
const FIRST_TITLE: &str = "01a24b69-760e-7863-93f4-0a548...";
const SECOND_TITLE: &str = "01a24b69-d658-78d0-9db1-72dfa...";
const UNRELATED: &str = "01a24b6b-2fa5-7aaa-8bbb-111122223333";

/// 只回 `initialize` 與 `thread/loaded/list` 的 daemon;回傳收到的 method 清單。
/// `hung`:握手後不回任何請求(卡住的 daemon)。清單一頁一個,用 `nextCursor` 翻頁。
fn fake_daemon_with(socket: &Path, loaded: Vec<&'static str>, hung: bool) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = Listener::bind(socket);
    let methods = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = methods.clone();
    tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            let (seen, loaded) = (seen.clone(), loaded.clone());
            tokio::spawn(async move {
                let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(text))) = socket.next().await {
                    let message: Value = serde_json::from_str(&text).unwrap();
                    let Some(method) = message["method"].as_str() else { continue };
                    seen.lock().unwrap().push(method.to_owned());
                    if hung {
                        continue;
                    }
                    let result = match method {
                        "initialize" => json!({"userAgent": "fixture/0.174.0 (test)", "codexHome": "/tmp"}),
                        "thread/loaded/list" => {
                            let at: usize = message["params"]["cursor"].as_str().and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
                            let next = (at + 1 < loaded.len()).then(|| (at + 1).to_string());
                            json!({"data": loaded.get(at).into_iter().collect::<Vec<_>>(), "nextCursor": next})
                        }
                        _ => continue,
                    };
                    let _ = socket
                        .send(Message::Text(json!({"id": message["id"], "result": result}).to_string().into()))
                        .await;
                }
            });
        }
    });
    methods
}

fn codex(pane: &str, title: &str, reported: &str) -> Value {
    json!({"pane_id": pane, "workspace_id": "w1", "tab_id": "w1:t1", "agent": "codex", "agent_status": "idle",
           "terminal_title": title, "cwd": "/tmp/work",
           "agent_session": {"source": "herdr:codex", "agent": "codex", "kind": "id", "value": reported}})
}

struct Setup {
    _codex: tempfile::TempDir,
    _herdr: FakeHerdr,
    service: support::TestHostService,
    daemon_methods: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
}

async fn start(agents: Vec<Value>, loaded: Option<Vec<&'static str>>) -> Setup {
    start_with(agents, loaded, false).await
}

async fn start_with(agents: Vec<Value>, loaded: Option<Vec<&'static str>>, hung: bool) -> Setup {
    let codex = short_temp_dir();
    let daemon_methods = loaded.map(|loaded| fake_daemon_with(&codex.path().join("app-server-control/app-server-control.sock"), loaded, hung));
    let snapshot = json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}], "agents": agents.clone(), "panes": agents}}});
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
    let transcripts = TranscriptEnvironment {
        home: Some(codex.path().to_owned()),
        codex_home: Some(codex.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let service = start_service_without_codex_requests(herdr.socket.clone(), transcripts).await;
    Setup {
        _codex: codex,
        _herdr: herdr,
        service,
        daemon_methods,
    }
}

async fn agents_list(setup: &Setup) -> Value {
    agents_list_with(TestClient::connect(&setup.service).await).await
}

async fn agents_list_with(mut client: TestClient) -> Value {
    client
        .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    client.request(json!({"type": "agents.list", "request_id": "r1"})).await
}

/// `agents` 的項目欄位叫 `session`,`panes` 的叫 `agent_session`(protocol 原樣)。
fn session_of(reply: &Value, key: &str, pane: &str) -> Option<String> {
    let field = if key == "agents" { "session" } else { "agent_session" };
    reply[key].as_array()?.iter().find(|entry| entry["pane_id"] == pane)?[field]["value"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn the_app_sees_each_codex_pane_bound_to_its_own_thread_even_when_herdr_reports_the_wrong_one() {
    // 實測的錯誤:daemon 繼承 p1 的環境,herdr 把 p2 的 thread 報在 p1 身上。
    let setup = start(
        vec![codex("w1:p1", FIRST_TITLE, SECOND), codex("w1:p2", SECOND_TITLE, FIRST)],
        Some(vec![FIRST, SECOND, UNRELATED]),
    )
    .await;
    let reply = agents_list(&setup).await;
    for key in ["agents", "panes"] {
        assert_eq!(session_of(&reply, key, "w1:p1").as_deref(), Some(FIRST), "{key}: {reply}");
        assert_eq!(session_of(&reply, key, "w1:p2").as_deref(), Some(SECOND), "{key}: {reply}");
    }
}

#[tokio::test]
async fn a_codex_pane_herdr_reports_no_session_for_is_bound_from_its_title() {
    // Windows 實測(#261):daemon 繼承 p1 的環境,所有 SessionStart hook 都以 p1 回報;p2 一直沒有 session。
    let mut without_session = codex("w1:p2", SECOND_TITLE, FIRST);
    without_session.as_object_mut().unwrap().remove("agent_session");
    let setup = start(vec![codex("w1:p1", FIRST_TITLE, FIRST), without_session], Some(vec![FIRST, SECOND])).await;
    let reply = agents_list(&setup).await;
    for key in ["agents", "panes"] {
        assert_eq!(session_of(&reply, key, "w1:p1").as_deref(), Some(FIRST), "{key}: {reply}");
        assert_eq!(session_of(&reply, key, "w1:p2").as_deref(), Some(SECOND), "{key}: {reply}");
    }
}

#[tokio::test]
async fn panes_without_evidence_keep_herdrs_session_and_never_wake_the_daemon() {
    // 以 `--no-daemon` 跑的 Pane:標題沒有 thread ID,herdr 的值是對的;也不必去問 daemon。
    let setup = start(vec![codex("w1:p1", "codex", FIRST)], Some(vec![SECOND])).await;
    let reply = agents_list(&setup).await;
    assert_eq!(session_of(&reply, "agents", "w1:p1").as_deref(), Some(FIRST), "{reply}");
    // 快照回來時 daemon 的查詢已結束(查詢在快照回覆之前),不必再等。
    assert_eq!(setup.daemon_methods.as_ref().unwrap().lock().unwrap().as_slice(), &[] as &[String]);
}

#[tokio::test]
async fn without_a_daemon_herdrs_session_is_left_alone() {
    let setup = start(vec![codex("w1:p1", FIRST_TITLE, SECOND)], None).await;
    let reply = agents_list(&setup).await;
    assert_eq!(session_of(&reply, "agents", "w1:p1").as_deref(), Some(SECOND), "{reply}");
}

#[tokio::test]
async fn a_loaded_list_spread_over_several_pages_is_read_completely() {
    // 清單一頁一個:p2 的 thread 在第二頁。
    let setup = start(
        vec![codex("w1:p1", FIRST_TITLE, SECOND), codex("w1:p2", SECOND_TITLE, FIRST)],
        Some(vec![FIRST, SECOND]),
    )
    .await;
    let reply = agents_list(&setup).await;
    assert_eq!(session_of(&reply, "panes", "w1:p2").as_deref(), Some(SECOND), "{reply}");
}

/// 被卡住的 daemon 不會讓快照一直等,而且逾時過後不會讓下一次快照再問一輪。
/// 不斷言經過時間、不用暫停時鐘(#354):暫停時鐘遇到真的 socket I/O(假 herdr、假 daemon、橋接子行程)會在等 I/O 時被自動推進,
/// 量到的「經過時間」不是被測行為。這裡斷言的是結果與順序:快照回來了、帶的是 herdr 的值(daemon 沒回應、沒有證據),
/// 第一次真的問過 daemon、第二次沒有再問(daemon 收到的請求沒增加)。逾時值本身是產品常數 `CODEX_LOOKUP_TIMEOUT`(2 秒)。
#[tokio::test]
async fn a_hung_daemon_delays_the_snapshot_only_briefly_and_herdrs_value_is_kept() {
    let setup = start_with(vec![codex("w1:p1", FIRST_TITLE, SECOND)], Some(vec![FIRST]), true).await;
    let reply = agents_list(&setup).await;
    assert_eq!(session_of(&reply, "agents", "w1:p1").as_deref(), Some(SECOND), "{reply}");
    let asked = setup.daemon_methods.as_ref().unwrap().lock().unwrap().clone();
    assert_eq!(asked, vec!["initialize".to_owned()], "第一次有問 daemon,它握手後就卡住");

    // 剛逾時過的 daemon 不會讓下一次快照再問一輪。
    let again = agents_list(&setup).await;
    assert_eq!(session_of(&again, "agents", "w1:p1").as_deref(), Some(SECOND), "{again}");
    assert_eq!(setup.daemon_methods.as_ref().unwrap().lock().unwrap().clone(), asked, "第二次不該再問 daemon");
}
