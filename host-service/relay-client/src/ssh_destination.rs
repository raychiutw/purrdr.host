//! 使用者在終端機的 `ssh` 後面打的內容:主機別名或 `user@host`,可帶 `-p <埠>`。

use std::fmt;
use std::net::Ipv6Addr;

use crate::error::Error;

/// 登入哪裡。只有 `ssh` 不會當成選項、也不會被 shell 解讀的內容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshDestination {
    target: String,
    port: Option<u16>,
}

impl SshDestination {
    /// 目的地前後可以帶 `-p <埠>`;其他選項、多出來的字與特殊字元都是 [`Error::InvalidSshDestination`]。
    pub fn parse(text: &str) -> Result<Self, Error> {
        SshDestination::read(text).ok_or(Error::InvalidSshDestination)
    }

    fn read(text: &str) -> Option<Self> {
        let (mut target, mut port) = (None, None);
        let mut words = text.split_whitespace();
        while let Some(word) = words.next() {
            if let Some(attached) = word.strip_prefix("-p") {
                let digits = if attached.is_empty() { words.next()? } else { attached };
                if port.replace(digits.parse().ok()?).is_some() {
                    return None;
                }
            } else if target.replace(word).is_some() {
                return None;
            }
        }
        SshDestination::from_parts(target?, port)
    }

    pub(crate) fn from_parts(target: &str, port: Option<u16>) -> Option<Self> {
        (is_target(target) && port != Some(0)).then(|| SshDestination {
            target: target.to_owned(),
            port,
        })
    }

    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    pub(crate) fn port(&self) -> Option<u16> {
        self.port
    }
}

impl fmt::Display for SshDestination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.target)?;
        self.port.map_or(Ok(()), |port| write!(formatter, " -p {port}"))
    }
}

fn is_target(target: &str) -> bool {
    let (user, host) = match target.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, target),
    };
    let named = |text: &str, extra: &str| {
        !text.is_empty() && text.len() <= 255 && !text.starts_with('-') && text.chars().all(|letter| letter.is_alphanumeric() || extra.contains(letter))
    };
    user.is_none_or(|user| named(user, "._-+@\\") && !user.ends_with('\\')) && (named(host, "._-") || host.parse::<Ipv6Addr>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_after_ssh_is_understood() {
        for (typed, shown) in [
            ("studio", "studio"),
            ("  me@studio.example.com ", "me@studio.example.com"),
            ("me@studio -p 2222", "me@studio -p 2222"),
            ("-p 2222 me@studio", "me@studio -p 2222"),
            ("-p2222 studio", "studio -p 2222"),
            ("me@corp.example@studio", "me@corp.example@studio"),
            (r"CORP\me@studio", r"CORP\me@studio"),
            ("me@fe80::1", "me@fe80::1"),
            ("工作室", "工作室"),
        ] {
            assert_eq!(
                SshDestination::parse(typed).map(|destination| destination.to_string()),
                Ok(shown.to_owned()),
                "{typed}"
            );
        }
    }

    #[test]
    fn options_and_anything_a_shell_could_read_are_refused() {
        for typed in [
            "",
            "   ",
            "-oProxyCommand=touch",
            "-v studio",
            "studio -v",
            "studio uptime",
            "-p studio",
            "studio -p",
            "studio -p 0",
            "studio -p 65536",
            "studio -p 22 -p 23",
            "me@-oProxyCommand=x",
            "-me@studio",
            "me@",
            "@studio",
            "studio:2222",
            "ssh://studio",
            "studio;id",
            "$(id)@studio",
            "`id`",
            "me@stu'dio",
            "me\\@studio",
            "%h",
            "studio\u{0}",
        ] {
            assert_eq!(SshDestination::parse(typed), Err(Error::InvalidSshDestination), "{typed:?}");
        }
        assert_eq!(SshDestination::parse(&"a".repeat(256)), Err(Error::InvalidSshDestination));
    }
}
