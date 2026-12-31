//! 讀 workflow 腳本開頭的 `export const meta = {…}`。Claude Code 規定它是單純的值;不是的話就是不知道,不執行也不猜。

use std::char::{REPLACEMENT_CHARACTER, decode_utf16};

use serde_json::{Map, Value};

const MAXIMUM_DEPTH: usize = 32;

/// 宣告的階段標題,依順序。沒有宣告、同名或讀不懂時是 `None`。
pub(crate) fn declared_phases(script: &str) -> Option<Vec<String>> {
    let mut reader = Reader { rest: script };
    for word in ["export", "const", "meta", "="] {
        reader.take(word)?;
    }
    let meta = reader.value(0)?;
    let phases = meta["phases"].as_array()?;
    let titles: Vec<String> = phases.iter().map(|phase| Some(phase["title"].as_str()?.to_owned())).collect::<Option<_>>()?;
    let is_distinct = titles.iter().enumerate().all(|(index, title)| !titles[..index].contains(title));
    (!titles.is_empty() && is_distinct).then_some(titles)
}

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn skip_blanks(&mut self) -> Option<()> {
        loop {
            self.rest = self.rest.trim_start();
            if let Some(comment) = self.rest.strip_prefix("//") {
                self.rest = comment.split_once('\n').map_or("", |(_, rest)| rest);
            } else if let Some(comment) = self.rest.strip_prefix("/*") {
                self.rest = comment.split_once("*/")?.1;
            } else {
                return Some(());
            }
        }
    }

    fn take(&mut self, text: &str) -> Option<()> {
        self.skip_blanks()?;
        self.rest = self.rest.strip_prefix(text)?;
        Some(())
    }

    fn word(&mut self) -> &'a str {
        let is_part = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$' | '.' | '+' | '-');
        let length = self.rest.find(|character: char| !is_part(character)).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(length);
        self.rest = rest;
        word
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        self.skip_blanks()?;
        match self.rest.chars().next()? {
            _ if depth > MAXIMUM_DEPTH => None,
            '{' => self.object(depth),
            '[' => self.array(depth),
            '\'' | '"' | '`' => self.string().map(Value::String),
            _ => match self.word() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                "null" => Some(Value::Null),
                number if number.starts_with(|first: char| first.is_ascii_digit() || matches!(first, '-' | '.')) => number.parse::<f64>().ok().map(Value::from),
                _ => None,
            },
        }
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.take("{")?;
        let mut fields = Map::new();
        while self.take("}").is_none() {
            self.skip_blanks()?;
            let key = match self.rest.chars().next()? {
                '\'' | '"' => self.string()?,
                _ => self.word().to_owned(),
            };
            self.take(":")?;
            fields.insert(key, self.value(depth + 1)?);
            self.separator('}')?;
        }
        Some(Value::Object(fields))
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        self.take("[")?;
        let mut items = Vec::new();
        while self.take("]").is_none() {
            items.push(self.value(depth + 1)?);
            self.separator(']')?;
        }
        Some(Value::Array(items))
    }

    fn separator(&mut self, close: char) -> Option<()> {
        self.skip_blanks()?;
        if self.rest.starts_with(close) { Some(()) } else { self.take(",") }
    }

    fn string(&mut self) -> Option<String> {
        let quote = self.next()?;
        let mut units: Vec<u16> = Vec::new();
        loop {
            let character = match self.next()? {
                character if character == quote => break,
                '\n' if quote != '`' => return None,
                '$' if quote == '`' && self.rest.starts_with('{') => return None,
                '\\' => match self.next()? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    '0' => '\0',
                    '\n' => continue,
                    'x' => char::from_u32(self.hexadecimal(2)?)?,
                    'u' if self.rest.starts_with('{') => {
                        let (code, rest) = self.rest[1..].split_once('}')?;
                        self.rest = rest;
                        char::from_u32(u32::from_str_radix(code, 16).ok()?)?
                    }
                    'u' => {
                        units.push(u16::try_from(self.hexadecimal(4)?).ok()?);
                        continue;
                    }
                    other => other,
                },
                character => character,
            };
            units.extend_from_slice(character.encode_utf16(&mut [0; 2]));
        }
        Some(decode_utf16(units).map(|decoded| decoded.unwrap_or(REPLACEMENT_CHARACTER)).collect())
    }

    fn next(&mut self) -> Option<char> {
        let character = self.rest.chars().next()?;
        self.rest = &self.rest[character.len_utf8()..];
        Some(character)
    }

    fn hexadecimal(&mut self, digits: usize) -> Option<u32> {
        let code = self.rest.get(..digits)?;
        self.rest = &self.rest[digits..];
        u32::from_str_radix(code, 16).ok()
    }
}
