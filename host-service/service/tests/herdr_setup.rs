//! 沒有 herdr 也能連線,並由主機服務安裝與啟動 herdr(raychiutw/purrdr.host#432、ADR-0040)。
//! 查找位置、家目錄與安裝腳本都是假的:不下載真的安裝程式,也不看這台電腦的 herdr。

use crate::support::HANG_LIMIT;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use purrdr_host_service::herdr_cli::{HerdrCli, HerdrSearch};
use purrdr_host_service::herdr_setup::{FetchError, HerdrSetupOptions, InstallerSource};
use purrdr_host_service::herdr_socket::{HerdrSocket, Platform};
use serde_json::{Value, json};

use crate::support;
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_herdr_setup, unique_socket};

/// 固定回一段腳本(或下載失敗),並記下被取用幾次。
#[derive(Debug)]
struct FakeInstaller {
    script: Mutex<Result<String, FetchError>>,
    fetches: AtomicUsize,
}

impl InstallerSource for FakeInstaller {
    fn fetch(&self, _platform: Platform) -> Result<Vec<u8>, FetchError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.script.lock().unwrap().clone().map(String::into_bytes)
    }
}

pub(crate) struct Host {
    pub(crate) home: tempfile::TempDir,
    pub(crate) socket: HerdrSocket,
    installer: Arc<FakeInstaller>,
}

impl Host {
    pub(crate) fn new() -> Host {
        Host {
            home: tempfile::tempdir().unwrap(),
            socket: unique_socket(),
            installer: Arc::new(FakeInstaller {
                script: Mutex::new(Err(FetchError::Network("no script".into()))),
                fetches: AtomicUsize::new(0),
            }),
        }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    pub(crate) fn herdr_path(&self) -> PathBuf {
        let name = if cfg!(windows) { "herdr.exe" } else { "herdr" };
        match cfg!(windows) {
            true => self.path("Programs/Herdr/bin").join(name),
            false => self.path(".local/bin").join(name),
        }
    }

    pub(crate) fn cli(&self) -> HerdrCli {
        let home = self.home.path().to_str().unwrap().to_owned();
        HerdrCli::searching(HerdrSearch {
            path: None,
            home: Some(home.clone()),
            local_app_data: Some(home),
        })
    }

    async fn start(&self) -> TestHostService {
        self.start_with(|_| {}).await
    }

    pub(crate) async fn start_with(&self, change: impl FnOnce(&mut HerdrSetupOptions)) -> TestHostService {
        self.start_cli(self.cli(), change).await
    }

    async fn start_cli(&self, cli: HerdrCli, change: impl FnOnce(&mut HerdrSetupOptions)) -> TestHostService {
        let mut options = HerdrSetupOptions {
            systemd_run: false,
            installer: self.installer.clone(),
            home: Some(self.home.path().to_owned()),
            ..HerdrSetupOptions::default()
        };
        // 一律用假的登入 Shell:不跑這台電腦的,也就不讀真家目錄的 profile。
        if cfg!(unix) {
            let shell = self.path("fake-login-shell");
            write_executable(&shell, "#!/bin/sh\nprintf 'PATH=/usr/bin:/bin\\0__purrdr_env_end__\\0'\n");
            options.login_shell = Some(shell);
        }
        change(&mut options);
        start_service_with_herdr_setup(self.socket.clone(), cli, options).await
    }

    fn fetches(&self) -> usize {
        self.installer.fetches.load(Ordering::SeqCst)
    }

    fn put_herdr_executable(&self, content: &str) {
        // Windows 只能放真的執行檔;主機服務自己的 `--version` 會成功。
        if cfg!(windows) {
            std::fs::create_dir_all(self.herdr_path().parent().unwrap()).unwrap();
            std::fs::copy(env!("CARGO_BIN_EXE_purrdr-host-service"), self.herdr_path()).unwrap();
            return;
        }
        write_executable(&self.herdr_path(), content);
    }

    async fn start_herdr(&self) -> FakeHerdr {
        FakeHerdr::start_at(
            self.socket.clone(),
            vec![
                ("ping", recorded("ping.ndjson"), Duration::ZERO),
                ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
            ],
        )
        .await
    }
}

pub(crate) fn write_executable(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

pub(crate) fn hello(accepts_herdr_state: bool) -> Value {
    let mut hello = json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.62.0"});
    if accepts_herdr_state {
        hello["accepts_herdr_state"] = json!(true);
    }
    hello
}

pub(crate) async fn connect(service: &TestHostService) -> (TestClient, Value) {
    let mut client = TestClient::connect(service).await;
    let welcome = client.request(hello(true)).await;
    (client, welcome)
}

#[tokio::test]
async fn an_app_without_the_hello_field_still_gets_herdr_unavailable() {
    let host = Host::new();
    let service = host.start().await;
    let mut client = TestClient::connect(&service).await;

    let reply = client.request(hello(false)).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "herdr_unavailable");
    assert!(reply.get("herdr_state").is_none(), "{reply}");
}

#[tokio::test]
async fn welcome_without_herdr_tells_the_state_and_the_operating_system() {
    let host = Host::new();
    let service = host.start().await;

    let (mut client, welcome) = connect(&service).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    assert_eq!(welcome["herdr_state"], "not_installed");
    assert_eq!(welcome["herdr"], json!({"version": "", "protocol": 0, "capabilities": []}));
    assert_eq!(welcome["host_os"], std::env::consts::OS);
    assert!(welcome["features"].as_array().unwrap().contains(&json!("herdr_setup")), "{welcome}");

    // 沒有任何來源時清單是空的,不是錯誤;照樣帶狀態。
    let agents = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;
    assert_eq!(agents["agents"], json!([]), "{agents}");
    assert_eq!(agents["herdr_state"], "not_installed");

    // 需要 herdr 的操作仍回 herdr_unavailable,帶同一個狀態。
    let keys = client
        .request(json!({"type": "pane.send_keys", "request_id": "k1", "pane_id": "w1:p1", "keys": ["enter"]}))
        .await;
    assert_eq!(keys["code"], "herdr_unavailable", "{keys}");
    assert_eq!(keys["herdr_state"], "not_installed");

    // 有執行檔、伺服器沒在跑。
    host.put_herdr_executable("#!/bin/sh\n");
    let (_, welcome) = connect(&service).await;
    assert_eq!(welcome["herdr_state"], "not_running", "{welcome}");

    // 可用。
    let _herdr = host.start_herdr().await;
    let (_, welcome) = connect(&service).await;
    assert_eq!(welcome["herdr_state"], "ready", "{welcome}");
    assert_eq!(welcome["herdr"]["version"], "0.9.5");
}

#[tokio::test]
async fn a_herdr_that_accepts_connections_but_does_not_answer_is_unknown() {
    let host = Host::new();
    let service = host.start().await;
    // 沒有 ping 的回應:收到後直接關閉連線。
    let herdr = FakeHerdr::start_at(host.socket.clone(), Vec::new()).await;

    let (_, welcome) = connect(&service).await;

    assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");
    // 只問一次:卡住的 herdr 每問一次要等到逾時。
    assert_eq!(herdr.count("ping"), 1);
}

/// 送出迴圈不等 herdr:查狀態卡住時,同一條連線的其他回應照常送出。
#[cfg(unix)]
#[tokio::test]
async fn a_herdr_check_that_hangs_does_not_delay_other_replies() {
    let host = Host::new();
    let gate = host.path("gate");
    let entered = host.path("entered");
    // `herdr --version` 在閘門打開前不結束(只有查狀態會執行它)。
    let fake = format!(
        "#!/bin/sh\n[ -f '{gate}' ] && : > '{entered}'\nwhile [ -f '{gate}' ]; do sleep 0.02; done\n",
        gate = gate.display(),
        entered = entered.display(),
    );
    host.put_herdr_executable(&fake);
    let service = host.start().await;
    let (mut client, _) = connect(&service).await;
    // 成功過的 `--version` 記到檔案變了為止:改一下檔案,讓下一次查狀態重跑。
    host.put_herdr_executable(&format!("{fake}# changed\n"));
    std::fs::write(&gate, "").unwrap();

    client.send(json!({"type": "agents.list", "request_id": "a1"})).await;
    // 上限只是卡死的保險。
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if entered.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(entered.is_file(), "沒有開始查狀態");
    client.send(json!({"type": "devices.list", "request_id": "d1"})).await;
    let first = client.receive_within(HANG_LIMIT).await;
    assert_eq!(first["request_id"], "d1", "{first}");

    std::fs::remove_file(&gate).unwrap();
    let agents = client.receive().await;
    assert_eq!(agents["code"], "herdr_unavailable", "{agents}");
    assert_eq!(agents["herdr_state"], "not_running", "{agents}");
}

async fn herdr_in_ade_status(service: &TestHostService) -> Value {
    let mut client = TestClient::connect(service).await;
    client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true}))
        .await;
    let reply = client.request(json!({"type": "ade.status", "request_id": "ade"})).await;
    assert_eq!(reply["type"], "ade.status.result", "{reply}");
    reply["ades"][0].clone()
}

#[tokio::test]
async fn ade_status_follows_herdr_from_missing_to_installed_to_running() {
    let host = Host::new();
    let service = host.start().await;
    // herdr 桌面版的程式不是 herdr CLI。
    write_executable(&host.herdr_path().with_file_name("herdr-core"), "#!/bin/sh\necho 'herdr-core 2.0.0'\n");
    assert_eq!(
        herdr_in_ade_status(&service).await,
        json!({"id": "herdr", "name": "herdr", "state": "not_installed", "setup": "by_purrdr"})
    );

    host.put_herdr_executable("#!/bin/sh\necho 'herdr 0.9.4'\n");
    let installed = if cfg!(windows) { env!("CARGO_PKG_VERSION") } else { "0.9.4" };
    assert_eq!(
        herdr_in_ade_status(&service).await,
        json!({"id": "herdr", "name": "herdr", "state": "not_running", "version": installed, "setup": "by_purrdr"})
    );

    let _herdr = host.start_herdr().await;
    let running = herdr_in_ade_status(&service).await;
    assert_eq!((&running["state"], &running["version"]), (&json!("available"), &json!("0.9.5")));
}

#[cfg(unix)]
mod setup {
    use super::*;
    use purrdr_host_service::herdr_setup::{Clock, SetupLock};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Instant, SystemTime};

    /// 假的 herdr:`server` 記下參數與環境後結束(像背景化的伺服器)。
    const FAKE_HERDR: &str = "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\necho \"$* HOME=$HOME\" >> \"$HOME/server-started\"\n";

    /// 假的安裝程式:像官方腳本一樣裝到 `HERDR_INSTALL_DIR`。
    fn installs(herdr: &str) -> String {
        format!(
            "#!/bin/sh\ndir=\"${{HERDR_INSTALL_DIR:-$HOME/.local/bin}}\"\nmkdir -p \"$dir\"\ncat > \"$dir/herdr\" <<'HERDR'\n{herdr}HERDR\nchmod 755 \"$dir/herdr\"\n"
        )
    }

    fn installs_fake_herdr() -> String {
        installs(FAKE_HERDR)
    }

    fn script(host: &Host, script: impl Into<String>) {
        *host.installer.script.lock().unwrap() = Ok(script.into());
    }

    async fn setup(client: &mut TestClient, request_id: &str) -> Value {
        client.request(json!({"type": "herdr.setup", "request_id": request_id})).await
    }

    async fn status(client: &mut TestClient) -> Value {
        client.request(json!({"type": "herdr.setup.status", "request_id": "st"})).await
    }

    /// 等檔案出現。上限只是卡死的保險。
    async fn wait_for_file(path: &Path) -> String {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        loop {
            if let Ok(content) = std::fs::read_to_string(path)
                && content.ends_with('\n')
            {
                return content;
            }
            assert!(tokio::time::Instant::now() < deadline, "等不到 {}", path.display());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 查到結束為止。上限只是卡死的保險。
    async fn finished(client: &mut TestClient) -> Value {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        loop {
            let reply = status(client).await;
            if reply["phase"] == "done" || reply["phase"] == "failed" {
                return reply;
            }
            assert!(tokio::time::Instant::now() < deadline, "沒有結束:{reply}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn not_installed_installs_then_starts_the_server() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;
        assert_eq!(status(&mut client).await["phase"], "idle");

        let accepted = setup(&mut client, "s1").await;
        assert_eq!(accepted["type"], "herdr.setup.result", "{accepted}");
        assert_eq!(accepted["phase"], "installing");

        let started = wait_for_file(&host.path("server-started")).await;
        assert_eq!(started, format!("server HOME={}\n", host.home.path().display()));
        let _herdr = host.start_herdr().await;
        let done = finished(&mut client).await;
        assert_eq!(done["phase"], "done", "{done}");
        assert_eq!(done["herdr_state"], "ready");
        assert!(done.get("failure").is_none(), "{done}");
        assert_eq!(host.fetches(), 1);
        // 不必重啟主機服務。
        let agents = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;
        assert_eq!(agents["type"], "agents.list.result", "{agents}");
        assert!(service.audit_log().contains("herdr.setup"), "{}", service.audit_log());
    }

    #[tokio::test]
    async fn installed_but_stopped_only_starts_the_server() {
        let host = Host::new();
        host.put_herdr_executable(FAKE_HERDR);
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;

        let accepted = setup(&mut client, "s1").await;
        assert_eq!(accepted["phase"], "starting", "{accepted}");

        wait_for_file(&host.path("server-started")).await;
        let _herdr = host.start_herdr().await;
        assert_eq!(finished(&mut client).await["phase"], "done");
        assert_eq!(host.fetches(), 0, "已安裝卻重裝");
        assert_eq!(std::fs::read_to_string(host.herdr_path()).unwrap(), FAKE_HERDR);
    }

    #[tokio::test]
    async fn a_ready_herdr_needs_nothing() {
        let host = Host::new();
        let _herdr = host.start_herdr().await;
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;

        let reply = setup(&mut client, "s1").await;

        assert_eq!(reply["phase"], "done", "{reply}");
        assert_eq!(host.fetches(), 0);
    }

    #[tokio::test]
    async fn repeated_requests_attach_to_the_same_run() {
        let host = Host::new();
        // 安裝程式停在那裡,直到測試放行。
        script(
            &host,
            format!(
                "#!/bin/sh\necho run >> \"$HOME/runs\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.05; done\n{}",
                installs_fake_herdr().trim_start_matches("#!/bin/sh\n")
            ),
        );
        let service = host.start().await;
        let (mut first, _) = connect(&service).await;
        let (mut second, _) = connect(&service).await;

        assert_eq!(setup(&mut first, "s1").await["phase"], "installing");
        wait_for_file(&host.path("runs")).await;
        assert_eq!(setup(&mut second, "s2").await["phase"], "installing");
        assert_eq!(setup(&mut first, "s3").await["phase"], "installing");

        // 中途斷線:工作繼續,重連查得到結果。
        drop(first);
        drop(second);
        std::fs::write(host.path("go"), "").unwrap();
        wait_for_file(&host.path("server-started")).await;
        let _herdr = host.start_herdr().await;
        let (mut again, _) = connect(&service).await;
        assert_eq!(finished(&mut again).await["phase"], "done");
        assert_eq!(host.fetches(), 1);
        assert_eq!(std::fs::read_to_string(host.path("runs")).unwrap(), "run\n");
    }

    async fn failed_with(host: &Host, change: impl FnOnce(&mut HerdrSetupOptions)) -> Value {
        let service = host.start_with(change).await;
        let (mut client, _) = connect(&service).await;
        setup(&mut client, "s1").await;
        let reply = finished(&mut client).await;
        assert_eq!(reply["phase"], "failed", "{reply}");
        reply
    }

    #[tokio::test]
    async fn download_failures_have_their_own_codes() {
        for (error, code) in [
            (FetchError::Network("dns".into()), "network"),
            (FetchError::Incomplete("cut off".into()), "verification"),
        ] {
            let host = Host::new();
            *host.installer.script.lock().unwrap() = Err(error.clone());

            let reply = failed_with(&host, |_| {}).await;

            assert_eq!(reply["failure"], code, "{error:?}: {reply}");
            assert_eq!(reply["herdr_state"], "not_installed");
        }
    }

    #[tokio::test]
    async fn installer_failures_have_their_own_codes_and_keep_the_output() {
        for (body, code) in [
            ("echo \"error: can't reach https://herdr.dev/latest.json\" >&2; exit 1", "network"),
            ("echo 'curl: (6) Could not resolve host: herdr.dev' >&2; exit 6", "network"),
            ("echo 'error: downloaded Herdr checksum did not match' >&2; exit 1", "verification"),
            ("echo \"mkdir: /x: Permission denied\" >&2; exit 1", "permission"),
            ("echo 'error: unsupported OS: Plan9' >&2; exit 1", "unsupported_system"),
            ("echo 'error: unsupported architecture: mips' >&2; exit 1", "unsupported_system"),
            ("echo 'something odd happened' >&2; exit 3", "other"),
            ("echo 'claims success but installs nothing'", "other"),
        ] {
            let host = Host::new();
            script(&host, format!("#!/bin/sh\n{body}\n"));

            let reply = failed_with(&host, |_| {}).await;

            assert_eq!(reply["failure"], code, "{body}: {reply}");
            let printed = body.split(['\'', '"']).nth(1).unwrap();
            assert!(reply["detail"].as_str().unwrap().contains(printed), "{body}: {reply}");
        }
    }

    #[tokio::test]
    async fn an_installer_that_hangs_times_out() {
        let host = Host::new();
        script(&host, "#!/bin/sh\nsleep 600\n");

        let reply = failed_with(&host, |options| options.install_timeout = Duration::from_millis(300)).await;

        assert_eq!(reply["failure"], "timeout", "{reply}");
    }

    #[tokio::test]
    async fn a_server_that_exits_or_never_answers_fails_to_start() {
        for (herdr, start_timeout) in [
            (
                "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\necho 'config is broken' >&2\nexit 1\n",
                Duration::from_secs(60),
            ),
            (FAKE_HERDR, Duration::from_millis(300)),
        ] {
            let host = Host::new();
            host.put_herdr_executable(herdr);

            let reply = failed_with(&host, |options| options.start_timeout = start_timeout).await;

            assert_eq!(reply["failure"], "start_failed", "{herdr}: {reply}");
        }
    }

    /// 官方安裝位置已經有東西(即使不能執行或是斷掉的連結)就不執行安裝程式,不覆蓋。
    #[tokio::test]
    async fn an_existing_file_at_the_install_location_is_never_overwritten() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        std::fs::create_dir_all(host.herdr_path().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/nonexistent/herdr", host.herdr_path()).unwrap();

        let reply = failed_with(&host, |_| {}).await;

        assert_eq!(reply["failure"], "other", "{reply}");
        assert_eq!(host.fetches(), 0);
        assert!(std::fs::symlink_metadata(host.herdr_path()).unwrap().file_type().is_symlink());
    }

    /// 查不了執行檔時是 unknown,不可猜成沒安裝而去安裝。
    #[tokio::test]
    async fn an_unreadable_location_is_unknown_and_nothing_is_installed() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        // 繞圈的符號連結:不是「不存在」,root 也查不了。
        let directory = host.herdr_path().parent().unwrap().to_owned();
        std::fs::create_dir_all(directory.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&directory, &directory).unwrap();
        let service = host.start().await;
        let (mut client, welcome) = connect(&service).await;
        assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");
        let ade = herdr_in_ade_status(&service).await;
        assert_eq!((&ade["state"], &ade["setup"]), (&json!("unknown"), &json!("manual")), "代裝一定失敗");

        setup(&mut client, "s1").await;
        let reply = finished(&mut client).await;

        assert_eq!(reply["phase"], "failed", "{reply}");
        assert_eq!(host.fetches(), 0);
    }

    /// 安裝位置旁沒有我們留下的暫存資料夾。
    fn leftovers(host: &Host) -> Vec<String> {
        std::fs::read_dir(host.herdr_path().parent().unwrap())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name != "herdr")
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 安裝中途被殺不留半套,再按一次就好。
    #[tokio::test]
    async fn an_interrupted_install_leaves_nothing_and_can_be_retried() {
        let host = Host::new();
        script(&host, "#!/bin/sh\nprintf '#!/bin/sh' > \"$HERDR_INSTALL_DIR/herdr\"\nkill -9 $$\n");
        // 上一次服務被結束時留下的暫存資料夾。
        let stale = host.herdr_path().parent().unwrap().join(".purrdr-herdr-staging-old");
        std::fs::create_dir_all(&stale).unwrap();
        let service = host.start_with(|options| options.retry_interval = Duration::ZERO).await;
        let (mut client, _) = connect(&service).await;

        setup(&mut client, "s1").await;
        let reply = finished(&mut client).await;

        assert_eq!(reply["phase"], "failed", "{reply}");
        assert_eq!(reply["herdr_state"], "not_installed", "{reply}");
        assert!(!host.herdr_path().exists());
        assert_eq!(leftovers(&host), Vec::<String>::new());

        script(&host, installs_fake_herdr());
        setup(&mut client, "s2").await;
        wait_for_file(&host.path("server-started")).await;
        let _herdr = host.start_herdr().await;
        assert_eq!(finished(&mut client).await["phase"], "done");
        assert_eq!(leftovers(&host), Vec::<String>::new());
    }

    /// 裝出來的東西不能執行就不放到正式位置。
    #[tokio::test]
    async fn an_install_that_does_not_run_is_not_published() {
        let host = Host::new();
        script(&host, installs("#!/bin/sh\nexit 9\n"));

        let reply = failed_with(&host, |_| {}).await;

        assert_eq!(reply["failure"], "other", "{reply}");
        assert_eq!(reply["herdr_state"], "not_installed");
        assert!(!host.herdr_path().exists());
        assert_eq!(leftovers(&host), Vec::<String>::new());
    }

    /// 別人放在安裝位置、不能執行的檔案:不算已安裝,也不覆蓋、不刪除。
    #[tokio::test]
    async fn a_broken_herdr_that_we_did_not_install_is_left_untouched() {
        for (content, mode) in [("half", 0o644), ("#!/bin/sh\nexit 1\n", 0o755)] {
            let host = Host::new();
            script(&host, installs_fake_herdr());
            std::fs::create_dir_all(host.herdr_path().parent().unwrap()).unwrap();
            std::fs::write(host.herdr_path(), content).unwrap();
            std::fs::set_permissions(host.herdr_path(), std::fs::Permissions::from_mode(mode)).unwrap();

            let reply = failed_with(&host, |_| {}).await;

            assert_eq!(reply["herdr_state"], "unknown", "{content}: {reply}");
            assert!(reply["detail"].as_str().unwrap().contains("left untouched"), "{reply}");
            assert_eq!(std::fs::read_to_string(host.herdr_path()).unwrap(), content);
            assert_eq!(host.fetches(), 0);
        }
    }

    /// 別處(例如 Homebrew)有一個判斷不了或跑不起來的 herdr:不是「確定沒裝」,不可再裝一份。
    #[tokio::test]
    async fn a_herdr_elsewhere_that_cannot_be_judged_is_unknown_and_nothing_is_installed() {
        for (content, mode, category) in [
            ("#!/nonexistent/interpreter\n", 0o755, "failed to start"),
            ("#!/bin/sh\nkill -9 $$\n", 0o755, "other"),
            ("#!/bin/sh\nexit 1\n", 0o755, "failed to start"),
            ("not executable", 0o644, "no execute permission"),
        ] {
            let host = Host::new();
            script(&host, installs_fake_herdr());
            let elsewhere = host.path("brew/bin/herdr");
            std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
            std::fs::write(&elsewhere, content).unwrap();
            std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(mode)).unwrap();
            let search = HerdrSearch {
                path: Some(elsewhere.parent().unwrap().to_str().unwrap().to_owned()),
                home: Some(host.home.path().to_str().unwrap().to_owned()),
                local_app_data: None,
            };
            let service = host.start_cli(HerdrCli::searching(search), |_| {}).await;
            let (mut client, welcome) = connect(&service).await;
            assert_eq!(welcome["herdr_state"], "unknown", "{content}: {welcome}");

            setup(&mut client, "s1").await;
            let reply = finished(&mut client).await;

            assert_eq!(reply["phase"], "failed", "{content}: {reply}");
            assert!(reply["detail"].as_str().unwrap().contains(&format!("({category})")), "{content}: {reply}");
            assert_eq!(host.fetches(), 0, "{content}");
            assert!(!host.herdr_path().exists(), "{content}");
        }
    }

    /// `--version` 不結束:判斷不了,不安裝,它開的子程序也一起收掉。
    #[tokio::test]
    async fn a_version_check_that_times_out_is_unknown_and_nothing_is_installed() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        write_executable(
            &host.path("brew/bin/herdr"),
            "#!/bin/sh\nsleep 600 &\necho $! >> \"$(dirname \"$0\")/children\"\nwait\n",
        );
        let search = HerdrSearch {
            path: Some(host.path("brew/bin").to_str().unwrap().to_owned()),
            home: Some(host.home.path().to_str().unwrap().to_owned()),
            local_app_data: None,
        };
        // 每個候選都不會結束,期限長短不影響結果。
        let cli = HerdrCli::searching(search).with_probe_timeout(Duration::from_secs(1));
        let service = host.start_cli(cli, |_| {}).await;
        let (mut client, welcome) = connect(&service).await;
        assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");

        setup(&mut client, "s1").await;
        let reply = finished(&mut client).await;

        assert_eq!(reply["phase"], "failed", "{reply}");
        assert_eq!(host.fetches(), 0);
        assert!(!host.herdr_path().exists());
        assert!(reply["detail"].as_str().unwrap().contains("(timed out)"), "{reply}");
        assert_all_end(&std::fs::read_to_string(host.path("brew/bin/children")).unwrap()).await;
    }

    async fn assert_all_end(pids: &str) {
        let alive = |pid: &str| {
            std::process::Command::new("/bin/kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(!pids.trim().is_empty());
        for pid in pids.split_whitespace() {
            // 上限只是卡死的保險。
            let give_up_at = std::time::Instant::now() + HANG_LIMIT;
            while std::time::Instant::now() < give_up_at {
                if !alive(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let left_behind = alive(pid);
            if left_behind {
                let _ = std::process::Command::new("/bin/kill").args(["-9", pid]).status();
            }
            assert!(!left_behind, "{pid}");
        }
    }

    /// 成功過的 `--version` 記到檔案變了為止;失敗每次重問。
    #[tokio::test]
    async fn the_version_check_is_remembered_until_the_file_changes() {
        let counting = |exit: i32, note: &str| format!("#!/bin/sh\n# {note}\necho run >> \"$(dirname \"$0\")/runs\"\nexit {exit}\n");
        for (exit, note, after_two, after_change, after_mode) in [(0, "", 1, 2, 3), (1, "", 2, 3, 4)] {
            let host = Host::new();
            host.put_herdr_executable(&counting(exit, note));
            let service = host.start().await;
            let runs = || {
                std::fs::read_to_string(host.herdr_path().with_file_name("runs"))
                    .unwrap_or_default()
                    .lines()
                    .count()
            };

            connect(&service).await;
            connect(&service).await;
            assert_eq!(runs(), after_two, "exit {exit}");

            host.put_herdr_executable(&counting(exit, "upgraded"));
            connect(&service).await;
            assert_eq!(runs(), after_change, "exit {exit}");

            // 只改權限(大小與修改時間不變)。
            std::fs::set_permissions(host.herdr_path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            connect(&service).await;
            assert_eq!(runs(), after_mode, "exit {exit}");
        }
    }

    /// 登入 Shell 卡住:期限到了整組結束,沿用主機服務的 PATH 繼續啟動。
    #[tokio::test]
    async fn a_login_shell_that_hangs_is_ended_with_its_children() {
        let host = Host::new();
        host.put_herdr_executable(RECORDS_PATH);
        std::fs::write(host.path(".profile"), "sleep 600 &\necho $! > \"$HOME/background\"\nwait\n").unwrap();
        let service = host
            .start_with(|options| {
                options.login_shell = Some("/bin/sh".into());
                options.login_timeout = Duration::from_secs(3);
            })
            .await;
        let (mut client, _) = connect(&service).await;

        setup(&mut client, "s1").await;
        wait_for_file(&host.path("server-started")).await;

        let background = std::fs::read_to_string(host.path("background")).expect("期限到之前 Shell 就該跑到 profile");
        assert_all_end(&background).await;
    }

    /// profile 自己啟動的背景程序佔住 stdout:讀到結束標記就拿到 PATH,不等它、也不殺它。
    #[tokio::test]
    async fn the_login_shell_path_does_not_wait_for_or_kill_what_the_profile_started() {
        for (ending, expected) in [
            ("printf 'PATH=/from/profile\\0__purrdr_env_end__\\0'\n", Some("/from/profile")),
            // Shell 沒印出標記就結束:沿用主機服務的 PATH,一樣不殺。
            ("exit 1\n", None),
        ] {
            let host = Host::new();
            host.put_herdr_executable(RECORDS_PATH);
            let shell = login_shell(&host, &format!("nohup sleep 600 &\necho $! > \"$HOME/background\"\n{ending}"));
            let service = host
                .start_with(|options| {
                    options.login_shell = Some(shell);
                    // 遠大於測試的保險上限:等 stdout 的 EOF 就會失敗。
                    options.login_timeout = Duration::from_secs(600);
                })
                .await;
            let (mut client, _) = connect(&service).await;

            setup(&mut client, "s1").await;
            let path = wait_for_file(&host.path("server-started")).await;
            let background = std::fs::read_to_string(host.path("background")).unwrap();
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", background.trim()])
                .status()
                .unwrap()
                .success();
            let _ = std::process::Command::new("/bin/kill").args(["-9", background.trim()]).status();

            assert!(alive, "{ending}");
            if let Some(expected) = expected {
                assert_eq!(path.trim(), expected);
            }
        }
    }

    /// 守門:安裝流程開的每一種子程序,`HOME` 都是測試的暫存家目錄。
    #[tokio::test]
    async fn every_child_of_a_setup_gets_the_test_home() {
        let host = Host::new();
        let records = |name: &str| format!("echo \"$HOME\" > '{}'\n", host.path(name).display());
        let herdr = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then {}exit 0; fi\n{}",
            records("home-version"),
            records("home-server"),
        );
        script(&host, format!("{}{}", installs(&herdr), records("home-installer")));
        let shell = login_shell(
            &host,
            &format!("{}printf 'PATH=/usr/bin:/bin\\0__purrdr_env_end__\\0'\n", records("home-shell")),
        );
        let service = host.start_with(|options| options.login_shell = Some(shell)).await;
        let (mut client, _) = connect(&service).await;

        setup(&mut client, "s1").await;
        wait_for_file(&host.path("home-server")).await;

        let home = host.home.path().to_str().unwrap();
        for name in ["home-version", "home-installer", "home-shell", "home-server"] {
            assert_eq!(std::fs::read_to_string(host.path(name)).unwrap().trim(), home, "{name}");
        }
    }

    /// 整台主機同時只有一份:別的程序拿著鎖時不執行,放開就能再按。
    #[tokio::test]
    async fn only_one_setup_runs_on_the_computer() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        let held = SetupLock::try_acquire(host.home.path()).unwrap().unwrap();
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;

        let busy = setup(&mut client, "s1").await;

        assert_eq!(busy["phase"], "failed", "{busy}");
        assert_eq!(busy["failure"], "other");
        assert!(busy["detail"].as_str().unwrap().contains("still running"), "{busy}");
        assert_eq!(host.fetches(), 0);

        drop(held);
        assert_eq!(setup(&mut client, "s2").await["phase"], "installing");
    }

    #[tokio::test]
    async fn a_failed_setup_is_not_rerun_until_the_interval_has_passed() {
        let host = Host::new();
        *host.installer.script.lock().unwrap() = Err(FetchError::Network("dns".into()));
        let start = Instant::now();
        let elapsed = Arc::new(Mutex::new(Duration::ZERO));
        let clock = elapsed.clone();
        let service = host
            .start_with(|options| {
                options.retry_interval = Duration::from_secs(10);
                options.clock = Clock(Arc::new(move || start + *clock.lock().unwrap()));
            })
            .await;
        let (mut client, _) = connect(&service).await;
        setup(&mut client, "s1").await;
        finished(&mut client).await;

        *elapsed.lock().unwrap() = Duration::from_secs(9);
        let early = setup(&mut client, "s2").await;
        assert_eq!(early["phase"], "failed", "{early}");
        assert_eq!(early["failure"], "network");
        assert_eq!(host.fetches(), 1);

        *elapsed.lock().unwrap() = Duration::from_secs(10);
        assert_eq!(setup(&mut client, "s3").await["phase"], "installing");
        finished(&mut client).await;
        assert_eq!(host.fetches(), 2);
    }

    /// 安裝程式的輸出:遮掉家目錄;唯讀裝置看不到。
    #[tokio::test]
    async fn read_only_devices_get_no_installer_output() {
        let host = Host::new();
        script(&host, "#!/bin/sh\necho \"cannot write $HOME/.local/bin\" >&2\nexit 1\n");
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;
        setup(&mut client, "s1").await;
        let reply = finished(&mut client).await;
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.contains("cannot write ~/.local/bin"), "{reply}");

        let read_only = service.pair_device("唯讀手機", true);
        let mut watcher = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
        watcher.request(hello(true)).await;
        let seen = status(&mut watcher).await;

        assert_eq!(seen["phase"], "failed", "{seen}");
        assert!(seen.get("detail").is_none(), "{seen}");
    }

    /// herdr 好了之後,同一條連線直接能用,不必重連;使用者自己啟動的也查得到。
    #[tokio::test]
    async fn the_same_connection_works_once_herdr_is_up() {
        let host = Host::new();
        let service = host.start().await;
        let (mut client, welcome) = connect(&service).await;
        assert_eq!(welcome["herdr_state"], "not_installed");
        let early = client.request(json!({"type": "agents.list", "request_id": "a0"})).await;
        assert_eq!(early["agents"], json!([]), "{early}");
        let subscribe = json!({"type": "events.subscribe", "request_id": "e0", "stream_id": "s0", "subscriptions": [{"event": "workspace.created"}]});
        let refused = client.request(subscribe.clone()).await;
        assert_eq!(refused["code"], "herdr_unavailable", "{refused}");

        // 使用者自己在電腦上裝好並啟動。
        host.put_herdr_executable(FAKE_HERDR);
        let _herdr = FakeHerdr::start_at(
            host.socket.clone(),
            vec![
                ("ping", recorded("ping.ndjson"), Duration::ZERO),
                ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
                ("events.subscribe", recorded("events.subscribe.started.ndjson"), Duration::ZERO),
            ],
        )
        .await;

        assert_eq!(status(&mut client).await["herdr_state"], "ready");
        let agents = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;
        assert_eq!(agents["type"], "agents.list.result", "{agents}");
        let subscribed = client.request(subscribe).await;
        assert_eq!(subscribed["type"], "events.subscribe.result", "{subscribed}");
    }

    /// 假的登入 Shell:忽略參數,印 profile 的招呼與環境。
    fn login_shell(host: &Host, body: &str) -> PathBuf {
        let path = host.path("login-shell");
        write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
        path
    }

    const RECORDS_PATH: &str = "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\necho \"$PATH\" > \"$HOME/server-started\"\n";

    #[tokio::test]
    async fn the_server_gets_the_login_shell_path() {
        for (body, expected) in [
            (
                "echo welcome; printf 'PATH=/from/login:/usr/bin:/bin\\0HOME=/x\\0__purrdr_env_end__\\0'",
                Some("/from/login:/usr/bin:/bin"),
            ),
            // 取不到就沿用主機服務的。
            ("exit 1", None),
        ] {
            let host = Host::new();
            host.put_herdr_executable(RECORDS_PATH);
            let shell = login_shell(&host, body);
            let service = host.start_with(|options| options.login_shell = Some(shell)).await;
            let (mut client, _) = connect(&service).await;

            setup(&mut client, "s1").await;

            let path = wait_for_file(&host.path("server-started")).await;
            let own = std::env::var("PATH").unwrap();
            assert_eq!(path.trim_end(), expected.unwrap_or(&own), "{body}");
        }
    }

    /// 訊息裡多帶的網址、指令、路徑、參數都不採用。
    #[tokio::test]
    async fn extra_fields_in_the_message_are_ignored() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        let service = host.start().await;
        let (mut client, _) = connect(&service).await;

        client
            .request(json!({
                "type": "herdr.setup", "request_id": "s1",
                "url": "https://evil.example/install.sh", "command": "touch $HOME/owned",
                "path": "/tmp/evil", "args": ["--evil"]
            }))
            .await;

        let started = wait_for_file(&host.path("server-started")).await;
        assert!(started.starts_with("server HOME="), "{started}");
        assert!(!host.path("owned").exists());
        assert_eq!(host.fetches(), 1);
    }

    #[tokio::test]
    async fn read_only_and_pending_devices_cannot_set_up_herdr() {
        let host = Host::new();
        script(&host, installs_fake_herdr());
        let service = host.start().await;
        let read_only = service.pair_device("唯讀手機", true);
        let mut client = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
        client.request(hello(true)).await;

        let reply = setup(&mut client, "s1").await;

        assert_eq!(reply["code"], "read_only_device", "{reply}");
        // 唯讀裝置可以查進度。
        assert_eq!(status(&mut client).await["phase"], "idle");

        let code = service.store().create_pairing_code(false, SystemTime::now()).unwrap().code;
        let pending = service
            .store()
            .redeem_pairing_code_for_approval(&code, "待核准", SystemTime::now(), None)
            .unwrap();
        let mut waiting = TestClient::connect_with_token(&service, Some(&pending.device_token)).await;
        let reply = setup(&mut waiting, "s2").await;
        assert_eq!(reply["code"], "device_pending_approval", "{reply}");
        assert_eq!(host.fetches(), 0);
    }
}

/// Windows 的中斷安裝(只在 windows-2025 runner 上跑):假的 `install.ps1` 照官方位置放檔。
#[cfg(windows)]
mod windows_setup {
    use super::*;

    async fn finished(client: &mut TestClient) -> Value {
        // 上限只是卡死的保險。
        let give_up_at = std::time::Instant::now() + HANG_LIMIT;
        while std::time::Instant::now() < give_up_at {
            client.send(json!({"type": "herdr.setup.status", "request_id": "q"})).await;
            let reply = client.receive().await;
            if !["installing", "starting"].contains(&reply["phase"].as_str().unwrap()) {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("setup never finished");
    }

    async fn setup(service: &TestHostService) -> Value {
        let (mut client, _) = connect(service).await;
        client.send(json!({"type": "herdr.setup", "request_id": "s1"})).await;
        client.receive().await;
        let reply = finished(&mut client).await;
        assert_eq!(reply["phase"], "failed", "假的 herdr 起不了伺服器: {reply}");
        reply
    }

    fn marker(host: &Host) -> PathBuf {
        host.path(".purrdr/herdr-setup.installing")
    }

    fn put(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// 放一個能執行的 herdr.exe(主機服務自己)到官方位置。
    fn installs(host: &Host) {
        let script = format!(
            "$bin = Join-Path $env:HOME 'Programs\\Herdr\\bin'\nNew-Item -ItemType Directory -Force -Path $bin | Out-Null\nCopy-Item -Force -LiteralPath '{}' -Destination (Join-Path $bin 'herdr.exe')\n",
            env!("CARGO_BIN_EXE_purrdr-host-service")
        );
        *host.installer.script.lock().unwrap() = Ok(script);
    }

    #[tokio::test]
    async fn our_interrupted_install_is_run_again() {
        let host = Host::new();
        installs(&host);
        put(&host.herdr_path(), "half");
        put(&marker(&host), "");
        // 安裝程式執行時壞檔不可還在原位(官方腳本會先執行它而中止)。
        let guard = format!("if (Test-Path -LiteralPath '{}') {{ exit 9 }}\n", host.herdr_path().display());
        {
            let mut script = host.installer.script.lock().unwrap();
            *script = script.clone().map(|body| format!("{guard}{body}"));
        }
        let service = host.start().await;
        let (_, welcome) = connect(&service).await;
        assert_eq!(welcome["herdr_state"], "not_installed", "{welcome}");

        let reply = setup(&service).await;

        assert_eq!(host.fetches(), 1);
        assert_eq!(reply["failure"], "start_failed", "{reply}");
        assert!(std::fs::metadata(host.herdr_path()).unwrap().len() > 4);
        assert_eq!(std::fs::read_to_string(host.path(".purrdr/herdr-broken/herdr-1.exe")).unwrap(), "half");
        assert!(!marker(&host).exists());
    }

    #[tokio::test]
    async fn a_broken_herdr_without_our_marker_is_left_untouched() {
        let host = Host::new();
        installs(&host);
        put(&host.herdr_path(), "half");
        let service = host.start().await;
        let (_, welcome) = connect(&service).await;
        assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");

        setup(&service).await;

        assert_eq!(host.fetches(), 0);
        assert_eq!(std::fs::read_to_string(host.herdr_path()).unwrap(), "half");
    }

    #[tokio::test]
    async fn after_a_failed_installer_the_marker_stays_only_with_a_broken_file() {
        for (leaves, kept) in [("", false), ("half", true)] {
            let host = Host::new();
            let target = host.herdr_path().display().to_string();
            let write = match leaves {
                "" => String::new(),
                content => format!(
                    "New-Item -ItemType Directory -Force -Path (Split-Path '{target}') | Out-Null\nSet-Content -NoNewline -LiteralPath '{target}' -Value '{content}'\n"
                ),
            };
            *host.installer.script.lock().unwrap() = Ok(format!("{write}exit 1\n"));
            let service = host.start().await;

            setup(&service).await;

            assert_eq!(host.fetches(), 1);
            assert_eq!(marker(&host).exists(), kept, "{leaves:?}");
        }
    }
}
