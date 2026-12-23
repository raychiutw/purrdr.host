//! 協定範例(protocol/examples/)以產生的 Rust 型別編解碼後不失真。
//! 同一組範例也由 Swift 的 `HostServiceProtocolExampleTests` 驗證。

use std::collections::BTreeSet;
use std::path::PathBuf;

use purrdr_host_service::protocol::{
    AgentStatus, ClientMessage, ErrorCode, PairApproval, PairRequest, PairResponse, PairReveal, ServerMessage, SshPairRequest,
};
use serde_json::Value;

fn protocol_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol")
}

/// (檔名, 內容);`client.` 開頭是 app 送出的，`server.` 開頭是主機服務送出的。
fn examples() -> Vec<(String, Value)> {
    let mut examples: Vec<(String, Value)> = std::fs::read_dir(protocol_directory().join("examples"))
        .expect("protocol/examples 存在")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&path).unwrap();
            (name, serde_json::from_str(&text).unwrap())
        })
        .collect();
    examples.sort_by(|left, right| left.0.cmp(&right.0));
    examples
}

#[test]
fn every_example_round_trips_through_generated_types() {
    let examples = examples();
    assert!(examples.len() >= 8, "範例太少，路徑可能錯了:{}", examples.len());

    for (name, original) in examples {
        let reencoded = if name.starts_with("client.") {
            let message: ClientMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
            serde_json::to_value(message).unwrap()
        } else {
            let message: ServerMessage = serde_json::from_value(original.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
            serde_json::to_value(message).unwrap()
        };
        assert_eq!(reencoded, original, "{name} 編解碼後不同");
    }
}

#[test]
fn every_message_type_in_schema_has_an_example() {
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(protocol_directory().join("host-service.schema.json")).unwrap()).unwrap();
    let definitions = &schema["$defs"];
    let mut schema_types = BTreeSet::new();
    for union in ["ClientMessage", "ServerMessage"] {
        for variant in definitions[union]["oneOf"].as_array().unwrap() {
            let name = variant["$ref"].as_str().unwrap().rsplit('/').next().unwrap();
            schema_types.insert(definitions[name]["properties"]["type"]["const"].as_str().unwrap().to_owned());
        }
    }

    let example_types: BTreeSet<String> = examples().iter().map(|(_, example)| example["type"].as_str().unwrap().to_owned()).collect();

    assert_eq!(example_types, schema_types);
}

#[test]
fn decoding_ignores_unknown_fields() {
    let json = r#"{"type":"agents.list","request_id":"r9","future_field":true}"#;

    let message: ClientMessage = serde_json::from_str(json).unwrap();

    assert_eq!(
        message,
        ClientMessage::AgentsList(purrdr_host_service::protocol::AgentsList { request_id: "r9".into() })
    );
}

#[test]
fn decoded_examples_carry_their_values() {
    let welcome: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.welcome.json")).unwrap();
    let ServerMessage::Welcome(welcome) = welcome else { panic!("不是 welcome") };
    assert_eq!(welcome.protocol_version, 1);
    assert_eq!(welcome.herdr.protocol, 22);
    assert!(welcome.herdr.capabilities.contains(&"health_check".to_owned()));

    let result: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.agents-list-result.json")).unwrap();
    let ServerMessage::AgentsListResult(result) = result else {
        panic!("不是 agents.list.result")
    };
    assert_eq!(result.agents[0].status, AgentStatus::Idle);
    assert_eq!(result.agents[1].agent, None);
    assert_eq!(result.herdr.expect("範例帶 herdr").version, "0.9.5");
    let tabs = result.tabs.expect("範例帶 tabs");
    assert_eq!(tabs[0].label, "purrdr.ios");
    assert_eq!(tabs[2].workspace_id, "w2");
    let panes = result.panes.expect("範例帶 panes");
    assert_eq!(panes.len(), 3);
    assert_eq!(panes[0].agent.as_deref(), Some("claude"));
    assert_eq!(panes[1].agent, None, "純終端機 Pane 沒有 agent");
    assert_eq!(panes[1].agent_status, AgentStatus::Unknown);
    let layouts = result.layouts.expect("範例帶 layouts");
    assert_eq!(layouts[0].panes.len(), 2);
    assert_eq!(layouts[0].splits[0].direction, "right");
    assert_eq!(layouts[0].splits[0].ratio, 0.4);
    assert!(layouts[1].splits.is_empty());

    let slash: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.slash-list-result.json")).unwrap();
    let ServerMessage::SlashListResult(slash) = slash else {
        panic!("不是 slash.list.result")
    };
    assert_eq!(slash.commands[2].plugin.as_deref(), Some("mattpocock-skills"));
    assert_eq!(slash.commands[0].argument_hint.as_deref(), Some("<environment>"));
    assert_eq!(slash.disabled_plugins, ["frontend-design"]);

    let with_pane: ClientMessage = serde_json::from_str(include_str!("../../../protocol/examples/client.slash-list-pane.json")).unwrap();
    let ClientMessage::SlashList(with_pane) = with_pane else {
        panic!("不是 slash.list")
    };
    assert_eq!(with_pane.pane_id.as_deref(), Some("w1:p1"));
    let without_pane: ClientMessage = serde_json::from_str(include_str!("../../../protocol/examples/client.slash-list.json")).unwrap();
    let ClientMessage::SlashList(without_pane) = without_pane else {
        panic!("不是 slash.list")
    };
    assert_eq!(without_pane.pane_id, None);
    let contextual: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.slash-list-result-context.json")).unwrap();
    let ServerMessage::SlashListResult(contextual) = contextual else {
        panic!("不是 slash.list.result")
    };
    let sources: Vec<&str> = contextual.commands.iter().map(|command| command.source.as_str()).collect();
    assert_eq!(sources, ["project", "user", "plugin", "session"]);

    let error: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.error.invalid-message.json")).unwrap();
    let ServerMessage::ErrorMessage(error) = error else { panic!("不是 error") };
    assert_eq!(error.code, ErrorCode::InvalidMessage);
    assert_eq!(error.request_id, None);
}

/// 配對與撤銷的 HTTPS 請求本文(protocol/examples/http/)。
#[test]
fn http_examples_round_trip_through_generated_types() {
    let directory = protocol_directory().join("examples/http");
    let mut count = 0;
    for entry in std::fs::read_dir(&directory).expect("protocol/examples/http 存在") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let original: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let reencoded = match name.as_str() {
            "pair-reveal.json" => serde_json::to_value(serde_json::from_value::<PairReveal>(original.clone()).unwrap()).unwrap(),
            request if request.starts_with("pair-request") => serde_json::to_value(serde_json::from_value::<PairRequest>(original.clone()).unwrap()).unwrap(),
            response if response.starts_with("pair-response") => {
                serde_json::to_value(serde_json::from_value::<PairResponse>(original.clone()).unwrap()).unwrap()
            }
            status if status.starts_with("pair-status") => serde_json::to_value(serde_json::from_value::<PairApproval>(original.clone()).unwrap()).unwrap(),
            error if error.starts_with("error.") => serde_json::to_value(serde_json::from_value::<ServerMessage>(original.clone()).unwrap()).unwrap(),
            other => panic!("不認得的範例 {other}"),
        };
        assert_eq!(reencoded, original, "{name} 編解碼後不同");
        count += 1;
    }
    assert_eq!(count, 9);
}

/// SSH 換裝置權杖時寫進 `ssh-pair` stdin 的本文(protocol/examples/ssh/);回應與 HTTPS 配對相同。
#[test]
fn ssh_pair_examples_round_trip_through_generated_types() {
    let directory = protocol_directory().join("examples/ssh");
    let mut count = 0;
    for entry in std::fs::read_dir(&directory).expect("protocol/examples/ssh 存在") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let original: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(name.starts_with("pair-request"), "不認得的範例 {name}");
        let reencoded = serde_json::to_value(serde_json::from_value::<SshPairRequest>(original.clone()).unwrap()).unwrap();
        assert_eq!(reencoded, original, "{name} 編解碼後不同");
        count += 1;
    }
    assert_eq!(count, 2);
}

#[test]
fn only_write_messages_are_marked_as_write() {
    let decode =
        |name: &str| -> ClientMessage { serde_json::from_str(&std::fs::read_to_string(protocol_directory().join("examples").join(name)).unwrap()).unwrap() };

    assert!(decode("client.pane-send-keys.json").is_write());
    assert!(decode("client.pane-send-text.json").is_write());
    assert!(decode("client.agent-prompt.json").is_write());
    assert!(!decode("client.hello.json").is_write());
    assert!(!decode("client.agents-list.json").is_write());
    assert!(decode("client.push-install.json").is_write());
    assert!(decode("client.push-remove.json").is_write());
    assert!(decode("client.push-update-muted.json").is_write());
    assert!(!decode("client.push-status.json").is_write());
    for name in [
        "client.workspace-create.json",
        "client.workspace-rename.json",
        "client.tab-rename.json",
        "client.workspace-close.json",
        "client.worktree-create.json",
        "client.agent-start.json",
    ] {
        assert!(decode(name).is_write(), "{name}");
    }
    assert!(decode("client.file-upload-start.json").is_write());
    assert!(decode("client.file-upload-chunk.json").is_write());
    assert!(decode("client.devices-revoke.json").is_write());
    assert!(!decode("client.devices-list.json").is_write());
    assert!(!decode("client.device-revoke-self.json").is_write());
    assert!(!decode("client.slash-list.json").is_write());
}
