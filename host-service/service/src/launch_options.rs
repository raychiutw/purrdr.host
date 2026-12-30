//! 新增聊天可選的模型、推理強度與權限模式(raychiutw/purrdr.host#413):清單、預設與啟動旗標。
//!
//! 模型與推理強度的清單只來自主機自己:Claude = Claude Code 的模型目錄快取;Codex = `models_cache.json` 裡 `visibility` 為 `list` 的模型;
//! Antigravity = `agy models`。預設讀使用者在主機上的設定檔(唯讀),讀不到就不給。
//! 值一律要是單純名稱(英數字、`.`、`_`、`-`):herdr 把旗標值交給 shell,不需要加引號才安全。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent_arguments::BYPASS_PERMISSIONS;
use crate::antigravity_models::AntigravityModels;
use crate::host_policy;
use crate::protocol::{AgentLaunchOptionsResult, LaunchEffort, LaunchModel, LaunchResumeSupport};
use crate::transcript::{self, TranscriptEnvironment};

/// 清單裡的值與旗標值的長度上限。
const MAXIMUM_VALUE_LENGTH: usize = 64;

/// `agent.start` 的 `permission_mode` 收得到的值。
const AUTO: &str = "auto";
const CLAUDE_PERMISSION_MODES: [&str; 5] = ["manual", "acceptEdits", "plan", AUTO, BYPASS_PERMISSIONS];

/// 值可以直接放在命令列、不必加引號:英數字、`.`、`_`、`-`,不能以 `-` 開頭。
pub(crate) fn is_plain_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_VALUE_LENGTH
        && !value.starts_with('-')
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
}

/// 支援選模型與推理強度的 Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Launcher {
    Claude,
    Codex,
    Antigravity,
}

impl Launcher {
    /// herdr 的 Agent 種類(`agent.start` 的 `kind`)。
    pub(crate) fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "claude" => Some(Launcher::Claude),
            "codex" => Some(Launcher::Codex),
            "agy" => Some(Launcher::Antigravity),
            _ => None,
        }
    }

    /// 有沒有獨立的推理強度欄位(Antigravity 的推理強度在模型名稱裡)。
    pub(crate) fn has_effort(self) -> bool {
        self != Launcher::Antigravity
    }

    /// 續接時帶 model、effort 是否真的生效。2026-12-21 以真實 Agent 在隔離的 herdr session 實測(Claude Code 2.1.353、
    /// Codex 0.178.0):Claude 的 `--resume <id> --model … --effort …` 與 Codex 的 `resume <id>` 都會蓋掉對話紀錄裡原本的模型與推理強度;
    /// Antigravity 沒有實測過續接,不開放。
    pub(crate) fn resume_support(self) -> LaunchResumeSupport {
        match self {
            Launcher::Claude => LaunchResumeSupport {
                model: CLAUDE_RESUME_MODEL,
                effort: CLAUDE_RESUME_EFFORT,
            },
            Launcher::Codex => LaunchResumeSupport {
                model: CODEX_RESUME_MODEL,
                effort: CODEX_RESUME_EFFORT,
            },
            Launcher::Antigravity => LaunchResumeSupport { model: false, effort: false },
        }
    }
}

const CLAUDE_RESUME_MODEL: bool = true;
const CLAUDE_RESUME_EFFORT: bool = true;
const CODEX_RESUME_MODEL: bool = true;
const CODEX_RESUME_EFFORT: bool = true;

/// 讀出來的清單與預設。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Options {
    pub models: Vec<LaunchModel>,
    pub default_model: Option<String>,
    pub effort_may_be_ignored: bool,
}

/// 讀這個 Agent 的清單;取不到(沒裝、沒快取、沒有任何模型)回 `None`。
pub(crate) async fn read(
    launcher: Launcher,
    environment: &TranscriptEnvironment,
    antigravity: &AntigravityModels,
    process_sets_claude_effort: bool,
) -> Option<Options> {
    match launcher {
        Launcher::Claude => {
            let environment = environment.clone();
            crate::http::blocking(move || read_claude(&environment, process_sets_claude_effort)).await
        }
        Launcher::Codex => {
            let environment = environment.clone();
            crate::http::blocking(move || read_codex(&environment)).await
        }
        Launcher::Antigravity => {
            let models = antigravity.list().await?;
            let environment = environment.clone();
            crate::http::blocking(move || antigravity_options(&environment, &models)).await
        }
    }
}

/// 這台主機上 Claude Code 的模型目錄;沒有快取時是 `None`。
pub(crate) async fn claude_models(environment: &TranscriptEnvironment) -> Option<Vec<LaunchModel>> {
    let environment = environment.clone();
    let options = crate::http::blocking(move || read_claude(&environment, false)).await?;
    Some(options.models)
}

/// 啟動時可以選的權限模式,與使用者設定的預設。
pub(crate) struct PermissionModes {
    offered: Vec<String>,
    default: Option<String>,
}

/// 這種 Agent 沒有權限模式的設定時是 `None`。
pub(crate) fn permission_modes(launcher: Launcher, environment: &TranscriptEnvironment, state_directory: &Path) -> Option<PermissionModes> {
    if launcher != Launcher::Claude {
        return None;
    }
    let user = claude_directory(environment).map(|directory| directory.join("settings.json"));
    let layers: Vec<Value> = [environment.claude_managed_settings.clone(), user]
        .into_iter()
        .flatten()
        .filter_map(|path| read_json(&path))
        .collect();
    let turned_off = layers
        .iter()
        .any(|settings| settings["permissions"]["disableBypassPermissionsMode"] == "disable");
    let offers_bypass = !turned_off && host_policy::allows_bypass_permissions(state_directory);
    let turned_off_auto = layers
        .iter()
        .any(|settings| settings["disableAutoMode"] == "disable" || settings["permissions"]["disableAutoMode"] == "disable");
    let is_offered = |mode: &str| (offers_bypass || mode != BYPASS_PERMISSIONS) && !(turned_off_auto && mode == AUTO);
    let configured = layers.iter().find_map(|settings| settings["permissions"]["defaultMode"].as_str());
    let default = configured.map(|mode| if mode == "default" { "manual" } else { mode });
    Some(PermissionModes {
        offered: CLAUDE_PERMISSION_MODES.into_iter().filter(|mode| is_offered(mode)).map(str::to_owned).collect(),
        default: default
            .filter(|mode| CLAUDE_PERMISSION_MODES.contains(mode) && !(turned_off && *mode == BYPASS_PERMISSIONS) && !(turned_off_auto && *mode == AUTO))
            .map(str::to_owned),
    })
}

/// 組成回覆。
pub(crate) fn reply(
    request_id: String,
    kind: String,
    launcher: Option<Launcher>,
    options: Option<Options>,
    permission_modes: Option<PermissionModes>,
) -> AgentLaunchOptionsResult {
    let (permission_modes, default_permission_mode) = permission_modes.map_or((None, None), |modes| (Some(modes.offered), modes.default));
    match (launcher, options) {
        (Some(launcher), Some(options)) => AgentLaunchOptionsResult {
            request_id,
            kind,
            support: "supported".to_owned(),
            models: options.models,
            default_model: options.default_model,
            resume: launcher.resume_support(),
            effort_may_be_ignored: options.effort_may_be_ignored,
            permission_modes,
            default_permission_mode,
        },
        _ => AgentLaunchOptionsResult {
            request_id,
            kind,
            support: "unsupported".to_owned(),
            models: Vec::new(),
            default_model: None,
            resume: LaunchResumeSupport { model: false, effort: false },
            effort_may_be_ignored: false,
            permission_modes,
            default_permission_mode,
        },
    }
}

/// 選的模型與推理強度都在清單內(推理強度看所選的模型,沒選模型看預設模型)。
pub(crate) fn validate(options: &Options, model: Option<&str>, effort: Option<&str>) -> Result<(), &'static str> {
    let selected = match model {
        Some(model) => Some(
            options
                .models
                .iter()
                .find(|candidate| candidate.value == model)
                .ok_or("model is not in agent.launch_options")?,
        ),
        None => options
            .default_model
            .as_deref()
            .and_then(|default| options.models.iter().find(|candidate| candidate.value == default)),
    };
    if let Some(effort) = effort {
        let offered = selected.is_some_and(|model| model.effort_options.iter().any(|option| option.value == effort));
        if !offered {
            return Err("effort is not offered for the model in agent.launch_options");
        }
    }
    Ok(())
}

/// 主機替 Agent 產生的啟動旗標(照 herdr 的 args 順序);值已驗證過。
pub(crate) fn flags(launcher: Launcher, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
    let mut flags = Vec::new();
    match launcher {
        Launcher::Claude => {
            if let Some(model) = model {
                flags.extend(["--model".to_owned(), model.to_owned()]);
            }
            if let Some(effort) = effort {
                flags.extend(["--effort".to_owned(), effort.to_owned()]);
            }
        }
        Launcher::Codex => {
            if let Some(model) = model {
                flags.extend(["-m".to_owned(), model.to_owned()]);
            }
            if let Some(effort) = effort {
                flags.extend(["-c".to_owned(), format!("model_reasoning_effort={effort}")]);
            }
        }
        Launcher::Antigravity => {
            if let Some(model) = model {
                flags.extend(["--model".to_owned(), model.to_owned()]);
            }
        }
    }
    flags
}

/// 這些旗標在 `args` 裡再出現就是重複(主機已經用型別化欄位產生)。
pub(crate) fn conflicts_with_args(launcher: Launcher, arguments: &[String], model: bool, effort: bool) -> bool {
    let (model_flag, effort_flag) = match launcher {
        Launcher::Claude => ("--model", Some("--effort")),
        Launcher::Codex => ("-m", None),
        Launcher::Antigravity => ("--model", None),
    };
    (model && arguments.iter().any(|argument| argument == model_flag))
        || (effort && effort_flag.is_some_and(|flag| arguments.iter().any(|argument| argument == flag)))
}

// MARK: - Claude

fn claude_directory(environment: &TranscriptEnvironment) -> Option<PathBuf> {
    environment
        .claude_config_dir
        .clone()
        .or_else(|| environment.home.as_ref().map(|home| home.join(".claude")))
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_claude(environment: &TranscriptEnvironment, process_sets_effort: bool) -> Option<Options> {
    let directory = claude_directory(environment)?;
    let cache: Value = serde_json::from_str(&crate::model_catalog::read_claude_cache(&directory)?).ok()?;
    let settings = read_json(&directory.join("settings.json")).unwrap_or(Value::Null);
    let configuration = &cache["catalog"]["config"];
    let user_effort = settings["effortLevel"].as_str();
    let models: Vec<LaunchModel> = configuration["models"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let value = entry["id"].as_str().filter(|id| is_plain_value(id))?;
            let efforts: Vec<LaunchEffort> = entry["thinking"]["effort_options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    Some(LaunchEffort {
                        value: option["id"].as_str().filter(|id| is_plain_value(id))?.to_owned(),
                        display: option["name"].as_str().unwrap_or_else(|| option["id"].as_str().unwrap_or_default()).to_owned(),
                        badge: option["badge"]["message"].as_str().map(str::to_owned),
                    })
                })
                .collect();
            let offers = |level: &str| efforts.iter().any(|option| option.value == level);
            let default_effort = user_effort
                .filter(|level| offers(level))
                .or_else(|| entry["runtime"]["default_effort"].as_str().filter(|level| offers(level)))
                .map(str::to_owned);
            Some(LaunchModel {
                value: value.to_owned(),
                display: entry["name"].as_str().unwrap_or(value).to_owned(),
                default_effort,
                effort_options: efforts,
            })
        })
        .collect();
    if models.is_empty() {
        return None;
    }
    // settings.json 的 model 可以是別名(opus)或完整名稱;別名換成目錄指向的模型。
    let default_model = settings["model"].as_str().and_then(|configured| {
        let target = configuration["provider_alias_targets"][configured]["default"].as_str().unwrap_or(configured);
        models.iter().find(|model| model.value == target).map(|model| model.value.clone())
    });
    let effort_may_be_ignored = process_sets_effort || settings["env"]["CLAUDE_CODE_EFFORT_LEVEL"].as_str().is_some_and(|level| !level.is_empty());
    Some(Options {
        models,
        default_model,
        effort_may_be_ignored,
    })
}

// MARK: - Codex

fn read_codex(environment: &TranscriptEnvironment) -> Option<Options> {
    let home = transcript::codex_home(environment);
    let cache = read_json(&home.join("models_cache.json"))?;
    let configuration: toml::Table = std::fs::read_to_string(home.join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default();
    let user_effort = configuration.get("model_reasoning_effort").and_then(toml::Value::as_str);
    let mut entries: Vec<&Value> = cache["models"].as_array()?.iter().filter(|entry| entry["visibility"] == "list").collect();
    entries.sort_by_key(|entry| entry["priority"].as_i64().unwrap_or(i64::MAX));
    let models: Vec<LaunchModel> = entries
        .into_iter()
        .filter_map(|entry| {
            let value = entry["slug"].as_str().filter(|slug| is_plain_value(slug))?;
            let efforts: Vec<LaunchEffort> = entry["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| {
                    let effort = level["effort"].as_str().filter(|effort| is_plain_value(effort))?;
                    Some(LaunchEffort {
                        value: effort.to_owned(),
                        display: title_case(effort),
                        badge: None,
                    })
                })
                .collect();
            let offers = |level: &str| efforts.iter().any(|option| option.value == level);
            let default_effort = user_effort
                .filter(|level| offers(level))
                .or_else(|| entry["default_reasoning_level"].as_str().filter(|level| offers(level)))
                .map(str::to_owned);
            Some(LaunchModel {
                value: value.to_owned(),
                display: entry["display_name"].as_str().unwrap_or(value).to_owned(),
                default_effort,
                effort_options: efforts,
            })
        })
        .collect();
    if models.is_empty() {
        return None;
    }
    let default_model = configuration
        .get("model")
        .and_then(toml::Value::as_str)
        .and_then(|configured| models.iter().find(|model| model.value == configured))
        .map(|model| model.value.clone());
    Some(Options {
        models,
        default_model,
        effort_may_be_ignored: false,
    })
}

fn title_case(text: &str) -> String {
    let mut characters = text.chars();
    characters
        .next()
        .map_or_else(String::new, |first| first.to_uppercase().chain(characters).collect())
}

// MARK: - Antigravity

fn antigravity_options(environment: &TranscriptEnvironment, listed: &[crate::antigravity_models::AntigravityModel]) -> Option<Options> {
    let models: Vec<LaunchModel> = listed
        .iter()
        .map(|model| LaunchModel {
            value: model.id.clone(),
            display: model.label.clone(),
            default_effort: None,
            effort_options: Vec::new(),
        })
        .collect();
    // settings.json 的 model 以標籤存;和清單的名稱完全相同才採用,不猜。
    let settings = environment
        .home
        .as_ref()
        .and_then(|home| read_json(&home.join(".gemini").join("antigravity-cli").join("settings.json")));
    let default_model = settings
        .as_ref()
        .and_then(|settings| settings["model"].as_str())
        .and_then(|label| listed.iter().find(|model| model.label == label))
        .map(|model| model.id.clone());
    Some(Options {
        models,
        default_model,
        effort_may_be_ignored: false,
    })
}
