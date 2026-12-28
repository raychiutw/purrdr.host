//! 已安裝的指令列工具的版本:執行 `<工具> --version`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::herdr_cli::FileIdentity;
use crate::herdr_setup::{hide_window, kill_tree};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAXIMUM_OUTPUT: u64 = 4096;

/// 檔案沒變就不再執行;讀不到不記。
#[derive(Debug, Clone, Default)]
pub(crate) struct InstalledVersions {
    known: Arc<Mutex<HashMap<PathBuf, (FileIdentity, String)>>>,
}

impl InstalledVersions {
    pub(crate) async fn read(&self, program: &Path) -> Option<String> {
        let identity = FileIdentity::of(program)?;
        if let Some((known, version)) = self.known.lock().unwrap_or_else(PoisonError::into_inner).get(program)
            && *known == identity
        {
            return Some(version.clone());
        }
        let version = version_in(&ask(program).await?)?;
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.insert(program.to_owned(), (identity, version.clone()));
        Some(version)
    }
}

async fn ask(program: &Path) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    hide_window(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn().ok()?;
    let mut output = Vec::new();
    let mut stdout = child.stdout.take()?.take(MAXIMUM_OUTPUT);
    let finished = tokio::time::timeout(TIMEOUT, async {
        stdout.read_to_end(&mut output).await.ok()?;
        child.wait().await.ok().filter(std::process::ExitStatus::success)
    })
    .await;
    match finished {
        Ok(status) => status.map(|_| String::from_utf8_lossy(&output).into_owned()),
        Err(_) => {
            kill_tree(&mut child).await;
            None
        }
    }
}

/// `herdr 0.9.5`、`1.4.324` 這類輸出裡的版本。
fn version_in(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .map(|word| word.trim_start_matches('v'))
        .find(|word| word.starts_with(|first: char| first.is_ascii_digit()) && word.contains('.'))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::version_in;

    #[test]
    fn the_version_is_found_in_what_the_tools_print() {
        for (output, version) in [
            ("herdr 0.9.5\n", Some("0.9.5")),
            ("1.4.324\n", Some("1.4.324")),
            ("herdr v0.9.6-preview.3 (abc123)", Some("0.9.6-preview.3")),
            ("usage: herdr-core serve", None),
            ("", None),
        ] {
            assert_eq!(version_in(output).as_deref(), version, "{output}");
        }
    }
}
