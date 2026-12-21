//! 常駐的 Pane terminal model(raychiutw/purrdr.host#202、ADR-0025):沒有人開終端機串流時也維護每個 Pane 的畫面與歷史。
//!
//! herdr 的畫面只經 `terminal session observe|control` 子行程送出，所以每個 Pane 常駐一條唯讀的
//! `herdr terminal session observe <pane> --cols <欄> --rows <列>`,格數取 snapshot 版面裡 pane 的實際大小
//! (herdr 0.9.5 實測:observe 收到的是自己要求格數的畫面，從左上角裁切，不會改 pane 的大小;只有開始時送一次完整重繪)。
//!
//! 何時補起、收掉由 Agent 觀察者驅動(`herdr_state` 的 pane 訂閱):訂閱上與 pane 增減時以 snapshot 對帳
//! ([`ResidentModels::reconcile`]),定時比對發現格數變了時也對帳;不另外輪詢 herdr。
//! 同時最多 [`MAX_MODELS`](crate::terminal_model::MAX_MODELS) 份 model:滿了的 Pane 沒有觀察者也沒有重播，有空位時下次對帳補上。

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::herdr_cli::HerdrCli;
use crate::herdr_state::PaneSizes;
use crate::pane_terminal::{HerdrLine, MAX_COLUMNS, MAX_ROWS, pane_exited};
use crate::terminal_model::{ResidentFeed, TerminalModels};

/// 觀察者結束後第一次重開前等多久，之後每次加倍。
const RETRY_INITIAL: Duration = Duration::from_secs(1);
/// 重開等待的上限;跑得比這久才結束的，下次從頭退避。
const RETRY_MAXIMUM: Duration = Duration::from_secs(60);
/// 為了取得完整重繪而重開時等多久。
const RESYNC_DELAY: Duration = Duration::from_millis(200);

/// Windows:不開 console 視窗(背景執行檔沒有 console)。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 啟動一個 Pane 的觀察者:(pane id, 欄, 列) → 執行中的 task。測試換成不執行子行程的假的。
pub(crate) type Launch = Arc<dyn Fn(String, usize, usize) -> JoinHandle<()> + Send + Sync>;

/// 各 Pane 的常駐觀察者。
pub(crate) struct ResidentModels {
    models: TerminalModels,
    launch: Launch,
    observers: HashMap<String, Observer>,
}

struct Observer {
    size: (usize, usize),
    task: JoinHandle<()>,
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ResidentModels {
    /// 以 herdr CLI 執行觀察者。
    pub(crate) fn new(herdr: HerdrCli, models: TerminalModels) -> Self {
        let feed = models.clone();
        let launch: Launch = Arc::new(move |pane_id, columns, rows| tokio::spawn(observe(herdr.clone(), feed.clone(), pane_id, columns, rows)));
        Self::with_launch(models, launch)
    }

    pub(crate) fn with_launch(models: TerminalModels, launch: Launch) -> Self {
        ResidentModels {
            models,
            launch,
            observers: HashMap::new(),
        }
    }

    /// 依 snapshot 的 pane 對帳:消失的 Pane 收掉觀察者並釋放 model;新的 Pane 建空 model 並開觀察者;
    /// 格數變了或觀察者已結束的重開。model 已滿時新的 Pane 不建立(不淘汰既有的)。
    pub(crate) fn reconcile(&mut self, panes: &PaneSizes, targets: &HashSet<String>) {
        let gone: Vec<String> = self.observers.keys().filter(|pane_id| !panes.contains_key(*pane_id)).cloned().collect();
        for pane_id in gone {
            self.observers.remove(&pane_id);
            self.models.release(&pane_id);
        }
        // 串流建的 model(terminal id、沒排上觀察者的 Pane)沒有觀察者可依,Pane 不在 snapshot 就釋放(#202)。
        let live: HashSet<String> = panes.keys().chain(targets).cloned().collect();
        self.models.release_missing(&live);
        for (pane_id, &size) in panes {
            if self
                .observers
                .get(pane_id)
                .is_some_and(|observer| observer.size == size && !observer.task.is_finished())
            {
                continue;
            }
            self.observers.remove(pane_id);
            let (columns, rows) = (size.0.min(MAX_COLUMNS as usize), size.1.min(MAX_ROWS as usize));
            if !self.models.ensure(pane_id, columns, rows) {
                continue;
            }
            let task = (self.launch)(pane_id.clone(), columns, rows);
            self.observers.insert(pane_id.clone(), Observer { size, task });
        }
    }

    /// 有觀察者的 Pane 數。
    #[cfg(test)]
    fn observed(&self) -> usize {
        self.observers.len()
    }
}

/// 一次觀察怎麼結束的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    /// herdr 回報終端機結束(Pane 關了)。
    Exited,
    /// model 要完整重繪才能繼續(串流剛結束):重開觀察者就會收到。
    NeedsFullFrame,
    /// 其他原因結束(herdr 沒跑、連線斷了、被接管等)。
    Disconnected,
}

/// 一個 Pane 的觀察者:執行 `observe` 直到 Pane 結束;其他原因結束時退避後重開。
async fn observe(herdr: HerdrCli, models: TerminalModels, pane_id: String, columns: usize, rows: usize) {
    let mut delay = RETRY_INITIAL;
    let mut previous = Ending::Disconnected;
    loop {
        let started = Instant::now();
        let ending = run_observe(&herdr, &models, &pane_id, columns, rows).await;
        match ending {
            Ending::Exited => {
                models.release(&pane_id);
                return;
            }
            // 連續兩次都要重繪(herdr 開始時沒送完整重繪)時改走退避，不快速重開。
            Ending::NeedsFullFrame if previous != Ending::NeedsFullFrame => tokio::time::sleep(RESYNC_DELAY).await,
            _ => {
                if started.elapsed() >= RETRY_MAXIMUM {
                    delay = RETRY_INITIAL;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(RETRY_MAXIMUM);
            }
        }
        previous = ending;
    }
}

async fn run_observe(herdr: &HerdrCli, models: &TerminalModels, pane_id: &str, columns: usize, rows: usize) -> Ending {
    let mut command = Command::new(herdr.program());
    command
        .args(herdr.leading_arguments())
        .args(["terminal", "session", "observe", pane_id])
        .args(["--cols", &columns.to_string(), "--rows", &rows.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let Ok(mut child) = command.spawn() else {
        return Ending::Disconnected;
    };
    let ending = match child.stdout.take() {
        Some(stdout) => relay(BufReader::new(stdout), models, pane_id).await,
        None => Ending::Disconnected,
    };
    // observe 不會因 stdin 關閉而結束(實測):由這裡結束。
    let _ = child.kill().await;
    ending
}

/// 讀觀察者的 stdout,把畫面餵進 model,直到結束。
pub(crate) async fn relay(reader: impl AsyncBufRead + Unpin, models: &TerminalModels, pane_id: &str) -> Ending {
    let mut lines = reader.lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(herdr) = serde_json::from_str::<HerdrLine>(&line) else { continue };
        match herdr.kind.as_str() {
            "terminal.frame" => {
                let Some((width, height, full, bytes)) = decode_frame(herdr) else { continue };
                if models.feed_resident(pane_id, width, height, full, &bytes) == ResidentFeed::NeedsFullFrame {
                    return Ending::NeedsFullFrame;
                }
            }
            "terminal.closed" => {
                return if pane_exited(&herdr.reason.unwrap_or_default()) {
                    Ending::Exited
                } else {
                    Ending::Disconnected
                };
            }
            _ => {}
        }
    }
    Ending::Disconnected
}

fn decode_frame(herdr: HerdrLine) -> Option<(usize, usize, bool, Vec<u8>)> {
    let width = usize::try_from(herdr.width?).ok()?;
    let height = usize::try_from(herdr.height?).ok()?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(herdr.bytes?).ok()?;
    Some((width, height, herdr.full.unwrap_or(false), bytes))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::terminal_model::MAX_MODELS;

    /// 記下啟動了哪些觀察者;`alive` 為 false 時觀察者立刻結束。
    #[derive(Clone, Default)]
    struct Launches(Arc<Mutex<Vec<(String, usize, usize)>>>);

    impl Launches {
        fn launch(&self, alive: bool) -> Launch {
            let launches = self.clone();
            Arc::new(move |pane_id, columns, rows| {
                launches.0.lock().unwrap().push((pane_id, columns, rows));
                tokio::spawn(async move {
                    if alive {
                        std::future::pending::<()>().await;
                    }
                })
            })
        }

        fn take(&self) -> Vec<(String, usize, usize)> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    impl ResidentModels {
        /// 只用 pane id 當存活的 target(不含 terminal id)對帳。
        fn reconcile_panes(&mut self, panes: &PaneSizes) {
            let live = panes.keys().cloned().collect();
            self.reconcile(panes, &live);
        }
    }

    fn panes(ids: impl IntoIterator<Item = usize>) -> PaneSizes {
        ids.into_iter().map(|index| (format!("w1:p{index:02}"), (80, 24))).collect()
    }

    fn frame_line(width: usize, height: usize, full: bool, text: &str) -> String {
        let bytes = base64::engine::general_purpose::STANDARD.encode(format!("\x1b[1;1H{text}"));
        format!(r#"{{"type":"terminal.frame","seq":1,"width":{width},"height":{height},"full":{full},"bytes":"{bytes}"}}"#)
    }

    fn replay_text(models: &TerminalModels, pane_id: &str) -> String {
        String::from_utf8_lossy(&models.replay(pane_id).expect("有 model").bytes).into_owned()
    }

    #[tokio::test]
    async fn new_panes_get_an_empty_model_and_an_observer_at_their_size() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        resident.reconcile_panes(&PaneSizes::from([("w1:p1".to_owned(), (120, 40)), ("w1:p2".to_owned(), (900, 300))]));
        let mut launched = launches.take();
        launched.sort();
        // 超過協定上限的格數夾進範圍內。
        assert_eq!(launched, [("w1:p1".to_owned(), 120, 40), ("w1:p2".to_owned(), 500, 200)]);
        let summary = models.replay("w1:p1").expect("沒有任何畫面前就能重播").summary;
        assert_eq!((summary.width, summary.height, summary.history_lines), (120, 40, 0));
    }

    #[tokio::test]
    async fn beyond_sixteen_panes_the_rest_get_neither_model_nor_observer() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        resident.reconcile_panes(&panes(0..MAX_MODELS + 1));
        assert_eq!(models.len(), MAX_MODELS);
        assert_eq!(resident.observed(), MAX_MODELS);
        assert_eq!(launches.take().len(), MAX_MODELS);
        // 依 pane id 排序補，最後一個沒有空位。
        assert!(models.replay(&format!("w1:p{MAX_MODELS:02}")).is_none());
        // 再對帳一次也不淘汰既有的、不重開。
        resident.reconcile_panes(&panes(0..MAX_MODELS + 1));
        assert!(launches.take().is_empty());
        assert_eq!(models.len(), MAX_MODELS);
    }

    #[tokio::test]
    async fn closed_panes_release_their_model_and_free_a_slot() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        resident.reconcile_panes(&panes(0..MAX_MODELS + 1));
        launches.take();
        let mut remaining = panes(0..MAX_MODELS + 1);
        remaining.remove("w1:p03");
        resident.reconcile_panes(&remaining);
        assert!(models.replay("w1:p03").is_none(), "關掉的 Pane 釋放 model");
        let waiting = format!("w1:p{MAX_MODELS:02}");
        assert!(models.replay(&waiting).is_some(), "空出的名額給沒排上的 Pane");
        assert_eq!(launches.take(), [(waiting, 80, 24)]);
        assert_eq!(models.len(), MAX_MODELS);
    }

    #[tokio::test]
    async fn closing_a_pane_releases_the_model_a_stream_made_for_its_terminal_id() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        assert_eq!(models.feed("term_1", 80, 24, true, b"x"), crate::terminal_model::Fed::Forward);
        let live = HashSet::from(["w1:p01".to_owned(), "term_1".to_owned()]);
        resident.reconcile(&panes([1]), &live);
        assert!(models.replay("term_1").is_some(), "Pane 還在，它的 terminal id 開的串流 model 保留");

        resident.reconcile(&PaneSizes::new(), &HashSet::new());

        assert!(models.replay("w1:p01").is_none());
        assert!(
            models.replay("term_1").is_none(),
            "Pane 關了，串流 detach 後留下的 model 也要釋放，不能佔著 16 個名額之一"
        );
        assert_eq!(models.len(), 0);
    }

    #[tokio::test]
    async fn a_pane_without_a_resident_observer_does_not_leak_its_stream_model_when_it_closes() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        // 這個 Pane 還沒被對帳看過(沒有常駐觀察者),只有串流為它建了 model。
        assert_eq!(models.feed("w1:p99", 80, 24, true, b"x"), crate::terminal_model::Fed::Forward);
        resident.reconcile(&panes([1]), &HashSet::from(["w1:p01".to_owned()]));

        assert!(models.replay("w1:p99").is_none(), "不在 snapshot 裡、沒有串流開著的 model 要釋放");
        assert!(models.replay("w1:p01").is_some());
    }

    #[tokio::test]
    async fn a_model_with_a_stream_still_open_is_kept_until_the_stream_ends() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        let guard = models.attach_stream("term_2");
        assert_eq!(models.feed("term_2", 80, 24, true, b"x"), crate::terminal_model::Fed::Forward);

        resident.reconcile(&PaneSizes::new(), &HashSet::new());
        assert!(models.replay("term_2").is_some(), "串流還開著不釋放(新 Pane 可能還沒進 snapshot)");

        drop(guard);
        resident.reconcile(&PaneSizes::new(), &HashSet::new());
        assert!(models.replay("term_2").is_none());
    }

    #[tokio::test]
    async fn resized_or_finished_observers_are_relaunched_and_others_are_left_running() {
        let models = TerminalModels::default();
        let launches = Launches::default();
        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(false));
        resident.reconcile_panes(&panes([1]));
        assert_eq!(launches.take().len(), 1);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        resident.reconcile_panes(&panes([1]));
        assert_eq!(launches.take(), [("w1:p01".to_owned(), 80, 24)], "已結束的觀察者重開");

        let mut resident = ResidentModels::with_launch(models.clone(), launches.launch(true));
        resident.reconcile_panes(&panes([2]));
        launches.take();
        resident.reconcile_panes(&panes([2]));
        assert!(launches.take().is_empty(), "格數沒變、還在跑的不重開");
        resident.reconcile_panes(&PaneSizes::from([("w1:p02".to_owned(), (100, 30))]));
        assert_eq!(launches.take(), [("w1:p02".to_owned(), 100, 30)]);
    }

    #[tokio::test]
    async fn relay_feeds_frames_until_the_pane_exits() {
        let models = TerminalModels::default();
        assert!(models.ensure("w1:p1", 30, 8));
        let output = [
            frame_line(30, 8, true, "first"),
            "not json".to_owned(),
            frame_line(30, 8, false, "second"),
            r#"{"type":"terminal.closed","reason":"terminal term_1 exited"}"#.to_owned(),
            frame_line(30, 8, false, "after"),
        ]
        .join("\n");
        assert_eq!(relay(output.as_bytes(), &models, "w1:p1").await, Ending::Exited);
        let text = replay_text(&models, "w1:p1");
        assert!(text.contains("second") && !text.contains("after"));
    }

    #[tokio::test]
    async fn relay_ends_for_other_closings_and_for_a_needed_full_frame() {
        let models = TerminalModels::default();
        assert!(models.ensure("w1:p1", 30, 8));
        let detached = r#"{"type":"terminal.closed","reason":"detached"}"#;
        assert_eq!(relay(detached.as_bytes(), &models, "w1:p1").await, Ending::Disconnected);
        assert_eq!(relay(&b""[..], &models, "w1:p1").await, Ending::Disconnected);

        drop(models.attach_stream("w1:p1"));
        let diff = frame_line(30, 8, false, "diff");
        assert_eq!(relay(diff.as_bytes(), &models, "w1:p1").await, Ending::NeedsFullFrame);
    }

    #[tokio::test]
    async fn relay_drops_frames_while_a_stream_is_open() {
        let models = TerminalModels::default();
        assert!(models.ensure("w1:p1", 30, 8));
        let _stream = models.attach_stream("w1:p1");
        let output = frame_line(30, 8, true, "resident");
        assert_eq!(relay(output.as_bytes(), &models, "w1:p1").await, Ending::Disconnected);
        assert!(!replay_text(&models, "w1:p1").contains("resident"));
    }
}
