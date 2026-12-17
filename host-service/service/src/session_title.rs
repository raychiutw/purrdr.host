//! session 標題由主機判讀(raychiutw/purrdr.host#349、purrdr.ios spec #1401、ADR-0024):終端機標題是不是使用者取的名字。
//!
//! 規則搬自 app 的 `SessionDialect.title(sessionTitle:terminalTitle:)`,app 不再比對預設標題字串。
//! 取哪一段由 [`crate::agent_kind::AgentKind::title_rule`] 那張表決定(這裡不 match 種類):預設是 herdr 的 session 標題優先、
//! 沒有才用終端機標題,Codex 只取終端機標題「 | 」之前;取出的名稱去前後空白後:
//! - 空的、Agent 的預設標題(`claude code`、`claude`、`codex`、`agy`,不分大小寫)、含 `--resume`／`--continue`
//!   或以 `codex resume` 開頭的 resume 指令、含 UUID 開頭片段(8 位加 `-` 加 4 位十六進位,以字素比對)的 session id,
//!   都不是使用者取的名字(`title_is_default` 為 true)。
//! - 其餘是 `session_title`。
//!
//! 標題只有「是名字」與「不是」兩種,沒有看不懂的狀態。純函式;共用案例在 `protocol/session-title-cases.json`。

use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

use crate::agent_kind::{AgentKind, TitleRule};

/// Agent 的預設終端機標題(小寫)。
const DEFAULT_TITLES: [&str; 4] = ["claude code", "claude", "codex", "agy"];
/// resume 指令的特徵。
const RESUME_FLAGS: [&str; 2] = ["--resume", "--continue"];
const RESUME_PREFIX: &str = "codex resume";
/// 分開名稱與資料夾的分隔(Codex)。
const FOLDER_SEPARATOR: &str = " | ";

/// 判讀結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTitle {
    pub title_is_default: bool,
    /// 使用者取的名稱;`title_is_default` 為 true 時沒有。
    pub session_title: Option<String>,
}

/// `herdr_session_title` 是 herdr 提供的 session 標題(herdr 目前的快照沒有這個欄位,正式程式傳 `None`);
/// `terminal_title` 是去掉狀態符號的終端機標題;`agent` 是 `None`(沒有種類或不認得)時照預設規則
/// (`sessionTitle ?? terminalTitle`:有 session 標題就只看它,即使它是預設名稱也不退回終端機標題)。
pub fn interpret(agent: Option<AgentKind>, herdr_session_title: Option<&str>, terminal_title: Option<&str>) -> SessionTitle {
    let rule = agent.map_or(TitleRule::SessionThenTerminal, AgentKind::title_rule);
    let candidate = match rule {
        TitleRule::SessionThenTerminal => herdr_session_title.or(terminal_title),
        TitleRule::BeforeFolderSuffix => terminal_title.and_then(|title| title.rfind(FOLDER_SEPARATOR).map(|at| &title[..at])),
    };
    let name = candidate.map(str::trim).filter(|name| !name.is_empty() && !is_default_title(name));
    SessionTitle {
        title_is_default: name.is_none(),
        session_title: name.map(str::to_owned),
    }
}

/// 共用案例(`protocol/session-title-cases.json`)比對用:回主機會多帶的欄位。
pub fn describe(agent: Option<AgentKind>, herdr_session_title: Option<&str>, title: &str) -> Value {
    let title = interpret(agent, herdr_session_title, Some(title));
    let mut value = json!({"title_is_default": title.title_is_default});
    if let Some(name) = title.session_title {
        value["session_title"] = json!(name);
    }
    value
}

fn is_default_title(title: &str) -> bool {
    let lowered = title.to_lowercase();
    DEFAULT_TITLES.contains(&lowered.as_str())
        || RESUME_FLAGS.iter().any(|flag| lowered.contains(flag))
        || lowered.starts_with(RESUME_PREFIX)
        || contains_uuid_prefix(&lowered)
}

/// 含 `/[0-9a-f]{8}-[0-9a-f]{4}/`:以字素(而非 char)比對,後面接組合記號的十六進位字元不算十六進位。
fn contains_uuid_prefix(text: &str) -> bool {
    fn is_hex(grapheme: &str) -> bool {
        grapheme.len() == 1 && grapheme.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
    let mut hex_run = 0;
    // 8 個十六進位後的「-」之後已連續的十六進位數;None = 不在這個狀態。
    let mut after_dash: Option<u32> = None;
    for grapheme in text.graphemes(true) {
        if let Some(count) = after_dash {
            if is_hex(grapheme) {
                if count + 1 == 4 {
                    return true;
                }
                after_dash = Some(count + 1);
                continue;
            }
            after_dash = None;
        }
        if is_hex(grapheme) {
            hex_run += 1;
        } else {
            if grapheme == "-" && hex_run >= 8 {
                after_dash = Some(0);
            }
            hex_run = 0;
        }
    }
    false
}
