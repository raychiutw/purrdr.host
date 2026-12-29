//! Orca 對話的方案用量:假 Orca 與 app 端的共用步驟(`claude_plan_usage`、`codex_usage` 共用)。

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::fake_orca::FakeOrca;
use super::{HANG_LIMIT, TestClient, TestHostService};

pub const CHAT: &str = "orca:chat-a";
pub const TERMINAL: &str = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
const PANE_KEY: &str = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";

pub async fn orca_with_a_chat(agent: &str) -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", "session-a");
    orca.change_row("chat-a", json!({ "agent": agent }));
    orca
}

/// 一個跑著 `agent` 的終端機 Agent,對話紀錄在 `transcript`。
pub async fn orca_with_a_terminal(agent: &str, transcript: &Path) -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_terminal(PANE_KEY, "root-t");
    orca.change_row("root-t", json!({ "agent": agent }));
    orca.name_conversation(PANE_KEY);
    orca.change_agent_status(
        PANE_KEY,
        json!({ "agentType": agent, "providerSession": { "key": "session_id", "id": "provider-root-t", "transcriptPath": transcript } }),
    );
    orca
}

/// Orca `agentSession.accountUsage` 的回覆:5 小時與 7 天用量。
pub fn account_usage(account: Value) -> Value {
    json!({ "status": "ok", "account": account, "rateLimits": rate_limits(7.0, 8.0) })
}

pub fn rate_limits(five_hour: f64, week: f64) -> Value {
    json!({
        "provider": "claude", "status": "ok", "error": null, "updatedAt": 1_767_225_600_000_u64,
        "session": { "usedPercent": five_hour, "windowMinutes": 300, "resetsAt": 1_893_553_445_000_u64, "resetDescription": null },
        "weekly": { "usedPercent": week, "windowMinutes": 10080, "resetsAt": null, "resetDescription": null },
    })
}

pub fn reported_periods(five_hour: f64, week: f64) -> Value {
    json!([
        { "kind": "five_hour", "used_percentage": five_hour, "resets_at": "2030-01-02T03:04:05Z" },
        { "kind": "week", "used_percentage": week },
    ])
}

/// app 連上、看得到 `pane` 之後送出用量請求。
pub struct App {
    client: TestClient,
}

impl App {
    pub async fn connect(service: &TestHostService, pane: &str) -> App {
        let mut client = TestClient::connect(service).await;
        let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
            "accepts_agent_sources": true, "accepts_herdr_state": true});
        assert_eq!(client.request(hello).await["type"], "welcome");
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        loop {
            let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
            let agents = list["agents"].as_array().into_iter().flatten();
            // 終端機 Agent 要等認出對話紀錄,列表才有 `conversation`。
            if agents.clone().any(|agent| agent["pane_id"] == pane && agent["conversation"].is_string()) {
                return App { client };
            }
            assert!(tokio::time::Instant::now() < deadline, "沒有看到 {pane}:{list}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub async fn usage(&mut self, kind: &str, pane: &str) -> Value {
        self.client
            .request(json!({"type": format!("usage.{kind}"), "request_id": "usage", "pane_id": pane}))
            .await
    }

    pub async fn refreshed_usage(&mut self, kind: &str, pane: &str) -> Value {
        self.client
            .request(json!({"type": format!("usage.{kind}"), "request_id": "refresh", "pane_id": pane, "refresh": true}))
            .await
    }
}
