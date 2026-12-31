//! 主機的 SSH 金鑰:交給使用者核對的指紋,以及 known_hosts 裡的紀錄。

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

use crate::error::Error;
use crate::local_files::{Partial, failed};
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

/// 同時記住與刪除時,後寫的不會蓋掉先寫的。
fn one_change_at_a_time() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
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

/// 刪除 `file` 裡 `name` 的每一把金鑰,其他的原樣保留;沒有也算完成。
pub(crate) fn forget(name: &str, file: &Path) -> Result<(), Error> {
    let _guard = one_change_at_a_time();
    let file = match file.canonicalize() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        file => file.map_err(failed)?,
    };
    let existing = std::fs::read(&file).map_err(failed)?;
    let kept: Vec<u8> = existing
        .split_inclusive(|byte| *byte == b'\n')
        .flat_map(|line| record_without(name, line))
        .collect();
    if kept == existing {
        return Ok(());
    }
    let mut partial = Partial::create_private(file.parent().ok_or(Error::LocalFile)?)?;
    partial.write(&kept)?;
    partial.replace(&file)
}

/// 一行紀錄拿掉 `name` 之後的樣子;只有它的就整行拿掉。註解、`@` 開頭的標記與欄位不齊的不動。
fn record_without(name: &str, line: &[u8]) -> Vec<u8> {
    let start = line.iter().position(|byte| !byte.is_ascii_whitespace()).unwrap_or(line.len());
    let record = &line[start..];
    let has_key = record.split(u8::is_ascii_whitespace).filter(|field| !field.is_empty()).count() >= 3;
    if !has_key || record.starts_with(b"#") || record.starts_with(b"@") {
        return line.to_vec();
    }
    let (names, key) = record.split_at(record.iter().position(u8::is_ascii_whitespace).unwrap_or(record.len()));
    let all: Vec<&[u8]> = names.split(|byte| *byte == b',').collect();
    let others: Vec<&[u8]> = all.iter().copied().filter(|other| !other.eq_ignore_ascii_case(name.as_bytes())).collect();
    if others.len() == all.len() {
        return line.to_vec();
    }
    if others.is_empty() {
        return Vec::new();
    }
    [&line[..start], &others.join(&b','), key].concat()
}

fn append(records: &[&str], file: &Path) -> std::io::Result<()> {
    let _guard = one_change_at_a_time();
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let mut name = [0; 8];
            getrandom::fill(&mut name).unwrap();
            let folder = std::env::temp_dir().join(format!("purrdr-host-keys-{:x}", u64::from_ne_bytes(name)));
            fs::create_dir(&folder).unwrap();
            Folder(folder)
        }

        fn file(&self) -> PathBuf {
            self.0.join("ssh_known_hosts")
        }

        /// 刪掉 `name` 之後檔案的內容;資料夾裡沒有留下別的。
        fn after_forgetting(&self, name: &str, records: &[u8]) -> Vec<u8> {
            fs::write(self.file(), records).unwrap();
            forget(name, &self.file()).unwrap();
            assert_eq!(fs::read_dir(&self.0).unwrap().count(), 1);
            fs::read(self.file()).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_key_of_one_host_is_forgotten_and_the_rest_stays_as_it_was() {
        let folder = Folder::new();
        let records = b"# studio ssh-ed25519 AAAA\n\nstudio ssh-ed25519 AAAA\r\nstudio.local ssh-ed25519 BBBB\r\n[studio]:2222 ssh-ed25519 CCCC\n\
              Studio ssh-rsa DDDD note\n@revoked studio ssh-rsa EEEE\nstudio\n|1|c2FsdA==|aGFzaA== ssh-rsa FFFF\n\xff\xfe studio x\n\
              \tlab,studio,desk ssh-rsa GGGG\nstudio ecdsa-sha2-nistp256 HHHH";
        let kept = b"# studio ssh-ed25519 AAAA\n\nstudio.local ssh-ed25519 BBBB\r\n[studio]:2222 ssh-ed25519 CCCC\n\
              @revoked studio ssh-rsa EEEE\nstudio\n|1|c2FsdA==|aGFzaA== ssh-rsa FFFF\n\xff\xfe studio x\n\
              \tlab,desk ssh-rsa GGGG\n";
        assert_eq!(
            folder.after_forgetting("studio", records).escape_ascii().to_string(),
            kept.escape_ascii().to_string()
        );
        let other_port = folder.after_forgetting("[studio]:2222", b"studio ssh-rsa A\n[studio]:2222 ssh-rsa B\n[studio]:2200 ssh-rsa C\n");
        assert_eq!(other_port, b"studio ssh-rsa A\n[studio]:2200 ssh-rsa C\n");
        assert_eq!(
            folder.after_forgetting("fe80::1", b"fe80::1 ssh-rsa A\nfe80::12 ssh-rsa B\n"),
            b"fe80::12 ssh-rsa B\n"
        );
        assert_eq!(folder.after_forgetting("nas", b"studio ssh-rsa A"), b"studio ssh-rsa A");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_taken_as_forgotten() {
        let folder = Folder::new();
        assert_eq!(forget("studio", &folder.file()), Ok(()), "還沒有檔案");
        fs::create_dir(folder.file()).unwrap();
        assert_eq!(forget("studio", &folder.file()), Err(Error::LocalFile));
    }
}
