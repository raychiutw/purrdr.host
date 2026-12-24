//! 沒有 hook 時,主機讀 Pane 畫面判讀「需要你」並開 `agent_requests`(raychiutw/purrdr.host#346、purrdr.ios spec #1401)。
//!
//! 請求與 hook 來源同一個形狀(核准類是 `permission`、提問類是 `question`,多 `source: screen`),回答走既有的
//! `permission.answer`／`question.answer`。herdr 與畫面都是假的;判讀規則的案例在 `screen_prompt_cases.rs`,這裡驗流程:
//! blocked 開請求、回答前核對畫面才送鍵、能接文字的選項、送鍵期限、畫面變了收掉、有 hook 的 Pane 不重複送。
//!
//! **不靠牆鐘**:主機流程裡所有等待(settle、輪詢、確認、期限)都經 `ScreenPacing`,這裡換成 [`GatedPacing`]——
//! 每一種等待停在閘門上,測試明確放行;要確認「某件事沒發生」時,用流程結束的事件與 herdr 收到的請求當同步點,
//! 不等一段時間看有沒有訊息。

use crate::support;
use crate::support::HANG_LIMIT;
use crate::support::patient_herdr_requests;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::screen_requests::{Pacing, Pause, ScreenPacing};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_antigravity_question_service};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::watch;

const PANE: &str = "w1:pB";
const SESSION: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";
pub(crate) const CLAUDE_BASH: &str = "⏺ I'll run the forecast tests.\n\n────────────────────────────────────────────────────────────────────────────────\n Bash command\n\n   npm test -- --runInBand forecast\n   Run the forecast unit tests\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for npm test commands in /Users/demo/weather-app\n   3. No, and tell Claude what to do differently (esc)\n";
pub(crate) const CLAUDE_OTHER: &str = "────────────────────────────────────────────────────────────────────────────────\n Bash command\n\n   rm -rf build\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n";
const CLAUDE_ASK: &str = "────────────────────────────────────────────────────────────────────────────────\n ☐ Pet\n\n│ Which pet do you prefer?\n\n❯ 1. Cat\n  2. Dog\n  3. Fish\n  4. Type something.\n────────────────────────────────────────────────────────────────────────────────\n  5. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel\n";
pub(crate) const CLAUDE_MULTI: &str = "────────────────────────────────────────────────────────────────────────────────\n ←  ☐ Fruits  ✔ Submit  →\n\nWhich fruits do you want?\n\n❯ 1. [ ] Apple\n  2. [ ] Banana\n  3. [ ] Type something\n\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel\n";
const AGY_PERMISSION: &str = "\nRequesting permission for:\n   date -u\n\nRun this command?\n> 1. Yes, run command\n  2. No, cancel\n";
const SEPARATOR: &str = "────────────────────────────────────────────────────────────";

/// 判讀不出的提問:上方有一段歷史輸出,分隔線之後才是提問區塊(其中一行是會變的計時)。
fn unreadable_box(elapsed: &str) -> String {
    let history: String = (1..=12).map(|n| format!("● tool output line {n}\n")).collect();
    format!("{history}\n{SEPARATOR}\n? Pick a flavor\n\nflavor box line a\nflavor box line b\nElapsed {elapsed}\n> \n")
}

const AGY_RECORDING: &str = include_str!("../../../fixtures/antigravity-1.5.21/agy-a-single-select.txt");

/// 真實錄製的 Antigravity 畫面(before answer Dog / after answer Dog)。
fn recorded_screen(label_prefix: &str) -> String {
    let section = AGY_RECORDING.split("===== SCREEN: ").find(|s| s.starts_with(label_prefix)).unwrap();
    section.split_once('\n').unwrap().1.split("===== END =====").next().unwrap().to_owned()
}

const NOT_A_MENU: &str = "✻ Thinking about what to do next…\n\n> \n";

// MARK: - 逐步放行的等待

#[derive(Default, Clone)]
pub(crate) struct Gates {
    released: HashMap<Pause, u32>,
    waiting: HashMap<Pause, u32>,
    entered: HashMap<Pause, u32>,
    ended: u32,
}

/// 每一種等待停在閘門上,由測試放行;`waiting`／`detections_ended` 是明確的同步點。
#[derive(Clone)]
pub(crate) struct GatedPacing(Arc<watch::Sender<Gates>>);

impl Default for GatedPacing {
    fn default() -> Self {
        GatedPacing(Arc::new(watch::channel(Gates::default()).0))
    }
}

impl Pacing for GatedPacing {
    fn pause(&self, pause: Pause) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let gates = self.0.clone();
        Box::pin(async move {
            gates.send_modify(|state| {
                *state.waiting.entry(pause).or_default() += 1;
                *state.entered.entry(pause).or_default() += 1;
            });
            let mut changes = gates.subscribe();
            loop {
                let mut taken = false;
                gates.send_if_modified(|state| {
                    let permits = state.released.entry(pause).or_default();
                    if *permits > 0 {
                        *permits -= 1;
                        *state.waiting.entry(pause).or_default() -= 1;
                        taken = true;
                    }
                    taken
                });
                if taken {
                    return;
                }
                if changes.changed().await.is_err() {
                    return;
                }
            }
        })
    }

    fn detection_ended(&self, _pane_id: &str) {
        self.0.send_modify(|state| state.ended += 1);
    }
}

impl GatedPacing {
    pub(crate) fn release(&self, pause: Pause, times: u32) {
        self.0.send_modify(|state| *state.released.entry(pause).or_default() += times);
    }

    /// 流程停在這一種等待上(已經走到這一步)。
    pub(crate) async fn waiting(&self, pause: Pause) {
        let mut changes = self.0.subscribe();
        let reached = changes.wait_for(|state| state.waiting.get(&pause).copied().unwrap_or(0) > 0);
        // 逾時只在流程走不到這一步(測試失敗)時才用來讓測試紅燈,不是在斷言時間行為。
        tokio::time::timeout(HANG_LIMIT, reached)
            .await
            .unwrap_or_else(|_| panic!("流程沒有走到 {pause:?}"))
            .unwrap();
    }

    /// 流程已經第 `count` 次進入這一種等待(累計次數,不受放行與否影響,所以每一輪都是確定的同步點)。
    async fn entered(&self, pause: Pause, count: u32) {
        let mut changes = self.0.subscribe();
        tokio::time::timeout(HANG_LIMIT, changes.wait_for(|state| state.entered.get(&pause).copied().unwrap_or(0) >= count))
            .await
            .unwrap_or_else(|_| panic!("流程沒有第 {count} 次進入 {pause:?}"))
            .unwrap();
    }

    /// 判讀流程已經結束(開了請求並離開、或沒有請求要開)的次數至少是 `count`。
    async fn detections_ended(&self, count: u32) {
        let mut changes = self.0.subscribe();
        tokio::time::timeout(HANG_LIMIT, changes.wait_for(|state| state.ended >= count))
            .await
            .expect("判讀流程沒有結束")
            .unwrap();
    }
}

// MARK: - 假主機與裝置

struct Fixture {
    home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
    pacing: GatedPacing,
    agent: String,
}

pub(crate) fn options(pacing: &GatedPacing) -> ObserverOptions {
    ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        screen_pacing: ScreenPacing::new(pacing.clone()),
        ..ObserverOptions::default()
    }
}

pub(crate) fn pane_read(text: &str) -> Value {
    json!({"result": {"type": "pane_read", "read": {"text": text, "truncated": false}}})
}

fn snapshot(agent: &str, status: &str) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    let entry = snapshot["result"]["snapshot"]["agents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["pane_id"] == PANE)
        .unwrap();
    entry["agent"] = json!(agent);
    entry["agent_status"] = json!(status);
    entry["agent_session"] = json!({"source": "herdr:claude", "agent": agent, "kind": "id", "value": SESSION});
    snapshot
}

impl Fixture {
    async fn start(screen: &str) -> Fixture {
        Fixture::start_agent(screen, "claude").await
    }

    async fn start_agent(screen: &str, agent: &str) -> Fixture {
        let pacing = GatedPacing::default();
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start_delayed(vec![
            ("ping", recorded("ping.ndjson"), Duration::ZERO),
            ("session.snapshot", snapshot(agent, "working"), Duration::ZERO),
            ("events.subscribe", recorded("events.subscribe.started.ndjson"), Duration::ZERO),
            ("pane.send_keys", json!({"result": {"type": "ok"}}), Duration::ZERO),
            ("pane.send_text", json!({"result": {"type": "ok"}}), Duration::ZERO),
            ("pane.read", pane_read(screen), Duration::ZERO),
        ])
        .await;
        let service = start_antigravity_question_service(herdr.socket.clone(), home.path().to_owned(), options(&pacing), Duration::from_secs(10)).await;
        herdr
            .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
            .await;
        service.observer_subscribed().await;
        Fixture {
            home,
            herdr,
            service,
            pacing,
            agent: agent.to_owned(),
        }
    }

    /// herdr 回報狀態變了:快照與事件都換成這個狀態。
    fn report(&self, status: &str) {
        self.herdr.set_reply("session.snapshot", snapshot(&self.agent, status));
        self.herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": self.agent, "agent_status": status, "pane_id": PANE, "workspace_id": "w1"}}),
        );
    }

    /// 回報 blocked 並放行判讀前的等待,讓請求開出來。
    async fn block_and_detect(&self) {
        self.report("blocked");
        self.pacing.waiting(Pause::Settle).await;
        self.pacing.release(Pause::Settle, 1);
    }

    async fn device(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        let reply = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1", "kinds": ["permission", "question"]}))
            .await;
        assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
        client
    }

    /// 之後的 `pane.read` 依「已收到幾批按鍵(含文字)」回腳本裡對應的畫面。
    fn screens(&self, screens: &[&str]) {
        self.herdr.script_screens(screens.iter().map(|screen| (*screen).to_owned()).collect());
    }

    fn sent(&self) -> Vec<(String, Value)> {
        self.herdr
            .requests()
            .into_iter()
            .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
            .map(|request| {
                let params = &request["params"];
                (
                    request["method"].as_str().unwrap().to_owned(),
                    if params["keys"].is_null() {
                        params["text"].clone()
                    } else {
                        params["keys"].clone()
                    },
                )
            })
            .collect()
    }

    fn reads(&self) -> usize {
        self.herdr.methods().iter().filter(|method| *method == "pane.read").count()
    }

    /// 扮演 PermissionRequest hook(同一個 Pane):送出後不等回應。
    async fn hook_permission(&self) -> TcpStream {
        let token = std::fs::read_to_string(self.service.state_path.join("hook-token")).unwrap().trim().to_owned();
        let transcript = self.home.path().join(".claude/projects/-Users-demo-garden/session.jsonl");
        let body = json!({
            "event": "PermissionRequest", "session_id": SESSION, "transcript_path": transcript.to_string_lossy(),
            "cwd": "/Users/demo/garden", "pane_id": PANE, "tool_name": "Bash", "tool_input": {"command": "npm test"},
            "permission_suggestions": [],
        })
        .to_string();
        let mut stream = TcpStream::connect(self.service.local_addr()).await.unwrap();
        let request = format!(
            "POST /v1/hook/permission HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }
}

async fn next_of_type(client: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = client.receive_within(HANG_LIMIT).await;
        if message["type"] == wanted {
            return message;
        }
    }
}

async fn reply_to(client: &mut TestClient, request_id: &str) -> Value {
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["request_id"] == request_id {
            return reply;
        }
    }
}

fn request_id(opened: &Value) -> String {
    opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned()
}

/// 送出權限回答,等主機確認選單離開(放行確認的等待;畫面腳本在送完按鍵後換成下一個畫面)。
async fn answer_permission(fixture: &Fixture, client: &mut TestClient, id: &str, extra: Value) -> Value {
    let mut message = json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": id});
    message.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    client.send(message).await;
    fixture.pacing.waiting(Pause::Confirm).await;
    fixture.pacing.release(Pause::Confirm, 1);
    reply_to(client, "a1").await
}

/// 送出權限回答並一輪一輪放行「確認選單離開」的等待,直到收到結果或錯誤回應。
/// 畫面腳本跑完仍沒離開選單(實作不對)時,放行 `rounds` 輪後放行回答期限,回覆是 timed_out:
/// 讓失敗成為對回覆內容的斷言,而不是等不到回應的逾時。
async fn answer_permission_settled(fixture: &Fixture, client: &mut TestClient, id: &str, extra: Value, rounds: u32) -> Value {
    let mut message = json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": id});
    message.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    client.send(message).await;
    let mut seen = 0;
    loop {
        tokio::select! {
            reply = reply_to(client, "a1") => return reply,
            () = fixture.pacing.entered(Pause::Confirm, seen + 1) => {
                seen += 1;
                if seen > rounds {
                    fixture.pacing.release(Pause::AnswerDeadline, 1);
                } else {
                    fixture.pacing.release(Pause::Confirm, 1);
                }
            }
        }
    }
}

async fn answer_question(fixture: &Fixture, client: &mut TestClient, id: &str, action: &str, answers: Value) -> Value {
    client
        .send(json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": action, "answers": answers}))
        .await;
    fixture.pacing.waiting(Pause::Confirm).await;
    fixture.pacing.release(Pause::Confirm, 1);
    reply_to(client, "q1").await
}

// MARK: - 發現與形狀

#[tokio::test(flavor = "multi_thread")]
async fn welcome_declares_the_screen_requests_feature() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut client = TestClient::connect(&fixture.service).await;
    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;
    assert!(
        welcome["features"].as_array().unwrap().iter().any(|feature| feature == "screen_requests"),
        "{welcome}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_menu_without_hook_is_a_permission_request_from_the_screen() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;

    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "permission");
    assert_eq!(request["source"], "screen");
    assert_eq!(request["pane_id"], PANE);
    assert_eq!(request["permission"]["tool_name"], "Bash command");
    let options = request["permission"]["options"].as_array().unwrap();
    let semantics: Vec<&str> = options.iter().map(|option| option["semantic"].as_str().unwrap()).collect();
    assert_eq!(semantics, ["allow", "allow", "deny"]);
    assert_eq!(options[1]["persistent"], true);
    assert_eq!(options[2]["accepts_text"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_menu_is_a_question_request_and_an_unreadable_one_is_terminal_only() {
    let fixture = Fixture::start(CLAUDE_ASK).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let question = &opened["agent_request"]["question"];
    assert_eq!(opened["agent_request"]["kind"], "question");
    assert_eq!(opened["agent_request"]["source"], "screen");
    assert_eq!(question["questions"][0]["question"], "Which pet do you prefer?");
    assert_eq!(
        question["questions"][0]["options"],
        json!([{"label": "Cat"}, {"label": "Dog"}, {"label": "Fish"}])
    );
    assert_eq!(question["questions"][0]["allow_other"], true);
    assert_eq!(question["discuss_available"], false);
    assert_eq!(question["terminal_only"], Value::Null);

    // 判讀不出選單:讀三次(兩次重讀)才放棄,開 terminal_only 的空提問。
    let unreadable = Fixture::start(NOT_A_MENU).await;
    let mut device = unreadable.device().await;
    unreadable.report("blocked");
    unreadable.pacing.waiting(Pause::Settle).await;
    let before = unreadable.reads();
    unreadable.pacing.release(Pause::Settle, 1);
    unreadable.pacing.release(Pause::Redetect, 2);
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["question"]["terminal_only"], true);
    assert_eq!(opened["agent_request"]["question"]["questions"], json!([]));
    assert_eq!(unreadable.reads() - before, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_waits_for_its_own_question_flow_before_reading_the_screen() {
    let fixture = Fixture::start_agent(AGY_PERMISSION, "agy").await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;

    // 停在 Antigravity 自己的提問流程的寬限上:還沒讀過畫面。
    fixture.pacing.waiting(Pause::AntigravityGrace).await;
    let before = fixture.reads();
    fixture.pacing.release(Pause::AntigravityGrace, 1);

    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["permission"]["options"][0]["label"], "Yes, run command");
    assert!(fixture.reads() > before, "寬限結束後才讀畫面");
}

/// 判讀不出的提問開著,盯畫面時畫面變成 `next`;之後 herdr 才回報離開 blocked,回第一個 closed 的內容。
/// (請求若在盯畫面那一輪就收掉,原因是 answered_on_terminal;沒收掉就是離開 blocked 的 gone。)
async fn close_after_watching(opened_screen: &str, next: &str) -> Value {
    let fixture = Fixture::start_agent(opened_screen, "agy").await;
    let mut device = fixture.device().await;
    fixture.report("blocked");
    fixture.pacing.waiting(Pause::Settle).await;
    fixture.pacing.release(Pause::Settle, 1);
    fixture.pacing.waiting(Pause::AntigravityGrace).await;
    fixture.pacing.release(Pause::AntigravityGrace, 1);
    fixture.pacing.release(Pause::Redetect, 2);
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["question"]["terminal_only"], true, "要是判讀不出的提問:{opened}");

    fixture.herdr.set_reply("pane.read", pane_read(next));
    fixture.pacing.waiting(Pause::Watch).await;
    fixture.pacing.release(Pause::Watch, 1);
    fixture.pacing.entered(Pause::Watch, 2).await; // 這一輪判斷完了(已回到下一輪的等待)
    fixture.report("working");
    next_of_type(&mut device, "agent_request.closed").await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_request_closes_as_answered_on_terminal_when_the_question_block_vanishes() {
    let closed = close_after_watching(
        &unreadable_box("1s"),
        &format!(
            "{}\n> \n  auto · Gemini 4 Neon · medium\n",
            unreadable_box("1s").split(SEPARATOR).next().unwrap()
        ),
    )
    .await;
    assert_eq!(closed["outcome"], "answered_on_terminal", "歷史輸出還在、提問區塊不見了:{closed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_request_stays_open_when_only_the_timer_line_inside_the_block_changes() {
    let closed = close_after_watching(&unreadable_box("1s"), &unreadable_box("2s")).await;
    assert_eq!(closed["outcome"], "gone", "提問區塊還在,只有計時行在變:{closed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_request_stays_open_when_the_screen_reads_as_empty() {
    for empty in ["", "\n\n   \n"] {
        let closed = close_after_watching(&unreadable_box("1s"), empty).await;
        assert_eq!(closed["outcome"], "gone", "空畫面(重繪、清屏、換畫面)不算提問消失:{closed:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_antigravity_question_with_long_history_closes_when_answered_on_terminal() {
    // 真實錄製的畫面,選項的編號拿掉讓它判讀不出;上方有 12 行歷史輸出,答完後歷史仍在。
    let history: String = (1..=12).map(|n| format!("● tool output line {n}\n")).collect();
    let before = recorded_screen("before answer Dog");
    let unreadable: String = before
        .lines()
        .map(|line| match line.trim_start_matches(['>', ' ']).split_once(". ") {
            Some((number, label)) if number.len() == 1 && number.chars().all(|c| c.is_ascii_digit()) => format!("  {label}"),
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let after = recorded_screen("after answer Dog");
    let closed = close_after_watching(&format!("{history}{unreadable}"), &format!("{history}{after}")).await;
    assert_eq!(closed["outcome"], "answered_on_terminal", "{closed}");
}

// MARK: - Codex 0.178 回答框(purrdr.host#386)

const CODEX_FIXTURES: &str = include_str!("../../../fixtures/codex-0.178.0/codex-b-two-questions-write-in.txt");

fn codex_recorded(label: &str) -> String {
    let section = CODEX_FIXTURES
        .split("===== SCREEN: ")
        .find(|s| s.starts_with(&format!("{label} =====")))
        .unwrap();
    section.split_once('\n').unwrap().1.split("===== END =====").next().unwrap().to_owned()
}

/// Codex 的回答框開著(讀得出題目,不是 terminal_only),盯畫面時畫面變成 `next`;回第一個 closed 的內容。
async fn codex_close_after_watching(opened_screen: &str, next: &str) -> Value {
    let fixture = Fixture::start_agent(opened_screen, "codex").await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["question"]["terminal_only"], Value::Null, "回答框要判讀得出:{opened}");

    fixture.herdr.set_reply("pane.read", pane_read(next));
    fixture.pacing.waiting(Pause::Watch).await;
    fixture.pacing.release(Pause::Watch, 1);
    fixture.pacing.entered(Pause::Watch, 2).await;
    fixture.report("working");
    next_of_type(&mut device, "agent_request.closed").await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_answer_box_closes_as_answered_on_terminal_when_the_box_disappears() {
    let closed = codex_close_after_watching(&codex_recorded("two Q1 popup"), &codex_recorded("two after submit all")).await;
    assert_eq!(closed["outcome"], "answered_on_terminal", "{closed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_into_the_other_row_does_not_close_the_codex_answer_box_as_answered_on_terminal() {
    let closed = codex_close_after_watching(&codex_recorded("two Q1 popup"), &codex_recorded("two Q1 typed other")).await;
    assert_eq!(closed["outcome"], "gone", "還在打字、回答框還在,不算在終端機答掉:{closed}");
}

// MARK: - 去重

#[tokio::test(flavor = "multi_thread")]
async fn a_pane_with_a_hook_request_gets_no_screen_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.report("blocked");
    fixture.pacing.waiting(Pause::Settle).await;
    let before = fixture.reads();
    let _hook = fixture.hook_permission().await;
    let hook_request = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(hook_request["agent_request"]["source"], Value::Null, "hook 來源省略 source");

    fixture.pacing.release(Pause::Settle, 1);
    fixture.pacing.detections_ended(1).await;

    assert_eq!(fixture.reads(), before, "有 hook 的請求在等,不能再判讀畫面開請求");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_hook_request_replaces_the_screen_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let screen = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(screen["agent_request"]["source"], "screen");

    let _hook = fixture.hook_permission().await;

    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], screen["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pane_that_stopped_waiting_before_the_settle_ends_opens_nothing() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let _device = fixture.device().await;
    fixture.report("blocked");
    fixture.pacing.waiting(Pause::Settle).await;
    let before = fixture.reads();
    fixture.report("working");
    fixture.pacing.release(Pause::Settle, 1);
    fixture.pacing.detections_ended(1).await;

    assert_eq!(fixture.reads(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_blocked_closes_the_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let opened = next_of_type(&mut device, "agent_request.opened").await;

    fixture.report("working");

    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], opened["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_that_changes_by_itself_closes_the_request_and_opens_the_next_prompt() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let first = next_of_type(&mut device, "agent_request.opened").await;
    fixture.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));

    // 盯畫面輪詢一次:選單變了,請求以「在終端機答掉」結束。
    fixture.pacing.waiting(Pause::Watch).await;
    fixture.pacing.release(Pause::Watch, 1);
    // (關掉請求後,下一輪盯畫面才發現請求已結束、Pane 還在等 → 重新判讀。)
    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], first["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "answered_on_terminal");

    // Pane 還在等:再判讀一次,開下一個選單的請求。
    fixture.pacing.release(Pause::Watch, 1);
    fixture.pacing.waiting(Pause::Settle).await;
    fixture.pacing.release(Pause::Settle, 1);
    let second = next_of_type(&mut device, "agent_request.opened").await;
    assert!(
        second["agent_request"]["permission"]["tool_input_json"]
            .as_str()
            .unwrap()
            .contains("rm -rf build")
    );
}

// MARK: - 回答

#[tokio::test(flavor = "multi_thread")]
async fn allowing_once_sends_the_first_plain_allow_key_after_checking_the_screen() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    // 送過一批按鍵之後選單就離開。
    fixture.screens(&[CLAUDE_BASH, NOT_A_MENU]);

    let reply = answer_permission(&fixture, &mut device, &id, json!({"decision": "allow_once"})).await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    assert_eq!(reply["outcome"], "delivered");
    assert_eq!(fixture.sent(), vec![("pane.send_keys".to_owned(), json!(["1"]))]);
    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], id.as_str());
    assert_eq!(closed["outcome"], "answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn denying_with_a_note_selects_the_text_option_types_the_note_and_submits() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_BASH, CLAUDE_BASH, CLAUDE_BASH, NOT_A_MENU]);

    let reply = answer_permission(&fixture, &mut device, &id, json!({"decision": "deny", "message": "use pnpm instead"})).await;

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(reply["message_delivered"], true);
    assert_eq!(
        fixture.sent(),
        vec![
            ("pane.send_keys".to_owned(), json!(["3"])),
            ("pane.send_text".to_owned(), json!("use pnpm instead")),
            ("pane.send_keys".to_owned(), json!(["enter"])),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_deny_on_a_text_option_selects_it_and_submits_an_empty_answer() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_BASH, CLAUDE_BASH, NOT_A_MENU]);

    let reply = answer_permission(&fixture, &mut device, &id, json!({"decision": "deny"})).await;

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(reply["message_delivered"], Value::Null);
    assert_eq!(
        fixture.sent(),
        vec![("pane.send_keys".to_owned(), json!(["3"])), ("pane.send_keys".to_owned(), json!(["enter"]))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_that_accepts_text_types_the_message_and_submits() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_BASH, CLAUDE_BASH, CLAUDE_BASH, NOT_A_MENU]);

    let reply = answer_permission_settled(
        &fixture,
        &mut device,
        &id,
        json!({"decision": "claude_option", "option_index": 2, "message": "use pnpm instead"}),
        4,
    )
    .await;

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(reply["message_delivered"], true);
    assert_eq!(
        fixture.sent(),
        vec![
            ("pane.send_keys".to_owned(), json!(["3"])),
            ("pane.send_text".to_owned(), json!("use pnpm instead")),
            ("pane.send_keys".to_owned(), json!(["enter"])),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_that_does_not_accept_text_is_chosen_and_reports_the_message_undelivered() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_BASH, NOT_A_MENU]);

    let reply = answer_permission_settled(
        &fixture,
        &mut device,
        &id,
        json!({"decision": "claude_option", "option_index": 0, "message": "ignored"}),
        4,
    )
    .await;

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(reply["message_delivered"], false);
    assert_eq!(fixture.sent(), vec![("pane.send_keys".to_owned(), json!(["1"]))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_message_over_the_limit_or_with_control_characters_is_refused() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);

    let too_long = answer_permission_settled(
        &fixture,
        &mut device,
        &id,
        json!({"decision": "claude_option", "option_index": 2, "message": "x".repeat(2001)}),
        2,
    )
    .await;
    assert_eq!(too_long["code"], "invalid_message", "{too_long}");
    assert!(fixture.sent().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_message_with_control_characters_is_refused() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);

    let newline = answer_permission_settled(
        &fixture,
        &mut device,
        &id,
        json!({"decision": "claude_option", "option_index": 2, "message": "one\ntwo"}),
        2,
    )
    .await;
    assert_eq!(newline["code"], "invalid_message", "{newline}");
    assert!(fixture.sent().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_screen_refuses_the_answer_and_sends_nothing() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    // 畫面換成另一個選單(回答時不是請求當時的那一個)。
    fixture.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));

    device
        .send(json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": id, "decision": "allow_once"}))
        .await;
    // 送了鍵才會走到「確認選單離開」的等待;主機若守規矩,先回 pane_changed。兩者競速,走到 Confirm 就是送了鍵。
    let reply = tokio::select! {
        reply = reply_to(&mut device, "a1") => reply,
        () = fixture.pacing.waiting(Pause::Confirm) => panic!("畫面已變卻送了鍵: {:?}", fixture.sent()),
    };

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "pane_changed");
    assert!(fixture.sent().is_empty(), "畫面不同不能送任何按鍵");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_cannot_answer_a_screen_request() {
    for (screen, answer) in [
        (CLAUDE_BASH, json!({"type": "permission.answer", "decision": "allow_once"})),
        (
            CLAUDE_ASK,
            json!({"type": "question.answer", "action": "answer", "answers": [{"selected": ["Dog"]}]}),
        ),
    ] {
        let fixture = Fixture::start(screen).await;
        let mut device = fixture.device().await;
        fixture.block_and_detect().await;
        let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
        let read_only = fixture.service.pair_device("唯讀裝置", true);
        let mut watcher = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
        watcher
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;

        let mut message = answer;
        message["request_id"] = json!("a1");
        message["agent_request_id"] = json!(id);
        let rejected = watcher.request(message).await;

        assert_eq!(rejected["code"], "read_only_device", "{rejected}");
        assert!(fixture.sent().is_empty());
        let reply = device
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2", "kinds": ["permission", "question"]}))
            .await;
        assert_eq!(reply["pending"][0]["agent_request_id"], json!(id), "{reply}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_that_never_confirms_times_out_and_closes_the_request_unconfirmed() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);

    device
        .send(json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": id, "decision": "allow_once"}))
        .await;
    // 按鍵已送出、停在「確認選單離開」的等待上(畫面一直沒變):期限到。
    fixture.pacing.waiting(Pause::Confirm).await;
    fixture.pacing.release(Pause::AnswerDeadline, 1);
    let reply = reply_to(&mut device, "a1").await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    assert_eq!(reply["outcome"], "timed_out");
    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "unconfirmed");
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_the_wrong_message_kind_or_with_bad_text_are_refused_and_the_request_keeps_waiting() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);

    let wrong_kind = device
        .request(json!({"type": "question.answer", "request_id": "w1", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Yes"]}]}))
        .await;
    assert_eq!(wrong_kind["code"], "invalid_message", "{wrong_kind}");
    let newline = device
        .request(json!({"type": "permission.answer", "request_id": "w2", "agent_request_id": id, "decision": "deny", "message": "one\ntwo"}))
        .await;
    assert_eq!(newline["code"], "invalid_message", "{newline}");
    let missing = device
        .request(json!({"type": "permission.answer", "request_id": "w3", "agent_request_id": id, "decision": "claude_option"}))
        .await;
    assert_eq!(missing["code"], "invalid_message", "{missing}");

    assert!(fixture.sent().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_a_question_by_option_by_custom_text_or_by_cancelling() {
    // 選項:Dog 是第 2 個。
    let fixture = Fixture::start(CLAUDE_ASK).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_ASK, NOT_A_MENU]);
    let reply = answer_question(&fixture, &mut device, &id, "answer", json!([{"selected": ["Dog"]}])).await;
    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    assert_eq!(reply["outcome"], "adopted");
    assert_eq!(fixture.sent(), vec![("pane.send_keys".to_owned(), json!(["2"]))]);

    // 自訂文字:選「Type something.」(第 4 個),輸入文字,Enter。
    let fixture = Fixture::start(CLAUDE_ASK).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    fixture.screens(&[CLAUDE_ASK, CLAUDE_ASK, CLAUDE_ASK, NOT_A_MENU]);
    let reply = answer_question(&fixture, &mut device, &id, "answer", json!([{"text": "Hamster"}])).await;
    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(
        fixture.sent(),
        vec![
            ("pane.send_keys".to_owned(), json!(["4"])),
            ("pane.send_text".to_owned(), json!("Hamster")),
            ("pane.send_keys".to_owned(), json!(["enter"])),
        ]
    );

    // 取消是 Esc;先討論這種畫面做不到。
    let fixture = Fixture::start(CLAUDE_ASK).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let id = request_id(&next_of_type(&mut device, "agent_request.opened").await);
    let discuss = device
        .request(json!({"type": "question.answer", "request_id": "d1", "agent_request_id": id, "action": "discuss", "answers": []}))
        .await;
    assert_eq!(discuss["code"], "invalid_message", "{discuss}");
    fixture.screens(&[CLAUDE_ASK, NOT_A_MENU]);
    let reply = answer_question(&fixture, &mut device, &id, "cancel", json!([])).await;
    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(fixture.sent(), vec![("pane.send_keys".to_owned(), json!(["esc"]))]);
}

/// Claude Code 2.1.356 的自訂答案列是最後一列的「Type something else」(raychiutw/purrdr.host#464)。
#[tokio::test(flavor = "multi_thread")]
async fn a_type_something_else_row_takes_custom_text() {
    const SCREEN: &str = include_str!("../../../fixtures/claude-2.1.356/claude-a-single-select.txt");
    let fixture = Fixture::start(SCREEN).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["question"]["questions"][0]["allow_other"], true, "{opened}");
    let id = request_id(&opened);
    fixture.screens(&[SCREEN, SCREEN, SCREEN, NOT_A_MENU]);
    let reply = answer_question(&fixture, &mut device, &id, "answer", json!([{"text": "Purple"}])).await;
    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(
        fixture.sent(),
        vec![
            ("pane.send_keys".to_owned(), json!(["3"])),
            ("pane.send_text".to_owned(), json!("Purple")),
            ("pane.send_keys".to_owned(), json!(["enter"])),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multi_select_menu_can_only_be_answered_in_the_terminal() {
    let fixture = Fixture::start(CLAUDE_MULTI).await;
    let mut device = fixture.device().await;
    fixture.block_and_detect().await;
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["question"]["terminal_only"], true);
    let id = request_id(&opened);

    let reply = device
        .request(json!({"type": "question.answer", "request_id": "m1", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Apple"]}]}))
        .await;

    assert_eq!(reply["code"], "agent_request_terminal_only", "{reply}");
    assert!(fixture.sent().is_empty());
}

/// blocked 事件之後的判讀要讀到事件之後的狀態,不能沿用事件之前就開始的讀取(那份還是 working,請求就漏掉了)。
#[tokio::test]
async fn detection_does_not_use_a_read_started_before_the_event() {
    let _patient = patient_herdr_requests();
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device().await;
    let mut other = TestClient::connect(&fixture.service).await;
    other.request(json!({"type": "hello", "request_id": "h2", "protocol_version": 1})).await;
    let reads = fixture.herdr.count("session.snapshot");
    let older = fixture.herdr.hold_next("session.snapshot");
    other.send(json!({"type": "agents.list", "request_id": "older"})).await;
    fixture.herdr.wait_for_request("session.snapshot", reads + 1, "舊讀取沒有開始").await;

    fixture.block_and_detect().await;
    // 同一條連線走一個來回:放行後被喚醒的判讀先跑到要 snapshot 的那一步(current_thread 依序執行)。
    other.request(json!({"type": "hello", "request_id": "sync", "protocol_version": 1})).await;

    // 舊讀取回事件之前的狀態;之後判讀自己再讀一次(最多一個進行中、一個待跑,所以等舊的做完才發)。
    fixture.herdr.reply_once("session.snapshot", snapshot(&fixture.agent, "working"));
    older.release();

    fixture
        .herdr
        .wait_for_request("session.snapshot", reads + 2, "判讀沿用了事件之前開始的讀取")
        .await;
    next_of_type(&mut device, "agent_request.opened").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_antigravity_question_without_a_session_kind_is_read_from_the_transcript() {
    let fixture = Fixture::start_agent(AGY_PERMISSION, "agy").await;
    let transcript = fixture
        .home
        .path()
        .join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs/transcript.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let questions = json!([{"is_multi_select": false, "options": ["Tea", "Coffee"], "question": "Which drink?"}]).to_string();
    std::fs::write(
        &transcript,
        json!({"step_index": 15, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T08:00:01Z",
               "tool_calls": [{"name": "ask_question", "args": {"questions": questions}}]})
        .to_string()
            + "\n",
    )
    .unwrap();
    let mut device = fixture.device().await;
    let mut blocked = snapshot("agy", "blocked");
    for agent in blocked["result"]["snapshot"]["agents"].as_array_mut().unwrap() {
        if agent["pane_id"] == PANE {
            agent["agent_session"].as_object_mut().unwrap().remove("kind").unwrap();
        }
    }
    fixture.herdr.set_reply("session.snapshot", blocked);
    fixture
        .herdr
        .push_event(json!({"event": "pane.agent_status_changed", "data": {"agent": "agy", "agent_status": "blocked", "pane_id": PANE, "workspace_id": "w1"}}));

    let opened = next_of_type(&mut device, "agent_request.opened").await;

    assert_eq!(opened["agent_request"]["question"]["questions"][0]["question"], "Which drink?", "{opened}");
    assert_eq!(opened["agent_request"]["session_id"], SESSION);
}
