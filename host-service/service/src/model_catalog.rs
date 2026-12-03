//! context 上限的模型目錄(raychiutw/purrdr.host#143):`protocol/model-catalog.json` 內嵌進執行檔，隨主機服務更新。

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

use serde::Deserialize;

/// 目錄原文。
pub const CATALOG_JSON: &str = include_str!("../../../protocol/model-catalog.json");

const ONE_MILLION_MARKER: &str = "[1m]";
const ONE_MILLION_WINDOW: i64 = 1_000_000;

#[derive(Deserialize)]
struct Catalog {
    models: Vec<CatalogModel>,
}

#[derive(Deserialize)]
struct CatalogModel {
    id: String,
    windows: Vec<i64>,
}

fn catalog() -> &'static [CatalogModel] {
    static CATALOG: OnceLock<Vec<CatalogModel>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str::<Catalog>(CATALOG_JSON).map(|catalog| catalog.models).unwrap_or_default())
}

/// 模型已用 `tokens` 時的 context 上限;查不到或分不出 200k／1M 時回 `None`(不猜)。
pub fn limit(model: &str, tokens: i64) -> Option<i64> {
    let model = model.to_ascii_lowercase();
    if model.contains(ONE_MILLION_MARKER) {
        return Some(ONE_MILLION_WINDOW);
    }
    let entry = catalog()
        .iter()
        .filter(|entry| is_prefix_of(&entry.id, &model))
        .max_by_key(|entry| entry.id.len())?;
    if let [only] = entry.windows[..] {
        return Some(only);
    }
    let mut fitting = entry.windows.iter().copied().filter(|window| *window >= tokens);
    match (fitting.next(), fitting.next()) {
        (Some(window), None) => Some(window),
        _ => None,
    }
}

/// Claude Code 模型目錄快取的大小上限(同 app 的 `ModelCatalogCommand.maximumBytes`)。
pub const CACHE_MAXIMUM_BYTES: u64 = 524_288;

/// Claude Code 的模型目錄快取(raychiutw/purrdr.host#167;同 app 的 `ModelCatalogCommand`):
/// `<設定資料夾>/cache/model-catalog/` 下最新的 `*-cc.json`,最多讀 `CACHE_MAXIMUM_BYTES`。沒有快取(或讀不到、是空的)回 `None`。
/// `configuration_directory` 是 `CLAUDE_CONFIG_DIR` 或 `~/.claude`。
pub fn read_claude_cache(configuration_directory: &Path) -> Option<String> {
    let directory = configuration_directory.join("cache").join("model-catalog");
    let newest = fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with("-cc.json"))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), entry.path()))
        })
        .max()?;
    let mut bytes = Vec::new();
    fs::File::open(newest.1).ok()?.take(CACHE_MAXIMUM_BYTES).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// `id` 是 `model` 的開頭，且後面接 `-`、`[` 或結束(`claude-opus-4` 不比對到 `claude-opus-45`)。
fn is_prefix_of(id: &str, model: &str) -> bool {
    model
        .strip_prefix(id)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-') || rest.starts_with('['))
}
