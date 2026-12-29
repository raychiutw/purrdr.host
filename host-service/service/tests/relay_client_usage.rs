//! 以 client 讀取方案用量與 Context 用量。對面是行程內真的主機服務。
//!
//! 假的 claude 與 codex 就是這支測試執行檔本身(`fake-claude`／`fake-codex` 參數),所以不用 libtest(`harness = false`)。
//! 劇本是資料夾裡的 `scenario`:`signed-out` 沒有登入,`fails` 問不到,其他照常回答。

mod support;

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::SystemTime;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::claude_cli::ClaudeCli;
use purrdr_host_service::codex_usage::CodexCli;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{AgentKind, Capability, Connection, Error, ModelGroup, PlanUsage, UsagePeriod};
use serde_json::{Value, json};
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
