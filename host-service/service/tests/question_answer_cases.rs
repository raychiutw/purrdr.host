//! AskUserQuestion 結果的結構化答案(raychiutw/purrdr.host#342、purrdr.ios spec #1401):
//! 與 app 共用 `protocol/question-answer-cases.json`,經對話紀錄解析後 toolResult 片段的
//! `outcome` 與 `answers` 必須與期望值完全相同(新舊兩種結果措辭、跳脫、多選、自訂文字、拒絕、先討論、看不懂)。

use purrdr_host_service::claude_transcript;
use serde_json::Value;

fn cases() -> Vec<Value> {
    let cases: Value = serde_json::from_str(include_str!("../../../protocol/question-answer-cases.json")).unwrap();
    cases["cases"].as_array().unwrap().clone()
}

/// 最後一則訊息裡的 toolResult 片段,序列化成送給 app 的樣子。
fn last_tool_result(lines: &[&str]) -> Value {
    let messages = claude_transcript::parse_lines(lines.iter().copied());
    let (_, message) = messages.last().expect("至少有一則訊息");
    let value = serde_json::to_value(message).unwrap();
    value["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["type"] == "toolResult")
        .cloned()
        .expect("最後一則訊息有 toolResult")
}

#[test]
fn every_shared_case_yields_the_expected_structured_answer() {
    let cases = cases();
    assert!(cases.len() >= 15, "案例太少:{}", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let lines: Vec<&str> = case["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect();
        let part = last_tool_result(&lines);
        let expected = &case["expected"];
        assert_eq!(
            part.get("outcome").cloned().unwrap_or(Value::Null),
            expected.get("outcome").cloned().unwrap_or(Value::Null),
            "outcome:{name}"
        );
        assert_eq!(
            part.get("answers").cloned().unwrap_or(Value::Null),
            expected.get("answers").cloned().unwrap_or(Value::Null),
            "answers:{name}"
        );
    }
}
