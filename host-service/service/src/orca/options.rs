//! Orca 原生聊天的 `agentSession.options`。

use std::time::Duration;

use serde_json::{Value, json};

use super::calls::OrcaCalls;
use crate::protocol::TranscriptContext;

/// 讀不到就當沒有,不讓開對話跟著等。
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn read(calls: &OrcaCalls, session_id: &str) -> Option<Value> {
    let options = calls.call("agentSession.options", json!({ "sessionId": session_id }));
    tokio::time::timeout(TIMEOUT, options).await.ok()?.ok()
}

/// Orca 的 context 用量讀數:已用量與視窗大小分開到達,各自以最新的為準。
#[derive(Debug, Clone, Default)]
pub(super) struct ContextReading {
    used: Option<Value>,
    window: Option<i64>,
}

impl ContextReading {
    pub fn of_options(options: Option<&Value>) -> ContextReading {
        let mut reading = ContextReading::default();
        if let Some(options) = options {
            reading.merge(&options["contextUsage"]["current"]);
        }
        reading
    }

    pub fn merge(&mut self, usage: &Value) {
        if usage["used"].is_object() {
            self.used = Some(usage["used"].clone());
        }
        if let Some(window) = positive(&usage["window"]["tokens"]) {
            self.window = Some(window);
        }
    }

    /// 只有 `report` 與 `estimate` 算得出目前的 token 數;其他(百分比、不知道)不猜。
    pub fn context(&self) -> Option<TranscriptContext> {
        let used = self.used.as_ref()?;
        match used["kind"].as_str()? {
            "report" => Some(TranscriptContext {
                tokens: count(&used["usedTokens"])?,
                limit: positive(&used["windowTokens"]).or(self.window),
            }),
            "estimate" => {
                let usage = &used["usage"];
                let kinds = ["inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens"];
                Some(TranscriptContext {
                    tokens: kinds.iter().map(|kind| count(&usage[*kind])).sum::<Option<i64>>()?,
                    limit: self.window,
                })
            }
            _ => None,
        }
    }
}

fn count(value: &Value) -> Option<i64> {
    value.as_i64().filter(|tokens| *tokens >= 0)
}

fn positive(value: &Value) -> Option<i64> {
    value.as_i64().filter(|tokens| *tokens > 0)
}
