//! Antigravity 的可選模型(raychiutw/purrdr.host#413):執行固定參數的 `agy models`(輸出每行 `id<TAB>名稱`),
//! 記憶體快取 5 分鐘;失敗不快取。參數不來自 app。

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::cli_search::{child_path, locate};

/// 快取多久;模型很少變,而 `agy models` 要連線。
const CACHE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// 等 `agy models` 的上限。
const TIMEOUT: Duration = Duration::from_secs(20);
/// 讀輸出的上限(防止失控的程式)。
const MAXIMUM_OUTPUT_BYTES: u64 = 256 * 1024;

/// `agy models` 的一個模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityModel {
    /// `--model` 收的值(例如 `gemini-4-neon-high`)。
    pub id: String,
    /// 給人看的名稱(例如 `Gemini Neon (High)`)。
    pub label: String,
}

/// 上次讀到清單的時間與內容。
type CachedList = (Instant, Vec<AntigravityModel>);

/// 要執行的 agy 與它的快取。
#[derive(Debug, Clone, Default)]

pub struct AntigravityModels {
    /// `None`:每次執行時才找(agy 可能在主機服務啟動後才安裝)。
    program: Option<PathBuf>,
    /// 執行檔後面、`models` 前面固定的參數(測試的假 agy)。
    program_arguments: Vec<String>,
    cache: Arc<Mutex<Option<CachedList>>>,
}

impl AntigravityModels {
    /// 每次執行時才找 agy。
    pub fn search() -> Self {
        AntigravityModels::default()
    }

    /// 固定的執行檔與參數(測試)。
    pub fn at_path(program: PathBuf, program_arguments: Vec<String>) -> Self {
        AntigravityModels {
            program: Some(program),
            program_arguments,
            cache: Arc::default(),
        }
    }

    /// 目前可選的模型;agy 找不到、執行失敗、逾時或沒有任何模型時 `None`(不快取失敗)。
    pub(crate) async fn list(&self) -> Option<Vec<AntigravityModel>> {
        if let Some((read_at, models)) = self.cache.lock().unwrap().as_ref()
            && read_at.elapsed() < CACHE_LIFETIME
        {
            return Some(models.clone());
        }
        let models = self.run().await?;
        *self.cache.lock().unwrap() = Some((Instant::now(), models.clone()));
        Some(models)
    }

    async fn run(&self) -> Option<Vec<AntigravityModel>> {
        let program = self.program.clone().or_else(|| locate("agy"))?;
        let mut command = Command::new(&program);
        command
            .args(&self.program_arguments)
            .arg("models")
            .env("PATH", child_path(&program))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let mut bytes = Vec::new();
        let finished = tokio::time::timeout(TIMEOUT, async {
            stdout.take(MAXIMUM_OUTPUT_BYTES).read_to_end(&mut bytes).await.ok()?;
            child.wait().await.ok()
        })
        .await;
        let _ = child.start_kill();
        let status = finished.ok()??;
        if !status.success() {
            return None;
        }
        let models = parse(&String::from_utf8_lossy(&bytes));
        (!models.is_empty()).then_some(models)
    }
}

/// 每行 `id<TAB>名稱`;其他行(例如 `Fetching available models...`)與 id 不是單純名稱的行略過。
pub(crate) fn parse(output: &str) -> Vec<AntigravityModel> {
    output
        .lines()
        .filter_map(|line| {
            let (id, label) = line.split_once('\t')?;
            let (id, label) = (id.trim(), label.trim());
            (crate::launch_options::is_plain_value(id) && !label.is_empty()).then(|| AntigravityModel {
                id: id.to_owned(),
                label: label.to_owned(),
            })
        })
        .collect()
}
