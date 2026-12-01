//! 同一個 Codex session 有多份 rollout 時讀哪一份(raychiutw/purrdr.host#137):`protocol/codex-rollout-cases.json`
//! 列出 app 與主機服務各自的結果，刻意的差異寫在案例裡;這裡驗主機服務那一欄。

use std::path::Path;

use purrdr_host_service::transcript::{self, AgentSessionInfo, TranscriptEnvironment, TranscriptFailure};
use serde_json::Value;

fn document() -> Value {
    serde_json::from_str(include_str!("../../../protocol/codex-rollout-cases.json")).unwrap()
}

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = relative.split('/').fold(root.to_owned(), |path, component| path.join(component));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// 主機服務對這個案例的結果：選到的檔案(家目錄底下、以 `/` 分段的相對路徑)或失敗原因。
fn host_service_result(session_id: &str, case: &Value) -> String {
    let home = tempfile::tempdir().unwrap();
    for file in case["files"].as_array().unwrap() {
        write_file(
            home.path(),
            file["path"].as_str().unwrap(),
            &format!("{}\n", file["firstLine"].as_str().unwrap()),
        );
    }
    let environment = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let session = AgentSessionInfo {
        agent: "codex".to_owned(),
        cwd: case["cwd"].as_str().unwrap().to_owned(),
        kind: "id".to_owned(),
        value: session_id.to_owned(),
    };
    match transcript::locate(&environment, &session) {
        Ok(path) => {
            let relative = path.strip_prefix(home.path()).unwrap();
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        }
        Err(TranscriptFailure::Ambiguous) => "ambiguous".to_owned(),
        Err(TranscriptFailure::Absent) => "absent".to_owned(),
        Err(TranscriptFailure::Compressed) => "compressed".to_owned(),
        Err(other) => format!("{other:?}"),
    }
}

#[test]
fn the_host_service_picks_the_rollout_each_case_expects() {
    let document = document();
    let session_id = document["sessionId"].as_str().unwrap();
    let mismatches: Vec<String> = document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|case| {
            let actual = host_service_result(session_id, case);
            (actual != case["expected"]["host-service"]).then(|| format!("{}\n  實際:{actual}\n  期望:{}", case["name"], case["expected"]["host-service"]))
        })
        .collect();
    assert!(mismatches.is_empty(), "{} 個案例不一致:\n{}", mismatches.len(), mismatches.join("\n"));
}

#[test]
fn the_cases_spell_out_where_the_app_and_the_host_service_differ() {
    let document = document();
    let differing = document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["expected"]["app"] != case["expected"]["host-service"])
        .count();
    assert!(differing >= 2, "應有 app 與主機服務刻意不同的案例");
}
