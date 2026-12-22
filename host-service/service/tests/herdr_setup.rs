//! 沒有 herdr 也能連線,並由主機服務安裝與啟動 herdr(raychiutw/purrdr.host#432、ADR-0040)。
//! 查找位置、家目錄與安裝腳本都是假的:不下載真的安裝程式,也不看這台電腦的 herdr。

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

struct Host {
    home: tempfile::TempDir,
    socket: HerdrSocket,
    installer: Arc<FakeInstaller>,
}

impl Host {
    fn new() -> Host {
        Host {
            home: tempfile::tempdir().unwrap(),
            socket: unique_socket(),
            installer: Arc::new(FakeInstaller {
                script: Mutex::new(Err(FetchError::Network("no script".into()))),
                fetches: AtomicUsize::new(0),
            }),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn herdr_path(&self) -> PathBuf {
        let name = if cfg!(windows) { "herdr.exe" } else { "herdr" };
        match cfg!(windows) {
            true => self.path("Programs/Herdr/bin").join(name),
            false => self.path(".local/bin").join(name),
        }
    }

    fn cli(&self) -> HerdrCli {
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

    async fn start_with(&self, change: impl FnOnce(&mut HerdrSetupOptions)) -> TestHostService {
        let mut options = HerdrSetupOptions {
            systemd_run: false,
            installer: self.installer.clone(),
            home: Some(self.home.path().to_owned()),
            ..HerdrSetupOptions::default()
        };
        change(&mut options);
        start_service_with_herdr_setup(self.socket.clone(), self.cli(), options).await
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn fetches(&self) -> usize {
        self.installer.fetches.load(Ordering::SeqCst)
    }

    fn put_herdr_executable(&self, content: &str) {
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

fn write_executable(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn hello(accepts_herdr_state: bool) -> Value {
    let mut hello = json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.62.0"});
    if accepts_herdr_state {
        hello["accepts_herdr_state"] = json!(true);
    }
    hello
}

async fn connect(service: &TestHostService) -> (TestClient, Value) {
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

    // 需要 herdr 的操作仍回 herdr_unavailable,帶同一個狀態。
    let agents = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;
    assert_eq!(agents["code"], "herdr_unavailable", "{agents}");
    assert_eq!(agents["herdr_state"], "not_installed");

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
    let _herdr = FakeHerdr::start_at(host.socket.clone(), Vec::new()).await;

    let (_, welcome) = connect(&service).await;

    assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");
}

#[cfg(unix)]
mod setup {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;

    /// 假的 herdr:`server` 記下參數與環境後結束(像背景化的伺服器)。
    const FAKE_HERDR: &str = "#!/bin/sh\necho \"$* HOME=$HOME\" >> \"$HOME/server-started\"\n";

    /// 假的安裝程式:把假 herdr 放到官方安裝位置。
    fn installs_fake_herdr() -> String {
        format!(
            "#!/bin/sh\nmkdir -p \"$HOME/.local/bin\"\ncat > \"$HOME/.local/bin/herdr\" <<'HERDR'\n{FAKE_HERDR}HERDR\nchmod 755 \"$HOME/.local/bin/herdr\"\n"
        )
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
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
            ("#!/bin/sh\necho 'config is broken' >&2\nexit 1\n", Duration::from_secs(60)),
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
        let directory = host.herdr_path().parent().unwrap().to_owned();
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
        // root 不受權限限制,這個情境造不出來。
        if std::fs::metadata(host.herdr_path()).is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) {
            let service = host.start().await;
            let (mut client, welcome) = connect(&service).await;
            assert_eq!(welcome["herdr_state"], "unknown", "{welcome}");

            setup(&mut client, "s1").await;
            let reply = finished(&mut client).await;

            assert_eq!(reply["phase"], "failed", "{reply}");
            assert_eq!(host.fetches(), 0);
        }
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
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
        let pending = service.store().redeem_pairing_code_for_approval(&code, "待核准", SystemTime::now()).unwrap();
        let mut waiting = TestClient::connect_with_token(&service, Some(&pending.device_token)).await;
        let reply = setup(&mut waiting, "s2").await;
        assert_eq!(reply["code"], "device_pending_approval", "{reply}");
        assert_eq!(host.fetches(), 0);
    }
}
