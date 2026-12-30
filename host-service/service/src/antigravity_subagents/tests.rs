use serde_json::json;

use super::*;

const ALPHA: &str = "02b22273-3469-4ffa-a09a-0a7a5a8eab11";
const BETA: &str = "d0330ec3-8e60-4839-9fd2-08c4dd5c43d8";

fn screen(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/agent-stop-screens/{name}.txt"));
    std::fs::read_to_string(path).unwrap()
}

struct Brain(tempfile::TempDir);

impl Brain {
    fn write(&self, conversation: &str, file: &str, object: &Value) {
        let path = self.0.path().join(conversation).join(".system_generated").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, object.to_string()).unwrap();
    }

    fn launch(&self, id: &str, name: &str, step: i64) {
        let about = json!({"conversationId": id, "subagentDescriptor": {"typeName": "self", "role": name},
            "state": "SUBAGENT_STATE_ALIVE", "spawnStepIndex": step});
        self.write("main", &format!("subagents/{id}.json"), &about);
        self.ask(id, "2026-12-29T23:19:36.5Z");
    }

    fn ask(&self, id: &str, timestamp: &str) {
        let file = format!("messages/{}.json", timestamp.replace(':', ""));
        self.write(id, &file, &json!({"sender": "main", "timestamp": timestamp, "content": "Check it"}));
    }

    fn tell(&self, id: &str, timestamp: &str, content: &str) {
        let message = json!({"sender": "system", "timestamp": timestamp, "content": content, "sourceMetadata": {"conversationId": id}});
        self.write("main", &format!("messages/{id}.json"), &message);
    }

    fn transcript(&self) -> std::path::PathBuf {
        self.0.path().join("main/.system_generated/logs/transcript.jsonl")
    }

    fn running(&self) -> Vec<String> {
        running(&self.transcript()).unwrap().into_iter().map(|agent| agent.name).collect()
    }
}

#[test]
fn what_the_main_conversation_was_told_decides_who_is_running() {
    let brain = Brain(tempfile::tempdir().unwrap());
    assert_eq!(brain.running(), Vec::<String>::new());

    brain.launch(BETA, "beta nap", 9);
    brain.launch(ALPHA, "alpha nap", 4);
    assert_eq!(brain.running(), ["alpha nap", "beta nap"]);

    brain.tell(
        ALPHA,
        "2026-12-29T23:19:58.608787Z",
        &format!("Subagent \"{ALPHA}\" has been explicitly canceled by the user"),
    );
    brain.tell(
        BETA,
        "2026-12-29T23:19:36.58Z",
        &format!("Subagent {BETA} has gone idle. This was the subagent's most recent response: done"),
    );
    let own = json!({"sender": format!("{ALPHA}/task-2"), "timestamp": "2026-12-29T23:19:58.7Z", "content": "was canceled"});
    brain.write(ALPHA, "messages/task.json", &own);
    assert_eq!(brain.running(), Vec::<String>::new());
    assert_eq!(fate(&brain.transcript(), ALPHA), Ok(Some(Fate::Killed)));
    assert_eq!(fate(&brain.transcript(), BETA), Ok(Some(Fate::Ended)));

    brain.ask(BETA, "2026-12-29T23:24:21Z");
    assert_eq!(brain.running(), ["beta nap"], "又交代了新的事就是又在跑");
}

#[test]
fn those_left_over_from_before_a_restart_are_not_on_the_screen() {
    let agent = |name: &str| Running {
        id: ALPHA.to_owned(),
        name: name.to_owned(),
        kind: Some("self".to_owned()),
        is_waiting: false,
        can_be_told_apart: true,
    };
    let kept = |name: &str| {
        let mut running = vec![agent("alpha nap"), agent("golf nap")];
        keep_shown(&screen(name), &mut running);
        running.into_iter().map(|agent| agent.name).collect::<Vec<_>>()
    };
    assert_eq!(kept("agy-waiting"), ["alpha nap"]);
    assert_eq!(kept("agy-none"), Vec::<String>::new());
    assert_eq!(kept("agy-many"), ["alpha nap", "golf nap"], "清單比畫面長,看不到全部");
    assert_eq!(kept("agy-detail"), ["alpha nap", "golf nap"], "看不到清單");
}

#[test]
fn a_cut_name_only_matches_what_it_starts() {
    let agent = Running {
        id: ALPHA.to_owned(),
        name: "Investigate the login flow of the settings page".to_owned(),
        kind: Some("self".to_owned()),
        is_waiting: false,
        can_be_told_apart: true,
    };
    assert!(is_row_of("Agent(self: Investigate the login flow of the settin...) ...", &agent));
    assert!(!is_row_of("Agent(self: Investigate the logout flow of the setti...) ...", &agent));
    assert!(!is_row_of("Agent(self: Investigate)  Waiting for 1 background task · 1s", &agent));
    assert!(!is_row_of("[07:21:32] sleep 240 running", &agent));
}
