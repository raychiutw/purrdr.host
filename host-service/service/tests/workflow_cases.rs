//! workflow 進度解析(raychiutw/purrdr.host#162):與 app 共用 `protocol/workflow-cases.json`,
//! 解析結果必須與期望值完全相同。

use purrdr_host_service::protocol::TranscriptWorkflowKind;
use purrdr_host_service::workflow_run;
use serde_json::Value;

fn cases() -> Vec<Value> {
    let vectors: Value = serde_json::from_str(include_str!("../../../protocol/workflow-cases.json")).unwrap();
    vectors["cases"].as_array().unwrap().clone()
}

fn source_of(case: &Value) -> TranscriptWorkflowKind {
    match case["source"].as_str().unwrap() {
        "run" => TranscriptWorkflowKind::Run,
        "journal" => TranscriptWorkflowKind::Journal,
        other => panic!("不認得的 source:{other}"),
    }
}

#[test]
fn every_shared_case_parses_to_the_expected_run() {
    let cases = cases();
    assert!(cases.len() >= 20, "案例太少:{}", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let parsed = workflow_run::parse(source_of(&case), case["content"].as_str().unwrap());
        let actual = parsed.map_or(Value::Null, |run| serde_json::to_value(run).unwrap());
        assert_eq!(actual, case["run"], "{name}");
    }
}

#[test]
fn which_phase_it_is_in_comes_from_what_the_script_declares() {
    let vectors: Value = serde_json::from_str(include_str!("../../../protocol/workflow-cases.json")).unwrap();
    for case in vectors["phase_cases"].as_array().unwrap() {
        let parsed = workflow_run::parse(source_of(case), case["content"].as_str().unwrap()).unwrap();
        let run = workflow_run::with_phase_position(parsed, case["script"].as_str());
        assert_eq!(
            (run.current_phase, run.phase_count),
            (case["current_phase"].as_i64(), case["phase_count"].as_i64()),
            "{}",
            case["name"]
        );
    }
}
