//! 各 Agent 對話紀錄解析共用的 JSON、日期與字數工具(規則與 app 的解析器相同)。

use serde_json::{Map, Value};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

pub(crate) fn integer(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(Value::as_i64)
}

/// 每個元素都是物件的陣列;有任一個不是物件時整個視為沒有(與 Swift 的 `as? [[String: Any]]` 相同)。
pub(crate) fn object_array(value: Option<&Value>) -> Vec<&Map<String, Value>> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items.iter().map(Value::as_object).collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// 沒有 `uuid` 的行：整行的 FNV-1a 64 位元雜湊(十六進位、不補零)。
pub(crate) fn stable_id(line: &str) -> String {
    let hash = line
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("line-{hash:x}")
}

/// RFC 3339／ISO 8601(含或不含小數秒，`Z` 或 `±hh:mm`)→ UTC、精確到毫秒;看不懂回 `None`。
pub(crate) fn normalized_date(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        slice
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| slice.iter().fold(0, |value, digit| value * 10 + i64::from(digit - b'0')))
    };
    let separators_match = bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && bytes.get(10) == Some(&b'T')
        && bytes.get(13) == Some(&b':')
        && bytes.get(16) == Some(&b':');
    if !separators_match {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut position = 19;
    let mut milliseconds = 0;
    if bytes.get(position) == Some(&b'.') {
        let fraction = bytes[position + 1..].iter().take_while(|byte| byte.is_ascii_digit()).count();
        if fraction == 0 {
            return None;
        }
        milliseconds = bytes[position + 1..position + 1 + fraction.min(3)]
            .iter()
            .fold(0, |value, digit| value * 10 + i64::from(digit - b'0'));
        milliseconds *= 10_i64.pow(3 - fraction.min(3) as u32);
        position += 1 + fraction;
    }
    let offset_minutes = match &bytes[position..] {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (offset_hours, offset_minutes) = (digits(position + 1..position + 3)?, digits(position + 4..position + 6)?);
            let magnitude = offset_hours * 60 + offset_minutes;
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    let time = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(u64::try_from(seconds * 1_000 + milliseconds).ok()?))?;
    Some(humantime::format_rfc3339_millis(time).to_string())
}

/// 1970 起的毫秒(可有小數)→ UTC、精確到毫秒的 RFC 3339;不是有限的非負數時回 `None`。
pub(crate) fn date_from_unix_milliseconds(milliseconds: f64) -> Option<String> {
    if !milliseconds.is_finite() || milliseconds < 0.0 {
        return None;
    }
    let milliseconds = milliseconds.round();
    let time = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(milliseconds as u64))?;
    Some(humantime::format_rfc3339_millis(time).to_string())
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 西元日期 → 1970-01-01 起的天數(Howard Hinnant 的演算法)。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub(crate) fn grapheme_count(text: &str) -> usize {
    text.graphemes(true).count()
}

pub(crate) fn grapheme_prefix(text: &str, limit: usize) -> &str {
    text.grapheme_indices(true).nth(limit).map_or(text, |(end, _)| &text[..end])
}

/// 超過 `limit` 個字時截斷並加上「…」。
pub(crate) fn truncated(text: &str, limit: usize) -> String {
    if grapheme_count(text) > limit {
        format!("{}…", grapheme_prefix(text, limit))
    } else {
        text.to_owned()
    }
}
