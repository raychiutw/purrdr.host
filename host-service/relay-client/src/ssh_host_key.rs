//! 主機的 SSH 金鑰:交給使用者核對的指紋,以及 known_hosts 裡的紀錄。

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

use crate::error::Error;
use crate::ssh_destination::SshDestination;

/// 沒見過的主機金鑰,等使用者和主機上的核對。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostKey {
    destination: SshDestination,
    algorithm: String,
    fingerprint: String,
}

impl SshHostKey {
    pub fn new(destination: SshDestination, algorithm: impl Into<String>, fingerprint: impl Into<String>) -> Self {
        SshHostKey {
            destination,
            algorithm: algorithm.into(),
            fingerprint: fingerprint.into(),
        }
    }

    pub fn destination(&self) -> &SshDestination {
        &self.destination
    }

    /// 金鑰的種類,例如 `ssh-ed25519`。
    pub fn algorithm(&self) -> &str {
        &self.algorithm
    }

    /// `SHA256:` 開頭的指紋,和 `ssh` 與 `ssh-keygen -l` 顯示的相同。
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// `known_hosts` 裡一行紀錄的金鑰指紋;讀不懂就沒有。
fn fingerprint_of(record: &str) -> Option<String> {
    let key = STANDARD.decode(record.split_whitespace().nth(2)?).ok()?;
    Some(format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(key))))
}

/// 把 `ssh` 拿到的紀錄加進 `file`;只要有一把不是 `host_key` 就都不加。
pub(crate) fn remember(host_key: &SshHostKey, records: &str, file: &Path) -> Result<(), Error> {
    let records: Vec<&str> = records.lines().filter(|record| !record.trim().is_empty()).collect();
    if records.iter().any(|record| fingerprint_of(record).as_deref() != Some(host_key.fingerprint())) {
        return Err(Error::SshHostKeyChanged);
    }
    append(&records, file).map_err(|_| Error::ConnectionFailed)
}

fn append(records: &[&str], file: &Path) -> std::io::Result<()> {
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let existing = match std::fs::read_to_string(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        existing => existing.unwrap_or_default(),
    };
    let mut added = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        added.push('\n');
    }
    for record in records.iter().filter(|record| existing.lines().all(|line| line != **record)) {
        added.push_str(record);
        added.push('\n');
    }
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(added.as_bytes())
}
