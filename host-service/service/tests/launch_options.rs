//! 新增聊天可選的模型與推理強度(raychiutw/purrdr.host#413):agent.launch_options 的清單與預設,
//! 以及 agent.start 的 model、effort 欄位(值只收主機自己清單裡的,旗標由主機產生)。

use crate::support;
#[cfg(unix)]
use crate::support::HANG_LIMIT;

#[cfg(unix)]
use std::path::Path;

use purrdr_host_service::antigravity_models::AntigravityModels;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_launch_sources};
use tempfile::TempDir;

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1, "app_version": "0.58.0"})
}

fn claude_model(id: &str, name: &str, efforts: &[&str], default_effort: &str) -> Value {
    json!({
        "id": id, "name": name, "section": "main",
        "thinking": {"type": "effort", "effort_options": efforts.iter().map(|effort| {
            let mut option = json!({"id": effort, "name": effort.to_uppercase()});
            if *effort == "medium" {
                option["badge"] = json!({"message": "Recommended", "variant": "neutral"});
            }
            option
        }).collect::<Vec<_>>()},
        "runtime": {"default_effort": default_effort},
    })
}

/// 家目錄:Claude 模型目錄快取(Opus 五級、Sonnet 四級、Haiku 沒有推理強度、一個不合格的 id)與使用者設定。
pub(crate) fn claude_home(settings: &Value) -> TempDir {
    let home = TempDir::new().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(claude.join("cache").join("model-catalog")).unwrap();
    let catalog = json!({"version": 1, "catalog": {"config": {
        "models": [
            claude_model("claude-opus-5-5", "Opus 5.5", &["low", "medium", "high", "xhigh", "max"], "medium"),
            claude_model("claude-sonnet-5-5", "Sonnet 5.5", &["low", "medium", "high"], "medium"),
            claude_model("claude-haiku-4-5-20251001", "Haiku 4.5", &[], ""),
            claude_model("bad id with spaces", "Bad", &["low"], "low"),
            claude_model("--dangerously-skip-permissions", "Flag", &["low"], "low"),
        ],
        "provider_alias_targets": {"opus": {"default": "claude-opus-5-5"}},
    }}});
    std::fs::write(claude.join("cache").join("model-catalog").join("abc-cc.json"), catalog.to_string()).unwrap();
    std::fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
    home
}

fn codex_home(config: &str) -> TempDir {
    let home = TempDir::new().unwrap();
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    let model = |slug: &str, name: &str, visibility: &str, priority: i64, efforts: &[&str]| {
        json!({"slug": slug, "display_name": name, "visibility": visibility, "priority": priority, "default_reasoning_level": "medium",
               "supported_reasoning_levels": efforts.iter().map(|effort| json!({"effort": effort, "description": "long text"})).collect::<Vec<_>>()})
    };
    let cache = json!({"models": [
        model("gpt-5.6-luna", "GPT-5.6-Luna", "list", 4, &["low", "medium", "high"]),
        model("gpt-6-luna", "GPT-6-Luna", "list", 2, &["low", "medium", "high", "max"]),
        model("gpt-reserve", "Hidden", "hide", 1, &["low"]),
    ]});
    std::fs::write(codex.join("models_cache.json"), cache.to_string()).unwrap();
    std::fs::write(codex.join("config.toml"), config).unwrap();
    home
}

fn environment(home: &TempDir) -> TranscriptEnvironment {
    TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    }
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("agent.start", json!({"id": "", "result": {"type": "agent_started"}})),
    ])
    .await
}

async fn connected(herdr: &FakeHerdr, home: &TempDir, agy: AntigravityModels) -> (TestHostService, TestClient) {
    let service = start_service_with_launch_sources(herdr.socket.clone(), environment(home), agy).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    (service, client)
}

fn no_agy() -> AntigravityModels {
    AntigravityModels::at_path("purrdr-test-no-such-agy".into(), Vec::new())
}

fn options(kind: &str) -> Value {
    json!({"type": "agent.launch_options", "request_id": "r2", "kind": kind})
}

fn start(kind: &str, fields: Value) -> Value {
    let mut message = json!({"type": "agent.start", "request_id": "r3", "pane_id": "w3:p1", "name": "garden", "kind": kind});
    for (key, value) in fields.as_object().unwrap() {
        message[key] = value.clone();
    }
    message
}

fn forwarded_args(herdr: &FakeHerdr) -> Value {
    herdr
        .requests()
        .into_iter()
        .find(|request| request["method"] == "agent.start")
        .expect("有送出 agent.start")["params"]["args"]
        .clone()
}

// ---- 清單與預設 ----

#[tokio::test]
async fn claude_lists_the_catalog_models_with_their_efforts_and_the_users_defaults() {
    let home = claude_home(&json!({"model": "opus", "effortLevel": "high"}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(options("claude")).await;

    assert_eq!(reply["type"], "agent.launch_options.result");
    assert_eq!(reply["support"], "supported");
    assert_eq!(reply["default_model"], "claude-opus-5-5");
    assert_eq!(reply["effort_may_be_ignored"], false);
    let values: Vec<&str> = reply["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-4-5-20251001"]);
    let opus = &reply["models"][0];
    assert_eq!(opus["display"], "Opus 5.5");
    assert_eq!(opus["default_effort"], "high");
    assert_eq!(
        opus["effort_options"][1],
        json!({"value": "medium", "display": "MEDIUM", "badge": "Recommended"})
    );
    assert_eq!(opus["effort_options"].as_array().unwrap().len(), 5);
    assert_eq!(reply["models"][1]["default_effort"], "high");
    assert_eq!(reply["models"][2]["effort_options"], json!([]));
    assert!(reply["models"][2].get("default_effort").is_none());
}

#[tokio::test]
async fn claude_default_effort_falls_back_to_the_catalog_when_the_setting_is_not_offered() {
    let home = claude_home(&json!({"effortLevel": "max"}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(options("claude")).await;

    assert_eq!(reply["models"][0]["default_effort"], "max");
    assert_eq!(reply["models"][1]["default_effort"], "medium");
    assert!(reply.get("default_model").is_none());
}

#[tokio::test]
async fn claude_warns_when_the_environment_overrides_the_effort_flag() {
    let home = claude_home(&json!({"env": {"CLAUDE_CODE_EFFORT_LEVEL": "low"}}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(options("claude")).await;

    assert_eq!(reply["effort_may_be_ignored"], true);
}

#[tokio::test]
async fn codex_lists_only_the_visible_models_in_priority_order() {
    let home = codex_home("model = \"gpt-5.6-luna\"\nmodel_reasoning_effort = \"high\"\n");
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(options("codex")).await;

    assert_eq!(reply["support"], "supported");
    assert_eq!(reply["default_model"], "gpt-5.6-luna");
    let values: Vec<&str> = reply["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["gpt-6-luna", "gpt-5.6-luna"]);
    assert_eq!(reply["models"][0]["display"], "GPT-6-Luna");
    assert_eq!(reply["models"][0]["default_effort"], "high");
    assert_eq!(reply["models"][0]["effort_options"][3], json!({"value": "max", "display": "Max"}));
    // 第二個模型沒有 max,但 high 在,使用者設定的 high 仍是預設。
    assert_eq!(reply["models"][1]["default_effort"], "high");
}

#[tokio::test]
async fn codex_without_user_settings_has_no_default_model_and_uses_the_catalog_effort() {
    let home = codex_home("");
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(options("codex")).await;

    assert!(reply.get("default_model").is_none());
    assert_eq!(reply["models"][0]["default_effort"], "medium");
}

#[cfg(unix)]
fn fake_agy(directory: &Path, output: &str) -> AntigravityModels {
    use std::os::unix::fs::PermissionsExt;
    let program = directory.join("fake-agy");
    let counter = directory.join("runs");
    let script = format!("#!/bin/sh\necho run >> '{}'\ncat <<'EOF'\n{output}\nEOF\n", counter.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    AntigravityModels::at_path(program, Vec::new())
}

#[cfg(unix)]
const AGY_OUTPUT: &str =
    "Fetching available models...\ngemini-4-neon-high\tGemini Neon (High)\ngemini-4-neon-low\tGemini Neon (Low)\nnot a model line\nbad id\tIgnored";

#[cfg(unix)]
#[tokio::test]
async fn antigravity_lists_agy_models_without_efforts_and_caches_the_answer() {
    let home = TempDir::new().unwrap();
    let settings = home.path().join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("settings.json"), json!({"model": "Gemini Neon (Low)"}).to_string()).unwrap();
    let scripts = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, fake_agy(scripts.path(), AGY_OUTPUT)).await;

    let first = client.request(options("agy")).await;
    let second = client.request(options("agy")).await;

    assert_eq!(first["support"], "supported");
    assert_eq!(
        first["models"],
        json!([
            {"value": "gemini-4-neon-high", "display": "Gemini Neon (High)", "effort_options": []},
            {"value": "gemini-4-neon-low", "display": "Gemini Neon (Low)", "effort_options": []},
        ])
    );
    assert_eq!(first["default_model"], "gemini-4-neon-low");
    assert_eq!(second["models"], first["models"]);
    let runs = std::fs::read_to_string(scripts.path().join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "第二次應該用快取");
}

#[tokio::test]
async fn a_missing_source_is_unsupported_and_so_is_an_unknown_agent() {
    let home = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    for kind in ["claude", "codex", "agy", "opencode"] {
        let reply = client.request(options(kind)).await;
        assert_eq!(reply["support"], "unsupported", "{kind}");
        assert_eq!(reply["models"], json!([]), "{kind}");
    }
}

#[tokio::test]
async fn claude_offers_the_permission_modes_with_the_users_default() {
    let schema: Value = serde_json::from_str(include_str!("../../../protocol/host-service.schema.json")).unwrap();
    let modes = &schema["$defs"]["ClaudePermissionMode"]["enum"];
    for (configured, expected) in [
        (json!("plan"), Some("plan")),
        (json!("default"), Some("manual")),
        (json!("bypassPermissions"), Some("bypassPermissions")),
        (json!("dontAsk"), None),
        (json!(1), None),
    ] {
        let home = claude_home(&json!({"permissions": {"defaultMode": configured}}));
        let herdr = herdr().await;
        let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

        let reply = client.request(options("claude")).await;

        assert_eq!(&reply["permission_modes"], modes, "agent.start 收得到的都列出來:{configured}");
        assert_eq!(reply.get("default_permission_mode").and_then(Value::as_str), expected, "{configured}");
    }
}

#[tokio::test]
async fn the_organizations_claude_settings_come_before_the_users() {
    let home = claude_home(&json!({"permissions": {"defaultMode": "bypassPermissions"}}));
    let managed = home.path().join("managed-settings.json");
    let environment = TranscriptEnvironment {
        claude_managed_settings: Some(managed.clone()),
        ..environment(&home)
    };
    let herdr = herdr().await;
    let service = start_service_with_launch_sources(herdr.socket.clone(), environment, no_agy()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;

    std::fs::write(&managed, json!({"permissions": {"disableBypassPermissionsMode": "disable"}}).to_string()).unwrap();
    let turned_off = client.request(options("claude")).await;
    assert_eq!(turned_off["permission_modes"], json!(["manual", "acceptEdits", "plan", "auto"]));
    assert!(turned_off.get("default_permission_mode").is_none(), "{turned_off}");

    std::fs::write(&managed, json!({"permissions": {"defaultMode": "plan"}}).to_string()).unwrap();
    assert_eq!(client.request(options("claude")).await["default_permission_mode"], "plan");
}

#[tokio::test]
async fn claude_does_not_offer_auto_when_the_settings_turn_it_off() {
    for settings in [
        json!({"permissions": {"disableAutoMode": "disable", "defaultMode": "auto"}}),
        json!({"disableAutoMode": "disable", "permissions": {"defaultMode": "auto"}}),
    ] {
        let home = claude_home(&settings);
        let herdr = herdr().await;
        let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

        let reply = client.request(options("claude")).await;

        assert_eq!(
            reply["permission_modes"],
            json!(["manual", "acceptEdits", "plan", "bypassPermissions"]),
            "{settings}"
        );
        assert!(reply.get("default_permission_mode").is_none(), "{reply}");
    }
}

#[tokio::test]
async fn permission_modes_do_not_need_the_model_catalog_and_other_agents_have_none() {
    let home = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let claude = client.request(options("claude")).await;

    assert_eq!(claude["support"], "unsupported");
    assert_eq!(claude["permission_modes"].as_array().unwrap().len(), 5);
    assert!(claude.get("default_permission_mode").is_none());
    for kind in ["codex", "agy", "opencode"] {
        assert!(client.request(options(kind)).await.get("permission_modes").is_none(), "{kind}");
    }
}

// ---- agent.start ----

#[tokio::test]
async fn claude_start_builds_model_and_effort_flags_before_the_other_args() {
    let home = claude_home(&json!({}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client
        .request(start(
            "claude",
            json!({"model": "claude-sonnet-5-5", "effort": "high", "permission_mode": "plan", "args": ["--continue"]}),
        ))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!(["--permission-mode", "plan", "--model", "claude-sonnet-5-5", "--effort", "high", "--continue"])
    );
}

#[tokio::test]
async fn effort_without_a_model_is_checked_against_the_default_model() {
    let home = claude_home(&json!({"model": "claude-sonnet-5-5"}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let offered = client.request(start("claude", json!({"effort": "high"}))).await;
    let not_offered = client.request(start("claude", json!({"effort": "max"}))).await;

    assert_eq!(offered["type"], "agent.start.result", "{offered}");
    assert_eq!(forwarded_args(&herdr), json!(["--effort", "high"]));
    assert_eq!(not_offered["code"], "value_not_offered");
}

#[tokio::test]
async fn values_outside_the_hosts_list_are_refused_and_nothing_starts() {
    let home = claude_home(&json!({}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;
    let cases = [
        json!({"model": "claude-made-up"}),
        json!({"model": "claude-haiku-4-5-20251001", "effort": "low"}),
        json!({"model": "claude-sonnet-5-5", "effort": "max"}),
        json!({"model": "--dangerously-skip-permissions"}),
        json!({"effort": "high"}),
    ];

    for fields in cases {
        let reply = client.request(start("claude", fields.clone())).await;
        assert_eq!(reply["code"], "value_not_offered", "{fields}");
    }

    assert_eq!(herdr.methods(), ["ping"]);
}

#[tokio::test]
async fn codex_start_builds_m_and_the_reasoning_effort_config_after_no_daemon() {
    let home = codex_home("");
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(start("codex", json!({"model": "gpt-6-luna", "effort": "max"}))).await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!(["--no-daemon", "-m", "gpt-6-luna", "-c", "model_reasoning_effort=max"])
    );
}

#[tokio::test]
async fn codex_args_still_cannot_carry_config_overrides() {
    let home = codex_home("");
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client.request(start("codex", json!({"args": ["-c", "model_reasoning_effort=max"]}))).await;

    assert_eq!(reply["code"], "agent_argument_not_allowed");
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_start_passes_only_the_model_and_refuses_an_effort() {
    let home = TempDir::new().unwrap();
    let scripts = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, fake_agy(scripts.path(), AGY_OUTPUT)).await;

    let reply = client.request(start("agy", json!({"model": "gemini-4-neon-high"}))).await;
    let with_effort = client.request(start("agy", json!({"model": "gemini-4-neon-high", "effort": "high"}))).await;
    let unknown = client.request(start("agy", json!({"model": "gemini-nope"}))).await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(forwarded_args(&herdr), json!(["--model", "gemini-4-neon-high"]));
    assert_eq!(with_effort["code"], "invalid_message");
    assert_eq!(unknown["code"], "value_not_offered");
}

#[tokio::test]
async fn an_agent_without_a_list_cannot_take_a_model() {
    let home = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    for kind in ["claude", "codex", "agy"] {
        let reply = client.request(start(kind, json!({"model": "anything"}))).await;
        assert_eq!(reply["code"], "launch_options_unsupported", "{kind}");
    }

    assert_eq!(herdr.methods(), ["ping"]);
}

#[tokio::test]
async fn the_typed_fields_cannot_repeat_the_same_flag_in_args() {
    let home = claude_home(&json!({}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let model = client
        .request(start("claude", json!({"model": "claude-opus-5-5", "args": ["--model", "claude-opus-5-5"]})))
        .await;
    let effort = client
        .request(start(
            "claude",
            json!({"effort": "low", "model": "claude-opus-5-5", "args": ["--effort", "low"]}),
        ))
        .await;

    assert_eq!(model["code"], "agent_argument_not_allowed");
    assert_eq!(effort["code"], "agent_argument_not_allowed");
    assert_eq!(herdr.methods(), ["ping"]);
}

// ---- 續接 ----

const SESSION: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";

fn write_claude_transcript(home: &TempDir) {
    let folder = home.path().join(".claude").join("projects").join("-Users-demo-garden");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(format!("{SESSION}.jsonl")),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
}

fn write_codex_rollout(home: &TempDir) {
    let day = home.path().join(".codex").join("sessions").join("2025").join("11").join("20");
    std::fs::create_dir_all(&day).unwrap();
    let meta = json!({"type": "session_meta", "payload": {"id": SESSION, "cwd": "/Users/demo/garden"}});
    std::fs::write(day.join(format!("rollout-2025-11-20T08-00-00-{SESSION}.jsonl")), format!("{meta}\n")).unwrap();
}

#[tokio::test]
async fn the_result_says_where_resuming_applies_model_and_effort() {
    let home = claude_home(&json!({}));
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let claude = client.request(options("claude")).await;

    assert_eq!(claude["resume"], json!({"model": true, "effort": true}));
}

#[tokio::test]
async fn resuming_claude_with_a_model_puts_the_flags_before_resume() {
    let home = claude_home(&json!({}));
    write_claude_transcript(&home);
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client
        .request(start("claude", json!({"resume_session": SESSION, "model": "claude-opus-5-5", "effort": "max"})))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!(["--model", "claude-opus-5-5", "--effort", "max", "--resume", SESSION])
    );
}

#[tokio::test]
async fn resuming_codex_with_a_model_puts_the_flags_between_no_daemon_and_resume() {
    let home = codex_home("");
    write_codex_rollout(&home);
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, no_agy()).await;

    let reply = client
        .request(start("codex", json!({"resume_session": SESSION, "model": "gpt-5.6-luna", "effort": "low"})))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!(["--no-daemon", "-m", "gpt-5.6-luna", "-c", "model_reasoning_effort=low", "resume", SESSION])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_does_not_apply_the_model_on_resume_refuses_it() {
    let home = TempDir::new().unwrap();
    let scripts = TempDir::new().unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, fake_agy(scripts.path(), AGY_OUTPUT)).await;

    let reply = client
        .request(start("agy", json!({"model": "gemini-4-neon-high", "args": ["--conversation", SESSION]})))
        .await;
    let listed = client.request(options("agy")).await;

    assert_eq!(reply["code"], "launch_options_unsupported");
    assert_eq!(listed["resume"], json!({"model": false, "effort": false}));
    assert_eq!(herdr.methods(), ["ping"]);
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_lists_share_the_heavy_read_limit() {
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().unwrap();
    let scripts = TempDir::new().unwrap();
    let (program, log) = (scripts.path().join("fake-agy"), scripts.path().join("log"));
    let script = format!("#!/bin/sh\necho start >> '{0}'\nsleep 1\necho end >> '{0}'\nprintf 'a\\tA\\n'\n", log.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr, &home, AntigravityModels::at_path(program, Vec::new())).await;

    for index in 0..10 {
        client
            .send(json!({"type": "agent.launch_options", "request_id": format!("p{index}"), "kind": "agy"}))
            .await;
    }
    for _ in 0..10 {
        assert_eq!(client.receive_within(HANG_LIMIT).await["support"], "supported");
    }

    let (mut running, mut peak) = (0, 0);
    for line in std::fs::read_to_string(&log).unwrap().lines() {
        running += if line == "start" { 1 } else { -1 };
        peak = peak.max(running);
    }
    assert!((1..=2).contains(&peak), "同時執行 {peak} 個 agy models");
}
