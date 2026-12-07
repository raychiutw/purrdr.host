//! Codex 的核准與提問(raychiutw/purrdr.host#211):daemon 發起的請求轉成既有的 Agent 請求(核准卡、提問卡),
//! 手機的回答回給 daemon;另一端先答(`serverRequest/resolved`)或斷線就撤卡。
//!
//! 常駐、不依附任何裝置連線:herdr 裡每個 Codex Pane 的 thread 一條 daemon 連線,加入規則與即時層相同
//! (`codex_live::join`:只加入 daemon 已載入的 thread,絕不啟動任何程式)。看不懂或不能照實呈現的請求
//! (網路核准、`item/permissions`、MCP elicitation、不知道改了什麼的檔案變更)不開卡,留給電腦上的 TUI。
//! 請求內容只在記憶體與連線上,不寫進任何紀錄檔。

// daemon 的傳輸是 unix socket;其他平台不常駐連線。
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::agent_kind::AgentKind;
use crate::agent_requests::{AgentRequests, Content, Receipt, Resolution, Seed};
use crate::claude_hook::input_digest;
use crate::codex_live;
use crate::http::ServiceContext;
use crate::protocol::{
    AgentRequestKind, AgentRequestOutcome, PermissionContent, PermissionDecision, Question, QuestionAction, QuestionAnswer, QuestionContent, QuestionOption,
};
use crate::question_confirmation::Confirmation;
use crate::question_request::{AskedQuestion, Reply, complete_answers};
use crate::transcript::{self, AgentSessionInfo};

const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
const FILE_APPROVAL: &str = "item/fileChange/requestApproval";
const USER_INPUT: &str = "item/tool/requestUserInput";
const RESOLVED: &str = "serverRequest/resolved";
/// 等 daemon 收下拒絕理由的上限。
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// 查 rollout 結果的間隔。
const POLL_INTERVAL: Duration = Duration::from_millis(25);

// MARK: - 裝置的回答

/// 權限回答變成要給 daemon 的內容。核准回覆沒有理由欄位,理由另放 `reason`(以 `turn/steer` 送)。
pub(crate) fn decision_output(decision: PermissionDecision, message: Option<&str>) -> Result<Value, String> {
    match decision {
        PermissionDecision::AllowOnce => Ok(json!({"result": {"decision": "accept"}})),
        // `decline`:拒絕但這一輪繼續(`cancel` 會中斷整輪,理由就沒有地方可去)。
        PermissionDecision::Deny => Ok(json!({"result": {"decision": "decline"}, "reason": reason_of(message)})),
        PermissionDecision::ClaudeOption => Err("Codex has no options here; answer allow_once or deny".to_owned()),
        PermissionDecision::Unrecognized => Err("decision is not recognized".to_owned()),
    }
}

fn reason_of(message: Option<&str>) -> Option<&str> {
    message.map(str::trim).filter(|message| !message.is_empty())
}

/// 帶理由拒絕 Codex 核准時,等 daemon 回應理由有沒有收下;其他回答沒有這件事(`None`)。
pub(crate) async fn reason_delivery(content: &Content, decision: PermissionDecision, message: Option<&str>) -> Option<bool> {
    let Content::CodexApproval { delivered } = content else {
        return None;
    };
    if decision != PermissionDecision::Deny || reason_of(message).is_none() {
        return None;
    }
    let mut delivered = delivered.clone();
    let waited = tokio::time::timeout(DELIVERY_TIMEOUT, delivered.wait_for(Option::is_some)).await;
    Some(matches!(waited, Ok(Ok(value)) if *value == Some(true)))
}

/// 提問回答變成 daemon 的回覆。daemon 只有「回答」,沒有先討論與取消。
pub(crate) fn reply(content: &Content, answer: &QuestionAnswer) -> Result<Reply, String> {
    let Content::CodexQuestion {
        questions, ids, allow_other, ..
    } = content
    else {
        return Err("the request is not a question".to_owned());
    };
    if answer.action != QuestionAction::Answer {
        return Err("Codex questions can only be answered; discuss or cancel on the computer".to_owned());
    }
    let sent_answers = complete_answers(questions, &answer.answers)?;
    let custom_not_allowed =
        questions.iter().zip(allow_other).zip(&answer.answers).any(|((question, allow_other), item)| {
            !allow_other && !question.labels.is_empty() && item.text.as_deref().is_some_and(|text| !text.trim().is_empty())
        });
    if custom_not_allowed {
        return Err("this question only takes its options".to_owned());
    }
    let answers: Map<String, Value> = ids
        .iter()
        .zip(&sent_answers)
        .map(|(id, (_, text))| (id.clone(), json!({"answers": [text]})))
        .collect();
    Ok(Reply {
        output: json!({"result": {"answers": answers}}),
        sent_answers,
    })
}

/// 以 rollout 裡這次呼叫的 `function_call_output` 確認結果;時限內沒出現回無法確認。
pub(crate) async fn confirm(receipt: Receipt, sent_answers: Option<Vec<(String, String)>>, wait: Duration) -> Confirmation {
    let Content::CodexQuestion { questions, ids, call_id, .. } = receipt.content else {
        return Confirmation::Unconfirmed;
    };
    let path = PathBuf::from(receipt.transcript_path);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let (path_for_read, call_id, offset) = (path.clone(), call_id.clone(), receipt.transcript_offset);
        let found = crate::http::blocking(move || recorded_answers(&path_for_read, offset, &call_id)).await;
        if let Some(answers) = found {
            let actual: Vec<(String, String)> = questions
                .iter()
                .zip(&ids)
                .filter_map(|(question, id)| {
                    let parts: Vec<&str> = answers.get(id)?.get("answers")?.as_array()?.iter().filter_map(Value::as_str).collect();
                    (!parts.is_empty()).then(|| (question.question.clone(), parts.join(", ")))
                })
                .collect();
            return if actual.is_empty() {
                Confirmation::Gone
            } else if sent_answers.as_ref() == Some(&actual) {
                Confirmation::Adopted
            } else {
                Confirmation::AnsweredElsewhere(actual)
            };
        }
        if tokio::time::Instant::now() >= deadline {
            return Confirmation::Unconfirmed;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// rollout 自 `offset` 起,`call_id` 的結果裡的 `answers`。
fn recorded_answers(path: &std::path::Path, offset: u64, call_id: &str) -> Option<Map<String, Value>> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).find_map(|line| {
        let payload = line.get("payload")?;
        if payload.get("type")?.as_str()? != "function_call_output" || payload.get("call_id")?.as_str()? != call_id {
            return None;
        }
        let output: Value = serde_json::from_str(payload.get("output")?.as_str()?).ok()?;
        output.get("answers")?.as_object().cloned()
    })
}

// MARK: - 常駐連線

/// 要接上的一個 thread。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Target {
    thread_id: String,
    pane_id: String,
    session_id: String,
    rollout: PathBuf,
}

#[cfg(not(unix))]
pub(crate) fn spawn(_context: &ServiceContext) -> Option<JoinHandle<()>> {
    None
}

/// 啟動常駐的監看;沒有開、或不知道 Codex 的家目錄時不啟動。
#[cfg(unix)]
pub(crate) fn spawn(context: &ServiceContext) -> Option<JoinHandle<()>> {
    let environment = context.transcripts.clone();
    if !context.codex_live.requests || (environment.home.is_none() && environment.codex_home.is_none()) {
        return None;
    }
    let (state, requests) = (context.agent_state.clone(), context.agent_requests.clone());
    let (retry, limit) = (context.codex_live.retry, context.approval_wait);
    Some(tokio::spawn(async move {
        let socket = codex_live::control_socket(&transcript::codex_home(&environment));
        // 中止這個 task 時 JoinSet 一起中止,開著的卡隨之撤下。
        let mut connections = JoinSet::new();
        let mut attached: HashMap<Target, tokio::task::AbortHandle> = HashMap::new();
        loop {
            // daemon 沒在跑就什麼都不查。
            let wanted = if socket.exists() {
                match state.snapshot().await {
                    Ok(snapshot) => {
                        let environment = environment.clone();
                        Some(crate::http::blocking(move || targets(&environment, &snapshot)).await)
                    }
                    Err(_) => None,
                }
            } else {
                Some(HashSet::new())
            };
            if let Some(wanted) = wanted {
                attached.retain(|target, connection| {
                    let keep = wanted.contains(target);
                    if !keep {
                        connection.abort();
                    }
                    keep
                });
                for target in wanted {
                    attached.entry(target.clone()).or_insert_with(|| {
                        let (socket, requests) = (socket.clone(), requests.clone());
                        connections.spawn(async move {
                            loop {
                                if let Ok((daemon, _)) = codex_live::join(&socket, &target.thread_id).await {
                                    serve(daemon, &target, &requests, limit).await;
                                }
                                tokio::time::sleep(retry).await;
                            }
                        })
                    });
                }
            }
            while connections.try_join_next().is_some() {}
            tokio::time::sleep(retry).await;
        }
    }))
}

/// herdr 裡找得到 rollout 的 Codex Pane。
fn targets(environment: &transcript::TranscriptEnvironment, snapshot: &Value) -> HashSet<Target> {
    let agents = snapshot["snapshot"]["agents"].as_array().map(Vec::as_slice).unwrap_or_default();
    agents
        .iter()
        .filter_map(|agent| {
            let name = agent["agent"].as_str()?;
            if AgentKind::from_herdr(name) != Some(AgentKind::Codex) {
                return None;
            }
            let session = AgentSessionInfo {
                agent: name.to_owned(),
                cwd: agent["cwd"].as_str().unwrap_or_default().to_owned(),
                kind: agent["agent_session"]["kind"].as_str()?.to_owned(),
                value: agent["agent_session"]["value"].as_str()?.to_owned(),
            };
            let rollout = transcript::locate(environment, &session).ok()?;
            Some(Target {
                thread_id: transcript::codex_thread_id(&rollout)?,
                pane_id: agent["pane_id"].as_str()?.to_owned(),
                session_id: session.value,
                rollout,
            })
        })
        .collect()
}

/// 一張開著的卡。
struct Card {
    /// daemon 的請求 id。
    rpc_id: Value,
    agent_request_id: String,
    turn_id: String,
    delivered: watch::Sender<Option<bool>>,
}

/// 一條已加入 thread 的連線,直到斷線。離開時 `waiting` 隨之 drop,還開著的卡以 `gone` 撤下。
#[cfg(unix)]
async fn serve(mut daemon: codex_live::Daemon, target: &Target, requests: &AgentRequests, limit: Duration) {
    let mut cards: Vec<Card> = Vec::new();
    let mut waiting = JoinSet::new();
    // item id → 檔案變更內容(核准請求本身不帶)。
    let mut file_changes: HashMap<String, Value> = HashMap::new();
    // turn/steer 的請求 id → 要回報的卡。
    let mut steering: HashMap<u64, watch::Sender<Option<bool>>> = HashMap::new();
    let (answers, mut answered) = mpsc::unbounded_channel::<(String, Value)>();
    loop {
        tokio::select! {
            message = daemon.next() => {
                let Some(message) = message else {
                    return;
                };
                let params = &message["params"];
                let Some(method) = message["method"].as_str() else {
                    if let Some(delivered) = message["id"].as_u64().and_then(|id| steering.remove(&id)) {
                        let _ = delivered.send(Some(message.get("result").is_some()));
                    }
                    continue;
                };
                if params["threadId"].as_str() != Some(target.thread_id.as_str()) {
                    continue;
                }
                match (method, message.get("id")) {
                    ("item/started", None) if params["item"]["type"] == "fileChange" => {
                        if let Some(id) = params["item"]["id"].as_str() {
                            file_changes.insert(id.to_owned(), params["item"]["changes"].clone());
                        }
                    }
                    ("item/completed", None) => {
                        if let Some(id) = params["item"]["id"].as_str() {
                            file_changes.remove(id);
                        }
                    }
                    ("turn/completed", None) => {
                        for card in cards.iter().filter(|card| params["turn"]["id"] == card.turn_id.as_str()) {
                            requests.close(&card.agent_request_id, AgentRequestOutcome::Gone);
                        }
                    }
                    (RESOLVED, None) => {
                        // 手機答的卡這時已經結束,close 不做事;還開著的就是另一端先答了。
                        for card in cards.iter().filter(|card| card.rpc_id == params["requestId"]) {
                            requests.close(&card.agent_request_id, AgentRequestOutcome::AnsweredOnTerminal);
                        }
                        cards.retain(|card| card.rpc_id != params["requestId"]);
                    }
                    (_, Some(rpc_id)) => {
                        let (delivered, delivery) = watch::channel(None);
                        let Some(seed) = seed(method, params, target, &file_changes, delivery) else {
                            continue;
                        };
                        let Ok(open) = requests.open(seed) else {
                            continue;
                        };
                        let agent_request_id = open.agent_request_id().to_owned();
                        cards.push(Card {
                            rpc_id: rpc_id.clone(),
                            agent_request_id: agent_request_id.clone(),
                            turn_id: params["turnId"].as_str().unwrap_or_default().to_owned(),
                            delivered,
                        });
                        let answers = answers.clone();
                        waiting.spawn(async move {
                            if let Resolution::Answered(output) = open.wait(limit).await {
                                let _ = answers.send((agent_request_id, output));
                            }
                        });
                    }
                    _ => {}
                }
            }
            Some((agent_request_id, output)) = answered.recv() => {
                // resolved 可能比回答先處理到,卡已經移除:daemon 已經有答案,不再回。
                let Some(index) = cards.iter().position(|card| card.agent_request_id == agent_request_id) else {
                    continue;
                };
                let card = cards.remove(index);
                // 理由先送:那一輪還停在核准上,理由會和拒絕結果一起進到下一次模型呼叫。
                if let Some(reason) = output["reason"].as_str() {
                    let params = json!({"threadId": target.thread_id, "expectedTurnId": card.turn_id,
                        "input": [{"type": "text", "text": reason}]});
                    let Ok(id) = daemon.start(codex_live::STEER, params).await else {
                        return;
                    };
                    steering.insert(id, card.delivered);
                }
                if daemon.respond(&card.rpc_id, output["result"].clone()).await.is_err() {
                    return;
                }
            }
            Some(_) = waiting.join_next() => {}
        }
    }
}

/// daemon 的請求變成 Agent 請求;不處理的回 `None`(留給 TUI)。
fn seed(method: &str, params: &Value, target: &Target, file_changes: &HashMap<String, Value>, delivered: watch::Receiver<Option<bool>>) -> Option<Seed> {
    let (tool_name, tool_input) = match method {
        COMMAND_APPROVAL => {
            if params["kind"].as_str().is_some_and(|kind| kind != "command") || !params["networkApprovalContext"].is_null() {
                return None;
            }
            let mut input = Map::new();
            input.insert("command".to_owned(), json!(params["command"].as_str()?));
            copy(params, &mut input, "cwd", "cwd");
            copy(params, &mut input, "reason", "description");
            ("Bash", Value::Object(input))
        }
        FILE_APPROVAL => {
            let mut input = Map::new();
            input.insert("changes".to_owned(), file_changes.get(params["itemId"].as_str()?)?.clone());
            copy(params, &mut input, "reason", "description");
            copy(params, &mut input, "grantRoot", "grant_root");
            ("apply_patch", Value::Object(input))
        }
        USER_INPUT => return question_seed(params, target),
        _ => return None,
    };
    // 沒有「允許一次」可選的請求,手機的兩顆鈕不能照實表達。
    let accepts = params["availableDecisions"]
        .as_array()
        .is_none_or(|decisions| decisions.iter().any(|decision| decision == "accept"));
    accepts.then(|| Seed {
        kind: AgentRequestKind::Permission,
        pane_id: target.pane_id.clone(),
        session_id: target.session_id.clone(),
        tool_name: tool_name.to_owned(),
        input_digest: input_digest(&tool_input),
        permission: Some(PermissionContent {
            tool_name: tool_name.to_owned(),
            tool_input_json: tool_input.to_string(),
            options: Vec::new(),
        }),
        question: None,
        transcript_path: target.rollout.to_string_lossy().into_owned(),
        content: Content::CodexApproval { delivered },
    })
}

fn copy(params: &Value, input: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(text) = params[from].as_str() {
        input.insert(to.to_owned(), json!(text));
    }
}

fn question_seed(params: &Value, target: &Target) -> Option<Seed> {
    let asked = params["questions"].as_array().filter(|asked| !asked.is_empty())?;
    let (mut questions, mut shown, mut ids, mut allow_other) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut secret = false;
    for entry in asked {
        let text = entry["question"].as_str()?.to_owned();
        let options: Vec<QuestionOption> = entry["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|option| {
                Some(QuestionOption {
                    label: option["label"].as_str()?.to_owned(),
                    description: option["description"].as_str().map(str::to_owned),
                    preview: None,
                })
            })
            .collect::<Option<_>>()?;
        ids.push(entry["id"].as_str()?.to_owned());
        // daemon 的 `isOther` 對應內部與協定的 `allow_other`(可否自訂答案),全 host 只有這一行用 daemon 的名稱。
        let custom_allowed = entry["isOther"].as_bool().unwrap_or(false);
        allow_other.push(custom_allowed);
        // 密碼之類的答案不經手機。
        secret |= entry["isSecret"].as_bool().unwrap_or(false);
        questions.push(AskedQuestion {
            question: text.clone(),
            multi_select: false,
            labels: options.iter().map(|option| option.label.clone()).collect(),
        });
        shown.push(Question {
            question: text,
            header: entry["header"].as_str().map(str::to_owned),
            // 只在「有選項又不能自訂」時才送 false;純文字題與可自訂的題目省略。
            allow_other: (!custom_allowed && !options.is_empty()).then_some(false),
            options,
            multi_select: false,
        });
    }
    Some(Seed {
        kind: AgentRequestKind::Question,
        pane_id: target.pane_id.clone(),
        session_id: target.session_id.clone(),
        tool_name: "request_user_input".to_owned(),
        input_digest: input_digest(&params["questions"]),
        permission: None,
        question: Some(QuestionContent {
            questions: shown,
            discuss_available: Some(false),
            terminal_only: secret.then_some(true),
        }),
        transcript_path: target.rollout.to_string_lossy().into_owned(),
        content: Content::CodexQuestion {
            questions,
            ids,
            allow_other,
            call_id: params["itemId"].as_str()?.to_owned(),
        },
    })
}

#[cfg(test)]
mod tests;
