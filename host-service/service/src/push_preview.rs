//! 推播的「最後回覆開頭」摘要(raychiutw/purrdr.host#215):只有使用者在這支裝置的配對開了「帶內容」才會帶。
//!
//! 對話內容會經過 Purrdr 後台與 Apple 推播伺服器，所以偵測要保守:**寧可不帶也不能外送機密**。
//! 摘要含任何疑似機密(已知 token 樣式、私鑰、`password=` 這類指派、冒號後接密碼、長的不透明字串、帶帳密的網址)就整則不帶，
//! 退回固定文字。判斷看的是整段來源文字(不只截出來的開頭):被截斷點切開的機密不會漏。

use crate::message_text;
use crate::transcript_json::truncated;

/// 摘要的長度上限(字;超過加「…」)。
const MAX_CHARACTERS: usize = 60;
/// 這些詞後面緊接 `=` 或 `:`(中間可有空白與引號)就視為機密指派。
const SECRET_NAMES: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "pwd",
    "secret",
    "token",
    "api_key",
    "api-key",
    "apikey",
    "access_key",
    "private_key",
    "credential",
    "authorization",
    "密碼",
    "密鑰",
    "金鑰",
    "憑證",
];
/// 不含空白的字串長到這個長度、又像隨機內容(字母數字混雜)就視為機密。
const OPAQUE_LENGTH: usize = 32;

/// 來源文字 → 推播摘要;沒有可用文字、或疑似含機密時 `None`(呼叫端退回固定文字)。
pub(crate) fn summarize(source: &str) -> Option<String> {
    if looks_secret(source) {
        return None;
    }
    let plain = plain_line(source);
    // 去掉標記之後再看一次:標記拆開的樣式(如 `pass**word**=`)合起來才成形。
    if plain.is_empty() || looks_secret(&plain) {
        return None;
    }
    Some(truncated(&plain, MAX_CHARACTERS))
}

/// 去除 Markdown 標記、壓成單行。
fn plain_line(source: &str) -> String {
    let without_links = without_links(source);
    let without_marks = without_links.replace("~~", "").replace('*', "");
    let unquoted: Vec<&str> = without_marks.lines().map(|line| line.trim_start().trim_start_matches('>')).collect();
    crate::conversation::plain_text(&unquoted.join("\n"))
}

/// `[文字](網址)` 與 `![替代文字](網址)` 只留文字。
fn without_links(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|close| {
            let target = &after[close + 2..];
            target.find(')').map(|end| (&after[..close], close + 2 + end + 1))
        });
        match link {
            Some((label, consumed)) => {
                output.push_str(rest[..open].trim_end_matches('!'));
                output.push_str(label);
                rest = &after[consumed..];
            }
            None => {
                output.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    output.push_str(rest);
    output
}

/// 保守的機密偵測:任何一條成立就回 true。
fn looks_secret(text: &str) -> bool {
    if message_text::redact(text) != text || text.contains("-----BEGIN") {
        return true;
    }
    let lower = text.to_lowercase();
    has_secret_assignment(&lower) || lower.contains("bearer ") || has_credentials_in_url(&lower) || has_opaque_string(text)
}

/// `password=…`、`token: …`、`"api_key": "…"`:機密名稱後面(可隔空白與引號)接 `=` 或 `:`。
fn has_secret_assignment(lower: &str) -> bool {
    SECRET_NAMES.iter().any(|name| {
        lower.match_indices(name).any(|(start, _)| {
            let after = lower[start + name.len()..].trim_start_matches(|character: char| character.is_whitespace() || matches!(character, '"' | '\'' | '`'));
            after.starts_with(['=', ':', '：'])
        })
    })
}

/// `scheme://帳號:密碼@主機`。
fn has_credentials_in_url(lower: &str) -> bool {
    lower.match_indices("://").any(|(start, _)| {
        let authority = lower[start + 3..].split(['/', '?', '#']).next().unwrap_or("");
        authority.contains('@') && authority.split('@').next().is_some_and(|user_info| user_info.contains(':'))
    })
}

/// 夠長、不含空白、由 token 字元組成、又像隨機內容(同時有字母與數字，或長到 2 倍門檻)的字串，含 JWT。
fn has_opaque_string(text: &str) -> bool {
    text.split(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=' | '_' | '-' | '.')))
        .any(|word| {
            if word.starts_with("eyJ") && word.len() >= 20 {
                return true;
            }
            if word.len() < OPAQUE_LENGTH {
                return false;
            }
            let has_digit = word.bytes().any(|byte| byte.is_ascii_digit());
            let has_letter = word.bytes().any(|byte| byte.is_ascii_alphabetic());
            (has_digit && has_letter) || word.len() >= OPAQUE_LENGTH * 2
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_reply_is_cut_to_sixty_characters_on_one_line() {
        let source = "已完成重構:把 session 解析抽成獨立模組,並補上三個邊界案例的測試,所有測試都通過了,可以開 PR。\n\n下一步是更新文件。";

        let summary = summarize(source).unwrap();

        assert_eq!(summary.chars().count(), 61, "{summary}");
        assert!(summary.ends_with('…') && !summary.contains('\n'), "{summary}");
        assert!(summary.starts_with("已完成重構"), "{summary}");
    }

    #[test]
    fn a_short_reply_is_kept_whole() {
        assert_eq!(summarize("測試全綠").as_deref(), Some("測試全綠"));
    }

    #[test]
    fn markdown_marks_are_removed() {
        let source = "## 結果\n- **完成** `cargo test` 與 ~~舊的~~ [說明文件](https://example.test/doc)\n> 引用";

        assert_eq!(summarize(source).as_deref(), Some("結果 完成 cargo test 與 舊的 說明文件 引用"));
    }

    #[test]
    fn nothing_left_after_stripping_gives_none() {
        assert_eq!(summarize("   \n ** \n"), None);
    }

    #[test]
    fn replies_with_secrets_are_never_summarized() {
        let samples = [
            "金鑰在這:-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk=\n-----END OPENSSH PRIVATE KEY-----",
            "我把 token 設成 ghp_abcdefghijklmnopqrstuvwxyz0123456789 了",
            "Set password=hunter2 in the config",
            "db PASSWORD: hunter2",
            "\"api_key\": \"abc\"",
            "密碼:hunter2",
            "用 sk-ant-api03-abcdefghijklmnopqrstuvwx 呼叫",
            "AKIAIOSFODNN7EXAMPLE 是範例金鑰",
            "header 是 Authorization: Bearer abc.def",
            "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig",
            "連到 postgres://admin:s3cret@db.example.test/app",
            "hash 是 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "pass**word**=hunter2",
        ];
        for sample in samples {
            assert_eq!(summarize(sample), None, "不該外送:{sample}");
        }
    }

    #[test]
    fn a_secret_past_the_cut_still_blocks_the_whole_summary() {
        let source = format!("{} password=hunter2", "好".repeat(80));

        assert_eq!(summarize(&source), None);
    }

    #[test]
    fn ordinary_words_that_merely_look_technical_pass() {
        let source = "修好 src/push_preview.rs 的 token 計數(commit abc1234),測試 12 個全綠";

        assert!(summarize(source).is_some());
    }
}
