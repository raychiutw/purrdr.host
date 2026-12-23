//! 凍結協定(protocol/compat/<版本>/)的相容檢查,各版本的相容測試共用。
//! 協定只增不改：新主機服務要讀得懂舊 app 送的訊息，送出的訊息舊 app 也要讀得懂。

use crate::support::{HANG_LIMIT, quiet_window};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::herdr_cli::HerdrCli;
use serde_json::{Map, Value, json};

use super::{FakeHerdr, TestClient, recorded, start_service_with_herdr_cli_and_home};

/// 凍結在 `protocol/compat/<版本>/` 的協定。
#[derive(Clone, Copy)]
pub struct Frozen(pub &'static str);

pub fn protocol_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol")
}

pub fn read_json(path: PathBuf) -> Value {
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

pub fn current_schema() -> Value {
    read_json(protocol_directory().join("host-service.schema.json"))
}

impl Frozen {
    pub fn directory(self) -> PathBuf {
        protocol_directory().join("compat").join(self.0)
    }

    pub fn schema(self) -> Value {
        read_json(self.directory().join("host-service.schema.json"))
    }

    /// (檔名, 內容);只列 `subdirectory` 這一層。
    pub fn examples(self, subdirectory: &str) -> Vec<(String, Value)> {
        let mut examples: Vec<(String, Value)> = std::fs::read_dir(self.directory().join(subdirectory))
            .unwrap_or_else(|error| panic!("protocol/compat/{} 存在:{error}", self.0))
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), read_json(path)))
            .collect();
        examples.sort_by(|left, right| left.0.cmp(&right.0));
        examples
    }

    pub fn example(self, name: &str) -> Value {
        read_json(self.directory().join("examples").join(name))
    }

    pub fn assert_app_can_decode(self, message: &Value, context: &str) {
        let schema = self.schema();
        let violations = violations_against(&schema, &schema["$defs"]["ServerMessage"], message, "");
        assert!(violations.is_empty(), "{context}:{} app 解不開\n{}", self.0, violations.join("\n"));
    }

    /// 凍結的 client 範例每一則新主機服務都解得開，重新編碼後欄位一個不少。
    pub fn assert_client_examples_decode_without_losing_fields(self) {
        use purrdr_host_service::protocol::ClientMessage;
        let examples = self.examples("examples");
        assert!(examples.len() >= 100, "凍結範例太少，路徑可能錯了:{}", examples.len());
        for (name, original) in examples.iter().filter(|(name, _)| name.starts_with("client.")) {
            let message: ClientMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}:新主機服務解不開:{error}"));
            let reencoded = serde_json::to_value(message).unwrap();
            let missing = missing_fields(original, &reencoded, "");
            assert!(missing.is_empty(), "{name}:\n{}", missing.join("\n"));
        }
    }

    /// 凍結的 server 範例經新型別重新編碼後，舊 app 讀的欄位都在、舊 app 解得開。
    pub fn assert_server_examples_still_encode_every_field_the_app_reads(self) {
        use purrdr_host_service::protocol::ServerMessage;
        for (name, original) in self.examples("examples").iter().filter(|(name, _)| name.starts_with("server.")) {
            let message: ServerMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}:新型別解不開:{error}"));
            let reencoded = serde_json::to_value(message).unwrap();
            let missing = missing_fields(original, &reencoded, "");
            assert!(missing.is_empty(), "{name}:\n{}", missing.join("\n"));
            self.assert_app_can_decode(&reencoded, name);
        }
    }

    pub fn assert_http_examples_round_trip_without_losing_fields(self) {
        use purrdr_host_service::protocol::{PairRequest, PairResponse, ServerMessage};
        let examples = self.examples("examples/http");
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

    /// 目前的 schema 相對這份凍結協定的破壞性改動(空 = 沒有)。
    pub fn breaking_changes_in_current_schema(self) -> Vec<String> {
        breaking_changes(&self.schema(), &current_schema())
    }

    /// 凍結的每個 client 範例實際送進服務：回覆與期間收到的推送都要讓凍結的 app 解得開。
    /// 範例裡的路徑、裝置、佇列在這台假主機上不存在，多數回錯誤；要的是錯誤路徑的形狀也對。
    pub async fn assert_every_client_example_gets_replies_the_app_decodes(self, app_version: &str) {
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
        let mut hello = self.example("client.hello.json");
        hello["app_version"] = json!(app_version);
        assert_eq!(client.request(hello).await["type"], "welcome");

        // device.revoke_self 會撤銷這條連線的權杖並斷線，放最後送。
        let (revoke_self, others): (Vec<_>, Vec<_>) = self
            .examples("examples")
            .into_iter()
            .filter(|(name, _)| name.starts_with("client.") && name != "client.hello.json")
            .partition(|(name, _)| name == "client.device-revoke-self.json");
        for (name, example) in others {
            self.send_and_decode_replies(&mut client, &name, example).await;
        }
        let (trailing_frames, _) = client.read_for(quiet_window(Duration::from_millis(300))).await;
        for frame in trailing_frames {
            if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
                self.assert_app_can_decode(&serde_json::from_str(&text).unwrap(), "結尾的推送");
            }
        }
        for (name, example) in revoke_self {
            self.send_and_decode_replies(&mut client, &name, example).await;
        }
    }

    async fn send_and_decode_replies(self, client: &mut TestClient, name: &str, example: Value) {
        client.send(example.clone()).await;
        let Some(request_id) = example["request_id"].as_str() else {
            return;
        };
        loop {
            let message = client.receive_within(HANG_LIMIT).await;
            self.assert_app_can_decode(&message, name);
            if message["request_id"] == request_id && message["type"] != "request.accepted" {
                break;
            }
        }
    }
}

/// 舊訊息的每個欄位(含巢狀)在新的編碼裡都還在、值相同;新欄位不影響舊 app。
pub fn missing_fields(original: &Value, reencoded: &Value, path: &str) -> Vec<String> {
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
pub fn violations_against(schema: &Value, node: &Value, value: &Value, path: &str) -> Vec<String> {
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

/// 從 `root` 經 `$ref` 走得到的定義名稱。
pub fn reachable_definitions(schema: &Value, root: &str) -> BTreeSet<String> {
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
pub fn breaking_changes(frozen: &Value, current: &Value) -> Vec<String> {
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
