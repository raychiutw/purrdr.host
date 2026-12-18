//! Pane 終端機結束原因的共用案例(raychiutw/purrdr.host#350、purrdr.ios spec #1401):與 app 共用
//! `protocol/terminal-close-cases.json`,herdr `terminal.closed` 的原文經主機分類後必須與期望的錯誤碼完全相同。
//!
//! 期望值是人工依 app 現行規則與真實錄製寫成的,**不由實作產生**;分類規則改了要先改案例檔,看到紅燈才改實作。

use purrdr_host_service::protocol::PaneTerminalCloseCode;
use purrdr_host_service::terminal_close::{classify, classify_failure};
use serde_json::{Value, json};

const CASES: &str = include_str!("../../../protocol/terminal-close-cases.json");

fn code_of(name: &str) -> PaneTerminalCloseCode {
    serde_json::from_value(json!(name)).unwrap_or_else(|error| panic!("不認得的錯誤碼 {name}: {error}"))
}

#[test]
fn every_shared_case_is_classified_as_expected() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let expected = code_of(case["expected"].as_str().unwrap());
        let actual = classify(case["reason"].as_str().unwrap());
        if actual != expected {
            failures.push(format!("{name}: 實際 {actual:?},期望 {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn every_shared_failure_case_is_classified_as_expected() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["failed_cases"].as_array().unwrap();
    assert!(cases.iter().any(|case| case["expected"] == "herdr_not_installed") && cases.iter().any(|case| case["expected"] == "unknown"));
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        assert!(case["basis"].as_str().is_some_and(|basis| !basis.is_empty()), "{name}: 要寫依據");
        let expected = code_of(case["expected"].as_str().unwrap());
        let actual = classify_failure(case["stderr"].as_str().unwrap());
        if actual != expected {
            failures.push(format!("{name}: 實際 {actual:?},期望 {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_case_file_covers_every_code_and_states_its_basis() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    for code in ["detached", "taken_over", "already_attached", "not_found", "exited", "unknown"] {
        assert!(cases.iter().any(|case| case["expected"] == code), "沒有 {code} 案例");
    }
    assert!(
        cases.iter().all(|case| case["basis"].as_str().is_some_and(|basis| !basis.is_empty())),
        "每個案例都要寫依據"
    );
}

#[test]
fn the_wire_names_are_stable() {
    for (code, name) in [
        (PaneTerminalCloseCode::Detached, "detached"),
        (PaneTerminalCloseCode::TakenOver, "taken_over"),
        (PaneTerminalCloseCode::AlreadyAttached, "already_attached"),
        (PaneTerminalCloseCode::NotFound, "not_found"),
        (PaneTerminalCloseCode::Exited, "exited"),
        (PaneTerminalCloseCode::HerdrNotInstalled, "herdr_not_installed"),
        (PaneTerminalCloseCode::Unknown, "unknown"),
    ] {
        assert_eq!(serde_json::to_value(code).unwrap(), json!(name));
    }
}

#[test]
fn a_code_from_a_newer_host_decodes_as_unrecognized() {
    assert_eq!(code_of("something_new"), PaneTerminalCloseCode::Unrecognized);
}
