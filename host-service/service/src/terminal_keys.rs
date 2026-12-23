//! herdr 鍵名換成終端機收到的位元組。

const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;

pub(crate) fn encode(keys: &[String], application_cursor: bool) -> Result<String, String> {
    keys.iter()
        .map(|key| encode_key(key, application_cursor).ok_or_else(|| "unknown key name".to_owned()))
        .collect()
}

fn encode_key(name: &str, application_cursor: bool) -> Option<String> {
    let (modifiers, key) = split_modifiers(name)?;
    let mut characters = key.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        return character_key(character, modifiers);
    }
    let key = key.to_ascii_lowercase();
    let parameter = modifiers + 1;
    let letter = match key.as_str() {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(letter) = letter {
        return Some(match modifiers {
            0 if application_cursor => format!("\x1bO{letter}"),
            0 => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{parameter}{letter}"),
        });
    }
    let function = match key.as_str() {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(letter) = function {
        return Some(if modifiers == 0 {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[1;{parameter}{letter}")
        });
    }
    let number = match key.as_str() {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(number) = number {
        return Some(if modifiers == 0 {
            format!("\x1b[{number}~")
        } else {
            format!("\x1b[{number};{parameter}~")
        });
    }
    let plain = match (key.as_str(), modifiers & !ALT) {
        ("enter" | "return", 0) => "\r",
        ("esc" | "escape", 0) => "\x1b",
        ("tab", 0) => "\t",
        ("tab", SHIFT) => "\x1b[Z",
        ("backspace", 0) => "\x7f",
        ("backspace", CTRL) => "\x08",
        ("space", 0 | SHIFT) => " ",
        ("space", CTRL) => "\0",
        _ => return None,
    };
    Some(with_alt(plain.to_owned(), modifiers))
}

fn split_modifiers(name: &str) -> Option<(u8, &str)> {
    let (mut modifiers, mut rest) = (0, name);
    while let Some((modifier, key)) = rest.split_once('+').filter(|(modifier, key)| !modifier.is_empty() && !key.is_empty()) {
        modifiers |= match modifier.to_ascii_lowercase().as_str() {
            "shift" => SHIFT,
            "alt" => ALT,
            "ctrl" => CTRL,
            _ => return None,
        };
        rest = key;
    }
    Some((modifiers, rest))
}

fn character_key(character: char, modifiers: u8) -> Option<String> {
    if character.is_control() {
        return None;
    }
    let text = match modifiers & !ALT {
        0 => character.to_string(),
        SHIFT if character.is_alphabetic() => character.to_uppercase().collect(),
        CTRL => {
            let control = match character.to_ascii_uppercase() {
                letter @ 'A'..='Z' => letter as u8 - b'@',
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                '^' => 0x1e,
                '_' => 0x1f,
                _ => return None,
            };
            char::from(control).to_string()
        }
        _ => return None,
    };
    Some(with_alt(text, modifiers))
}

fn with_alt(text: String, modifiers: u8) -> String {
    if modifiers & ALT == 0 { text } else { format!("\x1b{text}") }
}
