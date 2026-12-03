//! 0.55.x app 的協定(主機服務 0.17.0,purrdr.host a6ccc31)凍結在 protocol/compat/0.55/。
//! 協定只增不改：新主機服務要讀得懂舊 app 送的訊息，送出的訊息舊 app 也要讀得懂。

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::claude_cli::ClaudeCli;
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::legacy_app::legacy_error_code;
use purrdr_host_service::protocol::{ClientMessage, ErrorCode, PairRequest, PairResponse, ServerMessage};
use serde_json::{Map, Value, json};
use support::{
    FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service, start_service, start_service_with_claude_cli,
    start_service_with_herdr_cli_and_home,
};

fn protocol_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol")
}

fn frozen_directory() -> PathBuf {
    protocol_directory().join("compat/0.55")
}

fn read_json(path: PathBuf) -> Value {
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn frozen_schema() -> Value {
    read_json(frozen_directory().join("host-service.schema.json"))
}

fn current_schema() -> Value {
    read_json(protocol_directory().join("host-service.schema.json"))
}

/// (檔名, 內容);只列 `examples/` 這一層。
fn frozen_examples(subdirectory: &str) -> Vec<(String, Value)> {
    let mut examples: Vec<(String, Value)> = std::fs::read_dir(frozen_directory().join(subdirectory))
        .expect("protocol/compat/0.55 存在")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), read_json(path)))
        .collect();
    examples.sort_by(|left, right| left.0.cmp(&right.0));
    examples
}

/// 舊訊息的每個欄位(含巢狀)在新的編碼裡都還在、值相同;新欄位不影響舊 app。
fn missing_fields(original: &Value, reencoded: &Value, path: &str) -> Vec<String> {
    match (original, reencoded) {
        (Value::Object(original_fields), Value::Object(reencoded_fields)) => original_fields
            .iter()
            .flat_map(|(key, value)| match reencoded_fields.get(key) {
                Some(reencoded_value) => missing_fields(value, reencoded_value, &format!("{path}.{key}")),
                None => vec![format!("{path}.{key} 不見了")],
            })
            .collect(),
        (Value::Array(original_items), Value::Array(reencoded_items)) if original_items.len() == reencoded_items.len() => original_items
            .iter()
            .zip(reencoded_items)
            .enumerate()
            .flat_map(|(index, (item, reencoded_item))| missing_fields(item, reencoded_item, &format!("{path}[{index}]")))
            .collect(),
        _ if original == reencoded => Vec::new(),
        _ => vec![format!("{path} 從 {original} 變成 {reencoded}")],
    }
}

fn resolve<'a>(schema: &'a Value, node: &'a Value) -> &'a Value {
    match node["$ref"].as_str() {
        Some(reference) => &schema["$defs"][reference.strip_prefix("#/$defs/").expect("只支援 $defs 參照")],
        None => node,
    }
}

/// 以舊 app 的解碼方式檢查:必填欄位要在、型別要對、列舉值要是舊的;不認得的欄位忽略。
fn violations_against(schema: &Value, node: &Value, value: &Value, path: &str) -> Vec<String> {
    let node = resolve(schema, node);
    if let Some(variants) = node["oneOf"].as_array() {
        let variant = variants
            .iter()
            .map(|variant| resolve(schema, variant))
            .find(|variant| variant["properties"]["type"]["const"] == value["type"]);
        return match variant {
            Some(variant) => violations_against(schema, variant, value, path),
            None => vec![format!("{path}:舊 app 不認得訊息種類 {}", value["type"])],
        };
    }
    if let Some(constant) = node.get("const") {
        return if constant == value {
            Vec::new()
        } else {
            vec![format!("{path}:應為 {constant},實際 {value}")]
        };
    }
    let type_matches = match node["type"].as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        other => panic!("{path}:不支援的 schema 型別 {other:?}"),
    };
    if !type_matches {
        return vec![format!("{path}:應為 {},實際 {value}", node["type"])];
    }
    if let Some(allowed) = node["enum"].as_array()
        && !allowed.contains(value)
    {
        return vec![format!("{path}:{value} 不在舊 app 的列舉 {allowed:?}")];
    }
    match value {
        Value::Object(fields) => {
            let empty = Map::new();
            let properties = node["properties"].as_object().unwrap_or(&empty);
            let mut violations: Vec<String> = node["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|required| !fields.contains_key(*required))
                .map(|required| format!("{path}.{required}:舊 app 必填，但沒有送"))
                .collect();
            for (key, field_value) in fields {
                if let Some(property) = properties.get(key)
                    && !(field_value.is_null() && !node["required"].as_array().is_some_and(|required| required.iter().any(|name| name == key)))
                {
                    violations.extend(violations_against(schema, property, field_value, &format!("{path}.{key}")));
                }
            }
            violations
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .flat_map(|(index, item)| violations_against(schema, &node["items"], item, &format!("{path}[{index}]")))
            .collect(),
        _ => Vec::new(),
    }
}

fn assert_frozen_app_can_decode(message: &Value, context: &str) {
    let schema = frozen_schema();
    let violations = violations_against(&schema, &schema["$defs"]["ServerMessage"], message, "");
    assert!(violations.is_empty(), "{context}:0.55.x app 解不開\n{}", violations.join("\n"));
}

#[test]
fn frozen_client_examples_decode_with_current_types_without_losing_fields() {
    let examples = frozen_examples("examples");
    assert!(examples.len() >= 100, "凍結範例太少，路徑可能錯了:{}", examples.len());

    for (name, original) in examples.iter().filter(|(name, _)| name.starts_with("client.")) {
        let message: ClientMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}:新主機服務解不開:{error}"));
        let reencoded = serde_json::to_value(message).unwrap();

        let missing = missing_fields(original, &reencoded, "");
        assert!(missing.is_empty(), "{name}:\n{}", missing.join("\n"));
    }
}

#[test]
fn frozen_server_examples_still_encode_every_field_the_old_app_reads() {
    for (name, original) in frozen_examples("examples").iter().filter(|(name, _)| name.starts_with("server.")) {
        let message: ServerMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}:新型別解不開:{error}"));
        let reencoded = serde_json::to_value(message).unwrap();

        let missing = missing_fields(original, &reencoded, "");
        assert!(missing.is_empty(), "{name}:\n{}", missing.join("\n"));
        assert_frozen_app_can_decode(&reencoded, name);
    }
}

#[test]
fn frozen_http_examples_round_trip_without_losing_fields() {
    let examples = frozen_examples("examples/http");
    assert_eq!(examples.len(), 3);

    for (name, original) in &examples {
        let reencoded = match name.as_str() {
            "pair-request.json" => serde_json::to_value(serde_json::from_value::<PairRequest>(original.clone()).unwrap()).unwrap(),
            "pair-response.json" => serde_json::to_value(serde_json::from_value::<PairResponse>(original.clone()).unwrap()).unwrap(),
            _ => serde_json::to_value(serde_json::from_value::<ServerMessage>(original.clone()).unwrap()).unwrap(),
        };

        let missing = missing_fields(original, &reencoded, "");
        assert!(missing.is_empty(), "{name}:\n{}", missing.join("\n"));
    }
}

/// 從 `root` 經 `$ref` 走得到的定義名稱。
fn reachable_definitions(schema: &Value, root: &str) -> BTreeSet<String> {
    fn references(node: &Value, found: &mut Vec<String>) {
        match node {
            Value::Object(fields) => {
                if let Some(reference) = fields.get("$ref").and_then(Value::as_str) {
                    found.push(reference.trim_start_matches("#/$defs/").to_owned());
                }
                fields.values().for_each(|child| references(child, found));
            }
            Value::Array(items) => items.iter().for_each(|child| references(child, found)),
            _ => {}
        }
    }
    let mut reachable = BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(name) = pending.pop() {
        if reachable.insert(name.clone()) {
            references(&schema["$defs"][&name], &mut pending);
        }
    }
    reachable
}

fn required_fields(definition: &Value) -> BTreeSet<String> {
    definition["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// 欄位的型別簽章(忽略 description、minimum 等說明與限制)。
fn type_signature(property: &Value) -> Value {
    let mut signature = Map::new();
    for key in ["type", "$ref", "const"] {
        if let Some(value) = property.get(key) {
            signature.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(items) = property.get("items") {
        signature.insert("items".to_owned(), type_signature(items));
    }
    Value::Object(signature)
}

/// 舊 schema 的定義、欄位、型別、列舉值與訊息種類都還在;舊 app 必填的回應欄位仍必填，新必填的請求欄位舊 app 不會送。
fn breaking_changes(frozen: &Value, current: &Value) -> Vec<String> {
    let sent_by_host = reachable_definitions(frozen, "ServerMessage");
    let sent_by_app = reachable_definitions(frozen, "ClientMessage");
    let mut changes = Vec::new();
    for (name, old_definition) in frozen["$defs"].as_object().unwrap() {
        let Some(new_definition) = current["$defs"].get(name) else {
            changes.push(format!("{name}:定義被刪除"));
            continue;
        };
        for old_variant in old_definition["oneOf"].as_array().into_iter().flatten() {
            if !new_definition["oneOf"].as_array().is_some_and(|variants| variants.contains(old_variant)) {
                changes.push(format!("{name}:訊息種類 {} 被刪除", old_variant["$ref"]));
            }
        }
        for old_value in old_definition["enum"].as_array().into_iter().flatten() {
            if !new_definition["enum"].as_array().is_some_and(|values| values.contains(old_value)) {
                changes.push(format!("{name}:列舉值 {old_value} 被刪除"));
            }
        }
        if old_definition["type"] != new_definition["type"] {
            changes.push(format!("{name}:型別從 {} 改成 {}", old_definition["type"], new_definition["type"]));
        }
        for (field, old_property) in old_definition["properties"].as_object().into_iter().flatten() {
            match new_definition["properties"].get(field) {
                None => changes.push(format!("{name}.{field}:欄位被刪除")),
                Some(new_property) if type_signature(old_property) != type_signature(new_property) => changes.push(format!(
                    "{name}.{field}:型別從 {} 改成 {}",
                    type_signature(old_property),
                    type_signature(new_property)
                )),
                Some(_) => {}
            }
        }
        let old_required = required_fields(old_definition);
        let new_required = required_fields(new_definition);
        if sent_by_host.contains(name) {
            for field in old_required.difference(&new_required) {
                changes.push(format!("{name}.{field}:舊 app 必填，新版改成選填"));
            }
        }
        if sent_by_app.contains(name) {
            for field in new_required.difference(&old_required) {
                changes.push(format!("{name}.{field}:新版必填，舊 app 不一定會送"));
            }
        }
    }
    changes
}

#[test]
fn current_schema_has_no_breaking_change_from_frozen_schema() {
    let changes = breaking_changes(&frozen_schema(), &current_schema());

    assert!(changes.is_empty(), "協定只增不改，以下改動會讓 0.55.x app 壞掉:\n{}", changes.join("\n"));
}

#[test]
fn deleting_a_field_or_changing_its_type_is_a_breaking_change() {
    let frozen = frozen_schema();
    let mut deleted_field = frozen.clone();
    deleted_field["$defs"]["Welcome"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("host_service_version");
    let mut changed_type = frozen.clone();
    changed_type["$defs"]["Hello"]["properties"]["protocol_version"]["type"] = Value::from("string");

    assert_eq!(breaking_changes(&frozen, &deleted_field), ["Welcome.host_service_version:欄位被刪除"]);
    assert_eq!(
        breaking_changes(&frozen, &changed_type),
        [r#"Hello.protocol_version:型別從 {"type":"integer"} 改成 {"type":"string"}"#]
    );
}

fn frozen_example(name: &str) -> Value {
    read_json(frozen_directory().join("examples").join(name))
}

#[tokio::test]
async fn service_answers_frozen_app_messages_in_a_shape_the_frozen_app_decodes() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;

    let welcome = client.request(frozen_example("client.hello.json")).await;
    let agents = client.request(frozen_example("client.agents-list.json")).await;
    let unsupported = client.request(serde_json::json!({"type": "agents.list"})).await;

    assert_eq!(welcome["type"], "welcome");
    assert_frozen_app_can_decode(&welcome, "welcome");
    assert_eq!(agents["type"], "agents.list.result");
    assert_frozen_app_can_decode(&agents, "agents.list.result");
    assert_eq!(unsupported["type"], "error");
    assert_frozen_app_can_decode(&unsupported, "error");
}

/// 0.55.x 的每個 client 範例實際送進服務：回覆與期間收到的推送都要讓 0.55.x app 解得開。
/// 範例裡的路徑、裝置、佇列在這台假主機上不存在，多數回錯誤；要的是錯誤路徑的形狀也對。
#[tokio::test]
async fn every_frozen_client_example_gets_replies_the_frozen_app_decodes() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("agent.prompt", recorded("agent.prompt.ndjson")),
        ("agent.wait", recorded("agent.wait.matched.ndjson")),
        ("agent.start", recorded("agent.start.ndjson")),
        ("agent.get", recorded("agent.get.ready.ndjson")),
        ("pane.read", recorded("pane.read.visible.ndjson")),
        ("pane.send_keys", recorded("pane.send_keys.ndjson")),
        ("pane.send_text", recorded("pane.send_keys.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("tab.create", recorded("tab.create.ndjson")),
        ("tab.rename", recorded("tab.rename.ndjson")),
        ("tab.close", recorded("tab.close.ndjson")),
        ("workspace.create", recorded("workspace.create.ndjson")),
        ("workspace.rename", recorded("workspace.rename.ndjson")),
        ("workspace.close", recorded("workspace.close.ndjson")),
        ("worktree.create", recorded("worktree.create.ndjson")),
    ])
    .await;
    let home = tempfile::tempdir().unwrap();
    // herdr CLI 不存在：推播外掛與 Pane 終端機不會碰到這台電腦真的 herdr。
    let service = start_service_with_herdr_cli_and_home(
        herdr.socket.clone(),
        HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        home.path().to_owned(),
    )
    .await;
    let mut client = TestClient::connect(&service).await;
    let mut frozen_hello = frozen_example("client.hello.json");
    frozen_hello["app_version"] = json!("0.55.2");
    assert_eq!(client.request(frozen_hello).await["type"], "welcome");

    for (name, example) in frozen_examples("examples")
        .into_iter()
        .filter(|(name, _)| name.starts_with("client.") && name != "client.hello.json")
    {
        client.send(example.clone()).await;
        let Some(request_id) = example["request_id"].as_str() else {
            continue;
        };
        loop {
            let message = client.receive_within(Duration::from_secs(10)).await;
            assert_frozen_app_can_decode(&message, &name);
            if message["request_id"] == request_id && message["type"] != "request.accepted" {
                break;
            }
        }
    }
    let (trailing_frames, _) = client.read_for(Duration::from_millis(300)).await;
    for frame in trailing_frames {
        if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
            assert_frozen_app_can_decode(&serde_json::from_str(&text).unwrap(), "結尾的推送");
        }
    }
}

#[test]
fn every_current_error_code_has_a_counterpart_the_frozen_app_decodes() {
    let frozen_codes = frozen_schema()["$defs"]["ErrorCode"]["enum"].clone();
    for current_code in current_schema()["$defs"]["ErrorCode"]["enum"].as_array().unwrap() {
        let code: ErrorCode = serde_json::from_value(current_code.clone()).unwrap();
        let sent_to_frozen_app = serde_json::to_value(legacy_error_code(code)).unwrap();

        assert!(
            frozen_codes.as_array().unwrap().contains(&sent_to_frozen_app),
            "{current_code} 送給 0.55.x app 時變成 {sent_to_frozen_app},舊 app 不認得"
        );
    }
}

fn hello_as(app_version: Option<&str>) -> Value {
    let mut hello = json!({"type": "hello", "request_id": "h1", "protocol_version": 1});
    if let Some(app_version) = app_version {
        hello["app_version"] = json!(app_version);
    }
    hello
}

/// 觸發 0.55.x schema 沒有的錯誤碼：家目錄是空的、claude 不存在、主機政策壞了。
async fn error_paths_service() -> (FakeHerdr, tempfile::TempDir, TestHostService) {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("agent.start", json!({"id": "", "result": {"type": "agent_started"}})),
    ])
    .await;
    let home = tempfile::tempdir().unwrap();
    let service = start_service_with_claude_cli(
        herdr.socket.clone(),
        home.path().to_owned(),
        ClaudeCli::at_path(PathBuf::from("/nonexistent/claude"), Vec::new()),
    )
    .await;
    std::fs::write(service.state_path.join("host-policy.json"), "not json").unwrap();
    (herdr, home, service)
}

/// (預期錯誤碼的開頭, 回覆)。
async fn new_error_code_replies(app_version: Option<&str>) -> Vec<(&'static str, Value)> {
    let (_herdr, home, service) = error_paths_service().await;
    // 讓 codex_launcher.install 撞上使用者自己的東西:Unix 是自己的 codex,Windows 是不是 Purrdr 寫的標記區塊。
    std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    std::fs::write(
        home.path().join(".local/bin/codex"),
        "#!/bin/sh
echo my own codex
",
    )
    .unwrap();
    if cfg!(windows) {
        let profile_directory = home.path().join("Documents/PowerShell");
        std::fs::create_dir_all(&profile_directory).unwrap();
        std::fs::write(
            profile_directory.join("Microsoft.PowerShell_profile.ps1"),
            "# >>> Purrdr Codex launcher >>>\r\nmine\r\n# <<< Purrdr Codex launcher <<<\r\n",
        )
        .unwrap();
    }
    let mut client = TestClient::connect(&service).await;
    client.request(hello_as(app_version)).await;
    let mut replies = Vec::new();
    for (expected_code, request) in [
        ("claude_cli_not_found", json!({"type": "usage.claude", "request_id": "u1"})),
        ("antigravity_", json!({"type": "antigravity_usage.install", "request_id": "a1"})),
        ("codex_launcher_", json!({"type": "codex_launcher.install", "request_id": "c1"})),
        (
            "agent_argument_not_allowed",
            json!({"type": "agent.start", "request_id": "s1", "pane_id": "w3:p1", "name": "garden", "kind": "claude", "args": ["--verbose"]}),
        ),
        (
            "bypass_permissions_disabled",
            json!({"type": "agent.start", "request_id": "s2", "pane_id": "w3:p1", "name": "garden", "kind": "claude", "args": ["--permission-mode", "bypassPermissions"]}),
        ),
    ] {
        replies.push((expected_code, client.request(request).await));
    }
    replies
}

#[tokio::test]
async fn new_error_codes_reach_a_frozen_app_as_codes_it_decodes() {
    for app_version in [Some("0.55.2"), Some("0.9.0"), None] {
        for (expected_code, reply) in new_error_code_replies(app_version).await {
            assert_eq!(reply["type"], "error", "{expected_code}:{reply}");
            assert_frozen_app_can_decode(&reply, &format!("{app_version:?} {expected_code}"));
        }
    }
}

#[tokio::test]
async fn apps_from_0_56_0_keep_receiving_the_new_error_codes() {
    for app_version in ["0.56.0", "0.56.1", "1.0.0"] {
        for (expected_code, reply) in new_error_code_replies(Some(app_version)).await {
            let code = reply["code"].as_str().unwrap_or_default();
            assert!(code.starts_with(expected_code), "{app_version} {expected_code}:{reply}");
        }
    }
}

#[tokio::test]
async fn an_interrupted_resend_reaches_a_frozen_app_as_a_code_it_decodes() {
    let herdr = FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
        (
            "agent.prompt",
            json!({"id": "", "result": {"type": "agent_prompted", "delivery": "written_to_pty"}}),
            Duration::from_secs(5),
        ),
    ])
    .await;
    let state_root = tempfile::tempdir().unwrap();
    let options = || FileServiceOptions {
        transcripts: Default::default(),
        temporary_directory: None,
        state_directory: Some(state_root.path().to_owned()),
    };
    let prompt = |request_id: &str| json!({"type": "agent.prompt", "request_id": request_id, "pane_id": "w1:p6", "text": "看一下", "idempotency_key": "key-1"});
    let before_restart = start_file_service(herdr.socket.clone(), options()).await;
    let mut client = TestClient::connect(&before_restart).await;
    client.request(hello_as(Some("0.55.2"))).await;
    client.send(prompt("p1")).await;
    client.receive().await;
    herdr.wait_until(|herdr| herdr.methods().contains(&"agent.prompt".to_owned())).await;
    let device_token = before_restart.device_token.clone();
    drop(client);
    drop(before_restart);

    let after_restart = start_file_service(herdr.socket.clone(), options()).await;
    let mut client = TestClient::connect_with_token(&after_restart, Some(&device_token)).await;
    client.request(hello_as(Some("0.55.2"))).await;
    client.send(prompt("p2")).await;
    client.receive().await;
    let reply = client.receive_within(Duration::from_secs(2)).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_frozen_app_can_decode(&reply, "request_interrupted");
}
