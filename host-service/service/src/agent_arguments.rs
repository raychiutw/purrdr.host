//! agent.start 的 args 允許清單(raychiutw/purrdr.host#148、ADR-0023):規則讀自協定 schema 的 `x-agent-start-arguments`。

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use serde::Deserialize;

/// 協定 schema(允許清單的唯一定義)。
const SCHEMA: &str = include_str!("../../../protocol/host-service.schema.json");

/// `name` 值的長度上限。
const MAXIMUM_NAME_LENGTH: usize = 64;

/// Claude 略過權限的 permission mode。
pub const BYPASS_PERMISSIONS: &str = "bypassPermissions";

const PERMISSION_MODE_FLAG: &str = "--permission-mode";

static POLICY: LazyLock<ArgumentPolicy> = LazyLock::new(|| ArgumentPolicy::parse(SCHEMA).expect("協定 schema 的 x-agent-start-arguments 格式正確"));

/// 旗標後面接的值。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum ValueRule {
    /// `none`、`session`、`name`。
    Named(String),
    /// 只收這些值。
    OneOf(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct ArgumentPolicy {
    #[serde(rename = "x-agent-start-arguments")]
    allowed: BTreeMap<String, BTreeMap<String, ValueRule>>,
    #[serde(rename = "x-agent-start-arguments-never")]
    never: BTreeMap<String, Vec<String>>,
}

impl ArgumentPolicy {
    fn parse(schema: &str) -> Result<Self, String> {
        let policy: ArgumentPolicy = serde_json::from_str(schema).map_err(|error| error.to_string())?;
        for (kind, flags) in &policy.allowed {
            for (flag, rule) in flags {
                if let ValueRule::Named(name) = rule
                    && !matches!(name.as_str(), "none" | "session" | "name")
                {
                    return Err(format!("{kind} {flag}: unknown value rule {name}"));
                }
                if policy.is_never(kind, flag) {
                    return Err(format!("{kind} {flag} is in x-agent-start-arguments-never"));
                }
            }
        }
        Ok(policy)
    }

    fn is_never(&self, kind: &str, flag: &str) -> bool {
        ["all", kind]
            .iter()
            .filter_map(|group| self.never.get(*group))
            .flatten()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => flag.starts_with(prefix),
                None => flag == pattern,
            })
    }
}

/// 檢查過的 args。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CheckedArguments {
    /// 照原順序轉給 herdr。
    pub arguments: Vec<String>,
    /// 要續接的 session／對話識別碼(值是 `session` 的旗標)。
    pub resume_session: Option<String>,
    /// 帶了續接類旗標(`session` 或 `none`)。
    pub resumes: bool,
    /// `--permission-mode` 的值。
    pub permission_mode: Option<String>,
}

/// 依 Agent 種類檢查 args;不合格時回傳第一個不合格參數的位置。
pub fn check(kind: &str, arguments: &[String]) -> Result<CheckedArguments, usize> {
    let policy = &*POLICY;
    let mut checked = CheckedArguments::default();
    if arguments.is_empty() {
        return Ok(checked);
    }
    let Some(flags) = policy.allowed.get(kind) else {
        return Err(0);
    };
    let mut seen = HashSet::new();
    let mut index = 0;
    while index < arguments.len() {
        let flag = arguments[index].as_str();
        let rule = flags.get(flag).filter(|_| !policy.is_never(kind, flag)).ok_or(index)?;
        if !seen.insert(flag) {
            return Err(index);
        }
        checked.arguments.push(flag.to_owned());
        if *rule == ValueRule::Named("none".to_owned()) {
            if checked.resumes {
                return Err(index);
            }
            checked.resumes = true;
            index += 1;
            continue;
        }
        let value = arguments.get(index + 1).map(String::as_str).ok_or(index)?;
        if !value_is_allowed(rule, value) {
            return Err(index + 1);
        }
        if *rule == ValueRule::Named("session".to_owned()) {
            if checked.resumes {
                return Err(index);
            }
            checked.resumes = true;
            checked.resume_session = Some(value.to_owned());
        }
        if flag == PERMISSION_MODE_FLAG {
            checked.permission_mode = Some(value.to_owned());
        }
        checked.arguments.push(value.to_owned());
        index += 2;
    }
    Ok(checked)
}

/// 稽核用：args 裡的旗標名稱(認不得的記成 `?`),不記值。
pub fn flag_names(kind: &str, arguments: &[String]) -> Vec<String> {
    let policy = &*POLICY;
    let flags = policy.allowed.get(kind);
    let mut names = Vec::new();
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        match flags.and_then(|flags| flags.get(argument)) {
            Some(rule) => {
                names.push(argument.to_owned());
                index += if *rule == ValueRule::Named("none".to_owned()) { 1 } else { 2 };
            }
            None => {
                names.push(if policy.is_never(kind, argument) {
                    argument.to_owned()
                } else {
                    "?".to_owned()
                });
                index += 1;
            }
        }
    }
    names
}

fn value_is_allowed(rule: &ValueRule, value: &str) -> bool {
    match rule {
        ValueRule::OneOf(values) => values.iter().any(|allowed| allowed == value),
        ValueRule::Named(name) if name == "session" => crate::session_history::is_safe_id(value),
        ValueRule::Named(_) => is_plain_name(value),
    }
}

/// 不需要在任何 shell 加引號的值：英數字、`.`、`_`、`-`,不能以 `-` 開頭。
fn is_plain_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_NAME_LENGTH
        && !value.starts_with('-')
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
}
