//! 執行 `<工具> --version`:herdr 能不能執行與版本、Orca 的版本。

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::herdr_setup::{hide_window, kill_tree};

const MAXIMUM_OUTPUT: u64 = 4096;
const BUSY_RETRY: Duration = Duration::from_millis(200);

pub(crate) enum Outcome {
    Exited(ExitStatus, String),
    /// 開不起來。
    NotStarted(std::io::Error),
    Lost,
    TimedOut,
}

pub(crate) async fn run(program: &Path, timeout: Duration, prepare: impl Fn(&mut Command)) -> Outcome {
    // 剛寫完的檔案可能還被別的行程開著(ETXTBSY),稍等再試。
    let mut tries = 0;
    let mut child = loop {
        let mut command = Command::new(program);
        command.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        hide_window(&mut command);
        prepare(&mut command);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        tries += 1;
        match tokio::process::Command::from(command).kill_on_drop(true).spawn() {
            Ok(child) => break child,
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 5 => tokio::time::sleep(BUSY_RETRY).await,
            Err(error) => return Outcome::NotStarted(error),
        }
    };
    let stdout = child.stdout.take().expect("stdout 是 pipe");
    let mut output = Vec::new();
    let finished = tokio::time::timeout(timeout, async {
        let mut head = stdout.take(MAXIMUM_OUTPUT);
        // 留在背景的子程序可能一直開著 stdout,所以結束與否只看程式本身。
        let mut reading = std::pin::pin!(head.read_to_end(&mut output));
        let mut has_read = false;
        let status = loop {
            tokio::select! {
                _ = &mut reading, if !has_read => has_read = true,
                status = child.wait() => break status,
            }
        };
        if !has_read {
            let _ = tokio::time::timeout(BUSY_RETRY, reading).await;
        }
        status
    })
    .await;
    match finished {
        Ok(Ok(status)) => Outcome::Exited(status, String::from_utf8_lossy(&output).into_owned()),
        Ok(Err(_)) => Outcome::Lost,
        Err(_) => {
            kill_tree(&mut child).await;
            Outcome::TimedOut
        }
    }
}

/// `herdr 0.9.5`、`1.4.324` 這類輸出裡的版本。
pub(crate) fn version_in(output: &str) -> Option<String> {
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
