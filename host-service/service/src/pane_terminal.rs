//! Pane 終端機(purrdr.ios#ADR-0005、#61):以子行程執行 `herdr terminal session control`(唯讀裝置用 `observe`),
//! 把 stdout 的 NDJSON 轉成協定訊息、把 app 的輸入寫進 stdin。這是主機服務唯一會執行的 herdr CLI(ADR-0010)。
//!
//! 實測行為見 `docs/research/terminal-session-control-macos.md`、`-windows.md`。

use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::herdr_cli::HerdrCli;
use crate::interpretation_diagnostics::{Interpretation, note_unknown};
use crate::protocol::{PaneTerminalCloseCode, PaneTerminalClosed, PaneTerminalEnding, PaneTerminalFrame, PaneTerminalOpen, ServerMessage};
use crate::terminal_close::{classify, classify_failure};
use crate::terminal_model::{Fed, StreamGuard, TerminalModels};

/// 格數上限(與 app 相同);herdr 會接受 5000 欄並回很大的 full frame。
pub const MAX_COLUMNS: i64 = 500;
pub const MAX_ROWS: i64 = 200;
/// 單則輸入的 base64 長度上限(64 KiB 的 bytes);herdr 收到 > 1 MiB 的單則會直接斷線。
pub const MAX_INPUT_BASE64_LENGTH: usize = (64 * 1024_usize).div_ceil(3) * 4;

/// control 關閉 stdin 後等 herdr 自己結束的時間，到了就結束子行程。
const RELEASE_GRACE: Duration = Duration::from_secs(2);
/// 失敗訊息保留的 stderr 長度。
const MAX_STDERR_BYTES: usize = 4096;

/// Windows:不開 console 視窗(背景執行檔沒有 console)。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// pane id 或 terminal id:不能以 `-` 開頭(會被當成選項)。
pub fn is_valid_target(target: &str) -> bool {
    !target.is_empty()
        && target.len() <= 128
        && !target.starts_with('-')
        && target
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, ':' | '_' | '-' | '.'))
}

pub fn is_valid_size(columns: i64, rows: i64) -> bool {
    (1..=MAX_COLUMNS).contains(&columns) && (1..=MAX_ROWS).contains(&rows)
}

/// 一條執行中的 Pane 終端機。drop 時關閉 stdin 並結束子行程(control 先等 herdr 自己 release)。
pub(crate) struct PaneTerminal {
    stdin: Option<ChildStdin>,
    /// drop 時通知讀取工作收尾。
    _stop: oneshot::Sender<()>,
}

impl PaneTerminal {
    /// 開始執行 herdr(`observe` 時只能看);之後的畫面更新與結束以開啟請求的 request_id 為串流識別碼送進 `outgoing`。
    pub fn spawn(
        herdr: &HerdrCli,
        request: &PaneTerminalOpen,
        observe: bool,
        outgoing: mpsc::Sender<ServerMessage>,
        models: TerminalModels,
    ) -> std::io::Result<PaneTerminal> {
        let mut command = Command::new(herdr.program());
        command
            .args(herdr.leading_arguments())
            .args(["terminal", "session", if observe { "observe" } else { "control" }, &request.target])
            .args(["--cols", &request.columns.to_string(), "--rows", &request.rows.to_string()]);
        if request.takeover == Some(true) && !observe {
            command.arg("--takeover");
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let (stop, stopped) = oneshot::channel();
        let grace = if observe { Duration::ZERO } else { RELEASE_GRACE };
        let model = ModelFeed::new(models, request.target.clone());
        tokio::spawn(relay(child, request.request_id.clone(), outgoing, stopped, grace, model));
        Ok(PaneTerminal { stdin, _stop: stop })
    }

    /// 寫一行 herdr 的 control 訊息。herdr 已結束時忽略(結束會另外以 `pane.terminal.closed` 告知)。
    pub async fn write(&mut self, message: Value) {
        let Some(stdin) = self.stdin.as_mut() else { return };
        let mut line = serde_json::to_vec(&message).expect("control 訊息可序列化");
        line.push(b'\n');
        if stdin.write_all(&line).await.is_err() {
            self.stdin = None;
        }
    }

    pub async fn input(&mut self, bytes: String) {
        self.write(json!({"type": "terminal.input", "bytes": bytes})).await;
    }

    pub async fn resize(&mut self, columns: i64, rows: i64) {
        self.write(json!({"type": "terminal.resize", "cols": columns, "rows": rows, "cell_width_px": 0, "cell_height_px": 0}))
            .await;
    }

    /// `source` 是 herdr 的 wheel／page_key(page_key 由 herdr 依 Pane 狀態捲 scrollback 或送 Page 鍵)。
    pub async fn scroll(&mut self, direction: &str, lines: i64, column: i64, row: i64, source: &str) {
        self.write(json!({
            "type": "terminal.scroll", "direction": direction, "lines": lines, "source": source,
            "column": column, "row": row, "modifiers": 0,
        }))
        .await;
    }
}

/// herdr stdout 的一行(只取轉接需要的欄位;常駐觀察者也用)。
#[derive(Deserialize)]
pub(crate) struct HerdrLine {
    #[serde(rename = "type")]
    pub kind: String,
    pub seq: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub full: Option<bool>,
    pub bytes: Option<String>,
    pub reason: Option<String>,
}

/// 讀 stdout 轉成協定訊息，直到 herdr 結束或被要求收尾。
async fn relay(
    mut child: Child,
    stream_id: String,
    outgoing: mpsc::Sender<ServerMessage>,
    stopped: oneshot::Receiver<()>,
    grace: Duration,
    mut model: ModelFeed,
) {
    // 歷史讀取期間被擋下的畫面(手機沒收到):放行後要補一則完整畫面,之後的差異才接得上(#408)。
    let mut held = false;
    let mut last_seq = 0;
    let stderr = child.stderr.take().map(|stderr| tokio::spawn(read_stderr(stderr)));
    let Some(stdout) = child.stdout.take() else { return };
    let mut lines = BufReader::new(stdout).lines();
    let mut stopped = stopped;
    let mut stop_deadline: Option<Instant> = None;
    let mut closed_reason: Option<(String, PaneTerminalCloseCode)> = None;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break };
                let Ok(herdr) = serde_json::from_str::<HerdrLine>(&line) else { continue };
                let message = match herdr.kind.as_str() {
                    "terminal.frame" => match frame(&stream_id, herdr) {
                        Some(frame) => {
                            // 先進 model 再送給 app:app 收到畫面時，重播已經包含它。
                            // 歷史讀取中(herdr 的畫面是捲動後的 viewport)不外送;之後的重播帶的是還原後的真實畫面(#408)。
                            match model.route(&stream_id, &mut held, &mut last_seq, frame) {
                                Some(frame) => ServerMessage::PaneTerminalFrame(frame),
                                None => continue,
                            }
                        }
                        None => continue,
                    },
                    "terminal.closed" => {
                        let reason = herdr.reason.unwrap_or_default();
                        let code = classify(&reason);
                        if code == PaneTerminalCloseCode::Unknown {
                            // 只記類別(原文不進 log);herdr 版本主機服務沒有讀它,記 unknown。
                            note_unknown(Interpretation::TerminalClose, None);
                        }
                        if code == PaneTerminalCloseCode::Exited {
                            model.release();
                        }
                        closed_reason = Some((reason, code));
                        break;
                    }
                    _ => continue,
                };
                if outgoing.send(message).await.is_err() && stop_deadline.is_none() {
                    // app 的連線已經結束。
                    stop_deadline = Some(Instant::now() + grace);
                }
            }
            _ = model.ended.changed(), if held => {
                if model.models.history_is_idle(&model.target) {
                    held = false;
                    if let Some(frame) = model.resync_frame(&stream_id, last_seq)
                        && outgoing.send(ServerMessage::PaneTerminalFrame(frame)).await.is_err()
                        && stop_deadline.is_none()
                    {
                        stop_deadline = Some(Instant::now() + grace);
                    }
                }
            }
            _ = &mut stopped, if stop_deadline.is_none() => stop_deadline = Some(Instant::now() + grace),
            _ = tokio::time::sleep_until(stop_deadline.unwrap_or_else(Instant::now)), if stop_deadline.is_some() => {
                let _ = child.kill().await;
                // observe 不會自己送 closed:由主機服務補上(app 已關閉時送不出去也沒關係)。
                let _ = outgoing.try_send(closed(&stream_id, PaneTerminalEnding::Closed, Some("detached".into()), Some(PaneTerminalCloseCode::Detached), None, None));
                return;
            }
        }
    }
    let ending = match closed_reason {
        Some((reason, code)) => closed(&stream_id, PaneTerminalEnding::Closed, Some(reason), Some(code), None, None),
        None => {
            // 沒有 terminal.closed 就結束:exit 0 是連線被切(超大輸入、herdr client 被殺);非 0 是 herdr 沒跑起來。
            let status = tokio::time::timeout(RELEASE_GRACE, child.wait()).await;
            let exit_code = status.ok().and_then(Result::ok).and_then(|status| status.code()).unwrap_or(0);
            if exit_code == 0 {
                closed(&stream_id, PaneTerminalEnding::Disconnected, None, None, None, None)
            } else {
                let message = match stderr {
                    Some(task) => tokio::time::timeout(RELEASE_GRACE, task).await.ok().and_then(Result::ok).unwrap_or_default(),
                    None => String::new(),
                };
                let code = classify_failure(&message);
                if code == PaneTerminalCloseCode::Unknown {
                    note_unknown(Interpretation::TerminalClose, None);
                }
                closed(
                    &stream_id,
                    PaneTerminalEnding::Failed,
                    None,
                    Some(code),
                    Some(i64::from(exit_code)),
                    Some(message),
                )
            }
        }
    };
    let _ = outgoing.send(ending).await;
    if tokio::time::timeout(RELEASE_GRACE, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

/// 一條串流餵給 Pane 的 headless model(#202)。串流開著的期間常駐觀察者的畫面不餵入(`_stream` drop 時恢復)。
struct ModelFeed {
    models: TerminalModels,
    target: String,
    /// 歷史讀取結束的通知。
    ended: tokio::sync::watch::Receiver<u64>,
    _stream: StreamGuard,
}

impl ModelFeed {
    fn new(models: TerminalModels, target: String) -> ModelFeed {
        ModelFeed {
            _stream: models.attach_stream(&target),
            ended: models.subscribe_history_end(),
            models,
            target,
        }
    }

    /// 一則 herdr 畫面該怎麼送給手機:`None` 不送(歷史讀取中被擋下);否則回要送的畫面。
    /// `held` 表示這條串流有畫面被擋下過(手機少了差異),`last_seq` 是最後被擋下那則的 seq。
    fn route(&self, stream_id: &str, held: &mut bool, last_seq: &mut i64, frame: PaneTerminalFrame) -> Option<PaneTerminalFrame> {
        match self.feed(&frame) {
            Fed::Hold => {
                *held = true;
                *last_seq = frame.seq;
                None
            }
            Fed::Forward if *held => {
                // 放行後第一則:手機少了被擋下的差異,這則差異接不上。model 已含它,改送完整畫面(seq 用這則的,單調不倒退)。
                *held = false;
                Some(self.resync_frame(stream_id, frame.seq).unwrap_or(frame))
            }
            _ => Some(frame),
        }
    }

    /// model 目前的畫面,包成一則完整畫面更新(歷史讀取擋下了差異畫面後,手機用它重新同步)。
    fn resync_frame(&self, stream_id: &str, seq: i64) -> Option<PaneTerminalFrame> {
        let (width, height, bytes) = self.models.screen_frame(&self.target)?;
        Some(PaneTerminalFrame {
            stream_id: stream_id.to_owned(),
            seq,
            width: i64::try_from(width).ok()?,
            height: i64::try_from(height).ok()?,
            full: true,
            bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    fn feed(&self, frame: &PaneTerminalFrame) -> Fed {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&frame.bytes) else {
            return Fed::NoModel;
        };
        let (Ok(width), Ok(height)) = (usize::try_from(frame.width), usize::try_from(frame.height)) else {
            return Fed::NoModel;
        };
        // 已滿 16 份時不建立:這個 target 沒有重播(`invalid_message`),不擠掉別的 Pane。
        self.models.feed(&self.target, width, height, frame.full, &bytes)
    }

    fn release(&self) {
        self.models.release(&self.target);
    }
}

/// herdr 的 `terminal.closed` 原因是終端機結束(`terminal <id> exited`):Pane 已不在，model 不再有用。
/// detached(自己或別的 client 離開)、被接管等原因 Pane 還活著，model 保留。
pub(crate) fn pane_exited(reason: &str) -> bool {
    classify(reason) == PaneTerminalCloseCode::Exited
}

fn frame(stream_id: &str, herdr: HerdrLine) -> Option<PaneTerminalFrame> {
    Some(PaneTerminalFrame {
        stream_id: stream_id.to_owned(),
        seq: herdr.seq?,
        width: herdr.width?,
        height: herdr.height?,
        full: herdr.full.unwrap_or(false),
        bytes: herdr.bytes?,
    })
}

fn closed(
    stream_id: &str,
    ending: PaneTerminalEnding,
    reason: Option<String>,
    code: Option<PaneTerminalCloseCode>,
    exit_code: Option<i64>,
    message: Option<String>,
) -> ServerMessage {
    ServerMessage::PaneTerminalClosed(PaneTerminalClosed {
        stream_id: stream_id.to_owned(),
        ending,
        reason,
        code,
        exit_code,
        message,
    })
}

/// 讀完 stderr(不讀會讓 herdr 卡在寫入),保留最後 `MAX_STDERR_BYTES`。
async fn read_stderr(mut stderr: ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 1024];
    while let Ok(count) = stderr.read(&mut buffer).await {
        if count == 0 {
            break;
        }
        kept.extend_from_slice(&buffer[..count]);
        if kept.len() > MAX_STDERR_BYTES {
            kept.drain(..kept.len() - MAX_STDERR_BYTES);
        }
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

#[cfg(test)]
#[path = "pane_terminal_tests.rs"]
mod tests;
