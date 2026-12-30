//! 這台電腦上的主機服務:裝在哪裡、能不能加入。

use std::path::PathBuf;

use tokio::process::Command;

use crate::connector::Wire;
use crate::error::Error;
use crate::host_program;
use crate::traffic::TrafficCounter;

/// 這台電腦的主機服務現在怎麼樣。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThisComputer {
    NotInstalled,
    /// 裝了,但沒有在執行。
    NotRunning,
    /// 可以加入。
    Ready,
}

/// 主機服務裝在這台電腦的哪裡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInstallation {
    program: PathBuf,
    state_directory: Option<PathBuf>,
}

impl HostInstallation {
    /// 安裝程式放的位置:家目錄的 `.purrdr/host-service/bin/`。
    pub fn in_home() -> Option<Self> {
        let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty())?;
        let program = format!("purrdr-host-service{}", std::env::consts::EXE_SUFFIX);
        Some(HostInstallation::at(home.join(".purrdr/host-service/bin").join(program)))
    }

    /// 執行檔在 `program`。
    pub fn at(program: impl Into<PathBuf>) -> Self {
        HostInstallation {
            program: program.into(),
            state_directory: None,
        }
    }

    /// 主機服務的資料不在家目錄底下。
    pub fn with_state_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.state_directory = Some(directory.into());
        self
    }
}

impl HostInstallation {
    fn command(&self, subcommand: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.arg(subcommand);
        if let Some(directory) = &self.state_directory {
            command.arg("--state-dir").arg(directory);
        }
        command
    }

    pub(crate) async fn state(&self) -> ThisComputer {
        match host_program::check(self.command("bridge")).await {
            Ok(()) => ThisComputer::Ready,
            Err(Error::HostNotInstalled) => ThisComputer::NotInstalled,
            Err(_) => ThisComputer::NotRunning,
        }
    }

    /// 換權杖不需要主機服務在執行,但沒在執行就連不上,所以先確認。
    pub(crate) async fn join(&self, device_name: &str) -> Result<String, Error> {
        host_program::check(self.command("bridge")).await?;
        host_program::join(self.command("ssh-pair"), device_name).await
    }

    pub(crate) async fn open(&self, device_token: &str, traffic: TrafficCounter) -> Result<Wire<String>, Error> {
        host_program::open(self.command("bridge"), device_token, traffic).await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// 換成 `script` 的主機服務;資料夾放掉就刪除。
    fn installed(script: &str) -> (Scratch, HostInstallation) {
        let mut name = [0; 8];
        getrandom::fill(&mut name).unwrap();
        let directory = std::env::temp_dir().join(format!("purrdr-test-{:x}", u64::from_ne_bytes(name)));
        std::fs::create_dir(&directory).unwrap();
        let program = directory.join("host-service");
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        (Scratch(directory), HostInstallation::at(program))
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_program_that_never_answers_is_given_up_on() {
        let (_scratch, installation) = installed("exec sleep 600");
        assert_eq!(installation.state().await, ThisComputer::NotRunning);
        assert_eq!(installation.join("Laptop").await.err(), Some(Error::ConnectionFailed));
        assert_eq!(
            installation.open("device-token-value", TrafficCounter::default()).await.err(),
            Some(Error::ConnectionFailed)
        );
    }

    #[tokio::test]
    async fn why_the_host_did_not_give_a_token_is_told_without_what_it_said() {
        let running = r#"if [ "$1" = bridge ]; then read -r _; echo HTTP/1.1; exit 0; fi; cat > /dev/null"#;
        for (answer, expected) in [
            (r#"{"type":"error","code":"internal_error","message":"secret-detail"}"#, Error::HostBusy),
            ("not json secret-detail", Error::ConnectionFailed),
            ("", Error::ConnectionFailed),
        ] {
            let (_scratch, installation) = installed(&format!("{running}; echo '{answer}'; exit 1"));
            let error = installation.join("Laptop").await.unwrap_err();
            assert_eq!(error, expected);
            assert!(!format!("{error} {error:?}").contains("secret-detail"));
        }
    }
}
