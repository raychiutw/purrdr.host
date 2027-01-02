use std::path::Path;
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::install_support::push_backend::FakePushBackend;
use crate::support::fake_orca::{Answer, FakeOrca};
use crate::support::{HANG_LIMIT, TestClient, TestHostService, start_service_paired_with_orca, unique_socket};

const MUTED_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const PHONE_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";

const OLD_KEY: &str = "3333333333333333333333333333333333333333333333333333333333333333";
const UNKNOWN_KEY: &str = "4444444444444444444444444444444444444444444444444444444444444444";

struct Setup {
    orca: FakeOrca,
    backend: FakePushBackend,
    home: TempDir,
    service: TestHostService,
}

fn pair(home: &Path, device: &str, endpoint: &str, key: &str, options: &str) {
    let directory = home.join(".purrdr").join(format!("push-{device}"));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("pairing"), format!("purrdr-push 1\nendpoint={endpoint}\nkey={key}\n{options}")).unwrap();
}

async fn hello(service: &TestHostService, token: &str, accepts_sources: Option<bool>) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(token)).await;
    let mut hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true});
    if let Some(accepts) = accepts_sources {
        hello["accepts_agent_sources"] = json!(accepts);
    }
    assert_eq!(client.request(hello).await["type"], "welcome");
    client
}

impl Setup {
    async fn start(reminder_after: Duration, prepare: impl FnOnce(&FakeOrca)) -> Setup {
        let orca = FakeOrca::start().await;
        orca.open_chat("chat-a", "session-a");
        prepare(&orca);
        let backend = FakePushBackend::start();
        let home = tempfile::tempdir().unwrap();
        pair(home.path(), "a-muted", &backend.endpoint(), MUTED_KEY, "muted=session-a\nmuted=root-t\n");
        pair(home.path(), "b-phone", &backend.endpoint(), PHONE_KEY, "preview=1\n");
        pair(home.path(), "c-old", &backend.endpoint(), OLD_KEY, "");
        pair(home.path(), "d-unknown", &backend.endpoint(), UNKNOWN_KEY, "");
        let observer = ObserverOptions {
            reminder_after,
            screen_check_interval: Duration::from_millis(20),
            ..ObserverOptions::default()
        };
        let service = start_service_paired_with_orca(unique_socket(), &orca, Some(home.path().to_owned()), Some(observer)).await;
        let setup = Setup { orca, backend, home, service };
        let phone = setup.service.store().authenticate(&setup.service.device_token).unwrap().device_id;
        setup.service.store().set_push_device(&phone, Some("b-phone")).unwrap();
        setup.device("a-muted", Some(true)).await;
        setup.device("c-old", None).await;
        setup.reaches("可以使用", |list| list["agents"][0]["conversation"].is_string()).await;
        setup
    }

    fn home(&self) -> &Path {
        self.home.path()
    }

    async fn device(&self, push_device: &str, accepts_sources: Option<bool>) -> String {
        let issued = self.service.pair_device(push_device, false);
        self.service.store().set_push_device(&issued.device.device_id, Some(push_device)).unwrap();
        hello(&self.service, &issued.device_token, accepts_sources).await;
        issued.device_token
    }

    async fn keys(&self, count: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            if self.backend.received().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let received = self.backend.received();
        received.iter().map(|(_, body)| body["key"].as_str().unwrap().to_owned()).collect()
    }

    async fn reaches(&self, what: &str, condition: impl Fn(&Value) -> bool) {
        let mut client = hello(&self.service, &self.service.device_token, Some(true)).await;
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            if condition(&client.request(json!({"type": "agents.list", "request_id": "list"})).await) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("沒有變成{what}");
    }

    async fn becomes(&self, summary: Value, status: &str) {
        self.orca.change_summary("session-a", summary);
        self.reaches(status, |list| list["agents"][0]["status"] == status).await;
    }

    async fn pushes(&self, count: usize) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            if self.backend.received().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let received = self.backend.received();
        assert_eq!(received.len(), count, "{received:?}");
        received
            .into_iter()
            .map(|(_, mut body)| {
                assert_eq!(body["key"], PHONE_KEY, "靜音了這段對話的裝置收不到");
                body.as_object_mut().unwrap().retain(|field, _| field != "key" && field != "workSeconds");
                body
            })
            .collect()
    }
}

const LONG: Duration = Duration::from_secs(3600);

#[tokio::test]
async fn waiting_and_finishing_are_pushed_once_with_the_existing_shape_and_mutes() {
    let setup = Setup::start(LONG, |orca| orca.say("session-a", "assistant", "**都好了**")).await;

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    let blocked = json!({"workspace": "seed-list", "status": "blocked", "pane": "orca:chat-a", "tab": "claude", "preview": "都好了"});
    assert_eq!(setup.pushes(1).await, std::slice::from_ref(&blocked));

    setup.becomes(json!({"status": "a_status_from_the_future"}), "unknown").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    let done = json!({"workspace": "seed-list", "status": "done", "pane": "orca:chat-a", "tab": "claude", "preview": "都好了"});
    assert_eq!(setup.pushes(2).await, [blocked, done]);
}

/// Bot 的項目上有問題要回答,那段對話算「需要你」(raychiutw/purrdr.host#627)。
#[tokio::test]
async fn a_question_on_a_needs_you_item_is_pushed_once_as_waiting() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "idle"}), "idle").await;

    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;

    let pushes = setup.pushes(1).await;
    assert_eq!((&pushes[0]["status"], &pushes[0]["pane"]), (&json!("blocked"), &json!("orca:chat-a")));
}

/// Bot 在 chat-a 有一個要回答的項目問題。
const ITEM_HOME: &str = "00000000-0000-4000-8000-0000000000c1";

fn bot_chat(orca: &FakeOrca) {
    orca.add_bot("Rose", ITEM_HOME);
    orca.change_row("chat-a", json!({ "worktreeId": format!("folder:{ITEM_HOME}"), "workspace": ITEM_HOME }));
}

fn ask_on_item(orca: &FakeOrca) {
    let decisions = json!([{ "question": "Merge?", "replies": [{ "label": "Yes", "recommended": false }] }]);
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", decisions);
}

/// 主機重啟時原本就在等的項目問題,清單先送出、之後才讀到,也不是新變化:
/// 和對話裡的提問一樣,不再推播一次。
#[tokio::test]
async fn an_item_question_already_waiting_at_start_is_not_pushed_again() {
    let setup = Setup::start(LONG, |orca| {
        bot_chat(orca);
        ask_on_item(orca);
        orca.hold_replies("bots.items.owner.list");
    })
    .await;

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while setup.orca.requests("bots.items.owner.list").is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    setup.orca.release_held_replies();
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    tokio::time::sleep(Duration::from_millis(800)).await;

    assert!(setup.keys(0).await.is_empty());
}

/// 啟動後第一次讀項目失敗,下一次讀到的仍是原本就在等的,不推播。
#[tokio::test]
async fn a_failed_first_item_read_does_not_push_the_waiting_question_later() {
    let setup = Setup::start(LONG, |orca| {
        bot_chat(orca);
        ask_on_item(orca);
        orca.refuse_once("bots.items.owner.list");
    })
    .await;

    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    tokio::time::sleep(Duration::from_millis(800)).await;

    assert!(setup.keys(0).await.is_empty());
}

/// 項目提問開著、對話一直顯示「需要你」時,Agent 自己停下來等人仍要通知。
#[tokio::test]
async fn an_agent_that_starts_waiting_under_an_item_question_is_pushed() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    setup.pushes(1).await;

    setup.orca.change_summary("session-a", json!({"status": "attention"}));

    let pushed = setup.pushes(2).await;
    let statuses: Vec<&Value> = pushed.iter().map(|push| &push["status"]).collect();
    assert_eq!(statuses, [&json!("blocked"), &json!("blocked")]);
}

/// 同上,做完也要通知;之後收掉提問不再通知第二次。
#[tokio::test]
async fn a_turn_that_ends_under_an_item_question_is_pushed_once() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    setup.pushes(1).await;

    setup.orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));
    setup.pushes(2).await;
    setup.orca.comment_elsewhere("item-1", "Yes");
    setup.reaches("done", |list| list["agents"][0]["status"] == "done").await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let pushed = setup.pushes(2).await;
    let statuses: Vec<&Value> = pushed.iter().map(|push| &push["status"]).collect();
    assert_eq!(statuses, [&json!("blocked"), &json!("done")]);
}

/// Agent 的狀態一時讀不出來再回到原樣,不是新的「做完」。
#[tokio::test]
async fn an_unreadable_status_under_an_item_question_does_not_push_done_again() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    setup.pushes(1).await;
    setup.orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));
    setup.pushes(2).await;

    setup.orca.change_summary("session-a", json!({"status": "a_status_from_the_future"}));
    tokio::time::sleep(Duration::from_millis(500)).await;
    setup.orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(setup.keys(2).await.len(), 2);
}

/// 做完之後才出現、又在別處收掉的項目問題:不能把同一次「做完」再通知一次。
#[tokio::test]
async fn withdrawing_an_item_question_does_not_push_done_again() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    setup.pushes(1).await;
    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;
    setup.pushes(2).await;

    setup.orca.comment_elsewhere("item-1", "Yes");
    setup.reaches("done", |list| list["agents"][0]["status"] == "done").await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let pushed = setup.pushes(2).await;
    let statuses: Vec<&Value> = pushed.iter().map(|push| &push["status"]).collect();
    assert_eq!(statuses, [&json!("done"), &json!("blocked")]);
}

/// 項目問題不擋住 Agent 這一輪:做完時排隊的訊息照樣送出。
#[tokio::test]
async fn a_queued_message_is_sent_when_the_turn_ends_with_an_item_question_waiting() {
    let setup = Setup::start(LONG, bot_chat).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    let mut client = hello(&setup.service, &setup.service.device_token, Some(true)).await;
    let queue = json!({"type": "queue.add", "request_id": "queue", "pane_id": "orca:chat-a", "text": "跑測試", "expected_session": "session-a"});
    assert_eq!(client.request(queue).await["type"], "queue.add.result");
    ask_on_item(&setup.orca);
    setup.reaches("blocked", |list| list["agents"][0]["status"] == "blocked").await;

    setup.orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while setup.orca.actions().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(setup.orca.actions().len(), 1, "排隊的訊息沒有送出");
}

/// 只有安靜回覆的那一輪不通知;同一段對話之後需要使用者、或真的有話要說時照常通知。
#[tokio::test]
async fn a_turn_that_ends_with_nothing_to_say_is_not_pushed() {
    let setup = Setup::start(LONG, |orca| {
        orca.say("session-a", "assistant", "都好了");
        orca.say("session-a", "assistant", "NO_REPLY");
    })
    .await;

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    let blocked = json!({"workspace": "seed-list", "status": "blocked", "pane": "orca:chat-a", "tab": "claude"});
    assert_eq!(setup.pushes(1).await, std::slice::from_ref(&blocked));

    setup.orca.say("session-a", "assistant", "測試修好了");
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    let done = json!({"workspace": "seed-list", "status": "done", "pane": "orca:chat-a", "tab": "claude", "preview": "測試修好了"});
    assert_eq!(setup.pushes(2).await, [blocked, done]);
}

/// 開始這一輪的訊息;Orca 把回合的項目寫在它後面。回傳回合項目的識別。
fn begun_by(orca: &FakeOrca, state: &str, message: impl FnOnce(&FakeOrca)) -> String {
    message(orca);
    let turn = orca.items_written("session-a");
    let id = format!("legacy:claude:turn-{turn}");
    orca.write_item(
        "session-a",
        json!({"itemId": id, "revision": 1,
            "body": {"kind": "turn", "turnId": format!("turn-{turn}"), "state": state, "userItemId": format!("claude:{turn}")}}),
    );
    id
}

fn told_by(orca: &FakeOrca, id: &str, body: Value) {
    let mut body = body;
    body["kind"] = json!("message");
    body["role"] = json!("user");
    orca.write_item("session-a", json!({"itemId": id, "revision": 1, "body": body}));
}

fn mail(orca: &FakeOrca) {
    let from = json!({"kind": "agent", "senders": [{"name": "審查工人", "agent": "claude", "party": {"address": "worker_1"}}]});
    told_by(orca, "orca:mail", json!({"blocks": [{"type": "text", "text": "審查好了"}], "from": from}));
}

fn mentioned(orca: &FakeOrca) {
    let text = "You are responding in the shared group \"小組\" as \"Rose\". \n\n<quoted_room_history>\n[]\n</quoted_room_history>\n\n\
        Fern mentioned you with @Rose in its reply, asking you to take a turn.\n\nOriginal human instruction (room message x):\n問 Rose";
    told_by(orca, "orca:mentioned", json!({"blocks": [{"type": "text", "text": text}]}));
}

fn look_around(orca: &FakeOrca) {
    let text = "Look around: find what is waiting on your owner and suggest up to 3 next steps for their Suggestions list.\n\n\
        Orca started this background run. This run only reads.";
    told_by(orca, "orca:look-around", json!({"blocks": [{"type": "text", "text": text}]}));
}

fn background_update(orca: &FakeOrca) {
    let body = json!({"blocks": [{"type": "text", "text": "工作完成的回報"}], "memorySource": {"kind": "event", "name": "回報"}});
    told_by(orca, "orca:update", body);
}

/// Agent 之間的對話做完不通知,不論最後說了什麼。
#[tokio::test]
async fn a_turn_another_agent_started_is_not_pushed_when_it_finishes() {
    for (name, started) in [
        ("別的 Agent 寄來的信", mail as fn(&FakeOrca)),
        ("群組裡別的 Bot 點名", mentioned),
        ("Orca 自己開始的背景工作", look_around),
        ("背景回報", background_update),
    ] {
        let setup = Setup::start(LONG, |orca| {
            begun_by(orca, "completed", |orca| orca.say("session-a", "user", "請看一下"));
            begun_by(orca, "completed", started);
            orca.say("session-a", "assistant", "收到,已處理");
        })
        .await;

        setup.becomes(json!({"status": "working"}), "working").await;
        setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
        setup.becomes(json!({"status": "working"}), "working").await;
        setup.becomes(json!({"status": "attention"}), "blocked").await;

        let pushes = setup.pushes(1).await;
        assert_eq!(pushes[0]["status"], "blocked", "{name}:需要使用者時照常通知");
    }
}

fn during(orca: &FakeOrca, turn: &str, mut body: Value) {
    body["kind"] = json!("message");
    body["role"] = json!("user");
    let scope = json!({"kind": "turn", "turnItemId": turn});
    orca.write_item(
        "session-a",
        json!({"itemId": format!("orca:during-{turn}"), "revision": 1, "body": body, "turnScope": scope}),
    );
}

/// 使用者開始的那一輪做完要通知:途中收到信、別的 Agent 開始的一輪裡使用者說了話、做完後立刻有信進來都一樣。
#[tokio::test]
async fn a_turn_the_person_took_part_in_is_pushed_when_it_finishes() {
    let person = |orca: &FakeOrca| orca.say("session-a", "user", "請看一下");
    let mail_body = || json!({"blocks": [{"type": "text", "text": "審查好了"}], "from": {"kind": "agent", "senders": []}});
    let mail_midway = move |orca: &FakeOrca| {
        let turn = begun_by(orca, "completed", person);
        during(orca, &turn, mail_body());
    };
    let person_midway = move |orca: &FakeOrca| {
        let turn = begun_by(orca, "completed", mail);
        during(orca, &turn, json!({"blocks": [{"type": "text", "text": "先停一下"}]}));
    };
    let mail_right_after = move |orca: &FakeOrca| {
        begun_by(orca, "completed", person);
        begun_by(orca, "running", mail);
    };
    let a_long_turn = move |orca: &FakeOrca| {
        let turn = begun_by(orca, "completed", person);
        for number in 0..250 {
            orca.say("session-a", "assistant", &format!("第 {number} 步"));
        }
        during(orca, &turn, mail_body());
    };
    for (name, happens) in [
        ("途中收到信", &mail_midway as &dyn Fn(&FakeOrca)),
        ("途中使用者說話", &person_midway),
        ("做完後立刻有信進來", &mail_right_after),
        ("很長的一輪", &a_long_turn),
    ] {
        let setup = Setup::start(LONG, |orca| {
            happens(orca);
            orca.say("session-a", "assistant", "都好了");
        })
        .await;

        setup.becomes(json!({"status": "working"}), "working").await;
        setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;

        assert_eq!(setup.pushes(1).await[0]["status"], "done", "{name}");
    }
}

/// 主機完全沒裝 herdr(本檔的主機服務本來就是),Orca 的通知由主機服務直接送。
#[tokio::test]
async fn orca_notifications_are_sent_from_a_host_without_herdr() {
    let setup = Setup::start(LONG, |_| {}).await;
    let mut phone = hello(&setup.service, &setup.service.device_token, Some(true)).await;
    let status = phone
        .request(json!({"type": "push.status", "request_id": "status", "device_id": "b-phone"}))
        .await;
    assert_eq!(status["plugin_installed"], false, "{status}");
    assert_eq!(status["direct_push"], true, "{status}");

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;

    assert_eq!(setup.pushes(1).await[0]["status"], "blocked");
}

#[tokio::test]
async fn what_was_already_so_when_orca_connected_is_not_pushed_but_what_changed_while_away_is() {
    let mut setup = Setup::start(LONG, |orca| {
        orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}))
    })
    .await;
    setup.reaches("完成", |list| list["agents"][0]["status"] == "done").await;

    setup.orca.stop().await;
    setup.reaches("中斷", |list| list["agent_sources"][0]["state"] == "not_running").await;
    setup.orca.change_summary("session-a", json!({"status": "attention"}));
    setup.orca.listen().await;
    setup.reaches("需要你", |list| list["agents"][0]["status"] == "blocked").await;

    assert_eq!(setup.pushes(1).await[0]["status"], "blocked");
}

#[tokio::test]
async fn a_chat_that_keeps_waiting_is_reminded_once() {
    let setup = Setup::start(Duration::from_millis(100), |_| {}).await;

    setup.becomes(json!({"status": "attention"}), "blocked").await;

    let statuses: Vec<Value> = setup.pushes(2).await.into_iter().map(|body| body["status"].clone()).collect();
    assert_eq!(statuses, ["blocked", "reminder"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    setup.pushes(2).await;
}

#[tokio::test]
async fn a_terminal_agent_is_pushed_without_a_preview_and_honours_the_same_mutes() {
    let terminal = |list: &Value, status: &str| {
        let mut agents = list["agents"].as_array().unwrap().iter();
        agents.any(|agent| agent["pane_id"] == "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da" && agent["status"] == status)
    };
    let setup = Setup::start(LONG, |orca| {
        orca.open_terminal("5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc", "root-t")
    })
    .await;
    setup.reaches("工作中", |list| terminal(list, "working")).await;

    setup.orca.change_row("root-t", json!({"state": "waiting"}));
    setup.reaches("需要你", |list| terminal(list, "blocked")).await;

    assert_eq!(
        setup.pushes(1).await,
        [json!({"workspace": "seed-list", "status": "blocked", "pane": "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da", "tab": "codex"})]
    );
}

#[tokio::test]
async fn a_readable_terminal_agent_is_pushed_with_its_last_reply_when_the_device_wants_previews() {
    let pane_key = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
    let is = |list: &Value, status: &str| {
        let mut agents = list["agents"].as_array().unwrap().iter();
        agents.any(|agent| agent["pane_id"] == "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da" && agent["status"] == status)
    };
    let setup = Setup::start(LONG, |orca| {
        orca.open_terminal(pane_key, "root-t");
        orca.name_conversation(pane_key);
    })
    .await;
    setup.reaches("工作中", |list| is(list, "working")).await;
    setup.orca.say_in_terminal("root-t", "user", "請修好測試");
    setup.orca.say_in_terminal("root-t", "assistant", "測試修好了");

    setup.orca.change_row("root-t", json!({"state": "done"}));
    setup.reaches("完成", |list| is(list, "done")).await;

    assert_eq!(setup.pushes(1).await[0]["preview"], "測試修好了");
}

#[tokio::test]
async fn only_a_device_whose_app_knows_other_sources_is_pushed_and_the_latest_hello_decides() {
    let setup = Setup::start(LONG, |_| {}).await;
    let token = setup.device("d-unknown", None).await;

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    assert_eq!(setup.keys(1).await, [PHONE_KEY]);

    hello(&setup.service, &token, Some(true)).await;
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    assert_eq!(setup.keys(3).await, [PHONE_KEY, PHONE_KEY, UNKNOWN_KEY], "升級後連上一次就收得到");

    hello(&setup.service, &token, None).await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;
    assert_eq!(setup.keys(4).await, [PHONE_KEY, PHONE_KEY, UNKNOWN_KEY, PHONE_KEY]);
}

#[tokio::test]
async fn a_push_pairing_the_host_did_not_match_to_a_device_is_matched_when_its_mutes_are_synced() {
    let setup = Setup::start(LONG, |_| {}).await;
    let issued = setup.service.pair_device("平板", false);
    let mut client = hello(&setup.service, &issued.device_token, Some(true)).await;
    pair(setup.home(), "d-unknown", "https://push.example.test/v1/push", UNKNOWN_KEY, "");
    let synced = client
        .request(json!({"type": "push.update_muted", "request_id": "push", "device_id": "d-unknown", "muted": []}))
        .await;
    assert_eq!(synced["type"], "push.update_muted.result", "{synced}");
    pair(setup.home(), "d-unknown", &setup.backend.endpoint(), UNKNOWN_KEY, "");

    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "attention"}), "blocked").await;

    assert_eq!(setup.keys(2).await, [PHONE_KEY, UNKNOWN_KEY]);
}

#[tokio::test]
async fn a_queue_that_stops_is_pushed_once() {
    let setup = Setup::start(LONG, |orca| {
        orca.answer_actions(Some(Answer::Error(json!({"code": "internal_error", "message": "x"}))))
    })
    .await;
    setup.becomes(json!({"status": "working"}), "working").await;
    let mut client = hello(&setup.service, &setup.service.device_token, Some(true)).await;
    let queue = json!({"type": "queue.add", "request_id": "queue", "pane_id": "orca:chat-a", "text": "跑測試", "expected_session": "session-a"});
    assert_eq!(client.request(queue).await["type"], "queue.add.result");

    setup.orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));

    let mut pushed = setup.pushes(2).await;
    pushed.sort_by_key(|body| body["status"].to_string());
    assert_eq!(pushed[0]["status"], "done");
    assert_eq!(
        pushed[1],
        json!({"workspace": "seed-list", "status": "queue_paused", "pane": "orca:chat-a", "tab": "claude"})
    );
    setup.becomes(json!({"status": "working"}), "working").await;
    setup.becomes(json!({"status": "idle", "turnOutcome": "success"}), "done").await;
    assert_eq!(setup.keys(3).await.len(), 3, "已經暫停的佇列不再通知");
}
