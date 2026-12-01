//! context 上限的模型目錄(raychiutw/purrdr.host#143):`protocol/model-catalog.json` 內嵌進執行檔，隨主機服務更新。

use std::sync::OnceLock;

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

/// `id` 是 `model` 的開頭，且後面接 `-`、`[` 或結束(`claude-opus-4` 不比對到 `claude-opus-45`)。
fn is_prefix_of(id: &str, model: &str) -> bool {
    model
        .strip_prefix(id)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-') || rest.starts_with('['))
}
