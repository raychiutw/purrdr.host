//! 沒有 hook 時,主機讀 Pane 畫面判讀「需要你」的選單(raychiutw/purrdr.host#346、purrdr.ios spec #1401、ADR-0024 延伸到終端機畫面)。
//!
//! 規則搬自 app 的 `BlockedPromptParser`(編號選單、資料夾信任、Codex 的 `@` 檔案選擇器)、`PermissionOptionKind.classify`
//! (選項語意)與 `AnswerKeys`(回答按鍵)。判讀結果與 hook 來源是同一個形狀:核准類的選單是 `permission` 請求,
//! 提問形狀的選單是 `question` 請求(`source: screen`),選項的語意由主機標好,app 不比對 Agent 文字。
//!
//! - 每個選項自帶回答按鍵([`ScreenOption::keys`]),不能從裝置回答的是 `None`;能接文字的選項([`ScreenOption::accepts_text`])
//!   選它之後再輸入文字(「Type something.」「No, and tell Claude…」)。
//! - 判讀不出選單時是 `terminal_only` 的空提問(不猜),並記一筆診斷:只有類別與 Agent 名稱,不含畫面內容。
//! - 會送按鍵的 Agent 以 [`AgentKind::screen_answers`] 為準(驗證過的 Claude Code、Codex、Antigravity);其他種類一律不能從裝置回答。
//! - 共用案例 `protocol/screen-prompt-cases.json`(主機測試與 app 的共用案例測試讀同一份,期望值人工寫成)。

use serde_json::json;

use crate::agent_kind::{AgentKind, ScreenAnswers};
use crate::approval_completeness::{self, Findings};
use crate::protocol::{
    ApprovalCompleteness, ApprovalScreenDetails, PermissionContent, PermissionOption, PermissionOptionSemantic, Question, QuestionContent, QuestionOption,
};

/// 畫面上的一個選項,加上主機送鍵時要用的東西(不進協定)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScreenOption {
    pub label: String,
    pub semantic: PermissionOptionSemantic,
    /// 會被記住(「不要再問」「這個 session 都允許」)。
    pub persistent: bool,
    /// 選它之後可以再輸入文字。
    pub accepts_text: bool,
    /// 回答這個選項依序送的 `pane.send_keys` 按鍵;`None` 是不能從裝置回答。
    pub keys: Option<Vec<String>>,
    pub has_draft: bool,
    row: Row,
    detail: Option<String>,
}

/// 選項在畫面上屬於哪一種列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Plain,
    /// 勾選列(多選)。
    Checkbox,
    /// 自訂回答列(「Type something.」)。
    TypeSomething,
    /// 「Chat about this」。
    Chat,
}

impl ScreenOption {
    /// 選這個選項(不含文字)要送的按鍵:要接文字的選項不送結尾的 Enter(Codex 的數字只移動游標,Enter 留到文字之後)。
    pub fn select_keys(&self) -> Option<Vec<String>> {
        let mut keys = self.keys.clone()?;
        if self.accepts_text && keys.last().is_some_and(|key| key == "enter") && keys.len() > 1 {
            keys.pop();
        }
        Some(keys)
    }

    /// 提問(question 請求)的題目列得出來的選項:不含勾選、自訂回答與「Chat about this」。
    pub fn is_listed(&self) -> bool {
        self.row == Row::Plain
    }
}

/// 畫面來源請求回答時要核對與送鍵的東西(隨請求存在記憶體,不進協定)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScreenState {
    /// herdr 回報的 Agent 種類;不認得是 `None`(送鍵前重讀畫面用同一種判讀)。
    pub agent: Option<AgentKind>,
    /// 判讀當時的簽章;判讀不出選單沒有簽章(不能回答)。
    pub signature: Option<String>,
    /// 全部選項,依畫面順序;`permission` 請求的 `options` 與它同序(`option_index` 就是位置)。
    pub options: Vec<ScreenOption>,
    /// 請求是 `permission`(核准類)還是 `question`:回答的訊息要對得上。
    pub is_permission: bool,
    pub cursor: Option<usize>,
    context: String,
}

impl ScreenState {
    /// 回答 question 請求的某個選項(以 label 指定,只認題目列得出來的選項)。
    pub fn asked_option(&self, label: &str) -> Option<&ScreenOption> {
        self.options.iter().find(|option| option.is_listed() && option.label == label)
    }

    pub fn is_same_prompt(&self, now: &ScreenState) -> bool {
        self.context == now.context
            && self.options.len() == now.options.len()
            && self
                .options
                .iter()
                .zip(&now.options)
                .all(|(option, now)| option.accepts_text || option.label == now.label)
    }

    /// 可以接文字的選項(自訂回答)。
    pub fn text_option(&self) -> Option<&ScreenOption> {
        self.options.iter().find(|option| option.accepts_text)
    }
}

/// 送給裝置的內容:與 hook 來源同一個形狀。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Content {
    Permission(PermissionContent),
    Question(QuestionContent),
}

/// 判讀結果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Interpretation {
    pub content: Content,
    pub state: ScreenState,
    pub title: Option<String>,
    pub text: String,
    pub is_complete: bool,
}

impl Interpretation {
    /// 畫面上沒有任何選單。
    pub fn is_unknown(&self) -> bool {
        self.state.signature.is_none()
    }
}

/// 判讀畫面。畫面上沒有任何選單時是 `terminal_only` 的空提問。
pub(crate) fn interpret(screen: &str, agent: Option<AgentKind>) -> Interpretation {
    match parse(screen, agent) {
        Some(prompt) => build(&prompt, agent),
        None => unknown(agent),
    }
}

/// 畫面上有選單時的簽章(回答前比對用);沒有選單是 `None`。
pub(crate) fn signature_of(screen: &str, agent: Option<AgentKind>) -> Option<String> {
    parse(screen, agent).map(|prompt| prompt.signature())
}

fn unknown(agent: Option<AgentKind>) -> Interpretation {
    Interpretation {
        content: Content::Question(QuestionContent {
            questions: Vec::new(),
            discuss_available: Some(false),
            terminal_only: Some(true),
        }),
        state: ScreenState {
            agent,
            signature: None,
            options: Vec::new(),
            is_permission: false,
            cursor: None,
            context: String::new(),
        },
        title: None,
        text: String::new(),
        is_complete: false,
    }
}

/// 畫面的簽章(回答前比對用)。只給測試用。
#[doc(hidden)]
pub fn signature_for(screen: &str, agent: &str) -> Option<String> {
    signature_of(screen, AgentKind::from_herdr(agent))
}

/// 共用案例(`protocol/screen-prompt-cases.json`)比對用的描述:請求內容(協定形狀)加每個選項回答時送的按鍵。
/// 只給測試用;期望值在案例檔裡人工寫成,不由這個函式產生。
#[doc(hidden)]
pub fn describe(screen: &str, agent: &str) -> serde_json::Value {
    let interpretation = interpret(screen, AgentKind::from_herdr(agent));
    let keys_of = |index: usize| json!(interpretation.state.options[index].keys);
    match &interpretation.content {
        Content::Permission(permission) => {
            let options: Vec<_> = permission
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let mut value = json!({"label": option.label, "semantic": option.semantic, "keys": keys_of(index)});
                    if option.persistent == Some(true) {
                        value["persistent"] = json!(true);
                    }
                    if option.accepts_text == Some(true) {
                        value["accepts_text"] = json!(true);
                    }
                    value
                })
                .collect();
            json!({
                "kind": "permission",
                "tool_name": permission.tool_name,
                "input": serde_json::from_str::<serde_json::Value>(&permission.tool_input_json).unwrap_or_default(),
                "options": options,
            })
        }
        Content::Question(question) => {
            let options: Vec<_> = interpretation
                .state
                .options
                .iter()
                .map(|option| {
                    let mut value = json!({"label": option.label, "semantic": option.semantic, "keys": option.keys});
                    if option.persistent {
                        value["persistent"] = json!(true);
                    }
                    if option.accepts_text {
                        value["accepts_text"] = json!(true);
                    }
                    value
                })
                .collect();
            let first = question.questions.first();
            let mut value = json!({
                "kind": "question",
                "question": first.map(|question| question.question.clone()),
                "listed": first.map(|question| question.options.iter().map(|option| option.label.clone()).collect::<Vec<_>>()).unwrap_or_default(),
                "allow_other": first.is_some_and(|question| question.allow_other == Some(true)),
                "multi_select": first.is_some_and(|question| question.multi_select),
                "terminal_only": question.terminal_only == Some(true),
                "options": options,
            });
            if let Some(header) = first.and_then(|question| question.header.clone()) {
                value["header"] = json!(header);
            }
            value
        }
    }
}

// MARK: - 協定內容

fn build(prompt: &Prompt, agent: Option<AgentKind>) -> Interpretation {
    let answers = agent.and_then(AgentKind::screen_answers);
    let multi_select = prompt.is_multi_select();
    let question_shaped = prompt.is_question_shaped();
    let semantics = if question_shaped { Vec::new() } else { classify_all(&prompt.options) };
    let options: Vec<ScreenOption> = prompt
        .options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let (semantic, persistent) = match semantics.get(index) {
                Some(Some(classified)) => *classified,
                _ => (PermissionOptionSemantic::Other, false),
            };
            ScreenOption {
                label: option.label.clone(),
                semantic,
                persistent,
                accepts_text: option.accepts_text(),
                // 多選要勾選再送出,一個數字做不到:整個提示只能到終端機回答。
                keys: if multi_select {
                    None
                } else {
                    answers.and_then(|answers| option.answer_keys(answers, prompt.kind))
                },
                has_draft: option.has_draft,
                row: option.row(),
                detail: (!option.detail.is_empty()).then(|| option.detail.join("\n")),
            }
        })
        .collect();
    let answerable = options.iter().any(|option| option.keys.is_some());
    let has_allow = options.iter().any(|option| option.semantic == PermissionOptionSemantic::Allow);
    let has_deny = options.iter().any(|option| option.semantic == PermissionOptionSemantic::Deny);
    let is_permission = answerable && has_allow && has_deny;
    let content = if is_permission {
        Content::Permission(permission_content(prompt, &options))
    } else {
        Content::Question(question_content(prompt, &options, answerable, multi_select))
    };
    Interpretation {
        content,
        state: ScreenState {
            agent,
            signature: Some(prompt.signature()),
            options,
            is_permission,
            cursor: prompt.options.iter().position(|option| option.is_cursor),
            context: prompt.context().join("\u{1F}"),
        },
        title: prompt
            .details
            .as_ref()
            .and_then(|details| details.title.clone())
            .or_else(|| prompt.question.clone()),
        text: prompt.text(),
        is_complete: prompt.completeness(is_permission) == ApprovalCompleteness::Complete,
    }
}

fn permission_content(prompt: &Prompt, options: &[ScreenOption]) -> PermissionContent {
    let details = prompt.details.as_ref();
    // tool_input_json(舊版 app 讀這個)與 screen_details 來自同一份資料。
    let shown = prompt.screen_details();
    let mut input = serde_json::Map::new();
    if let Some(shown) = &shown {
        if let Some(question) = &shown.question {
            input.insert("question".to_owned(), json!(question));
        }
        if let Some(summary) = &shown.summary {
            input.insert("summary".to_owned(), json!(summary));
        }
        if let Some(content) = &shown.content {
            input.insert("content".to_owned(), json!(content.split('\n').collect::<Vec<_>>()));
        }
        if let Some(note) = &shown.note {
            input.insert("note".to_owned(), json!(note));
        }
    }
    if prompt.details_offscreen {
        input.insert("details_offscreen".to_owned(), json!(true));
    }
    PermissionContent {
        tool_name: details.and_then(|details| details.title.clone()).unwrap_or_else(|| "Screen".to_owned()),
        tool_input_json: serde_json::Value::Object(input).to_string(),
        options: options
            .iter()
            .enumerate()
            .map(|(index, option)| PermissionOption {
                index: i64::try_from(index).unwrap_or(i64::MAX),
                suggestion_json: "{}".to_owned(),
                label: Some(option.label.clone()),
                semantic: Some(option.semantic),
                persistent: option.persistent.then_some(true),
                accepts_text: option.accepts_text.then_some(true),
                description: option.detail.clone(),
            })
            .collect(),
        // 畫面來源的請求不帶預覽:tool_input_json 是主機依畫面整理的欄位(question、summary、content、note),不是工具輸入。
        preview: None,
        completeness: Some(prompt.completeness(true)),
        screen_details: shown,
    }
}

fn question_content(prompt: &Prompt, options: &[ScreenOption], answerable: bool, multi_select: bool) -> QuestionContent {
    let listed: Vec<QuestionOption> = options
        .iter()
        // 不能回答的提示(終端機回答)照常列出所有選項,讓人看得到在問什麼。
        .filter(|option| !answerable || option.is_listed())
        .map(|option| QuestionOption {
            label: option.label.clone(),
            description: None,
            preview: None,
            recommended: None,
        })
        .collect();
    QuestionContent {
        questions: vec![Question {
            question: prompt.question.clone().unwrap_or_default(),
            header: prompt.details.as_ref().and_then(|details| details.title.clone()),
            options: listed,
            multi_select,
            allow_other: Some(options.iter().any(|option| option.accepts_text && option.keys.is_some())),
        }],
        discuss_available: Some(false),
        terminal_only: (!answerable).then_some(true),
    }
}

/// 同意與拒絕的選項都有才算權限提示(例如問答的選項不分類):回每個選項的語意,不是權限提示時全是 `None`。
fn classify_all(options: &[ParsedOption]) -> Vec<Option<(PermissionOptionSemantic, bool)>> {
    let classified: Vec<Option<(PermissionOptionSemantic, bool)>> = options.iter().map(|option| classify(&option.label)).collect();
    let has_allow = classified.iter().flatten().any(|(semantic, _)| *semantic == PermissionOptionSemantic::Allow);
    let has_deny = classified.iter().flatten().any(|(semantic, _)| *semantic == PermissionOptionSemantic::Deny);
    if has_allow && has_deny { classified } else { Vec::new() }
}

/// 依選項文字分類(Claude、Codex、Antigravity 的權限提示共通的說法);不像權限選項回 `None`。第二個值是「會被記住」。
fn classify(label: &str) -> Option<(PermissionOptionSemantic, bool)> {
    let text = label.to_lowercase();
    let persistent = [
        "don't ask again",
        "don\u{2019}t ask again",
        "always allow",
        "always deny",
        "allow all",
        "during this session",
        "this conversation",
    ]
    .iter()
    .any(|phrase| text.contains(phrase));
    let starts_with_no = text
        .strip_prefix("no")
        .is_some_and(|rest| !rest.chars().next().is_some_and(char::is_alphabetic));
    if starts_with_no || text.starts_with("deny") || text.starts_with("reject") {
        return Some((PermissionOptionSemantic::Deny, persistent));
    }
    if ["yes", "allow", "approve", "proceed"].iter().any(|prefix| text.starts_with(prefix)) {
        return Some((PermissionOptionSemantic::Allow, persistent));
    }
    None
}

// MARK: - 診斷

/// Agent 在等你但畫面判讀不出選單:經共用的判讀診斷(同一種 Agent 只記一次,只有類別與 Agent 名稱,不含任何畫面內容)。
/// herdr 回報的狀態沒有 Agent 版本,所以版本是 unknown。
pub(crate) fn note_unknown(agent: Option<AgentKind>) {
    crate::interpretation_diagnostics::note_unknown(
        crate::interpretation_diagnostics::Interpretation::ScreenPrompt {
            agent: agent.map_or("other", AgentKind::herdr_name),
        },
        None,
    );
}

// MARK: - 畫面判讀

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Menu,
    Trust,
    FilePicker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedOption {
    number: Option<u32>,
    label: String,
    checked: Option<bool>,
    /// 選項自己的按鍵(資料夾信任:方向鍵 × n 再 `enter`)。
    keys: Option<Vec<String>>,
    is_cursor: bool,
    /// Codex 回答框最後一列的自行輸入(「Other」):按它的數字後直接打字,字會進那一列(標籤隨之變成輸入的字,所以固定記成 `Other`)。
    write_in: bool,
    has_draft: bool,
    /// 選項底下縮排的行(描述、折行的標籤):權限請求放在 `PermissionOption.description`,不丟掉。
    detail: Vec<String>,
}

const CHAT_ABOUT_THIS: &str = "Chat about this";
const TYPE_SOMETHING: &str = "Type something.";
const TYPE_SOMETHING_ELSE: &str = "Type something else";
/// Antigravity 提問的自行輸入列:按它的數字進入輸入框(有編號、有按鍵),與 Claude 的「Type something.」同一種列。
const WRITE_IN: &str = "Write-in...";
const CODEX_WRITE_IN: &str = "Other";

impl ParsedOption {
    fn is_chat_about_this(&self) -> bool {
        self.checked.is_none() && self.label == CHAT_ABOUT_THIS
    }

    fn is_type_something(&self) -> bool {
        self.checked.is_none() && self.keys.is_none() && (self.label == TYPE_SOMETHING || (self.write_in && self.label == TYPE_SOMETHING_ELSE))
    }

    fn is_write_in(&self) -> bool {
        self.checked.is_none() && self.label == WRITE_IN
    }

    fn row(&self) -> Row {
        if self.checked.is_some() {
            Row::Checkbox
        } else if self.write_in || self.is_type_something() || self.is_write_in() {
            Row::TypeSomething
        } else if self.is_chat_about_this() {
            Row::Chat
        } else {
            Row::Plain
        }
    }

    /// 選它之後可以再輸入文字:自訂回答列,與拒絕時「告訴 Agent 該怎麼做」的那一項。
    fn accepts_text(&self) -> bool {
        self.row() == Row::TypeSomething || self.label.to_lowercase().contains("what to do differently")
    }

    /// 回答這個選項要送的按鍵(Agent 已驗證時才呼叫)。勾選列與「Chat about this」不能用按鍵回答。
    fn answer_keys(&self, answers: ScreenAnswers, kind: Kind) -> Option<Vec<String>> {
        if kind == Kind::FilePicker {
            return Some(vec!["esc".to_owned()]);
        }
        if let Some(keys) = &self.keys {
            return Some(keys.clone());
        }
        if matches!(self.row(), Row::Checkbox | Row::Chat) {
            return None;
        }
        // 只有 1–9 能用一個按鍵輸入:「10」會先選 1,接著的「0」(與 Enter)又送出一個雜訊 turn。
        let number = self.number.filter(|number| (1..=9).contains(number))?;
        let mut keys = vec![number.to_string()];
        if answers == ScreenAnswers::DigitThenEnter {
            keys.push("enter".to_owned());
        }
        Some(keys)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Details {
    title: Option<String>,
    summary: Option<String>,
    content: Vec<String>,
    note: Option<String>,
    /// 解析時丟掉或歸不了類的行,或無法確認讀到了開頭:不能說看到的是全部。
    unconfirmed: bool,
}

impl Details {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.summary.is_none() && self.content.is_empty() && self.note.is_none() && !self.unconfirmed
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Prompt {
    kind: Kind,
    question: Option<String>,
    details: Option<Details>,
    details_offscreen: bool,
    options: Vec<ParsedOption>,
    /// 畫面上有 Agent 收合內容的標示。
    collapsed: bool,
    /// Codex 回答框的題號計數(「1 of 2」);兩題的題目與選項完全相同時靠它區分簽章。
    position: Option<String>,
}

impl Prompt {
    /// 畫面上看得到的是不是全部。提問只看有沒有捲出畫面;權限提示(資料夾信任除外,問題就是全部內容)還要讀得到細節。
    fn completeness(&self, is_permission: bool) -> ApprovalCompleteness {
        let read = |details: &Details| !details.unconfirmed && (details.summary.is_some() || !details.content.is_empty());
        approval_completeness::judge(Findings {
            offscreen: self.details_offscreen,
            missing: is_permission
                && match self.kind {
                    // 信任資料夾的問題就是全部內容,除非抓不到資料夾。
                    Kind::Trust => self.details.as_ref().is_some_and(|details| details.unconfirmed),
                    _ => !self.details.as_ref().is_some_and(read),
                },
            truncated: self.collapsed,
        })
    }

    /// 給 app 顯示的畫面內容;一項都沒有就不帶。
    fn screen_details(&self) -> Option<ApprovalScreenDetails> {
        let details = self.details.clone().unwrap_or_default();
        let shown = ApprovalScreenDetails {
            question: self.question.clone(),
            summary: details.summary,
            content: Some(details.content.join("\n")).filter(|content| !content.is_empty()),
            note: details.note,
        };
        let is_empty = shown.question.is_none() && shown.summary.is_none() && shown.content.is_none() && shown.note.is_none();
        (!is_empty).then_some(shown)
    }

    fn is_multi_select(&self) -> bool {
        self.options.iter().any(|option| option.checked.is_some())
    }

    /// 提問形狀的選單(勾選列、「Type something.」、「Chat about this」):只告知到終端機回答。
    fn is_question_shaped(&self) -> bool {
        self.kind == Kind::Menu
            && (self.is_multi_select()
                || self.options.iter().any(|option| option.number.is_some() && option.is_chat_about_this())
                || self.options.iter().any(ParsedOption::is_type_something))
    }

    fn text(&self) -> String {
        let details = self.details.clone().unwrap_or_default();
        let content = Some(details.content.join("\n")).filter(|content| !content.is_empty());
        let parts = [self.question.clone(), details.summary, content, details.note];
        parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n")
    }

    fn context(&self) -> Vec<String> {
        let mut parts = vec![
            format!("{:?}", self.kind),
            self.question.clone().unwrap_or_default(),
            self.position.clone().unwrap_or_default(),
        ];
        if let Some(details) = &self.details {
            parts.push(details.title.clone().unwrap_or_default());
            parts.push(details.summary.clone().unwrap_or_default());
            parts.extend(details.content.iter().cloned());
        } else {
            parts.push(String::new());
            parts.push(String::new());
        }
        parts
    }

    /// 判斷「同一個提示」用:問題、細節的標題、摘要、內容(不含附註:期限每秒在變)與每個選項的編號、勾選與標籤。
    fn signature(&self) -> String {
        let mut parts = self.context();
        for option in &self.options {
            let boxed = match option.checked {
                Some(true) => "[x]",
                Some(false) => "[ ]",
                None => "",
            };
            let number = option.number.map_or_else(|| "-".to_owned(), |number| number.to_string());
            parts.push(format!("{number}.{boxed}{}", option.label));
        }
        parts.join("\u{1F}")
    }
}

fn is_space(character: char) -> bool {
    character.is_whitespace() && character != '\n' && character != '\r'
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_space)
}

fn is_blank(line: &str) -> bool {
    trimmed(line).is_empty()
}

fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|character| *character == ' ').count()
}

/// 解析畫面;看不出任何選單時回 `None`。
fn parse(screen: &str, agent: Option<AgentKind>) -> Option<Prompt> {
    let is_codex = agent == Some(AgentKind::Codex);
    let stripped = crate::claude_transcript::strip_ansi(screen);
    let lines: Vec<String> = stripped
        .split('\n')
        .map(|line| line.replace('\r', "").replace('\t', "    ").trim_end_matches(' ').to_owned())
        .collect();
    if is_codex && is_codex_file_picker(&lines) {
        return Some(Prompt {
            kind: Kind::FilePicker,
            question: Some("Codex has its file picker open.".to_owned()),
            details: None,
            details_offscreen: false,
            collapsed: false,
            options: vec![ParsedOption {
                number: None,
                label: "Close".to_owned(),
                checked: None,
                keys: Some(vec!["esc".to_owned()]),
                is_cursor: false,
                write_in: false,
                has_draft: false,
                detail: Vec::new(),
            }],
            position: None,
        });
    }
    if let Some(trust) = trust_prompt(&lines) {
        return Some(trust);
    }
    let mut menu = last_menu(&lines)?;
    let answer_box = is_codex && is_codex_answer_box(&lines);
    if answer_box {
        mark_codex_write_in(&mut menu);
    }
    if agent == Some(AgentKind::Claude) {
        mark_claude_write_in(&mut menu);
    }
    let mut position = None;
    let mut question = question_lines(menu.first_line, &lines, answer_box.then_some(&mut position));
    let mut details = None;
    let mut offscreen = false;
    let question_start = question.as_ref().map_or(menu.first_line, |question| question.1);
    let is_approval = !answer_box && !classify_all(&menu.options).is_empty();
    if let Some((asked, found)) = (is_codex && is_approval).then(|| codex_details(menu.first_line, &lines)).flatten() {
        question = Some((asked, question_start));
        details = Some(found);
    } else {
        match locate_details(question_start, &lines) {
            DetailsLocation::Block(range) => {
                let asked = question.as_ref().map_or("", |question| question.0.as_str());
                details = Some(parse_block(&lines[range], agent, asked, leading_spaces(&lines[question_start])));
            }
            DetailsLocation::Offscreen => offscreen = true,
            DetailsLocation::Conversation => {}
        }
    }
    let question = question.map(|question| question.0);
    let details = details.filter(|details: &Details| !details.is_empty());
    // 題目那幾行是併成一句的,收合標示要看原本的行。
    let collapsed = is_collapsed(&lines[question_start..menu.first_line], details.as_ref(), agent);
    Some(Prompt {
        kind: Kind::Menu,
        question,
        details,
        details_offscreen: offscreen,
        collapsed,
        options: menu.options,
        position,
    })
}

/// Agent 自己收合內容的標示(真實錄製:agy 的「...」「⋯ (28 lines hidden)」「… 52 more lines (f for full diff)」,
/// Claude、Codex 的「… +N lines」)。底部的「f full diff」「ctrl+g edit/expand command」是固定提示,不算。
fn is_collapsed(asked: &[String], details: Option<&Details>, agent: Option<AgentKind>) -> bool {
    let empty = Details::default();
    let details = details.unwrap_or(&empty);
    let texts = [details.title.as_deref(), details.summary.as_deref(), details.note.as_deref()];
    let counted = texts
        .into_iter()
        .flatten()
        .chain(details.content.iter().map(String::as_str))
        .chain(asked.iter().map(String::as_str))
        .flat_map(str::lines)
        .any(hides_counted_lines);
    // agy 把太長的指令直接切掉,只在結尾留「...」。
    let cut = agent == Some(AgentKind::Antigravity) && details.content.last().is_some_and(|line| line.ends_with("...") || line.ends_with('…'));
    counted || cut
}

/// 整行(去掉縮排與框線後)就是收合標示,例如「… +12 lines (ctrl+o to expand)」「⋯ (28 lines hidden)」
/// 「… 52 more lines (f for full diff)」「@@ 14 lines hidden @@」。指令或檔案內容裡提到行數的句子不算。
fn hides_counted_lines(line: &str) -> bool {
    let text = line.trim_start_matches(|first: char| first.is_whitespace() || "│┃|⎿".contains(first));
    let mut marked = false;
    let mut rest = text;
    // 開頭:`@@`、括號、省略號、加號,順序與空白不拘。
    loop {
        let next = rest.trim_start();
        if let Some(after) = ["…", "⋯", "...", "@@"].iter().find_map(|mark| next.strip_prefix(mark)) {
            marked = true;
            rest = after;
        } else if let Some(after) = next.strip_prefix(['(', '[', '+']) {
            rest = after;
        } else {
            rest = next;
            break;
        }
    }
    let digits = rest.len() - rest.trim_start_matches(|digit: char| digit.is_ascii_digit()).len();
    if digits == 0 {
        return false;
    }
    rest = rest[digits..].trim_start();
    for word in ["more ", "earlier "] {
        if let Some(after) = rest.strip_prefix(word) {
            marked = true;
            rest = after;
        }
    }
    let Some(mut rest) = rest.strip_prefix("lines").or_else(|| rest.strip_prefix("line")) else {
        return false;
    };
    for word in [" hidden", " truncated"] {
        if let Some(after) = rest.strip_prefix(word) {
            marked = true;
            rest = after;
        }
    }
    // 結尾:收尾的括號或 `@@`、括號裡或 `ctrl` 開頭的按鍵提示。
    let rest = rest.trim_start();
    marked && (rest.is_empty() || rest.starts_with(['(', ')', ']']) || rest.starts_with("@@") || rest.starts_with("ctrl"))
}

pub(crate) fn has_input_row(screen: &str) -> bool {
    let mut rows = screen.lines().rev().map(trimmed);
    let row = rows.find(|line| line.starts_with(['›', '❯', '>']));
    row.is_some_and(|row| {
        let is_trust = TRUST_VARIANTS.iter().any(|variant| trust_label(row) == variant.yes_label) || trust_label(row).starts_with("No");
        !is_trust && option_line(row).is_none()
    })
}

/// Codex 0.178 的回答框(`request_user_input_async` 按 Shift+左 打開):底下的操作提示有「enter submit」與「⌃] skip」。
fn is_codex_answer_box(lines: &[String]) -> bool {
    lines.iter().any(|line| {
        let text = trimmed(line);
        text.starts_with("enter submit") && text.contains("⌃] skip")
    })
}

/// 回答框的最後一列是自行輸入(「Other」,選它之後打字,字直接進那一列,標籤隨之變成輸入的字):固定記成 `Other`,
/// 簽章才不會因為使用者正在打字而變,請求也不會被當成「已在終端機答掉」。
fn mark_codex_write_in(menu: &mut Menu) {
    if let Some(last) = menu.options.last_mut() {
        last.write_in = true;
        last.has_draft = last.label != CODEX_WRITE_IN;
        last.label = CODEX_WRITE_IN.to_owned();
    }
}

fn mark_claude_write_in(menu: &mut Menu) {
    if let Some(last) = menu.options.last_mut() {
        last.write_in = last.checked.is_none() && last.label == TYPE_SOMETHING_ELSE;
    }
}

// MARK: 選單

#[derive(Default)]
struct Menu {
    options: Vec<ParsedOption>,
    /// 編號所在的欄(縮排超過它的行屬於上一個選項)。
    number_column: usize,
    first_line: usize,
    has_cursor: bool,
}

struct OptionLine {
    number: u32,
    label: String,
    checked: Option<bool>,
    is_cursor: bool,
    column: usize,
}

const CURSOR_CHARACTERS: [char; 7] = ['❯', '›', '▶', '>', '→', '•', '*'];

/// 最後一個連續選單(編號不大於前一個時重置)。至少要有一列帶游標,否則只是對話中的編號清單。
fn last_menu(lines: &[String]) -> Option<Menu> {
    let mut result: Option<Menu> = None;
    let mut current: Option<Menu> = None;
    let mut pending_wrap: Vec<String> = Vec::new();

    fn close(result: &mut Option<Menu>, current: &mut Option<Menu>, pending_wrap: &mut Vec<String>) {
        if let Some(menu) = current.take()
            && menu.has_cursor
            && !menu.options.is_empty()
        {
            *result = Some(menu);
        }
        pending_wrap.clear();
    }

    for (index, line) in lines.iter().enumerate() {
        if let Some(menu) = &mut current
            && leading_spaces(line) > menu.number_column
            && !is_blank(line)
        {
            // 縮排超過編號欄:上一個選項的描述、折行或預覽,永不是新選項。
            if let Some(last) = menu.options.last_mut() {
                last.detail.push(trimmed(line).to_owned());
            }
            continue;
        }
        if let Some(option) = option_line(line) {
            let continues = current
                .as_ref()
                .and_then(|menu| menu.options.last())
                .and_then(|last| last.number)
                .is_some_and(|last| option.number > last);
            let entry = ParsedOption {
                number: Some(option.number),
                label: option.label.clone(),
                checked: option.checked,
                keys: None,
                is_cursor: option.is_cursor,
                write_in: false,
                has_draft: false,
                detail: Vec::new(),
            };
            if continues {
                let menu = current.as_mut().expect("continues 代表有 current");
                if !pending_wrap.is_empty()
                    && let Some(last) = menu.options.last_mut()
                {
                    last.label.push(' ');
                    last.label.push_str(&pending_wrap.join(" "));
                }
                pending_wrap.clear();
                menu.has_cursor = menu.has_cursor || option.is_cursor;
                menu.options.push(entry);
            } else {
                close(&mut result, &mut current, &mut pending_wrap);
                current = Some(Menu {
                    number_column: option.column,
                    first_line: index,
                    has_cursor: option.is_cursor,
                    options: vec![entry],
                });
            }
            continue;
        }
        let Some(open) = &current else { continue };
        if is_separator(line) && chat_option_follows(index, lines, open.options.last().and_then(|option| option.number)) {
            // AskUserQuestion:分隔線之後的「Chat about this」仍屬於同一張問題卡。
            continue;
        }
        if is_blank(line) || is_separator(line) {
            close(&mut result, &mut current, &mut pending_wrap);
        } else {
            // 兩個選項之間、沒縮排的非選項行:接續上面的標籤(agy 會折到第 0 欄)。
            pending_wrap.push(trimmed(line).to_owned());
        }
    }
    close(&mut result, &mut current, &mut pending_wrap);
    result
}

/// 分隔線之後(只隔空行)緊接著下一個編號的「Chat about this」。
fn chat_option_follows(index: usize, lines: &[String], last: Option<u32>) -> bool {
    let Some(last) = last else { return false };
    let mut next = index + 1;
    while next < lines.len() && is_blank(&lines[next]) {
        next += 1;
    }
    next < lines.len() && option_line(&lines[next]).is_some_and(|option| option.number == last + 1 && option.label == CHAT_ABOUT_THIS)
}

fn option_line(line: &str) -> Option<OptionLine> {
    let characters: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < characters.len() && characters[index] == ' ' {
        index += 1;
    }
    let mut is_cursor = false;
    if index < characters.len() && CURSOR_CHARACTERS.contains(&characters[index]) {
        is_cursor = true;
        index += 1;
        while index < characters.len() && characters[index] == ' ' {
            index += 1;
        }
    }
    let column = index;
    // `(\d{1,2})[.)]\s+(.+)` 整行相符。
    let rest = &characters[index..];
    let digits = rest.iter().take_while(|character| character.is_ascii_digit()).count();
    if !(1..=2).contains(&digits) || !matches!(rest.get(digits), Some('.' | ')')) {
        return None;
    }
    let number: u32 = rest[..digits].iter().collect::<String>().parse().ok()?;
    let after = &rest[digits + 1..];
    let spaces = after.iter().take_while(|character| is_space(**character)).count();
    if spaces == 0 || spaces >= after.len() {
        return None;
    }
    let mut label: String = after[spaces..].iter().collect();
    let mut checked = None;
    if let Some((state, remainder)) = checkbox_prefix(&label) {
        checked = Some(state);
        label = remainder;
    }
    let label = clean_label(&label);
    if label.is_empty() {
        return None;
    }
    Some(OptionLine {
        number,
        label,
        checked,
        is_cursor,
        column,
    })
}

/// `\[([ xX✔✓])\]\s*` 開頭:回勾選狀態與去掉勾選框的剩餘文字。
fn checkbox_prefix(label: &str) -> Option<(bool, String)> {
    let mut characters = label.chars();
    if characters.next()? != '[' {
        return None;
    }
    let state = characters.next()?;
    if !matches!(state, ' ' | 'x' | 'X' | '✔' | '✓') || characters.next()? != ']' {
        return None;
    }
    Some((state != ' ', characters.as_str().trim_start_matches(is_space).to_owned()))
}

/// 截掉側邊預覽面板,去掉結尾的快捷鍵提示。
fn clean_label(raw: &str) -> String {
    let mut label = raw.to_owned();
    if let Some(cut) = side_panel_start(&label) {
        label.truncate(cut);
    }
    let mut label = trimmed(&label).to_owned();
    if label.ends_with(')')
        && let Some(open) = label.rfind('(')
    {
        let inner = &label[open + 1..label.len() - 1];
        let is_hint = (inner.chars().count() == 1 && inner.chars().all(|character| character.is_ascii_lowercase()))
            || ["esc", "enter", "return", "tab", "shift+tab"].contains(&inner);
        if is_hint {
            label.truncate(open);
        }
    }
    trimmed(&label).to_owned()
}

/// `\s{2,}[│┃┌└├╭╰]` 的起點(兩個以上空白接框線字元)。
fn side_panel_start(label: &str) -> Option<usize> {
    let characters: Vec<(usize, char)> = label.char_indices().collect();
    let mut index = 0;
    while index < characters.len() {
        if is_space(characters[index].1) {
            let start = index;
            while index < characters.len() && is_space(characters[index].1) {
                index += 1;
            }
            if index - start >= 2 && index < characters.len() && "│┃┌└├╭╰".contains(characters[index].1) {
                return Some(characters[start].0);
            }
        } else {
            index += 1;
        }
    }
    None
}

// MARK: 問題

/// 第一個選項正上方的連續行(先跳過空行),往上到空行、選項或分隔線,以空白連接。
/// `counter` 只在 Codex 的回答框給:題目上方的「1 of 2」題號計數行不是題目內容,值記到 `counter`(簽章用它區分題目與選項相同的兩題)。
fn question_lines(first: usize, lines: &[String], mut counter: Option<&mut Option<String>>) -> Option<(String, usize)> {
    let mut index = isize::try_from(first).ok()? - 1;
    while index >= 0 && is_blank(&lines[index as usize]) {
        index -= 1;
    }
    let mut collected: Vec<String> = Vec::new();
    let mut start = first;
    while index >= 0 {
        let line = &lines[index as usize];
        if is_blank(line) || is_separator(line) || is_dashed(line) || option_line(line).is_some() {
            break;
        }
        match counter.as_deref_mut() {
            Some(slot) if is_question_counter(trimmed(line)) => *slot = Some(trimmed(line).to_owned()),
            _ => collected.insert(0, question_text(line)),
        }
        start = index as usize;
        index -= 1;
    }
    (!collected.is_empty()).then(|| (collected.join(" "), start))
}

/// 「1 of 2」:Codex 回答框的題號計數(只在 Codex 的回答框認,其他 Agent 的畫面不剝)。
fn is_question_counter(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    text.split_once(" of ").is_some_and(|(n, m)| digits(n) && digits(m))
}

/// 題目一行的文字:Claude Code 的 AskUserQuestion 在題目前加左邊線「│ 」,不是題目內容。
fn question_text(line: &str) -> String {
    let text = trimmed(line);
    let text = match text.strip_prefix('│') {
        Some(rest) => trimmed(rest),
        None => text,
    };
    without_question_counter(text).to_owned()
}

/// Antigravity 的題目前有「Question 1/1: 」計數前綴,不是題目內容。
fn without_question_counter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("Question ") else {
        return text;
    };
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    match rest.split_once(": ") {
        Some((counter, question)) if counter.split_once('/').is_some_and(|(n, m)| digits(n) && digits(m)) => trimmed(question),
        _ => text,
    }
}

// MARK: 細節

enum DetailsLocation {
    /// 開頭分隔線之後到問題之前。
    Block(std::ops::Range<usize>),
    /// 越過邊界後到了畫面頂端:提示開頭在畫面外。
    Offscreen,
    /// 先遇到對話記號(Codex 沒有分隔線,另走 [`codex_details`])或什麼都沒有:讀不到細節。
    Conversation,
}

const CONVERSATION_MARKS: [char; 11] = ['⏺', '⎿', '❯', '›', '•', '✻', '✳', '✢', '✶', '✽', '>'];

/// 提示自己的框線(分隔線、虛線)貼著左邊;縮排的同樣字元是指令或檔案的內容。
fn is_frame(line: &str) -> bool {
    leading_spaces(line) <= 1
}

fn locate_details(question_start: usize, lines: &[String]) -> DetailsLocation {
    let mut crossed_boundary = false;
    for index in (0..question_start).rev() {
        let line = &lines[index];
        if is_separator(line) && is_frame(line) {
            return DetailsLocation::Block((index + 1)..question_start);
        }
        if leading_spaces(line) <= 2
            && let Some(first) = trimmed(line).chars().next()
            && CONVERSATION_MARKS.contains(&first)
        {
            return DetailsLocation::Conversation;
        }
        if is_dashed(line) || trimmed(line).starts_with("│ ") {
            crossed_boundary = true;
        }
    }
    if crossed_boundary {
        DetailsLocation::Offscreen
    } else {
        DetailsLocation::Conversation
    }
}

/// 前後的空行不是內容。
fn trim_blank(mut lines: &[String]) -> &[String] {
    while lines.first().is_some_and(|line| is_blank(line)) {
        lines = &lines[1..];
    }
    while lines.last().is_some_and(|line| is_blank(line)) {
        lines = &lines[..lines.len() - 1];
    }
    lines
}

const AGY_COMMAND_HEADER: &str = "Requesting permission for:";

/// 分隔線到問題之間的每一行都要歸到標題、摘要、內容或備註;只有貼著左邊的虛線框與前後空行可以丟。
fn parse_block(raw: &[String], agent: Option<AgentKind>, question: &str, question_indent: usize) -> Details {
    let is_agy = agent == Some(AgentKind::Antigravity);
    let mut lines = trim_blank(raw);
    let mut note: Vec<String> = Vec::new();
    // 標題上方的提示語放備註。
    while let Some(tip) = lines.first().filter(|line| trimmed(line).starts_with("Tip:")) {
        note.push(trimmed(tip).to_owned());
        lines = trim_blank(&lines[1..]);
    }
    // 指令類的 agy 提示一定有這一行標題;沒讀到就是指令開頭不在區塊裡。
    let headless = is_agy && question == "Run this command?" && lines.first().is_none_or(|line| trimmed(line) != AGY_COMMAND_HEADER);
    let mut details = Details {
        unconfirmed: headless,
        ..Details::default()
    };
    if let Some(first) = lines.first() {
        // 標題比問題縮排得深:區塊是從內容中間開始的,前面的看不到。
        details.unconfirmed |= leading_spaces(first) > question_indent;
        let title = trimmed(first);
        if title.starts_with(|first: char| "←→☐☒☑✔✓□■●◯".contains(first)) {
            details.unconfirmed = true;
        } else {
            details.title = Some(title.to_owned());
        }
        lines = &lines[1..];
    }
    let is_frame_dash = |line: &String| is_dashed(line) && is_frame(line);
    // 標題下緊接的行(到空行或虛線)是摘要;agy 沒有摘要,標題下全是內容。
    if !is_agy {
        let count = lines.iter().take_while(|line| !is_blank(line) && !is_frame_dash(line)).count();
        details.summary = (count > 0).then(|| lines[..count].iter().map(|line| trimmed(line)).collect::<Vec<_>>().join("\n"));
        lines = &lines[count..];
    }
    let dashes: Vec<usize> = (0..lines.len()).filter(|index| is_frame_dash(&lines[*index])).collect();
    let content: Vec<String> = match dashes[..] {
        [open, .., close] => {
            note.extend(lines[close + 1..].iter().filter(|line| !is_blank(line)).map(|line| trimmed(line).to_owned()));
            trim_blank(&lines[..open]).iter().chain(&lines[open + 1..close]).cloned().collect()
        }
        _ => {
            let mut content: Vec<String> = lines.iter().filter(|line| !is_frame_dash(line)).cloned().collect();
            // 結尾的警告與倒數是備註;指令中間像警告的行留在內容。
            let is_note = |line: &String| is_blank(line) || trimmed(line).starts_with('⚠') || line.contains("automatically deny");
            let end = content.iter().rposition(|line| !is_note(line)).map_or(0, |last| last + 1);
            note.extend(
                content
                    .split_off(end)
                    .iter()
                    .filter(|line| !is_blank(line))
                    .map(|line| trimmed(line).to_owned()),
            );
            content
        }
    };
    details.content = dedent(trim_blank(&content));
    details.note = (!note.is_empty()).then(|| note.join(" "));
    details
}

/// Codex:沒有分隔線;選項上方有一行 `Would you like to …`,它之後到選項之前全部都要看得到。
/// 指令核准(標題以 `the following command?` 結尾):`$ ` 開頭那行起是指令(內容,保留換行),之前的散文是摘要;
/// 找不到 `$ ` 行就不能確定看到了指令。回問題與細節。
fn codex_details(first_option: usize, lines: &[String]) -> Option<(String, Details)> {
    // 貼著左邊的對話記號之後才是這次的提示;指令的行都有縮排。取最上面那個標題,寧可多顯示。
    let from = lines[..first_option]
        .iter()
        .rposition(|line| line.starts_with(['•', '›']))
        .map_or(0, |mark| mark + 1);
    let title_index = (from..first_option).find(|index| trimmed(&lines[*index]).starts_with("Would you like to"))?;
    let title = trimmed(&lines[title_index]).to_owned();
    let region = trim_blank(&lines[title_index + 1..first_option]);
    let is_command = title.ends_with("the following command?");
    let command = is_command.then(|| region.iter().position(|line| trimmed(line).starts_with("$ "))).flatten();
    let (summary, content) = match command {
        Some(start) => {
            let prose: Vec<&str> = region[..start].iter().filter(|line| !is_blank(line)).map(|line| trimmed(line)).collect();
            ((!prose.is_empty()).then(|| prose.join("\n")), dedent(&region[start..]))
        }
        None => (None, dedent(region)),
    };
    let details = Details {
        title: None,
        summary,
        content,
        note: None,
        unconfirmed: if is_command { command.is_none() } else { is_only_prose(region) },
    };
    Some((title, details))
}

/// 每一段(以空行分開,折行算同一段)都是理由或環境說明:沒有差異、檔案或權限內容,看不到要核准什麼。
fn is_only_prose(region: &[String]) -> bool {
    region
        .split(|line| is_blank(line))
        .filter_map(|paragraph| paragraph.first())
        .all(|first| ["Reason:", "Environment:"].iter().any(|label| trimmed(first).starts_with(label)))
}

// MARK: 資料夾信任

struct TrustVariant {
    header: &'static str,
    is_suffix: bool,
    yes_label: &'static str,
}

impl TrustVariant {
    fn header_matches(&self, line: &str) -> bool {
        if self.is_suffix { line.ends_with(self.header) } else { line == self.header }
    }
}

const WORKTREE_HEADER_SUFFIX: &str = " wants to use a worktree of:";

const TRUST_VARIANTS: [TrustVariant; 2] = [
    TrustVariant {
        header: "Accessing workspace:",
        is_suffix: false,
        yes_label: "Yes, I trust this folder",
    },
    TrustVariant {
        header: WORKTREE_HEADER_SUFFIX,
        is_suffix: true,
        yes_label: "Yes, trust this repository",
    },
];

fn trust_prompt(lines: &[String]) -> Option<Prompt> {
    TRUST_VARIANTS.iter().find_map(|variant| trust_prompt_for(lines, variant))
}

fn trust_prompt_for(lines: &[String], variant: &TrustVariant) -> Option<Prompt> {
    let header = lines.iter().position(|line| variant.header_matches(trimmed(line)))?;
    let yes = lines.iter().rposition(|line| trust_label(line) == variant.yes_label)?;
    // 底下還有編號選單:上面像信任畫面的字只是內容。
    if last_menu(lines).is_some_and(|menu| menu.first_line > yes) {
        return None;
    }
    let mut start = yes;
    while start > 0 && !is_blank(&lines[start - 1]) {
        start -= 1;
    }
    let mut end = yes;
    while end + 1 < lines.len() && !is_blank(&lines[end + 1]) {
        end += 1;
    }
    let rows: Vec<usize> = (start..=end).collect();
    let cursor = *rows.iter().find(|row| is_trust_cursor(&lines[**row]))?;
    let options: Vec<ParsedOption> = rows
        .iter()
        .filter_map(|row| {
            let label = trust_label(&lines[*row]);
            if !(label == variant.yes_label || label.starts_with("No")) {
                return None;
            }
            let distance = *row as isize - cursor as isize;
            let direction = if distance > 0 { "down" } else { "up" };
            let mut keys = vec![direction.to_owned(); distance.unsigned_abs()];
            keys.push("enter".to_owned());
            Some(ParsedOption {
                number: None,
                label,
                checked: None,
                keys: Some(keys),
                is_cursor: *row == cursor,
                write_in: false,
                has_draft: false,
                detail: Vec::new(),
            })
        })
        .collect();
    // 資料夾:標頭下第一段,折行接回不加空白。
    let mut index = header + 1;
    while index < lines.len() && is_blank(&lines[index]) {
        index += 1;
    }
    let mut folder = String::new();
    while index < lines.len() && !is_blank(&lines[index]) {
        folder.push_str(trimmed(&lines[index]));
        index += 1;
    }
    let agent = lines
        .iter()
        .find_map(|line| {
            let end = line.find(" requires permission to").or_else(|| line.find(WORKTREE_HEADER_SUFFIX))?;
            let name = trimmed(&line[..end]);
            (!name.is_empty()).then(|| name.to_owned())
        })
        .unwrap_or_else(|| "Claude Code".to_owned());
    let has_folder = is_absolute_path(&folder) || folder.starts_with('~');
    let question = if has_folder {
        format!("Trust {folder}? {agent} will be able to read, edit, and run files there.")
    } else {
        "Trust this folder?".to_owned()
    };
    Some(Prompt {
        kind: Kind::Trust,
        question: Some(question),
        // 抓不到資料夾就不知道要信任什麼。
        details: (!has_folder).then(|| Details {
            unconfirmed: true,
            ..Details::default()
        }),
        details_offscreen: false,
        collapsed: false,
        options,
        position: None,
    })
}

fn is_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/'))
}

fn is_trust_cursor(line: &str) -> bool {
    let text = trimmed(line);
    text.starts_with('❯') || text.starts_with('>')
}

fn trust_label(line: &str) -> String {
    let text = trimmed(line);
    let text = if is_trust_cursor(text) {
        &text[text.chars().next().map_or(0, char::len_utf8)..]
    } else {
        text
    };
    trimmed(text).to_owned()
}

// MARK: 其他

fn is_codex_file_picker(lines: &[String]) -> bool {
    let screen = lines.join("\n");
    screen.contains("All Results") && screen.contains("Filesystem Only") && screen.contains("Plugins")
}

/// 實心分隔線(8 個以上 `─━▔`)或框頂 `╭──…╮`。
/// 畫面底部的提問區塊:最後一條分隔線之後的各行(去前後空白、略過空行)。找不到分隔線是空的(不猜)。
/// 判讀不出的提問用它認「這個提問還在不在」:上方的歷史輸出不算,計時之類只會動區塊裡的一兩行。
pub(crate) fn bottom_block(screen: &str) -> Vec<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let Some(last) = lines.iter().rposition(|line| is_separator(line) || is_dashed(line)) else {
        return Vec::new();
    };
    lines[last + 1..]
        .iter()
        .map(|line| trimmed(line))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_separator(line: &str) -> bool {
    let text = trimmed(line);
    if text.chars().count() >= 8 && text.chars().all(|character| "─━▔".contains(character)) {
        return true;
    }
    text.starts_with("╭──") && text.ends_with('╮')
}

/// 虛線分隔(8 個以上 `╌╍┄┅┈┉`)。
fn is_dashed(line: &str) -> bool {
    let text = trimmed(line);
    text.chars().count() >= 8 && text.chars().all(|character| "╌╍┄┅┈┉".contains(character))
}

/// 去掉共同縮排與指令的 `│ ` 邊界。
fn dedent(lines: &[String]) -> Vec<String> {
    let unbordered: Vec<String> = lines
        .iter()
        .map(|line| {
            let stripped = line.trim_start_matches(' ');
            match stripped.strip_prefix("│ ") {
                Some(rest) => rest.to_owned(),
                None => line.clone(),
            }
        })
        .collect();
    let indent = unbordered
        .iter()
        .filter(|line| !is_blank(line))
        .map(|line| leading_spaces(line))
        .min()
        .unwrap_or(0);
    unbordered
        .iter()
        .map(|line| {
            let drop = indent.min(leading_spaces(line));
            line.chars().skip(drop).collect()
        })
        .collect()
}
