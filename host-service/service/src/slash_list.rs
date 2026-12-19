//! Claude 的 slash 清單(raychiutw/purrdr.host#106):`slash.list` 讀家目錄(`files.home`)底下的 `.claude`,
//! 規則比照 app 的 SSH 作法(`ClaudeSlashDiscovery`):使用者層的 skills／commands,加上已安裝且啟用的 plugin
//! (`plugin.json` 宣告了 skills／commands 路徑就只用宣告的,沒宣告才用預設的 `skills/`、`commands/`)。
//! 帶 `Context`(raychiutw/purrdr.host#176)時再加專案層(`<專案>/.claude` 的 skills、commands、settings、專案層 plugin)
//! 與對話紀錄 `skill_listing` 的 session 層 skill;專案資料夾與對話紀錄都由主機服務從 herdr snapshot 決定。
//!
//! 只讀檔案、不執行任何指令。每個檔案先解析 symlink,實際位置必須在家目錄(或解析後的 `.claude`)之內、
//! 不在排除清單、不在主機服務資料夾;plugin 宣告的路徑不可含 `..`。只讀 frontmatter 開頭的一小段，
//! 且只留名稱、說明與參數提示,絕不回傳檔案內容。大小與數量都有上限。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::Value;

use crate::host_files;
use crate::protocol::SlashCommandEntry;

/// 回傳的指令數上限;更多時以 `truncated` 告知。
pub const MAXIMUM_COMMANDS: usize = 2000;
/// 最多看幾個目錄項目就停(限制工作量，不只是回覆大小)。
const MAXIMUM_SCANNED_ENTRIES: usize = 20_000;
/// 指令資料夾的遞迴深度上限(也擋 symlink 造成的迴圈)。
const MAXIMUM_DEPTH: usize = 8;
/// 最多處理幾個已安裝的 plugin。
const MAXIMUM_PLUGINS: usize = 200;
/// JSON 設定檔(installed_plugins.json、settings.json、plugin.json)的大小上限。
const MAXIMUM_JSON_BYTES: u64 = 1024 * 1024;
/// 每個 SKILL.md／指令檔只讀開頭這麼多 bytes(frontmatter 在最前面)。
const MAXIMUM_FRONTMATTER_BYTES: u64 = 16 * 1024;
const MAXIMUM_SUMMARY_CHARS: usize = 500;
const MAXIMUM_HINT_CHARS: usize = 200;
/// 讀對話紀錄的上限。
#[derive(Debug, Clone, Copy)]
struct TranscriptLimits {
    /// 最多讀這麼多 bytes(超過時只讀尾段)。
    bytes: u64,
    /// 單行上限;更長的行(內嵌大圖等)直接略過,不讀進記憶體。
    line_bytes: usize,
}

const TRANSCRIPT_LIMITS: TranscriptLimits = TranscriptLimits {
    bytes: 512 * 1024 * 1024,
    line_bytes: 2 * 1024 * 1024,
};

#[derive(Debug, Default, PartialEq)]
pub struct Listing {
    pub commands: Vec<SlashCommandEntry>,
    pub disabled_plugins: Vec<String>,
    pub truncated: bool,
}

/// `slash.list` 依哪個 Agent 的規則列出;Claude 以外只列 skill(內建指令由 app 處理)。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    /// 協定 `agent` 欄位的值。
    pub fn wire_name(self) -> &'static str {
        match self {
            Agent::Claude => "claude_code",
            Agent::Codex => "codex",
            Agent::Antigravity => "antigravity",
        }
    }
}

/// 一個 pane 的 agent 帶來的額外來源。兩個路徑都由主機服務自己從 herdr snapshot 決定,不採用 app 給的路徑。
#[derive(Debug, Default, Clone)]
pub struct Context {
    /// 這個 Pane 是哪個 Agent(raychiutw/purrdr.host#385);不是 Codex、Antigravity 的一律照 Claude 的規則。
    pub agent: Agent,
    /// agent 的工作資料夾(專案層)。
    pub project: Option<PathBuf>,
    /// Claude 對話紀錄(session 層)。
    pub transcript: Option<PathBuf>,
}

/// `home` 是主機服務的家目錄;`claude_config_dir` 是 `CLAUDE_CONFIG_DIR`(沒設就用 `<home>/.claude`,與對話紀錄的解析相同);
/// `state_directory` 是主機服務資料夾(一律不讀)。沒有家目錄或沒有設定目錄回空清單。
pub fn list(
    home: Option<&Path>,
    claude_config_dir: Option<&Path>,
    codex_home: Option<&Path>,
    state_directory: &Path,
    context: &Context,
    cache: &TranscriptCache,
) -> Listing {
    match context.agent {
        Agent::Claude => scan(home, claude_config_dir, state_directory, context, cache, MAXIMUM_SCANNED_ENTRIES),
        agent => scan_agent(agent, home, codex_home, state_directory, context, MAXIMUM_SCANNED_ENTRIES),
    }
}

#[cfg(test)]
fn list_with_scan_limit(home: Option<&Path>, claude_config_dir: Option<&Path>, state_directory: &Path, scan_limit: usize) -> Listing {
    scan(
        home,
        claude_config_dir,
        state_directory,
        &Context::default(),
        &TranscriptCache::default(),
        scan_limit,
    )
}

fn scan(
    home: Option<&Path>,
    claude_config_dir: Option<&Path>,
    state_directory: &Path,
    context: &Context,
    cache: &TranscriptCache,
    scan_limit: usize,
) -> Listing {
    let Some(home) = home.and_then(host_files::resolve) else {
        return Listing::default();
    };
    let claude = claude_config_dir.map_or_else(|| home.join(".claude"), Path::to_owned);
    // 沒有使用者的 .claude 也要能列專案層與 session 層;掃不存在的資料夾什麼都不會找到。
    let claude = host_files::resolve(&claude).filter(|resolved| resolved.is_dir()).unwrap_or(claude);
    let state = host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned());
    let project = context.project.as_deref().and_then(|project| project_folder(project, &home));
    // 專案的 .claude 就是使用者的 .claude(專案是家目錄)時不重複掃,免得把使用者層標成專案層。
    let project_claude = project
        .as_ref()
        .map(|project| project.join(".claude"))
        .filter(|folder| host_files::resolve(folder).is_some_and(|resolved| resolved != claude));
    let mut roots = vec![home, claude.clone()];
    roots.extend(project.clone());
    let mut scanner = Scanner {
        roots,
        state,
        remaining: scan_limit,
        truncated: false,
        found: Vec::new(),
        hidden_key: "user-invocable",
        hidden_when: "false",
        prefix: None,
    };

    if let Some(project_claude) = &project_claude {
        scanner.skills(&project_claude.join("skills"), &Origin::Project);
        scanner.commands(&project_claude.join("commands"), &Origin::Project);
    }
    scanner.skills(&claude.join("skills"), &Origin::User);
    scanner.commands(&claude.join("commands"), &Origin::User);
    let disabled_plugins = scanner.plugins(&claude, project_claude.as_deref(), context.project.as_deref());
    if let Some(transcript) = &context.transcript {
        scanner.session_skills(transcript, cache, TRANSCRIPT_LIMITS);
    }
    scanner.finish(disabled_plugins)
}

/// Codex 與 Antigravity 的 skill 清單(raychiutw/purrdr.host#385)。規則依錄製(fixtures 的 slash-menu、skill-picker 與
/// `protocol/slash-list-agents-cases.json`):
/// - Antigravity(agy 1.6.1):使用者層 `~/.agents/skills`、`~/.gemini/config/skills`;專案層(工作資料夾)只有 `.agents/skills` 與 `.agent/skills`;
///   plugin 在 `~/.gemini/config/plugins/<名稱>/`(`plugin.json`),`config.json` 的 `plugins.<名稱>.enabled` 為 false 就不列;
///   frontmatter `disable-slash-command: true` 的不列。
/// - Codex(0.178.0):`/` 選單沒有 skill,skill 以 `$` 觸發(項目 `prefix` 是 `$`);來源是 `~/.codex/skills`(含 `.system`)、`~/.agents/skills`、
///   工作資料夾的 `.agents/skills` 與 `~/.codex/plugins/cache/<marketplace>/<plugin>/<最高版本>/` 的 skills;`config.toml` 的
///   `[plugins."<名稱>@<marketplace>"] enabled = false` 不列。
///
/// 沒有資料夾回空清單;讀不到的略過。
fn scan_agent(agent: Agent, home: Option<&Path>, codex_home: Option<&Path>, state_directory: &Path, context: &Context, scan_limit: usize) -> Listing {
    let Some(home) = home.and_then(host_files::resolve) else {
        return Listing::default();
    };
    let state = host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned());
    let project = context.project.as_deref().and_then(|project| project_folder(project, &home));
    let codex_home = codex_home.map_or_else(|| home.join(".codex"), Path::to_owned);
    let mut roots = vec![home.clone()];
    roots.extend(host_files::resolve(&codex_home));
    roots.extend(project.clone());
    let mut scanner = Scanner {
        roots,
        state,
        remaining: scan_limit,
        truncated: false,
        found: Vec::new(),
        hidden_key: if agent == Agent::Antigravity { "disable-slash-command" } else { "" },
        hidden_when: "true",
        prefix: (agent == Agent::Codex).then_some("$"),
    };
    // 專案資料夾若就是家目錄,它的 .agents/skills 與使用者層是同一個資料夾,不重複標成專案層。
    let project = project.filter(|project| *project != home);
    let mut disabled = BTreeSet::new();
    match agent {
        Agent::Antigravity => {
            for folder in [".agents/skills", ".agent/skills"] {
                if let Some(project) = &project {
                    scanner.skills(&project.join(folder), &Origin::Project);
                }
            }
            scanner.skills(&home.join(".agents/skills"), &Origin::User);
            let config = home.join(".gemini/config");
            scanner.skills(&config.join("skills"), &Origin::User);
            scanner.antigravity_plugins(&config, &mut disabled);
        }
        Agent::Codex => {
            if let Some(project) = &project {
                scanner.skills(&project.join(".agents/skills"), &Origin::Project);
            }
            scanner.skills(&codex_home.join("skills"), &Origin::User);
            scanner.skills(&codex_home.join("skills/.system"), &Origin::User);
            scanner.skills(&home.join(".agents/skills"), &Origin::User);
            scanner.codex_plugins(&codex_home, &mut disabled);
        }
        Agent::Claude => {}
    }
    scanner.finish(disabled.into_iter().collect())
}

impl Scanner {
    /// `~/.gemini/config/plugins/<名稱>/`:`plugin.json` 的 name(沒有時用資料夾名);`config.json` 的 `plugins.<名稱>.enabled` 是 false 就停用。
    fn antigravity_plugins(&mut self, config: &Path, disabled: &mut BTreeSet<String>) {
        let enabled = self
            .read_json(&config.join("config.json"))
            .and_then(|document| document.get("plugins").cloned());
        let Some(plugins) = self.allowed(&config.join("plugins")).filter(|resolved| resolved.is_dir()) else {
            return;
        };
        let mut folders = self.child_names(&plugins);
        folders.truncate(MAXIMUM_PLUGINS);
        for folder in folders {
            let install = config.join("plugins").join(&folder);
            if !self.allowed(&install).is_some_and(|resolved| resolved.is_dir()) {
                continue;
            }
            let name = self
                .read_json(&install.join("plugin.json"))
                .and_then(|manifest| manifest.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).map(str::to_owned))
                .unwrap_or_else(|| folder.clone());
            let switched_off = |key: &str| {
                enabled
                    .as_ref()
                    .and_then(|plugins| plugins.get(key))
                    .and_then(|plugin| plugin.get("enabled"))
                    .and_then(Value::as_bool)
                    == Some(false)
            };
            if switched_off(&name) || switched_off(&folder) {
                disabled.insert(name);
                continue;
            }
            self.plugin_with(&install, folder, "plugin.json", false);
        }
    }

    /// `<codex_home>/plugins/cache/<marketplace>/<plugin>/<版本>/`,每個 plugin 取版本最高的一份。
    fn codex_plugins(&mut self, codex_home: &Path, disabled: &mut BTreeSet<String>) {
        let cache = codex_home.join("plugins/cache");
        let switched_off: HashSet<String> = self
            .read_text(&codex_home.join("config.toml"))
            .and_then(|text| text.parse::<toml::Table>().ok())
            .and_then(|document| document.get("plugins").and_then(toml::Value::as_table).cloned())
            .map(|plugins| {
                plugins
                    .into_iter()
                    .filter(|(_, plugin)| plugin.get("enabled").and_then(toml::Value::as_bool) == Some(false))
                    .map(|(key, _)| key)
                    .collect()
            })
            .unwrap_or_default();
        let Some(resolved) = self.allowed(&cache).filter(|resolved| resolved.is_dir()) else {
            return;
        };
        let mut seen = 0;
        for market in self.child_names(&resolved) {
            let market_folder = cache.join(&market);
            let Some(market_resolved) = self.allowed(&market_folder).filter(|resolved| resolved.is_dir()) else {
                continue;
            };
            for plugin_name in self.child_names(&market_resolved) {
                seen += 1;
                if seen > MAXIMUM_PLUGINS {
                    self.truncated = true;
                    return;
                }
                let plugin_folder = market_folder.join(&plugin_name);
                let Some(plugin_resolved) = self.allowed(&plugin_folder).filter(|resolved| resolved.is_dir()) else {
                    continue;
                };
                if switched_off.contains(&format!("{plugin_name}@{market}")) {
                    disabled.insert(plugin_name);
                    continue;
                }
                let mut versions = self.child_names(&plugin_resolved);
                versions.retain(|version| plugin_resolved.join(version).is_dir());
                versions.sort_by(|left, right| version_order(left).cmp(&version_order(right)).then_with(|| left.cmp(right)));
                if let Some(latest) = versions.last() {
                    self.plugin_with(&plugin_folder.join(latest), plugin_name, ".codex-plugin/plugin.json", false);
                }
            }
        }
    }
}

/// `0.10.0` 比 `0.9.0` 新:依數字段比較(非數字段當 0,同分再比原字串)。
fn version_order(version: &str) -> Vec<u64> {
    version
        .split(|character: char| !character.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// 解析後的專案資料夾;不是資料夾、是根目錄或是家目錄的上層(等於放行整個家目錄以上)時不用。
fn project_folder(project: &Path, home: &Path) -> Option<PathBuf> {
    let resolved = host_files::resolve(project).filter(|resolved| resolved.is_dir())?;
    let has_name = resolved.components().any(|component| matches!(component, std::path::Component::Normal(_)));
    let above_home = resolved != home && host_files::is_under_or_same(home, &resolved);
    (has_name && !above_home).then_some(resolved)
}

#[derive(Clone)]
enum Origin {
    Project,
    User,
    Plugin(String),
    /// 只出現在對話紀錄 `skill_listing`、主機上找不到出處的 skill。
    Session,
}

struct Scanner {
    /// 實際路徑必須落在其中之一(家目錄與解析後的 `.claude`:使用者可能把 `.claude` 連到 dotfiles 資料夾)。
    roots: Vec<PathBuf>,
    state: PathBuf,
    remaining: usize,
    truncated: bool,
    found: Vec<(Origin, SlashCommandEntry)>,
    /// frontmatter 這個鍵的值等於 `hidden_when`(不分大小寫)的項目不列:Claude 是 `user-invocable: false`,agy 是 `disable-slash-command: true`。
    hidden_key: &'static str,
    hidden_when: &'static str,
    /// 項目的觸發字元;`None` 是 `/`(協定省略)。
    prefix: Option<&'static str>,
}

impl Scanner {
    /// 解析 symlink 後的實際路徑;不在允許範圍就是 `None`。
    fn allowed(&self, path: &Path) -> Option<PathBuf> {
        let resolved = host_files::resolve(path)?;
        let inside = self.roots.iter().any(|root| host_files::is_under_or_same(&resolved, root));
        (inside && !host_files::is_excluded(&resolved) && !host_files::is_under_or_same(&resolved, &self.state)).then_some(resolved)
    }

    /// 花一個掃描額度;用完就標示不完整。
    fn spend(&mut self) -> bool {
        if self.remaining == 0 {
            self.truncated = true;
            return false;
        }
        self.remaining -= 1;
        true
    }

    fn read_text(&self, path: &Path) -> Option<String> {
        let resolved = self.allowed(path)?;
        let file = File::open(&resolved).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > MAXIMUM_JSON_BYTES {
            return None;
        }
        let mut text = String::new();
        file.take(MAXIMUM_JSON_BYTES).read_to_string(&mut text).ok()?;
        Some(text)
    }

    fn read_json(&self, path: &Path) -> Option<Value> {
        serde_json::from_str(&self.read_text(path)?).ok()
    }

    /// 檔案開頭的 frontmatter(不含 `---`),每行一個元素。不是一般檔案、不在允許範圍或沒有 frontmatter 回 `None`。
    fn read_frontmatter(&self, path: &Path) -> Option<Vec<String>> {
        let resolved = self.allowed(path)?;
        let file = File::open(&resolved).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut head = Vec::new();
        file.take(MAXIMUM_FRONTMATTER_BYTES).read_to_end(&mut head).ok()?;
        let text = String::from_utf8_lossy(&head);
        // 有些編輯器會在檔頭寫 UTF-8 BOM,不該讓 frontmatter 被當成不存在。
        let mut lines = text.strip_prefix('\u{feff}').unwrap_or(&text).lines();
        if lines.next()?.trim_end() != "---" {
            return None;
        }
        Some(lines.take_while(|line| line.trim_end() != "---").map(str::to_owned).collect())
    }

    /// 一個資料夾直接含 `SKILL.md` 就是一個 skill;否則它的每個子資料夾各自可以有 `SKILL.md`(一層)。
    fn skills(&mut self, root: &Path, origin: &Origin) {
        let Some(resolved) = self.allowed(root) else {
            return;
        };
        // plugin.json 直接指到一個 `SKILL.md`:那個檔案所在的資料夾就是一個 skill。
        if resolved.is_file() {
            if root.file_name().is_some_and(|name| name == "SKILL.md")
                && let Some(folder) = root.parent()
            {
                self.add_skill(folder, origin);
            }
            return;
        }
        if !resolved.is_dir() {
            return;
        }
        if resolved.join("SKILL.md").is_file() {
            self.add_skill(root, origin);
            return;
        }
        for name in self.child_names(&resolved) {
            self.add_skill(&root.join(&name), origin);
        }
    }

    fn add_skill(&mut self, folder: &Path, origin: &Origin) {
        let Some(lines) = self.read_frontmatter(&folder.join("SKILL.md")) else {
            return;
        };
        let meta = parse_frontmatter(&lines);
        let folder_name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let local = meta.get("name").filter(|name| !name.is_empty()).cloned().unwrap_or(folder_name);
        self.add(origin, local, &meta);
    }

    /// `root` 底下所有 `.md`(遞迴、跟著 symlink);名稱是相對 `root` 的路徑，`/` 換成 `:`。
    fn commands(&mut self, root: &Path, origin: &Origin) {
        // plugin.json 直接指到一個 `.md` 檔:它就是一個指令,名稱取檔名(去掉 `.md`)。
        if self.allowed(root).is_some_and(|resolved| resolved.is_file()) {
            if let Some(parent) = root.parent()
                && let Some(local) = command_name(parent, root)
                && let Some(lines) = self.read_frontmatter(root)
            {
                self.add(origin, local, &parse_frontmatter(&lines));
            }
            return;
        }
        let mut visited = HashSet::new();
        self.walk_commands(root, root, origin, 0, &mut visited);
    }

    fn walk_commands(&mut self, root: &Path, folder: &Path, origin: &Origin, depth: usize, visited: &mut HashSet<PathBuf>) {
        let Some(resolved) = self.allowed(folder).filter(|resolved| resolved.is_dir()) else {
            return;
        };
        if depth > MAXIMUM_DEPTH || !visited.insert(resolved.clone()) {
            return;
        }
        for name in self.child_names(&resolved) {
            let child = folder.join(&name);
            let Some(actual) = self.allowed(&child) else { continue };
            if actual.is_dir() {
                self.walk_commands(root, &child, origin, depth + 1, visited);
            } else if actual.is_file()
                && let Some(local) = command_name(root, &child)
                && let Some(lines) = self.read_frontmatter(&child)
            {
                self.add(origin, local, &parse_frontmatter(&lines));
            }
        }
    }

    /// 資料夾的子項目名稱(排序;每個項目花一個掃描額度)。
    fn child_names(&mut self, resolved: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(resolved) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            if !self.spend() {
                break;
            }
            if let Ok(name) = entry.file_name().into_string() {
                names.push(name);
            }
        }
        names.sort();
        names
    }

    fn add(&mut self, origin: &Origin, local: String, meta: &HashMap<String, String>) {
        if meta.get(self.hidden_key).is_some_and(|value| value.eq_ignore_ascii_case(self.hidden_when)) {
            return;
        }
        let name = match origin {
            Origin::Plugin(plugin) => format!("{plugin}:{local}"),
            _ => local,
        };
        self.push(
            origin,
            name,
            meta.get("argument-hint").map(String::as_str),
            meta.get("description").map_or("", String::as_str),
        );
    }

    /// 名稱不合法的不列;說明與參數提示截斷到上限。
    fn push(&mut self, origin: &Origin, name: String, argument_hint: Option<&str>, summary: &str) {
        if name.is_empty()
            || !name
                .chars()
                .all(|character| character.is_alphanumeric() || matches!(character, '_' | ':' | '.' | '-'))
        {
            return;
        }
        let (source, plugin) = match origin {
            Origin::Project => ("project", None),
            Origin::User => ("user", None),
            Origin::Plugin(plugin) => ("plugin", Some(plugin.clone())),
            Origin::Session => ("session", None),
        };
        let limited = |text: &str, limit: usize| text.chars().take(limit).collect::<String>();
        self.found.push((
            origin.clone(),
            SlashCommandEntry {
                name,
                argument_hint: argument_hint.filter(|hint| !hint.is_empty()).map(|hint| limited(hint, MAXIMUM_HINT_CHARS)),
                summary: limited(summary, MAXIMUM_SUMMARY_CHARS),
                source: source.to_owned(),
                plugin,
                prefix: self.prefix.map(str::to_owned),
            },
        ));
    }

    /// 對話紀錄(經快取讀)最後一次完整的 `skill_listing`(`isInitial`)加上之後的增量;名稱帶 `<plugin>:` 的歸到該 plugin,其他是 session 層。
    fn session_skills(&mut self, transcript: &Path, cache: &TranscriptCache, limits: TranscriptLimits) {
        let Some(resolved) = self.allowed(transcript) else {
            return;
        };
        let (attachments, cut_short) = cache.read(&resolved, limits);
        self.truncated |= cut_short;
        let mut seen = HashSet::new();
        for attachment in &attachments {
            let summaries = listing_summaries(attachment.get("content").and_then(Value::as_str).unwrap_or_default());
            let names = attachment
                .get("names")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            for name in names.filter(|name| seen.insert((*name).to_owned())) {
                let origin = match name.split_once(':') {
                    Some((plugin, _)) => Origin::Plugin(plugin.to_owned()),
                    None => Origin::Session,
                };
                self.push(&origin, name.to_owned(), None, summaries.get(name).map_or("", String::as_str));
            }
        }
    }

    /// 已安裝且啟用的 plugin;回傳停用的 plugin 名稱。
    fn plugins(&mut self, claude: &Path, project_claude: Option<&Path>, project: Option<&Path>) -> Vec<String> {
        let installed = self.read_json(&claude.join("plugins/installed_plugins.json"));
        let Some(plugins) = installed.as_ref().and_then(|document| document.get("plugins")).and_then(Value::as_object) else {
            return Vec::new();
        };
        // 使用者層、專案層的 settings.json 與 settings.local.json 的 enabledPlugins 依序合併,後者覆蓋同名的鍵。
        let mut enabled = serde_json::Map::new();
        for folder in std::iter::once(claude).chain(project_claude) {
            for file in ["settings.json", "settings.local.json"] {
                if let Some(layer) = self
                    .read_json(&folder.join(file))
                    .and_then(|document| document.get("enabledPlugins").and_then(Value::as_object).cloned())
                {
                    enabled.extend(layer.into_iter().filter(|(_, value)| value.is_boolean()));
                }
            }
        }
        let mut keys: Vec<&String> = plugins.keys().collect();
        keys.sort();
        if keys.len() > MAXIMUM_PLUGINS {
            keys.truncate(MAXIMUM_PLUGINS);
            self.truncated = true;
        }

        let mut disabled = BTreeSet::new();
        for key in keys {
            let fallback = key.split('@').next().unwrap_or(key).to_owned();
            if enabled.get(key).and_then(Value::as_bool) == Some(false) {
                disabled.insert(fallback);
                continue;
            }
            // 專案層(projectPath 等於專案資料夾)的那一筆優先,否則用使用者層(沒有 projectPath)的。
            let entries: Vec<&Value> = match &plugins[key] {
                Value::Array(many) => many.iter().collect(),
                one @ Value::Object(_) => vec![one],
                _ => Vec::new(),
            };
            let for_project = |entry: &&&Value| {
                project.is_some_and(|project| entry.get("projectPath").and_then(Value::as_str).is_some_and(|path| Path::new(path) == project))
            };
            let Some(install) = entries
                .iter()
                .find(for_project)
                .or_else(|| entries.iter().find(|entry| entry.get("projectPath").is_none()))
                .and_then(|entry| entry.get("installPath"))
                .and_then(Value::as_str)
                .filter(|path| host_files::is_plain_absolute(path))
                .and_then(|path| self.allowed(Path::new(path)))
            else {
                continue;
            };
            self.plugin(&install, fallback);
        }
        disabled.into_iter().collect()
    }

    fn plugin(&mut self, install: &Path, fallback: String) {
        self.plugin_with(install, fallback, ".claude-plugin/plugin.json", true);
    }

    /// `manifest_path` 是 plugin 資料夾底下的 manifest;`with_commands` 為 false 時只讀 skills(Codex、Antigravity 沒有指令資料夾)。
    fn plugin_with(&mut self, install: &Path, fallback: String, manifest_path: &str, with_commands: bool) {
        let manifest = self.read_json(&install.join(manifest_path));
        let name = manifest
            .as_ref()
            .and_then(|document| document.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map_or(fallback, str::to_owned);
        let origin = Origin::Plugin(name);
        let declared = |key: &str, default: &str| -> Vec<PathBuf> {
            let paths: Vec<&str> = match manifest.as_ref().and_then(|document| document.get(key)) {
                Some(Value::String(single)) => vec![single.as_str()],
                Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            // 宣告了就只用宣告的(不合法的路徑直接丟掉,不退回預設)。
            if paths.is_empty() {
                vec![install.join(default)]
            } else {
                paths.into_iter().filter_map(|path| plugin_relative(install, path)).collect()
            }
        };
        for path in declared("skills", "skills") {
            self.skills(&path, &origin);
        }
        if with_commands {
            for path in declared("commands", "commands") {
                self.commands(&path, &origin);
            }
        }
    }

    fn finish(self, disabled_plugins: Vec<String>) -> Listing {
        let Scanner { mut found, truncated, .. } = self;
        // 專案層、使用者層在前,接著 plugin(依名稱),最後 session 層。同名只留排序在前的,說明空白時用被擋掉的同名項補上。
        found.sort_by(|(left_origin, left), (right_origin, right)| {
            let rank = |origin: &Origin| match origin {
                Origin::Project => (0, String::new()),
                Origin::User => (1, String::new()),
                Origin::Plugin(name) => (2, name.clone()),
                Origin::Session => (3, String::new()),
            };
            rank(left_origin).cmp(&rank(right_origin)).then_with(|| left.name.cmp(&right.name))
        });
        let mut summaries: HashMap<String, String> = HashMap::new();
        for (_, entry) in &found {
            if !entry.summary.is_empty() {
                summaries.entry(entry.name.clone()).or_insert_with(|| entry.summary.clone());
            }
        }
        let mut seen = HashSet::new();
        let mut commands: Vec<SlashCommandEntry> = found
            .into_iter()
            .map(|(_, mut entry)| {
                if entry.summary.is_empty() {
                    entry.summary = summaries.get(&entry.name).cloned().unwrap_or_default();
                }
                entry
            })
            .filter(|entry| seen.insert(entry.name.clone()))
            .collect();
        let over_limit = commands.len() > MAXIMUM_COMMANDS;
        commands.truncate(MAXIMUM_COMMANDS);
        Listing {
            commands,
            disabled_plugins,
            truncated: truncated || over_limit,
        }
    }
}

/// 快取的對話紀錄解析狀態上限(條目數);超過時淘汰最久沒用的。
const MAXIMUM_CACHED_TRANSCRIPTS: usize = 16;
/// 續讀前用來確認檔案沒被換掉的內容長度(續讀位移之前的 bytes)。
const ANCHOR_BYTES: u64 = 64;

/// 對話紀錄 `skill_listing` 的解析快取,整個主機服務共用:key 是解析後的實際路徑。
/// 檔案只變長時從上次讀完的位移續讀;變短、換檔(位移前的內容不同)或長度沒變但 mtime 變了就重讀。
/// 超過位元組上限時只讀尾段(最後 `byte_limit` bytes),找最後一次 `isInitial` 之後的 listing。
#[derive(Clone, Default)]
pub struct TranscriptCache {
    entries: Arc<Mutex<HashMap<PathBuf, CachedTranscript>>>,
    bytes_read: Arc<AtomicU64>,
}

struct CachedTranscript {
    length: u64,
    modified: Option<SystemTime>,
    /// 最後一個換行之後的位置:下次續讀的起點(沒寫完的行不解析)。
    resume: u64,
    /// `resume` 之前的最多 `ANCHOR_BYTES` bytes。
    anchor: Vec<u8>,
    attachments: Vec<Value>,
    /// 起點是尾段(檔案超過上限)而不是檔案開頭。
    from_tail: bool,
    last_used: u64,
}

impl CachedTranscript {
    fn has_initial(&self) -> bool {
        self.attachments.first().is_some_and(is_initial_listing)
    }
}

impl TranscriptCache {
    /// 對話紀錄中最後一次完整的 `skill_listing`(`isInitial`)與之後的增量(依出現順序);超過單行上限的行略過。
    /// 檔案超過位元組上限時讀尾段,尾段裡找不到 `isInitial` 就回 `true`(可能缺了前面的);讀取中途失敗也回 `true`,且不寫入快取。
    fn read(&self, path: &Path, limits: TranscriptLimits) -> (Vec<Value>, bool) {
        let Ok(mut file) = File::open(path) else {
            return (Vec::new(), false);
        };
        let Some(metadata) = file.metadata().ok().filter(std::fs::Metadata::is_file) else {
            return (Vec::new(), false);
        };
        self.read_from(path, &mut file, metadata.len(), metadata.modified().ok(), limits)
    }

    fn read_from<F: Read + Seek>(&self, path: &Path, file: &mut F, length: u64, modified: Option<SystemTime>, limits: TranscriptLimits) -> (Vec<Value>, bool) {
        let cached = self.entries.lock().ok().and_then(|mut entries| entries.remove(path));
        let (mut entry, complete) = match cached {
            Some(entry) if entry.length == length && entry.modified == modified => (entry, true),
            Some(mut entry) if length > entry.length && length - entry.resume <= limits.bytes && anchor_matches(file, &entry) => {
                let span = Span {
                    start: entry.resume,
                    end: length,
                    skip_partial_first_line: false,
                };
                let complete = self.parse(file, span, limits.line_bytes, &mut entry);
                entry.length = length;
                entry.modified = modified;
                (entry, complete)
            }
            _ => {
                let from_tail = length > limits.bytes;
                let start = if from_tail { length - limits.bytes } else { 0 };
                let mut entry = CachedTranscript {
                    length,
                    modified,
                    resume: start,
                    anchor: Vec::new(),
                    attachments: Vec::new(),
                    from_tail,
                    last_used: 0,
                };
                let span = Span {
                    start,
                    end: length,
                    skip_partial_first_line: from_tail && !starts_at_line_boundary(file, start),
                };
                let complete = self.parse(file, span, limits.line_bytes, &mut entry);
                (entry, complete)
            }
        };
        let result = (entry.attachments.clone(), !complete || (entry.from_tail && !entry.has_initial()));
        if complete && let Ok(mut entries) = self.entries.lock() {
            entry.last_used = entries.values().map(|cached| cached.last_used).max().map_or(0, |latest| latest + 1);
            entries.insert(path.to_owned(), entry);
            if entries.len() > MAXIMUM_CACHED_TRANSCRIPTS
                && let Some(oldest) = entries.iter().min_by_key(|(_, cached)| cached.last_used).map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
        }
        result
    }

    /// 讀 `span`,把完整的行解析進 `entry`;讀取失敗回 `false`(結果不完整,呼叫端不可快取)。
    fn parse<F: Read + Seek>(&self, file: &mut F, span: Span, line_limit: usize, entry: &mut CachedTranscript) -> bool {
        const MARKER: &[u8] = b"\"skill_listing\"";
        let Span {
            start,
            end,
            skip_partial_first_line,
        } = span;
        if file.seek(SeekFrom::Start(start)).is_err() {
            return false;
        }
        let mut reader = BufReader::new(file.by_ref().take(end - start));
        let mut line: Vec<u8> = Vec::new();
        let mut skipping = skip_partial_first_line;
        let mut consumed_total = 0_u64;
        let mut resume = start;
        let mut complete = true;
        loop {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    complete = false;
                    break;
                }
            };
            if available.is_empty() {
                break;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let content = &available[..newline.unwrap_or(available.len())];
            if !skipping {
                if line.len() + content.len() > line_limit {
                    skipping = true;
                    line.clear();
                } else {
                    line.extend_from_slice(content);
                }
            }
            let consumed = newline.map_or(available.len(), |index| index + 1);
            reader.consume(consumed);
            consumed_total += consumed as u64;
            if newline.is_some() {
                resume = start + consumed_total;
                if !skipping && line.windows(MARKER.len()).any(|window| window == MARKER) {
                    let attachment = serde_json::from_slice::<Value>(&line)
                        .ok()
                        .and_then(|document| document.get("attachment").cloned())
                        .filter(|attachment| attachment.get("type").and_then(Value::as_str) == Some("skill_listing"));
                    if let Some(attachment) = attachment {
                        if is_initial_listing(&attachment) {
                            entry.attachments.clear();
                        }
                        entry.attachments.push(attachment);
                    }
                }
                line.clear();
                skipping = false;
            }
        }
        drop(reader);
        self.bytes_read.fetch_add(consumed_total, Ordering::Relaxed);
        entry.resume = resume;
        entry.anchor = read_anchor(file, resume);
        complete
    }

    #[cfg(test)]
    fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn entry_count(&self) -> usize {
        self.entries.lock().map_or(0, |entries| entries.len())
    }
}

fn is_initial_listing(attachment: &Value) -> bool {
    attachment.get("isInitial").and_then(Value::as_bool) == Some(true)
}

/// 要讀的範圍 `[start, end)`。
struct Span {
    start: u64,
    end: u64,
    /// 丟掉第一個換行之前的殘行(從行中間開始讀時)。
    skip_partial_first_line: bool,
}

/// `start` 在檔案開頭或剛好接在換行之後;讀不到前一個 byte 時視為不是(保守地丟第一行)。
fn starts_at_line_boundary<F: Read + Seek>(file: &mut F, start: u64) -> bool {
    if start == 0 {
        return true;
    }
    let mut previous = [0_u8; 1];
    file.seek(SeekFrom::Start(start - 1)).is_ok() && file.read_exact(&mut previous).is_ok() && previous[0] == b'\n'
}

fn read_anchor<F: Read + Seek>(file: &mut F, resume: u64) -> Vec<u8> {
    let length = resume.min(ANCHOR_BYTES);
    let mut anchor = vec![0_u8; length as usize];
    if file.seek(SeekFrom::Start(resume - length)).is_err() || file.read_exact(&mut anchor).is_err() {
        anchor.clear();
    }
    anchor
}

fn anchor_matches<F: Read + Seek>(file: &mut F, entry: &CachedTranscript) -> bool {
    !entry.anchor.is_empty() && read_anchor(file, entry.resume) == entry.anchor
}

/// `- 名稱: 說明` 的清單(名稱後面第一個 `: ` 之前)。
fn listing_summaries(content: &str) -> HashMap<String, String> {
    content
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .filter_map(|line| line.split_once(": "))
        .map(|(name, summary)| (name.to_owned(), summary.trim().to_owned()))
        .collect()
}

/// plugin 內的相對路徑(`./skills/x`)→ 絕對路徑。含 `..`、反斜線或 `:` 的不接受。
fn plugin_relative(install: &Path, path: &str) -> Option<PathBuf> {
    let mut result = install.to_owned();
    for segment in path.split('/').filter(|segment| !segment.is_empty() && *segment != ".") {
        if segment == ".." || segment.contains(['\\', ':']) || segment.chars().any(char::is_control) {
            return None;
        }
        result.push(segment);
    }
    Some(result)
}

/// 指令檔相對 `root` 的名稱:`db/migrate.md` → `db:migrate`。
fn command_name(root: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(root).ok()?;
    let text = relative.to_str()?;
    let stem = text.strip_suffix(".md")?;
    Some(stem.split(['/', '\\']).collect::<Vec<_>>().join(":"))
}

/// SKILL.md／指令 .md 的 YAML frontmatter(只取頂層的字串欄位)。支援:引號字串、block scalar(`>`、`|` 與 `-`、`+`)、
/// 跨行的 plain scalar。不是完整的 YAML(與 app 的 `ClaudeFrontmatter` 同一套規則)。
fn parse_frontmatter(lines: &[String]) -> HashMap<String, String> {
    let mut result = HashMap::new();
    let mut index = 0;
    while index < lines.len() {
        let line = &lines[index];
        index += 1;
        let Some(first) = line.chars().next() else { continue };
        let Some(colon) = line.find(':') else { continue };
        if matches!(first, ' ' | '\t' | '#') {
            continue;
        }
        let key = line[..colon].trim().to_owned();
        let raw = line[colon + 1..].trim().to_owned();
        let mut continuation = Vec::new();
        while index < lines.len() && (lines[index].is_empty() || lines[index].starts_with([' ', '\t'])) {
            continuation.push(lines[index].trim().to_owned());
            index += 1;
        }
        let non_empty = || continuation.iter().filter(|line| !line.is_empty()).cloned();
        let value = if let Some(indicator @ ('>' | '|')) = raw.chars().next()
            && raw.chars().count() <= 3
        {
            while continuation.last().is_some_and(String::is_empty) {
                continuation.pop();
            }
            if indicator == '>' {
                continuation
                    .split(|line| line.is_empty())
                    .filter(|paragraph| !paragraph.is_empty())
                    .map(|paragraph| paragraph.join(" "))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                continuation.join("\n")
            }
        } else if raw.starts_with('"') {
            unquote_double(&std::iter::once(raw.clone()).chain(non_empty()).collect::<Vec<_>>().join(" "))
        } else if raw.starts_with('\'') {
            let joined = std::iter::once(raw.clone()).chain(non_empty()).collect::<Vec<_>>().join(" ");
            let inner = &joined[1..];
            inner.strip_suffix('\'').unwrap_or(inner).replace("''", "'")
        } else {
            std::iter::once(raw.clone())
                .chain(non_empty())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        result.insert(key, value);
    }
    result
}

fn unquote_double(text: &str) -> String {
    let mut inner = &text[1..];
    if inner.ends_with('"') && (!inner.ends_with("\\\"") || inner.ends_with("\\\\\"")) {
        inner = &inner[..inner.len() - 1];
    }
    let mut output = String::new();
    let mut escaping = false;
    for character in inner.chars() {
        if escaping {
            output.push(match character {
                'n' => '\n',
                't' => '\t',
                other => other,
            });
            escaping = false;
        } else if character == '\\' {
            escaping = true;
        } else {
            output.push(character);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_command_count_is_capped_and_reported_as_truncated() {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        for index in 0..(MAXIMUM_COMMANDS + 5) {
            write(&home.path().join(format!(".claude/commands/c{index:05}.md")), "---\ndescription: x\n---\n");
        }

        let listing = list_with_scan_limit(Some(home.path()), None, state.path(), usize::MAX);

        assert_eq!(listing.commands.len(), MAXIMUM_COMMANDS);
        assert!(listing.truncated);
    }

    #[test]
    fn scanning_stops_at_the_scan_limit_and_reports_truncated() {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        for index in 0..20 {
            write(&home.path().join(format!(".claude/commands/c{index:02}.md")), "---\ndescription: x\n---\n");
        }

        let listing = list_with_scan_limit(Some(home.path()), None, state.path(), 5);

        assert_eq!(listing.commands.len(), 5, "只掃前 5 個項目");
        assert!(listing.truncated);
        assert!(!list_with_scan_limit(Some(home.path()), None, state.path(), 100).truncated);
    }

    #[test]
    fn only_the_head_of_a_huge_file_is_read_and_long_fields_are_cut() {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let long = "x".repeat(5000);
        write(
            &home.path().join(".claude/commands/long.md"),
            &format!("---\ndescription: {long}\nargument-hint: {long}\n---\n{}", "y".repeat(2_000_000)),
        );
        // frontmatter 沒結束在讀取範圍內:仍只回有限長度。
        write(
            &home.path().join(".claude/commands/open.md"),
            &format!("---\ndescription: ok\n{}", "z: 1\n".repeat(100_000)),
        );

        let listing = list_with_scan_limit(Some(home.path()), None, state.path(), usize::MAX);

        let long = listing.commands.iter().find(|command| command.name == "long").unwrap();
        assert_eq!(long.summary.chars().count(), MAXIMUM_SUMMARY_CHARS);
        assert_eq!(long.argument_hint.as_ref().unwrap().chars().count(), MAXIMUM_HINT_CHARS);
        assert!(listing.commands.iter().any(|command| command.name == "open"));
    }

    #[test]
    fn a_symlink_loop_in_commands_terminates() {
        #[cfg(unix)]
        {
            let home = tempfile::tempdir().unwrap();
            let state = tempfile::tempdir().unwrap();
            write(&home.path().join(".claude/commands/a/one.md"), "---\ndescription: x\n---\n");
            std::os::unix::fs::symlink(home.path().join(".claude/commands"), home.path().join(".claude/commands/a/back")).unwrap();

            let listing = list_with_scan_limit(Some(home.path()), None, state.path(), usize::MAX);

            assert_eq!(listing.commands.iter().map(|command| command.name.as_str()).collect::<Vec<_>>(), ["a:one"]);
        }
    }

    fn listing_line(name: &str, initial: bool) -> String {
        format!(r#"{{"attachment":{{"type":"skill_listing","names":["{name}"],"content":"- {name}: d","isInitial":{initial}}}}}"#)
    }

    #[test]
    fn an_oversized_transcript_line_is_skipped_without_losing_the_lines_around_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let huge = format!(r#"{{"type":"user","data":"{}","note":"skill_listing"}}"#, "x".repeat(10_000));
        write(&path, &format!("{}\n{huge}\n{}\n", listing_line("before", true), listing_line("after", false)));

        let (attachments, cut_short) = TranscriptCache::default().read(
            &path,
            TranscriptLimits {
                bytes: u64::MAX,
                line_bytes: 1_000,
            },
        );

        assert_eq!(names(&attachments), ["before", "after"]);
        assert!(!cut_short);
    }

    const ROOMY: TranscriptLimits = TranscriptLimits {
        bytes: u64::MAX,
        line_bytes: 100_000,
    };

    fn tail_only(bytes: u64) -> TranscriptLimits {
        TranscriptLimits { bytes, line_bytes: 100_000 }
    }

    fn names(attachments: &[Value]) -> Vec<&str> {
        attachments.iter().map(|attachment| attachment["names"][0].as_str().unwrap()).collect()
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn a_transcript_over_the_byte_limit_is_read_from_its_tail() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let filler = format!(r#"{{"type":"user","data":"{}"}}"#, "x".repeat(200));
        let tail = format!("{}\n{}\n", listing_line("late-initial", true), listing_line("late-extra", false));
        write(&path, &format!("{}\n{filler}\n{filler}\n{filler}\n{tail}", listing_line("early-initial", true)));

        let (attachments, cut_short) = TranscriptCache::default().read(&path, tail_only(tail.len() as u64 + 20));

        assert_eq!(names(&attachments), ["late-initial", "late-extra"]);
        assert!(!cut_short);
    }

    #[test]
    fn a_tail_without_an_initial_listing_reports_truncated() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let first = listing_line("first", true);
        write(&path, &format!("{first}\n{}\n", listing_line("second", false)));

        let (attachments, cut_short) = TranscriptCache::default().read(&path, tail_only(first.len() as u64 + 1));

        assert!(attachments.is_empty());
        assert!(cut_short);
    }

    #[test]
    fn a_tail_that_starts_right_after_a_newline_keeps_its_first_line() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let filler = format!(r#"{{"type":"user","data":"{}"}}"#, "x".repeat(200));
        let tail = format!(
            "{}
{}
",
            listing_line("tail-initial", true),
            listing_line("tail-extra", false)
        );
        write(
            &path,
            &format!(
                "{filler}
{tail}"
            ),
        );

        let (attachments, cut_short) = TranscriptCache::default().read(&path, tail_only(tail.len() as u64));

        assert_eq!(names(&attachments), ["tail-initial", "tail-extra"]);
        assert!(!cut_short);
    }

    /// 讀到 `healthy_bytes` 之後每次讀取都失敗的檔案。
    struct FailsAfter {
        inner: std::io::Cursor<Vec<u8>>,
        healthy_bytes: u64,
    }

    impl Read for FailsAfter {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let remaining = self.healthy_bytes.saturating_sub(self.inner.position());
            if remaining == 0 {
                return Err(std::io::Error::other("disk gone"));
            }
            let allowed = buffer.len().min(remaining as usize);
            self.inner.read(&mut buffer[..allowed])
        }
    }

    impl Seek for FailsAfter {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(position)
        }
    }

    #[test]
    fn a_read_that_fails_midway_is_reported_cut_short_and_not_cached() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let text = format!(
            "{}
{}
",
            listing_line("a", true),
            listing_line("b", false)
        );
        write(&path, &text);
        let cache = TranscriptCache::default();
        let mut failing = FailsAfter {
            inner: std::io::Cursor::new(text.clone().into_bytes()),
            healthy_bytes: listing_line("a", true).len() as u64 + 1,
        };

        let (partial, cut_short) = cache.read_from(&path, &mut failing, text.len() as u64, None, ROOMY);

        assert_eq!(names(&partial), ["a"]);
        assert!(cut_short);
        assert_eq!(cache.entry_count(), 0);
        let (attachments, cut_short) = cache.read(&path, ROOMY);
        assert_eq!(names(&attachments), ["a", "b"]);
        assert!(!cut_short);
    }

    #[test]
    fn an_unchanged_transcript_is_not_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        write(&path, &format!("{}\n", listing_line("a", true)));
        let cache = TranscriptCache::default();

        let first = cache.read(&path, ROOMY);
        let bytes_after_first = cache.bytes_read();
        let second = cache.read(&path, ROOMY);

        assert_eq!(first, second);
        assert!(bytes_after_first > 0);
        assert_eq!(cache.bytes_read(), bytes_after_first);
    }

    #[test]
    fn appended_lines_are_read_from_where_the_last_read_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let initial = format!("{}\n", listing_line("a", true));
        write(&path, &initial);
        let cache = TranscriptCache::default();
        cache.read(&path, ROOMY);
        let extra = format!("{}\n", listing_line("b", false));
        append(&path, &extra);

        let (attachments, cut_short) = cache.read(&path, ROOMY);

        assert_eq!(names(&attachments), ["a", "b"]);
        assert!(!cut_short);
        assert_eq!(cache.bytes_read(), (initial.len() + extra.len()) as u64);
    }

    #[test]
    fn a_later_initial_listing_replaces_the_cached_ones() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        write(&path, &format!("{}\n", listing_line("a", true)));
        let cache = TranscriptCache::default();
        cache.read(&path, ROOMY);
        append(&path, &format!("{}\n", listing_line("b", true)));

        let (attachments, _) = cache.read(&path, ROOMY);

        assert_eq!(names(&attachments), ["b"]);
    }

    #[test]
    fn a_line_still_being_written_is_picked_up_once_it_is_finished() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        let second = listing_line("b", false);
        write(&path, &format!("{}\n{}", listing_line("a", true), &second[..10]));
        let cache = TranscriptCache::default();
        assert_eq!(names(&cache.read(&path, ROOMY).0), ["a"]);
        append(&path, &format!("{}\n", &second[10..]));

        let (attachments, _) = cache.read(&path, ROOMY);

        assert_eq!(names(&attachments), ["a", "b"]);
    }

    #[test]
    fn a_shorter_or_replaced_transcript_is_read_from_scratch() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("t.jsonl");
        write(&path, &format!("{}\n{}\n", listing_line("old-a", true), listing_line("old-b", false)));
        let cache = TranscriptCache::default();
        cache.read(&path, ROOMY);

        write(&path, &format!("{}\n", listing_line("new", true)));
        assert_eq!(names(&cache.read(&path, ROOMY).0), ["new"]);

        write(
            &path,
            &format!(
                "{}\n{}\n{}\n",
                listing_line("rep-a", true),
                listing_line("rep-b", false),
                listing_line("rep-c", false)
            ),
        );
        assert_eq!(names(&cache.read(&path, ROOMY).0), ["rep-a", "rep-b", "rep-c"]);
    }

    #[test]
    fn the_cache_keeps_a_bounded_number_of_transcripts() {
        let folder = tempfile::tempdir().unwrap();
        let cache = TranscriptCache::default();
        for index in 0..40 {
            let path = folder.path().join(format!("t{index}.jsonl"));
            write(&path, &format!("{}\n", listing_line("a", true)));
            cache.read(&path, ROOMY);
        }

        assert!(cache.entry_count() > 0);
        assert!(cache.entry_count() <= MAXIMUM_CACHED_TRANSCRIPTS);
    }

    #[test]
    fn frontmatter_block_scalars_fold_paragraphs() {
        let lines: Vec<String> = ">-\n  one\n  two\n\n  three".lines().map(str::to_owned).collect();
        let parsed = parse_frontmatter(
            &[format!("description: {}", lines[0])]
                .into_iter()
                .chain(lines[1..].iter().cloned())
                .collect::<Vec<_>>(),
        );

        assert_eq!(parsed["description"], "one two\nthree");
    }

    #[test]
    fn a_transcript_of_exactly_the_byte_limit_is_not_truncated() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("t.jsonl");
        let line = format!("{}\n", listing_line("a", true));
        write(&path, &line);

        let (attachments, cut_short) = TranscriptCache::default().read(&path, tail_only(line.len() as u64));

        assert_eq!(attachments.len(), 1);
        assert!(!cut_short);
    }
}
