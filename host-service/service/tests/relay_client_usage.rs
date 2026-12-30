//! 以 client 讀取方案用量與 Context 用量。對面是行程內真的主機服務。
//!
//! 假的 claude 與 codex 就是這支測試執行檔本身(`fake-claude`／`fake-codex` 參數),所以不用 libtest(`harness = false`)。
//! 劇本是資料夾裡的 `scenario`:`signed-out` 沒有登入,`fails` 問不到,其他照常回答。

mod support;

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::{HostLogin, ReportedUsage, SessionUsage, SourceSession, Unavailable};
use purrdr_host_service::claude_cli::ClaudeCli;
use purrdr_host_service::codex_usage::CodexCli;
use purrdr_host_service::protocol::{AgentCapability, PlanUsagePeriod, PlanUsagePeriodKind};
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{AgentKind, Capability, Connection, Error, ModelGroup, OtherChat, PlanUsage, UsagePeriod};
use serde_json::{Value, json};
use support::memory_source::{MemorySource, session};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, TestClient, recorded};
use tempfile::TempDir;

const FAKE_CLAUDE: &str = "fake-claude";
const FAKE_CODEX: &str = "fake-codex";
const RESET: &str = "2090-01-02T03:04:05Z";
const SESSION: &str = "00000000-0000-0000-0000-000000000001";

// MARK: - 假的 Agent

fn answer_lines(directory: &str, answer: impl Fn(&str, &Value) -> Option<Value>) -> u8 {
    let directory = Path::new(directory);
    let scenario = std::fs::read_to_string(directory.join("scenario")).unwrap_or_default();
    let mut launches = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("launches")).unwrap();
    writeln!(launches, "launch").unwrap();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if let Some(reply) = answer(&scenario, &serde_json::from_str(&line).unwrap()) {
            writeln!(out, "{reply}").unwrap();
            out.flush().unwrap();
        }
    }
    0
}

fn claude_answer(scenario: &str, message: &Value) -> Option<Value> {
    let id = &message["request_id"];
    let response = match (message["request"]["subtype"].as_str()?, scenario) {
        ("initialize", _) => json!({"account": {"email": "me@example.com", "organization": "Garden", "subscriptionType": "max", "tokenSource": "claude.ai"}}),
        ("get_usage", "fails") => {
            return Some(json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": "usage endpoint failed"}}));
        }
        ("get_usage", _) => json!({"rate_limits_available": true, "rate_limits": {
            "five_hour": {"utilization": 42.5, "resets_at": RESET}, "seven_day": {"utilization": 12, "resets_at": null}}}),
        _ => return None,
    };
    Some(json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": response}}))
}

fn codex_answer(scenario: &str, message: &Value) -> Option<Value> {
    let id = &message["id"];
    match (message["method"].as_str()?, scenario) {
        ("initialize", _) => Some(json!({"id": id, "result": {"userAgent": "codex/0.1"}})),
        ("account/read", "signed-out") => Some(json!({"id": id, "result": {"account": null, "requiresOpenaiAuth": true}})),
        ("account/read", _) => {
            Some(json!({"id": id, "result": {"account": {"type": "chatgpt", "email": "me@example.com", "planType": "plus"}, "requiresOpenaiAuth": true}}))
        }
        ("account/rateLimits/read", "signed-out") => {
            Some(json!({"id": id, "error": {"code": -32600, "message": "authentication required to read rate limits"}}))
        }
        ("account/rateLimits/read", _) => Some(json!({"id": id, "result": {"rateLimits": {"primary": {"usedPercent": 70.0, "windowDurationMins": 43200}}}})),
        _ => None,
    }
}

// MARK: - 測試環境

struct Fixture {
    host: RelayHost,
    home: TempDir,
    agents: TempDir,
}

impl Fixture {
    async fn start(scenario: &str) -> Fixture {
        Fixture::start_with(scenario, std::env::current_exe().unwrap()).await
    }

    async fn start_with(scenario: &str, program: PathBuf) -> Fixture {
        Fixture::start_beside(scenario, program, &[]).await
    }

    async fn start_beside(scenario: &str, program: PathBuf, tools: &[&Arc<MemorySource>]) -> Fixture {
        let tools: Vec<_> = tools.iter().map(|tool| (*tool).clone()).collect();
        let (home, agents) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(agents.path().join("scenario"), scenario).unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let (home_path, folder) = (home.path().to_owned(), agents.path().to_string_lossy().into_owned());
        let host = RelayHost::start_with(herdr, move |config| HostServiceConfig {
            transcripts: TranscriptEnvironment {
                home: Some(home_path.clone()),
                ..TranscriptEnvironment::default()
            },
            claude_cli: ClaudeCli::at_path(program.clone(), vec![FAKE_CLAUDE.to_owned(), folder.clone()]),
            codex_cli: CodexCli::at_path(program.clone(), vec![FAKE_CODEX.to_owned(), folder.clone()]),
            agent_sources: tools.iter().map(|tool| tool.clone() as _).collect(),
            ..config
        })
        .await;
        Fixture { host, home, agents }
    }

    fn becomes(&self, scenario: &str) {
        std::fs::write(self.agents.path().join("scenario"), scenario).unwrap();
    }

    fn launches(&self) -> usize {
        std::fs::read_to_string(self.agents.path().join("launches")).unwrap_or_default().lines().count()
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.home.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    async fn turn_on_antigravity(&self) {
        let mut device = TestClient::connect(&self.host.service).await;
        device.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
        let installed = device.request(json!({"type": "antigravity_usage.install", "request_id": "i"})).await;
        assert_eq!(installed["wrapper_active"], true, "{installed}");
    }
}

fn kind(name: &str) -> AgentKind {
    AgentKind::from(name.to_owned())
}

async fn usage(connection: &Connection, agent: &str) -> Result<PlanUsage, Error> {
    within(connection.plan_usage(&kind(agent))).await
}

fn numbers(usage: &PlanUsage) -> Vec<(UsagePeriod, Option<ModelGroup>, f64, Option<&str>)> {
    let limits = usage.limits.iter();
    limits
        .map(|limit| (limit.period, limit.models, limit.used_percentage, limit.resets_at.as_deref()))
        .collect()
}

// MARK: - 測試

async fn the_plan_of_each_agent_is_read_with_whose_it_is(way: Way) {
    let fixture = Fixture::start("").await;
    let connection = fixture.host.connect_read_only(way).await;
    assert!(connection.supports(Capability::Usage));

    let claude = usage(&connection, "claude").await.unwrap();
    let codex = usage(&connection, "codex").await.unwrap();

    assert_eq!(
        numbers(&claude),
        [(UsagePeriod::FiveHours, None, 42.5, Some(RESET)), (UsagePeriod::Week, None, 12.0, None)]
    );
    assert_eq!(numbers(&codex), [(UsagePeriod::Month, None, 70.0, None)]);
    assert!(claude.read_at.is_some() && !claude.is_last_known);
    let account = claude.account.unwrap();
    assert_eq!((account.email.as_str(), account.workspace.as_deref()), ("me@example.com", Some("Garden")));
    assert!(!format!("{account:?}").contains("example.com"), "帳號不會跟著除錯訊息出去");
    assert_ne!(codex.account.unwrap(), account, "同一個 email 的另一個工作區是另一個方案");
}

async fn a_reading_is_kept_until_it_is_refreshed(way: Way) {
    let fixture = Fixture::start("").await;
    let connection = fixture.host.connect(way).await;
    let first = usage(&connection, "claude").await.unwrap();

    let again = usage(&connection, "claude").await.unwrap();
    assert_eq!((again.read_at, again.is_last_known), (first.read_at.clone(), false), "主機沒有重新查");
    assert_eq!(fixture.launches(), 1);

    within(connection.refresh_plan_usage(&kind("claude"))).await.unwrap();
    assert_eq!(fixture.launches(), 2);

    fixture.becomes("fails");
    let refreshed = within(connection.refresh_plan_usage(&kind("claude"))).await.unwrap();
    assert!(refreshed.is_last_known, "問不到,是上次的值");
    assert_eq!(refreshed.limits, first.limits);
}

async fn why_there_is_no_plan_usage_can_be_told_apart(way: Way) {
    let fixture = Fixture::start("signed-out").await;
    let connection = fixture.host.connect(way).await;
    assert_eq!(usage(&connection, "codex").await, Err(Error::AgentNotSignedIn));
    fixture.becomes("fails");
    assert_eq!(usage(&connection, "claude").await, Err(Error::UsageUnavailable));
    assert_eq!(usage(&connection, "grok").await, Err(Error::UsageUnsupported));

    let fixture = Fixture::start_with("", PathBuf::from("purrdr-test-no-such-agent")).await;
    let connection = fixture.host.connect(way).await;
    for agent in ["claude", "codex", "agy"] {
        assert_eq!(usage(&connection, agent).await, Err(Error::AgentNotInstalled), "{agent}");
    }
}

async fn antigravity_usage_follows_its_integration(way: Way) {
    let fixture = Fixture::start("").await;
    let connection = fixture.host.connect(way).await;
    fixture.write(".gemini/antigravity-cli/.keep", "");
    assert_eq!(usage(&connection, "agy").await, Err(Error::UsageNotEnabled));

    fixture.turn_on_antigravity().await;
    let unused = usage(&connection, "agy").await.unwrap();
    assert_eq!((unused.read_at, unused.limits.len()), (None, 0), "開了但還沒用過");

    let quota = json!({"gemini-5h": {"remaining_fraction": 0.75, "reset_time": RESET}, "3p-weekly": {"remaining_fraction": 0.5, "reset_time": RESET}});
    let saved = json!({"captured_at": 1_796_000_000, "status_line_input": {"model": {"id": "m"}, "quota": quota}});
    fixture.write(".purrdr/antigravity-usage/usage.json", &saved.to_string());
    let used = within(connection.refresh_plan_usage(&kind("agy"))).await.unwrap();
    assert_eq!(
        numbers(&used),
        [
            (UsagePeriod::FiveHours, Some(ModelGroup::Gemini), 25.0, Some(RESET)),
            (UsagePeriod::Week, Some(ModelGroup::ThirdParty), 50.0, Some(RESET)),
        ]
    );
    assert!(used.read_at.is_some() && !used.is_last_known);
    assert_eq!(used.account, None);

    fixture.write(".gemini/antigravity-cli/settings.json", "{}");
    assert!(usage(&connection, "agy").await.unwrap().is_last_known, "整合關了,留著的是舊的");
}

async fn the_context_of_a_chat_is_read_after_its_latest_reply(way: Way) {
    let fixture = Fixture::start("").await;
    let connection = fixture.host.connect_read_only(way).await;
    let chats = within(connection.chats()).await.unwrap();
    let record = format!(".claude/projects/-Users-demo-Projects-garden-journal/{SESSION}.jsonl");
    let mut found = Vec::new();
    fixture.write(&record, "{\"type\":\"user\"}\n");
    for chat in &chats {
        if let Ok(context) = within(connection.context_usage(chat)).await {
            found.push((chat, context));
        }
    }
    let [(chat, None)] = found[..] else { panic!("{found:?}") };

    let reply = |model: &str| {
        json!({"type": "assistant", "isSidechain": false, "uuid": "u1", "message": {"model": model, "role": "assistant",
            "content": [{"type": "text", "text": "好"}],
            "usage": {"input_tokens": 100, "cache_creation_input_tokens": 20, "cache_read_input_tokens": 300, "output_tokens": 50}}})
    };
    let before = SystemTime::now();
    fixture.write(&record, &format!("{}\n", reply("claude-haiku-4-5")));
    let context = within(connection.context_usage(chat)).await.unwrap().unwrap();
    assert_eq!((context.tokens, context.limit), (470, Some(200_000)));
    assert!(context.received_at >= before);

    fixture.write(&record, &format!("{}\n", reply("claude-future-9")));
    let context = within(connection.context_usage(chat)).await.unwrap().unwrap();
    assert_eq!((context.tokens, context.limit), (470, None), "不猜上限");
}

const TOOLS: [(&str, &str); 2] = [("seedling", "Seedling 2"), ("later-tool", "Later")];

fn chat_of(key: &str, agent: Option<&str>) -> SourceSession {
    SourceSession {
        agent: agent.map(str::to_owned),
        ..session(key)
    }
}

async fn beside(way: Way, tool: &Arc<MemorySource>) -> (Fixture, Connection, Vec<OtherChat>) {
    let fixture = Fixture::start_beside("", std::env::current_exe().unwrap(), &[tool]).await;
    let connection = fixture.host.connect_read_only_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    let chats = within(async {
        loop {
            match updates.next().await.expect("還連著") {
                Ok(listed) if !listed.chats.is_empty() => return listed.chats,
                _ => {}
            }
        }
    });
    let chats = chats.await;
    (fixture, connection, chats)
}

fn reported(email: &str, used: f64) -> ReportedUsage {
    let period = |kind, resets_at: &str| PlanUsagePeriod {
        kind,
        used_percentage: used,
        resets_at: Some(resets_at.to_owned()),
    };
    ReportedUsage {
        periods: vec![
            period(PlanUsagePeriodKind::FiveHour, "2020-01-01T00:00:00Z"),
            period(PlanUsagePeriodKind::Week, RESET),
        ],
        captured_at: "2026-12-30T00:00:00Z".to_owned(),
        email: Some(email.to_owned()),
        workspace: Some("Other garden".to_owned()),
        stale: false,
    }
}

async fn another_tools_chat_on_the_same_plan_shows_the_same_plan(way: Way) {
    for (id, name) in TOOLS {
        let tool = MemorySource::new(id, name, vec![chat_of("chat-1", Some("claude"))]);
        let (fixture, connection, chats) = beside(way, &tool).await;
        assert!(connection.supports(Capability::OtherUsage));
        let folder = fixture.home.path().join(".claude");
        std::fs::create_dir_all(&folder).unwrap();
        tool.use_plan(SessionUsage {
            host_login: Some(HostLogin::Folder(folder)),
            reported: Some(reported("me@example.com", 1.0)),
            may_change: false,
        });

        let of_chat = within(connection.other_plan_usage(&chats[0])).await.unwrap();

        assert_eq!(chats[0].kind, Some(kind("claude")));
        assert_eq!(of_chat, usage(&connection, "claude").await.unwrap(), "{id}");
        assert_eq!(fixture.launches(), 1, "同一份,主機只問一次");
        within(connection.refresh_other_plan_usage(&chats[0])).await.unwrap();
        assert_eq!(fixture.launches(), 2);
    }
}

async fn another_tools_chat_on_another_plan_shows_what_the_tool_says(way: Way) {
    for (id, name) in TOOLS {
        let tool = MemorySource::new(id, name, vec![chat_of("chat-1", Some("codex"))]);
        tool.use_plan(SessionUsage {
            reported: Some(ReportedUsage {
                stale: true,
                ..reported("you@example.com", 33.5)
            }),
            ..SessionUsage::default()
        });
        let (_fixture, connection, chats) = beside(way, &tool).await;

        let of_chat = within(connection.other_plan_usage(&chats[0])).await.unwrap();

        assert_eq!(numbers(&of_chat), [(UsagePeriod::Week, None, 33.5, Some(RESET))]);
        assert_eq!((of_chat.read_at.as_deref(), of_chat.is_last_known), (Some("2026-12-30T00:00:00Z"), true));
        let own = usage(&connection, "codex").await.unwrap();
        assert_ne!(of_chat.account.unwrap(), own.account.unwrap());
    }
}

async fn a_known_account_without_an_answer_is_not_called_unknown(way: Way) {
    let tool = MemorySource::new("seedling", "Seedling 2", vec![chat_of("chat-1", Some("claude"))]);
    tool.use_plan(SessionUsage {
        host_login: Some(HostLogin::Account {
            email: "you@example.com".to_owned(),
            id: "another-organization".to_owned(),
        }),
        ..SessionUsage::default()
    });
    let (_fixture, connection, chats) = beside(way, &tool).await;

    assert_eq!(within(connection.other_plan_usage(&chats[0])).await, Err(Error::UsageUnavailable));
}

async fn why_another_tools_chat_has_no_usage_can_be_told_apart(way: Way) {
    let mut mute = chat_of("chat-5", Some("claude"));
    mute.capabilities = vec![AgentCapability::Send];
    let sessions = vec![
        chat_of("chat-1", Some("claude")),
        chat_of("chat-2", Some("codex")),
        chat_of("chat-3", Some("agy")),
        chat_of("chat-4", None),
        mute,
    ];
    let tool = MemorySource::new("seedling", "Seedling 2", sessions);
    let (_fixture, connection, chats) = beside(way, &tool).await;
    let mut found = Vec::new();
    for chat in &chats {
        found.push((chat.name.as_deref().unwrap(), within(connection.other_plan_usage(chat)).await.map(|_| ())));
    }
    found.sort_by_key(|(name, _)| *name);
    let results: Vec<_> = found.into_iter().map(|(_, result)| result).collect();
    let (unknown, unsupported) = (Err(Error::UsageAccountUnknown), Err(Error::UsageUnsupported));
    assert_eq!(results, [unknown, unknown, unsupported, unsupported, unknown]);

    let chat = |key: &str| chats.iter().find(|chat| chat.name.as_deref() == Some(&format!("對話 {key}"))).unwrap();
    tool.fail_usage();
    for key in ["chat-1", "chat-2"] {
        assert_eq!(
            within(connection.other_plan_usage(chat(key))).await,
            Err(Error::UsageUnavailable),
            "工具沒有回答:{key}"
        );
    }
    let context = async |chat: &OtherChat| within(connection.other_context_usage(chat)).await.map(|found| found.map(|_| ()));
    assert_eq!(context(chat("chat-5")).await, Err(Error::ActionUnsupported));
    assert_eq!(context(chat("chat-1")).await, Err(Error::ConversationUnavailable), "還沒有對話內容");

    tool.unavailable(Unavailable::NotRunning);
    let gone = within(async {
        loop {
            let listed = connection.other_chats().await.unwrap();
            if let Some(chat) = listed.chats.into_iter().find(|chat| chat.abilities.is_empty()) {
                return chat;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    let gone = gone.await;
    assert_eq!(within(connection.other_plan_usage(&gone)).await, Err(Error::SourceUnavailable));
    assert_eq!(context(&gone).await, Err(Error::SourceUnavailable));
}

async fn the_context_of_another_tools_chat_is_what_the_host_says(way: Way) {
    for (id, name) in TOOLS {
        let tool = MemorySource::new(id, name, vec![session("chat-1")]);
        tool.say("conversation-chat-1", "user", "早");
        let (_fixture, connection, chats) = beside(way, &tool).await;
        let read = async || within(connection.other_context_usage(&chats[0])).await.unwrap();
        assert_eq!(read().await, None, "沒有數字不是零");

        let before = SystemTime::now();
        tool.fill_context(470, Some(200_000));
        let context = read().await.unwrap();
        assert_eq!((context.tokens, context.limit), (470, Some(200_000)));
        assert!(context.received_at >= before);
        tool.fill_context(480, None);
        let context = read().await.unwrap();
        assert_eq!((context.tokens, context.limit), (480, None));
    }
}

type Test = fn(Way) -> Pin<Box<dyn Future<Output = ()>>>;

fn tests() -> Vec<(String, Way, Test)> {
    let tests: Vec<(&str, Test)> = vec![
        ("the_plan_of_each_agent_is_read_with_whose_it_is", |way| {
            Box::pin(the_plan_of_each_agent_is_read_with_whose_it_is(way))
        }),
        ("a_reading_is_kept_until_it_is_refreshed", |way| {
            Box::pin(a_reading_is_kept_until_it_is_refreshed(way))
        }),
        ("why_there_is_no_plan_usage_can_be_told_apart", |way| {
            Box::pin(why_there_is_no_plan_usage_can_be_told_apart(way))
        }),
        ("antigravity_usage_follows_its_integration", |way| {
            Box::pin(antigravity_usage_follows_its_integration(way))
        }),
        ("the_context_of_a_chat_is_read_after_its_latest_reply", |way| {
            Box::pin(the_context_of_a_chat_is_read_after_its_latest_reply(way))
        }),
        ("another_tools_chat_on_the_same_plan_shows_the_same_plan", |way| {
            Box::pin(another_tools_chat_on_the_same_plan_shows_the_same_plan(way))
        }),
        ("another_tools_chat_on_another_plan_shows_what_the_tool_says", |way| {
            Box::pin(another_tools_chat_on_another_plan_shows_what_the_tool_says(way))
        }),
        ("a_known_account_without_an_answer_is_not_called_unknown", |way| {
            Box::pin(a_known_account_without_an_answer_is_not_called_unknown(way))
        }),
        ("why_another_tools_chat_has_no_usage_can_be_told_apart", |way| {
            Box::pin(why_another_tools_chat_has_no_usage_can_be_told_apart(way))
        }),
        ("the_context_of_another_tools_chat_is_what_the_host_says", |way| {
            Box::pin(the_context_of_another_tools_chat_is_what_the_host_says(way))
        }),
    ];
    let over = |way: Way| tests.iter().map(move |(name, test)| (format!("{way:?}::{name}"), way, *test));
    Way::ALL.iter().copied().flat_map(over).collect()
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some(FAKE_CLAUDE) => return std::process::ExitCode::from(answer_lines(&arguments[1], claude_answer)),
        Some(FAKE_CODEX) => return std::process::ExitCode::from(answer_lines(&arguments[1], codex_answer)),
        _ => {}
    }
    let filters: Vec<&String> = arguments.iter().filter(|argument| !argument.starts_with('-')).collect();
    let selected: Vec<(String, Way, Test)> = tests()
        .into_iter()
        .filter(|(name, ..)| filters.is_empty() || filters.iter().any(|filter| name.contains(filter.as_str())))
        .collect();
    println!("\nrunning {} tests", selected.len());
    let mut failures = Vec::new();
    for (name, way, test) in &selected {
        let outcome = std::panic::catch_unwind(|| {
            tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(test(*way));
        });
        println!("test {name} ... {}", if outcome.is_ok() { "ok" } else { "FAILED" });
        if outcome.is_err() {
            failures.push(name);
        }
    }
    println!("\ntest result: {} passed; {} failed", selected.len() - failures.len(), failures.len());
    if failures.is_empty() {
        std::process::ExitCode::SUCCESS
    } else {
        println!("failures: {failures:?}");
        std::process::ExitCode::FAILURE
    }
}
