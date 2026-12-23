use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use super::*;
use crate::agent_controls::{Controls, Inputs, TranscriptFacts};

const CASES: &str = include_str!("../../../../protocol/agent-controls-switch-cases.json");

fn screens_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/agent-controls-switch-screens")
}

fn file(name: &str) -> String {
    fs::read_to_string(screens_directory().join(name)).unwrap_or_else(|failure| panic!("讀不到畫面檔 {name}: {failure}"))
}

/// 共用案例的畫面寫法(見案例檔的 description)。
fn screen(spec: &str) -> String {
    let Some(rest) = spec.strip_prefix('@') else {
        return spec.to_owned();
    };
    let (kind, argument) = rest.split_once(':').unwrap();
    match kind {
        "file" => {
            if let Some((name, line)) = argument.split_once("|prepend:") {
                format!("{line}\n{}", file(name))
            } else if let Some((name, change)) = argument.split_once("|replace:") {
                let (from, to) = change.split_once("=>").unwrap();
                let original = file(name);
                assert!(original.contains(from), "{name} 沒有可換的 {from}");
                original.replacen(from, to, 1)
            } else {
                file(argument)
            }
        }
        "claude" => {
            let marker = match argument {
                "normal" => "  ? for shortcuts",
                "acceptEdits" => "  ⏵⏵ accept edits on (shift+tab to cycle)",
                "plan" => "  ⏸ plan mode on (shift+tab to cycle)",
                "bypassPermissions" => "  ⏵⏵ bypass permissions on (shift+tab to cycle)",
                "auto" => "  ⏵⏵ auto mode on (shift+tab to cycle)",
                "dontAsk" => "  ⏵⏵ don't ask on (shift+tab to cycle)",
                other => panic!("不認得的模式 {other}"),
            };
            format!("╭──────────────╮\n│ > ▌          │\n╰──────────────╯\n{marker}\n")
        }
        "composer" => {
            let rule = "─".repeat(60);
            format!("{rule}\n❯\u{a0}{argument}\n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n")
        }
        "output" => format!("❯ /command\n  ⎿  {argument}\n\n{}", file("claude-idle.txt")),
        // 把提示列的「s … this session only」段拿掉(模擬找不到只用在這個 session 的鍵)。
        "without-s" => {
            let text = file(argument);
            let stripped = text.replace("s to use this session only · ", "").replace("s for this session only · ", "");
            assert_ne!(stripped, text, "{argument} 沒有可拿掉的 s 段");
            stripped
        }
        "effort-panel" => {
            let (levels, current) = argument.split_once('|').unwrap();
            effort_panel(&levels.split(',').collect::<Vec<_>>(), current)
        }
        other => panic!("不認得的畫面寫法 {other}"),
    }
}

/// 只有指定層級的 /effort 面板(版面同真實錄製:`▲` 在軌道上對著目前層級,下一行是層級名)。
fn effort_panel(levels: &[&str], current: &str) -> String {
    let mut names = String::from("   ");
    let mut centers = Vec::new();
    for level in levels {
        let start = names.chars().count();
        names.push_str(level);
        centers.push((*level, start + level.chars().count() / 2));
        names.push_str("     ");
    }
    let width = names.trim_end().chars().count();
    let column = centers.iter().find(|(level, _)| *level == current).unwrap().1;
    let track: String = (0..width)
        .map(|index| {
            if index < 3 {
                ' '
            } else if index == column {
                '▲'
            } else {
                '─'
            }
        })
        .collect();
    format!(
        "{}\n   Effort\n\n   Faster   Smarter\n{track}\n{}\n\n   ←/→ to adjust · Enter to confirm · s for this session only · Esc to cancel\n",
        "▔".repeat(40),
        names.trim_end()
    )
}

/// 按順序回畫面、記下送出的鍵的模擬 Pane;按鍵送出一律成功。
struct ScriptedPane {
    screens: Vec<String>,
    reads: usize,
    sent: Vec<String>,
    recorded: Option<String>,
}

impl ScriptedPane {
    fn new(screens: Vec<String>) -> Self {
        ScriptedPane {
            screens,
            reads: 0,
            sent: Vec::new(),
            recorded: None,
        }
    }
}

impl Pane for ScriptedPane {
    async fn screen(&mut self) -> Option<String> {
        let index = self.reads.min(self.screens.len().checked_sub(1)?);
        self.reads += 1;
        Some(self.screens[index].clone())
    }

    async fn send_text(&mut self, text: &str) -> bool {
        self.sent.push(format!("text:{text}"));
        true
    }

    async fn send_keys(&mut self, keys: &[&str]) -> bool {
        self.sent.push(format!("keys:{}", keys.join(",")));
        true
    }

    async fn recorded_ultracode(&mut self) -> Option<String> {
        self.recorded.clone()
    }

    async fn pause(&mut self) {}
}

fn controls_for(agent: AgentKind, observed: &[String]) -> Controls {
    resolve(&Inputs {
        agent: Some(agent),
        transcript: Some(&TranscriptFacts {
            observed_permission_modes: observed.to_vec(),
            ..TranscriptFacts::default()
        }),
        status_file: None,
        screen: None,
        model_catalog: None,
        observed: None,
    })
}

fn run(case: &Value) -> (Report, Vec<String>) {
    let agent = AgentKind::from_herdr(case["agent"].as_str().unwrap()).unwrap();
    let observed: Vec<String> = case
        .get("observedPermissionModes")
        .and_then(Value::as_array)
        .map(|modes| modes.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let controls = controls_for(agent, &observed);
    let screens = case
        .get("screens")
        .and_then(Value::as_array)
        .map(|screens| screens.iter().map(|spec| screen(spec.as_str().unwrap())).collect())
        .unwrap_or_default();
    let mut pane = ScriptedPane::new(screens);
    pane.recorded = case.get("recorded").and_then(Value::as_str).map(str::to_owned);
    let report = futures_lite_block_on(switch(
        &mut pane,
        &Request {
            agent,
            status: wire(&case["status"]),
            control: wire(&case["control"]),
            value: case["value"].as_str().unwrap(),
            controls: &controls,
        },
    ));
    (report, pane.sent)
}

/// 案例檔裡手寫的 wire 值解成 codegen 的列舉;不認得的值會變成 `Unrecognized`,下面的斷言就會紅。
fn wire<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

fn futures_lite_block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
}

#[test]
fn shared_cases_switch_as_expected() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 35, "共用案例太少:{}", cases.len());
    let failed: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let (report, sent) = run(case);
            let expect = &case["expect"];
            let wanted: Vec<&str> = case["sent"].as_array().unwrap().iter().map(|sent| sent.as_str().unwrap()).collect();
            let matches = report.outcome == wire::<AgentSwitchOutcome>(&expect["outcome"])
                && report.reason == expect.get("reason").map(wire::<AgentSwitchReason>)
                && report.verified.as_deref() == expect["verified"].as_str()
                && sent == wanted;
            (!matches).then(|| format!("{}: {:?}/{:?} sent {sent:?}", case["name"], report.outcome, report.reason))
        })
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_shared_cases_cover_every_outcome_and_reason() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    let text = file["cases"].to_string();
    for needle in [
        r#""outcome":"switched""#,
        r#""outcome":"unsupported""#,
        r#""outcome":"busy""#,
        r#""outcome":"not_applied""#,
        r#""reason":"agent_unsupported""#,
        r#""reason":"value_not_offered""#,
        r#""reason":"waiting_for_answer""#,
        r#""reason":"working""#,
        r#""reason":"screen_unreadable""#,
        r#""reason":"panel_not_found""#,
        r#""reason":"not_reached""#,
        r#""reason":"mode_not_in_cycle""#,
        r#""reason":"input_not_empty""#,
    ] {
        assert!(text.contains(needle), "共用案例沒有涵蓋 {needle}");
    }
}

#[test]
fn a_refused_switch_sends_nothing_and_does_not_read_the_screen() {
    let file: Value = serde_json::from_str(CASES).unwrap();
    for case in file["cases"].as_array().unwrap() {
        if matches!(case["expect"]["outcome"].as_str(), Some("unsupported" | "busy")) && case.get("screens").is_none() {
            let (_, sent) = run(case);
            assert!(sent.is_empty(), "{}", case["name"]);
        }
    }
}

#[test]
fn the_real_model_panel_is_parsed_with_its_current_row_and_cursor() {
    let panel = parse_panel(&file("claude-panel-model.txt")).expect("面板");
    let labels: Vec<&str> = panel.options.iter().map(|option| option.label.as_str()).collect();
    assert_eq!(labels, ["Default (recommended)", "Opus 5.5", "Fable 5.2", "Sonnet 5.5", "Haiku 5.5"]);
    assert_eq!(panel.options.iter().position(|option| option.is_current), Some(1));
    assert_eq!(panel.options.iter().position(|option| option.is_cursor), Some(1));
    assert!(panel.action_keys.iter().any(|key| key == "s"));
}

#[test]
fn the_real_effort_panel_reads_the_slider() {
    let panel = parse_panel(&file("claude-panel-effort.txt")).expect("面板");
    assert_eq!(
        panel.slider,
        Some((["low", "medium", "high", "xhigh", "max"].map(str::to_owned).to_vec(), Some(1)))
    );
}

#[test]
fn an_idle_screen_is_not_a_panel() {
    assert_eq!(parse_panel(&file("claude-idle.txt")), None);
}

#[test]
fn model_keys_match_names_ids_and_dates() {
    assert_eq!(model_key("Sonnet 5.5"), "sonnet 5 5");
    assert_eq!(model_key("claude-sonnet-5-5"), "sonnet 5 5");
    assert_eq!(model_key("claude-sonnet-5-5-20260101"), "sonnet 5 5");
    assert_eq!(model_key("claude-opus-5-5[1m]"), "opus 5 5");
    assert_ne!(model_key("Sonnet 5.5"), model_key("Sonnet 5.4"));
}

#[test]
fn needs_diagnostic_only_for_keys_sent_without_a_confirmed_result() {
    assert!(Report::not_applied(AgentSwitchReason::NotReached).needs_diagnostic());
    assert!(Report::not_applied(AgentSwitchReason::PanelNotFound).needs_diagnostic());
    assert!(Report::not_applied(AgentSwitchReason::ModeNotInCycle).needs_diagnostic());
    assert!(!Report::refused(AgentSwitchOutcome::Unsupported, AgentSwitchReason::ValueNotOffered).needs_diagnostic());
    assert!(!Report::switched("plan").needs_diagnostic());
}

/// 預設版面的面板頂端和對話框是同一種 `─`:只認得自己的面板,權限對話框不算(工作中對它按 Esc 等於拒絕)。
#[test]
fn a_permission_dialog_is_not_our_panel() {
    let rule = "─".repeat(60);
    let dialog = format!("{rule}\n Bash command\n\n   rm -rf build\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend\n");
    assert!(own_panel(&dialog).is_none());
    for name in [
        "claude-working-classic-panel-model.txt",
        "claude-working-classic-panel-effort.txt",
        "claude-working-classic-confirm.txt",
    ] {
        assert!(own_panel(&file(name)).is_some(), "{name}");
    }
    assert!(own_panel(&file("claude-working-fs-running.txt")).is_none());
    // 全螢幕版面的其他面板(使用者自己開的)也不替他關。
    let other = format!("{}\n   Background tasks\n\n   1 shell\n\n   Esc to close\n", "▔".repeat(40));
    assert!(own_panel(&other).is_none());
}
