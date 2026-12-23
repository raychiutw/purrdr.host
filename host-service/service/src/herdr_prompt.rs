use std::time::Duration;

use serde_json::{Value, json};

use crate::herdr_client::HerdrFailure;
use crate::herdr_state::HerdrState;
use crate::protocol::{AgentStatus, PromptWait};

/// 送出確認:文字寫進終端機後等 Agent 反應的時間，與補 Enter 之後再等的時間(與 app 的 SSH 作法相同)。
const CONFIRM_WAIT: Duration = Duration::from_millis(3500);
const ENTER_WAIT: Duration = Duration::from_millis(2500);

#[derive(Debug, Default)]
pub(crate) struct Submitted {
    pub delivery: Option<String>,
    pub submit_confirmed: Option<bool>,
    pub enter_sent: Option<bool>,
}

pub(crate) async fn submit(
    state: &HerdrState,
    pane_id: &str,
    text: &str,
    expected_session: Option<&str>,
    wait: Option<PromptWait>,
) -> Result<Submitted, HerdrFailure> {
    let mut params = json!({"target": pane_id, "text": text});
    let mut herdr_wait = Duration::ZERO;
    let waited = wait.is_some();
    if let Some(wait) = wait {
        herdr_wait = Duration::from_millis(u64::try_from(wait.timeout_ms).unwrap_or(0));
        params["wait"] = json!({"until": wait.until, "timeout_ms": wait.timeout_ms});
    }
    let result = state.client().request_waiting("agent.prompt", params, herdr_wait).await?;
    let mut submitted = Submitted {
        delivery: result["delivery"].as_str().map(str::to_owned),
        ..Submitted::default()
    };
    // 只有 prompt 路徑(帶 wait)才確認;slash／`!` 指令不帶 wait，不等也不補 Enter。
    if waited && submitted.delivery.as_deref() == Some("written_to_pty") {
        confirm_written(state, pane_id, expected_session, &result, &mut submitted).await;
    }
    Ok(submitted)
}

/// herdr 只回報文字寫進終端機時，照 SSH 的規則確認(raychiutw/purrdr.host#107):等 Agent 進入 working／blocked,
/// 沒反應就重讀狀態，只有 idle／done(且 session 沒換)才補一個 Enter,再等一次。Codex 沒有送達回條，不處理。
async fn confirm_written(state: &HerdrState, pane_id: &str, expected_session: Option<&str>, result: &Value, submitted: &mut Submitted) {
    let agent = &result["agent"];
    if agent["agent"].as_str().is_none_or(|kind| kind == "codex") {
        return;
    }
    match agent["agent_status"].as_str() {
        // 原本就在工作(prompt 只會排隊)或已停下來問問題:不用等。
        Some("working" | "blocked") => {
            submitted.submit_confirmed = Some(true);
            return;
        }
        Some("idle" | "done") => {}
        _ => return,
    }
    // 送出後的序號基準:等待期間序號前進，代表 Agent 在我們開始等之前(或之間)已經工作過又回到 idle／done。
    let baseline = [agent["state_change_seq"].as_u64(), agent["completion_seq"].as_u64()];
    submitted.submit_confirmed = Some(false);
    match wait_for_reaction(state, pane_id, CONFIRM_WAIT).await {
        Ok(true) => {
            submitted.submit_confirmed = Some(true);
            return;
        }
        Ok(false) => {}
        Err(_) => return,
    }
    // 要寫入之後的狀態:舊的一份會讓已送出的 prompt 看起來沒動靜。
    let Ok(snapshot) = state.snapshot().await else {
        return;
    };
    let current = snapshot.agent(pane_id);
    let status = current.and_then(|agent| agent.agent_status);
    let session_matches = expected_session.is_none_or(|expected| snapshot.session_id(pane_id) == Some(expected));
    if !matches!(status, Some(AgentStatus::Idle | AgentStatus::Done)) || !session_matches {
        return;
    }
    // 序號已變動:Agent 曾經工作過，prompt 已被收下，不補 Enter(避免打進新輸入或確認對話框)。沒有序號欄位時維持保守行為。
    let advanced = current.is_some_and(|agent| {
        baseline
            .into_iter()
            .zip([agent.state_change_seq, agent.completion_seq])
            .any(|(before, now)| before.is_some() && now.is_some() && before != now)
    });
    if advanced {
        submitted.submit_confirmed = Some(true);
        return;
    }
    if state
        .client()
        .request("pane.send_keys", json!({"pane_id": pane_id, "keys": ["enter"]}))
        .await
        .is_err()
    {
        return;
    }
    submitted.enter_sent = Some(true);
    submitted.submit_confirmed = Some(matches!(wait_for_reaction(state, pane_id, ENTER_WAIT).await, Ok(true)));
}

/// `agent.wait` 等 Agent 進入 working／blocked;herdr 回 `timeout` 是 `Ok(false)`。
async fn wait_for_reaction(state: &HerdrState, pane_id: &str, timeout: Duration) -> Result<bool, HerdrFailure> {
    let params = json!({"target": pane_id, "until": ["working", "blocked"], "timeout_ms": timeout.as_millis()});
    match state.client().request_waiting("agent.wait", params, timeout).await {
        Ok(_) => Ok(true),
        Err(HerdrFailure::Herdr { code, .. }) if code == "timeout" => Ok(false),
        Err(failure) => Err(failure),
    }
}
