use serde_json::{Value, json};

use super::*;
use crate::switch_observations::Observed;

const CASES: &str = include_str!("../../../../protocol/agent-controls-cases.json");

fn agent(name: &str) -> Option<AgentKind> {
    AgentKind::from_herdr(name)
}

fn transcript_facts(value: &Value) -> TranscriptFacts {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    TranscriptFacts {
        model: text("model"),
        effort: text("effort"),
        approval_policy: text("approval_policy"),
        permission_mode: text("permission_mode"),
        ultracode: text("ultracode"),
        observed_permission_modes: value
            .get("observed_permission_modes")
            .and_then(Value::as_array)
            .map(|modes| modes.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default(),
    }
}

fn as_json(controls: &Controls) -> Value {
    let protocol = |value: &ControlValue| serde_json::to_value(value.clone().into_protocol()).unwrap();
    let mut value = json!({
        "model": protocol(&controls.model),
        "effort": protocol(&controls.effort),
        "permission_mode": protocol(&controls.permission_mode),
        "permission_mode_options": controls.permission_mode_options,
        "effort_options": controls.effort_options,
    });
    if let Some(source) = controls.effort_options_source {
        value["effort_options_source"] = json!(source.wire());
    }
    if let Some(policy) = &controls.approval_policy {
        value["approval_policy"] = json!(policy);
    }
    value
}

#[test]
fn shared_cases_resolve_to_the_expected_controls() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let now = file["now"].as_u64().unwrap();
    let retention = file["statusFileRetentionSeconds"].as_u64().unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 30, "共用案例太少:{}", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let transcript = case.get("transcript").map(transcript_facts);
        let status_file = case.get("statusFile").and_then(|file| parse_status_file(file, now, retention));
        let model_catalog = case.get("modelCatalog").map(Value::to_string);
        let observed = case.get("switched").map(|switched| {
            let text = |key: &str| switched.get(key).and_then(Value::as_str).map(str::to_owned);
            Observed {
                model: text("model"),
                effort: text("effort"),
                permission_mode: text("permission_mode"),
                ultracode: text("ultracode"),
                plan_unreachable: switched["plan_unreachable"] == true,
            }
        });
        let inputs = Inputs {
            agent: agent(case["agent"].as_str().unwrap()),
            transcript: transcript.as_ref(),
            status_file: status_file.as_ref(),
            screen: case.get("screen").and_then(Value::as_str),
            model_catalog: model_catalog.as_deref(),
            observed: observed.as_ref(),
        };
        assert_eq!(as_json(&resolve(&inputs)), case["expect"], "{name}");
    }
}

const ULTRACODE_CASES: &str = include_str!("../../../../protocol/agent-controls-ultracode-cases.json");

/// 共用案例的畫面寫法:`@file:<名稱>`(真實錄製,可接 `|prepend:<行>`)或原文。
fn case_screen(spec: &str) -> String {
    let Some(rest) = spec.strip_prefix("@file:") else {
        return spec.to_owned();
    };
    let (name, prepend) = rest.split_once("|prepend:").map_or((rest, None), |(name, line)| (name, Some(line)));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../protocol/agent-controls-switch-screens")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|failure| panic!("讀不到畫面檔 {name}: {failure}"));
    match prepend {
        Some(line) => format!("{line}\n{text}"),
        None => text,
    }
}

#[test]
fn ultracode_shared_cases_resolve_to_the_expected_control() {
    let file: Value = serde_json::from_str(ULTRACODE_CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 12, "共用案例太少:{}", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let transcript = case.get("transcript").map(transcript_facts);
        let screen = case.get("screen").and_then(Value::as_str).map(case_screen);
        let controls = resolve(&Inputs {
            agent: agent(case["agent"].as_str().unwrap()),
            transcript: transcript.as_ref(),
            status_file: None,
            screen: screen.as_deref(),
            model_catalog: None,
            observed: None,
        });
        let actual = serde_json::to_value(controls.ultracode.into_protocol()).unwrap();
        assert_eq!(json!({"ultracode": actual}), case["expect"], "{name}");
    }
}

#[test]
fn the_ultracode_cases_cover_every_state_and_source() {
    let text = serde_json::from_str::<Value>(ULTRACODE_CASES).unwrap()["cases"].to_string();
    for needle in [
        r#""state":"known""#,
        r#""state":"unknown""#,
        r#""state":"unsupported""#,
        r#""source":"screen""#,
        r#""source":"transcript""#,
        r#""value":"on""#,
        r#""value":"off""#,
    ] {
        assert!(text.contains(needle), "共用案例沒有涵蓋 {needle}");
    }
}

#[test]
fn the_shared_cases_cover_every_state_and_source() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let text = file["cases"].to_string();
    for needle in [
        r#""state":"known""#,
        r#""state":"unknown""#,
        r#""state":"unsupported""#,
        r#""source":"status_line""#,
        r#""source":"transcript""#,
        r#""source":"screen""#,
    ] {
        assert!(text.contains(needle), "共用案例沒有涵蓋 {needle}");
    }
}

#[test]
fn unknown_controls_names_only_the_unreadable_ones() {
    let controls = resolve(&Inputs {
        agent: agent("claude"),
        transcript: Some(&TranscriptFacts {
            model: Some("claude-opus-5-5".to_owned()),
            ..TranscriptFacts::default()
        }),
        status_file: None,
        screen: None,
        model_catalog: None,
        observed: None,
    });
    assert_eq!(controls.unknown_controls(), vec!["effort", "permission_mode"]);
}

#[test]
fn an_unsupported_control_is_never_reported_as_unknown() {
    let controls = resolve(&Inputs {
        agent: agent("codex"),
        transcript: None,
        status_file: None,
        screen: None,
        model_catalog: None,
        observed: None,
    });
    assert_eq!(controls.permission_mode.state, ControlState::Unsupported);
    assert_eq!(controls.unknown_controls(), vec!["model", "effort"]);
}

#[test]
fn a_status_file_without_any_known_field_is_not_a_source() {
    let file = json!({"captured_at": 1_800_000_000u64, "session_id": "s", "status_line_input": {"context_window": {"used_percentage": 3}}});
    assert_eq!(parse_status_file(&file, 1_800_000_000, 604_800), None);
}
