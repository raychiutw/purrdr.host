//! 從 app 管理主機服務(raychiutw/purrdr.host#18):`host_service.status`／`host_service.update`／`host_service.set_auto_update`。
//! 以真正的 WebSocket client 從協定這一端驗證，背後是假 Release 伺服器、暫存家目錄與假系統(同 `tests/update.rs`)。

use crate::install_support;
use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use install_support::release::FakeReleaseServer;
use install_support::{FakeSystem, TestHost, executable_names, fake_host_service, reserved_port};
use purrdr_host_service::install::{InstallPlatform, InstalledService, Installer};
use purrdr_host_service::remote_management::{self, HostServiceManagement, InstalledServiceManagement, ServiceManagement};
use purrdr_host_service::update::{AgentActivity, HttpReleaseSource, InstallLocation, UpdateError, UpdateLauncher, UpdateRecord, Updater};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_management};

const INSTALLED: &str = "0.5.0";
const PLATFORM: InstallPlatform = InstallPlatform::Linux;

fn publish(server: &FakeReleaseServer, version: &str, traits: &str) {
    let executables: Vec<(&str, String)> = executable_names(PLATFORM)
        .into_iter()
        .map(|name| (name, fake_host_service(version, &format!("{name} {traits}"))))
        .collect();
    server.publish(PLATFORM, version, &executables);
}

/// 被要求啟動更新程序時，像真的 `update --yes` 一樣在另一條執行緒套用;收到放行訊號才開始。
#[derive(Clone)]
struct HelperProcess {
    launches: Arc<AtomicUsize>,
    release: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    finished: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    /// 安裝時啟動、還在聽埠的假系統(重啟時先停掉它)。
    running_system: Arc<Mutex<Option<FakeSystem>>>,
    host: Arc<TestHost>,
    port: u16,
    release_url: String,
}

impl UpdateLauncher for HelperProcess {
    fn launch(&mut self) -> Result<(), String> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let Some(release) = self.release.lock().unwrap().take() else {
            return Ok(());
        };
        let host = self.host.clone();
        let running_system = self.running_system.lock().unwrap().take();
        let (port, release_url) = (self.port, self.release_url.clone());
        let helper = std::thread::spawn(move || {
            let _ = release.recv();
            let mut system = running_system.unwrap_or_else(|| FakeSystem::ready(&host.home.0));
            system.service_port = Some(port);
            let location = InstalledService::new(host.environment(), system).with_start_timeout(Duration::from_secs(3));
            // 套用時已確認重啟後的服務在聽埠且回報新版。
            let applied = Updater::new(HttpReleaseSource::at(&release_url), location).apply();
            assert!(applied.is_ok(), "{applied:?}");
        });
        *self.finished.lock().unwrap() = Some(helper);
        Ok(())
    }
}

/// 已安裝 0.5.0、背景服務執行中的主機，加上連著它的主機服務(時鐘由測試推進)。
struct ManagedHost {
    host: Arc<TestHost>,
    server: FakeReleaseServer,
    helper: HelperProcess,
    service: TestHostService,
    clock: Arc<Mutex<SystemTime>>,
    _herdr: FakeHerdr,
}

impl ManagedHost {
    async fn start() -> ManagedHost {
        ManagedHost::start_with_herdr(vec![("ping", recorded("ping.ndjson"))]).await
    }

    /// 同 `start`,herdr 回應 `herdr_replies`。
    async fn start_with_herdr(herdr_replies: Vec<(&str, Value)>) -> ManagedHost {
        let host = Arc::new(TestHost::new(PLATFORM));
        for name in executable_names(PLATFORM) {
            std::fs::write(host.downloads.0.join(name), fake_host_service(INSTALLED, name)).unwrap();
        }
        let port = reserved_port();
        let mut system = FakeSystem::ready(&host.home.0);
        system.service_port = Some(port);
        let mut installer = Installer::new(host.environment(), system);
        installer.install(&host.options(port)).unwrap();
        let running_system = installer.into_system();

        let server = FakeReleaseServer::start();
        let helper = HelperProcess {
            launches: Arc::default(),
            release: Arc::default(),
            finished: Arc::default(),
            running_system: Arc::new(Mutex::new(Some(running_system))),
            host: host.clone(),
            port,
            release_url: server.url(),
        };
        let clock = Arc::new(Mutex::new(SystemTime::now()));
        let management = {
            let (home, release_url, launcher, now) = (host.home.0.clone(), server.url(), helper.clone(), clock.clone());
            InstalledServiceManagement::new(
                host.environment(),
                move || FakeSystem::ready(&home),
                move || HttpReleaseSource::at(&release_url),
                move |_: &InstalledService<FakeSystem>| Box::new(launcher.clone()) as Box<dyn UpdateLauncher>,
            )
            .with_clock(move || *now.lock().unwrap())
        };
        let herdr = FakeHerdr::start(herdr_replies).await;
        let service = start_service_with_management(herdr.socket.clone(), Some(ServiceManagement::new(management))).await;
        ManagedHost {
            host,
            server,
            helper,
            service,
            clock,
            _herdr: herdr,
        }
    }

    fn advance_clock(&self, elapsed: Duration) {
        *self.clock.lock().unwrap() += elapsed;
    }

    async fn client(&self, read_only: bool) -> TestClient {
        let mut client = if read_only {
            let device = self.service.pair_device("唯讀裝置", true);
            TestClient::connect_with_token(&self.service, Some(&device.device_token)).await
        } else {
            TestClient::connect(&self.service).await
        };
        let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome", "{welcome}");
        client
    }

    fn location(&self) -> InstalledService<FakeSystem> {
        InstalledService::new(self.host.environment(), FakeSystem::ready(&self.host.home.0))
    }

    fn install_record(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.host.service_directory().join("install.json")).unwrap()).unwrap()
    }
}

fn status(request_id: &str) -> Value {
    json!({"type": "host_service.status", "request_id": request_id})
}

#[tokio::test]
async fn status_reports_installed_and_latest_versions_and_auto_update() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(true).await;

    let reply = client.request(status("s1")).await;

    assert_eq!(
        reply,
        json!({
            "type": "host_service.status.result",
            "request_id": "s1",
            "installed_version": INSTALLED,
            "latest_version": "0.5.1",
            "update_available": true,
            "auto_update": true,
            "channel": "stable",
            "agents_working": false,
            "updating": false
        })
    );
}

#[tokio::test]
async fn status_reports_whether_an_agent_is_working_before_the_app_asks_to_update() {
    let working = ManagedHost::start_with_herdr(herdr_with_snapshot(recorded("session.snapshot.ndjson"))).await;
    let idle = ManagedHost::start_with_herdr(herdr_with_snapshot(snapshot_without_working_agents())).await;

    let working_reply = working.client(false).await.request(status("s4")).await;
    let idle_reply = idle.client(false).await.request(status("s5")).await;

    assert_eq!(working_reply["agents_working"], true, "{working_reply}");
    assert_eq!(idle_reply["agents_working"], false, "{idle_reply}");
}

#[tokio::test]
async fn status_after_a_rolled_back_update_shows_the_failure_and_the_rolled_back_version() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "broken");
    let running_system = managed.helper.running_system.lock().unwrap().take().unwrap();
    let location = InstalledService::new(managed.host.environment(), running_system).with_start_timeout(Duration::from_secs(3));
    assert!(Updater::new(HttpReleaseSource::at(&managed.server.url()), location).apply().is_err());
    let mut client = managed.client(false).await;

    let reply = client.request(status("s2")).await;

    assert_eq!(reply["installed_version"], INSTALLED, "{reply}");
    assert_eq!(reply["rolled_back"], "0.5.1", "{reply}");
    let last_update = reply["last_update"]["result"].as_str().unwrap();
    assert!(last_update.starts_with("update failed: ") && last_update.contains("0.5.1"), "{last_update}");
    assert!(reply["last_update"]["checked_at"].as_str().unwrap().ends_with('Z'), "{reply}");
}

struct Agents(bool);

impl AgentActivity for Agents {
    fn has_working_agent(&mut self) -> bool {
        self.0
    }
}

struct Launcher(Result<(), String>);

impl UpdateLauncher for Launcher {
    fn launch(&mut self) -> Result<(), String> {
        self.0.clone()
    }
}

impl ManagedHost {
    fn updater(&self) -> Updater<HttpReleaseSource, InstalledService<FakeSystem>> {
        let mut system = self
            .helper
            .running_system
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| FakeSystem::ready(&self.host.home.0));
        system.service_port = Some(self.helper.port);
        let location = InstalledService::new(self.host.environment(), system).with_start_timeout(Duration::from_secs(3));
        Updater::new(HttpReleaseSource::at(&self.server.url()), location)
    }

    fn check_automatically(&self, agents_working: bool, launched: Result<(), String>) {
        Updater::new(HttpReleaseSource::at(&self.server.url()), self.location()).automatic(&mut Launcher(launched), &mut Agents(agents_working));
    }

    fn install_by_hand(&self, version: &str) {
        for name in executable_names(PLATFORM) {
            std::fs::write(self.host.service_directory().join("bin").join(name), fake_host_service(version, name)).unwrap();
        }
    }

    /// 以新的連線讀 `last_update`。
    async fn last_update(&self) -> Value {
        self.client(true).await.request(status("last")).await["last_update"].clone()
    }
}

/// 結果、想更新的版本與失敗的原因。
fn told(last_update: &Value) -> [Option<&str>; 3] {
    ["outcome", "to_version", "failure"].map(|field| last_update[field].as_str())
}

#[tokio::test]
async fn a_failed_update_tells_which_step_failed_and_the_version_it_was_for() {
    let asset = install_support::release::asset_name(PLATFORM);
    let at = |name: &str| format!("releases/download/host-service-v0.5.1/{name}");
    let not_an_archive = b"not an archive".to_vec();
    let its_checksum = format!("{}  {asset}\n", install_support::release::sha256_hex(&not_an_archive)).into_bytes();
    type Prepare<'a> = Box<dyn Fn(&FakeReleaseServer) + 'a>;
    let cases: [(&str, Prepare); 4] = [
        ("download_failed", Box::new(|server| server.refuse(&at(&asset), "500 Internal Server Error"))),
        (
            "verify_failed",
            Box::new(|server| server.put(&at("SHA256SUMS"), format!("{}  {asset}\n", "0".repeat(64)).into_bytes())),
        ),
        (
            "install_failed",
            Box::new(|server| {
                server.put(&at("SHA256SUMS"), its_checksum.clone());
                server.put(&at(&asset), not_an_archive.clone());
            }),
        ),
        ("start_failed", Box::new(|server| publish(server, "0.5.1", "broken"))),
    ];
    for (failure, prepare) in cases {
        let managed = ManagedHost::start().await;
        publish(&managed.server, "0.5.1", "");
        prepare(&managed.server);

        assert!(managed.updater().apply().is_err(), "{failure}");

        let last = managed.last_update().await;
        assert_eq!(told(&last), [Some("failed"), Some("0.5.1"), Some(failure)], "{last}");
    }
}

#[tokio::test]
async fn a_release_that_cannot_be_looked_up_tells_when_github_limits_the_requests() {
    let limited = [
        "403 Forbidden\r\nx-ratelimit-remaining: 0",
        "403 Forbidden\r\nretry-after: 60",
        "429 Too Many Requests",
    ];
    let other = ["403 Forbidden", "403 Forbidden\r\nx-ratelimit-remaining: 12", "500 Internal Server Error"];
    for (heads, failure) in [(limited, "rate_limited"), (other, "check_failed")] {
        for head in heads {
            let managed = ManagedHost::start().await;
            managed.server.refuse("releases/latest", head);

            managed.check_automatically(false, Ok(()));

            let last = managed.last_update().await;
            assert_eq!(told(&last), [Some("failed"), None, Some(failure)], "{head:?} {last}");
        }
    }
}

#[tokio::test]
async fn a_check_that_did_not_fail_tells_what_it_did() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, INSTALLED, "");
    managed.check_automatically(false, Ok(()));
    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("up_to_date"), None, None], "{last}");

    publish(&managed.server, "0.5.1", "");
    managed.check_automatically(true, Ok(()));
    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("deferred"), Some("0.5.1"), None], "{last}");

    managed.location().set_rolled_back_version(Some("0.5.1".parse().unwrap()));
    managed.check_automatically(false, Ok(()));
    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("skipped"), Some("0.5.1"), None], "{last}");

    publish(&managed.server, "0.5.2", "");
    managed.check_automatically(false, Ok(()));
    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("started"), Some("0.5.2"), None], "{last}");
}

#[tokio::test]
async fn one_failure_keeps_its_id_until_the_next_attempt_and_goes_away_after_a_success() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let fail = || managed.check_automatically(false, Err("spawn failed".to_owned()));

    fail();
    let first = managed.last_update().await;
    let again = managed.last_update().await;
    fail();
    let second = managed.last_update().await;
    managed.updater().apply().unwrap();
    let updated = managed.last_update().await;

    assert_eq!(told(&first), [Some("failed"), Some("0.5.1"), Some("install_failed")], "{first}");
    assert!(first["id"].as_str().is_some_and(|id| !id.is_empty()), "{first}");
    assert_eq!(first, again, "重新連線後是同一次");
    assert_ne!(first["id"], second["id"], "同一秒內的兩次也分得開");
    assert_eq!(told(&updated), [Some("updated"), Some("0.5.1"), None], "{updated}");
    assert_ne!(updated["id"], second["id"]);
}

#[tokio::test]
async fn a_check_leaves_the_record_of_an_update_that_is_under_way() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    managed.check_automatically(false, Ok(()));
    let underway = managed.last_update().await;

    managed.check_automatically(false, Ok(()));

    assert_eq!(told(&underway), [Some("started"), Some("0.5.1"), None], "{underway}");
    assert_eq!(managed.last_update().await, underway);
}

#[tokio::test]
async fn a_failure_is_gone_once_that_version_is_installed_some_other_way() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    managed.check_automatically(false, Err("spawn failed".to_owned()));
    let failed = managed.last_update().await;
    managed.install_by_hand("0.5.1");

    let after = managed.last_update().await;

    assert_eq!(told(&failed), [Some("failed"), Some("0.5.1"), Some("install_failed")], "{failed}");
    assert_eq!(after, Value::Null);
}

#[tokio::test]
async fn a_version_that_did_not_start_keeps_its_failure_when_later_checks_skip_it() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "broken");
    assert!(managed.updater().apply().is_err());
    let failed = managed.last_update().await;

    managed.check_automatically(false, Ok(()));

    assert_eq!(told(&failed), [Some("failed"), Some("0.5.1"), Some("start_failed")], "{failed}");
    assert_eq!(managed.last_update().await, failed);
}

#[tokio::test]
async fn a_failed_downgrade_is_not_taken_for_one_that_was_installed_later() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.4.9", "");
    managed
        .server
        .refuse("releases/download/host-service-v0.4.9/SHA256SUMS", "500 Internal Server Error");

    assert!(managed.updater().apply_with(true).is_err());

    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("failed"), Some("0.4.9"), Some("download_failed")], "{last}");
}

#[tokio::test]
async fn a_lookup_that_failed_is_gone_once_another_version_is_installed() {
    let managed = ManagedHost::start().await;
    managed.server.refuse("releases/latest", "429 Too Many Requests");
    managed.check_automatically(false, Ok(()));
    let failed = managed.last_update().await;
    managed.install_by_hand("0.5.1");

    assert_eq!(told(&failed), [Some("failed"), None, Some("rate_limited")], "{failed}");
    assert_eq!(managed.last_update().await, Value::Null);
}

#[tokio::test]
async fn asking_to_update_when_up_to_date_takes_the_place_of_an_earlier_failure() {
    let managed = ManagedHost::start().await;
    managed.server.refuse("releases/latest", "429 Too Many Requests");
    managed.check_automatically(false, Ok(()));
    managed.server.allow("releases/latest");
    publish(&managed.server, INSTALLED, "");

    managed.client(false).await.request(update("u")).await;

    let last = managed.last_update().await;
    assert_eq!(told(&last), [Some("up_to_date"), None, None], "{last}");
}

#[tokio::test]
async fn what_an_older_host_service_wrote_is_not_mixed_with_an_earlier_failure() {
    let managed = ManagedHost::start().await;
    managed.server.refuse("releases/latest", "429 Too Many Requests");
    managed.check_automatically(false, Ok(()));
    let file = managed.host.service_directory().join("update.json");
    let mut written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    written["checked_at"] = json!("2026-12-30T01:00:00Z");
    written["result"] = json!("updated 0.4.0 -> 0.5.0");
    std::fs::write(&file, written.to_string()).unwrap();

    let last = managed.last_update().await;

    assert_eq!(last, json!({"checked_at": "2026-12-30T01:00:00Z", "result": "updated 0.4.0 -> 0.5.0"}));
}

#[tokio::test]
async fn the_last_update_does_not_give_away_the_home_folder() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let home = managed.host.home.0.display().to_string();
    let program = managed.host.service_directory().join("bin").join("purrdr-host-service");

    managed.check_automatically(false, Err(format!("{}: not found", program.display())));

    let last = managed.last_update().await;
    assert!(!last.to_string().contains(serde_json::to_string(&home).unwrap().trim_matches('"')), "{last}");
    assert!(last["result"].as_str().unwrap().contains("not found"), "{last}");
}

#[tokio::test]
async fn status_without_release_source_still_reports_the_installed_version() {
    let managed = ManagedHost::start().await;
    let mut client = managed.client(false).await;

    let reply = client.request(status("s3")).await;

    assert_eq!(reply["type"], "host_service.status.result", "{reply}");
    assert_eq!(reply["installed_version"], INSTALLED);
    assert_eq!(reply["update_available"], false);
    assert!(reply.get("latest_version").is_none(), "{reply}");
    assert!(reply["latest_error"].as_str().is_some_and(|message| !message.is_empty()), "{reply}");
}

#[tokio::test]
async fn status_reuses_the_latest_version_for_fifteen_minutes() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;

    let first = client.request(status("c1")).await;
    publish(&managed.server, "0.5.2", "");
    managed.advance_clock(Duration::from_secs(14 * 60));
    let cached = client.request(status("c2")).await;
    managed.advance_clock(Duration::from_secs(2 * 60));
    let refreshed = client.request(status("c3")).await;

    assert_eq!(first["latest_version"], "0.5.1", "{first}");
    assert_eq!(cached["latest_version"], "0.5.1", "15 分鐘內不重查：{cached}");
    assert_eq!(refreshed["latest_version"], "0.5.2", "過期後重查：{refreshed}");
}

#[tokio::test]
async fn update_queries_the_latest_version_instead_of_the_cached_one() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;
    client.request(status("c4")).await;
    publish(&managed.server, "0.5.2", "");

    let reply = client.request(update("c5")).await;

    assert_eq!(reply["to_version"], "0.5.2", "{reply}");
}

fn update(request_id: &str) -> Value {
    json!({"type": "host_service.update", "request_id": request_id})
}

fn installed_executable(managed: &ManagedHost) -> String {
    std::fs::read_to_string(managed.host.service_directory().join("bin").join(executable_names(PLATFORM)[0])).unwrap()
}

#[tokio::test]
async fn update_replies_before_the_restart_and_the_helper_installs_the_new_version() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let (allow_helper, helper_allowed) = mpsc::channel();
    *managed.helper.release.lock().unwrap() = Some(helper_allowed);
    let mut client = managed.client(false).await;

    let reply = client.request(update("u1")).await;

    assert_eq!(
        reply,
        json!({"type": "host_service.update.result", "request_id": "u1", "outcome": "started", "from_version": INSTALLED, "to_version": "0.5.1", "agents_working": false})
    );
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 1);
    assert!(installed_executable(&managed).starts_with("fake-host-service 0.5.0 "), "回應時還沒替換、沒重啟");
    let during = client.request(status("u1s")).await;
    assert_eq!(during["updating"], true, "{during}");
    allow_helper.send(()).unwrap();
    let helper = managed.helper.finished.lock().unwrap().take().unwrap();
    tokio::task::spawn_blocking(move || helper.join().unwrap()).await.unwrap();
    let after = client.request(status("u2")).await;
    assert_eq!(after["installed_version"], "0.5.1", "{after}");
    assert_eq!(after["last_update"]["result"], "updated 0.5.0 -> 0.5.1", "{after}");
    assert_eq!(after["updating"], false, "{after}");
}

/// 錄製的 snapshot 有 `working` 的 Agent;把它們都換成 idle。
fn snapshot_without_working_agents() -> Value {
    let recorded = serde_json::to_string(&recorded("session.snapshot.ndjson")).unwrap();
    serde_json::from_str(&recorded.replace(r#""agent_status":"working""#, r#""agent_status":"idle""#)).unwrap()
}

fn herdr_with_snapshot(snapshot: Value) -> Vec<(&'static str, Value)> {
    vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]
}

#[tokio::test]
async fn update_starts_even_while_an_agent_is_working_and_reports_it() {
    let managed = ManagedHost::start_with_herdr(herdr_with_snapshot(recorded("session.snapshot.ndjson"))).await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;

    let reply = client.request(update("w1")).await;

    assert_eq!(reply["outcome"], "started", "{reply}");
    assert_eq!(reply["agents_working"], true, "{reply}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 1, "不因 Agent 工作中而延後");
}

#[tokio::test]
async fn update_without_working_agents_reports_none_working() {
    let managed = ManagedHost::start_with_herdr(herdr_with_snapshot(snapshot_without_working_agents())).await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;

    let reply = client.request(update("w2")).await;

    assert_eq!(reply["outcome"], "started", "{reply}");
    assert_eq!(reply["agents_working"], false, "{reply}");
}

#[tokio::test]
async fn update_when_the_host_is_newer_than_the_latest_release_starts_nothing() {
    let managed = ManagedHost::start_with_herdr(herdr_with_snapshot(recorded("session.snapshot.ndjson"))).await;
    publish(&managed.server, "0.4.9", "");
    let mut client = managed.client(false).await;

    let reply = client.request(update("w3")).await;

    assert_eq!(
        reply,
        json!({"type": "host_service.update.result", "request_id": "w3", "outcome": "up_to_date", "from_version": INSTALLED, "to_version": "0.4.9"})
    );
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
    assert!(installed_executable(&managed).starts_with("fake-host-service 0.5.0 "), "不降版");
}

#[tokio::test]
async fn update_when_up_to_date_starts_nothing() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, INSTALLED, "");
    let mut client = managed.client(false).await;

    let reply = client.request(update("u3")).await;

    assert_eq!(
        reply,
        json!({"type": "host_service.update.result", "request_id": "u3", "outcome": "up_to_date", "from_version": INSTALLED, "to_version": INSTALLED})
    );
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn update_while_another_update_runs_is_in_progress() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut other_update = managed.location();
    let held = other_update.lock().unwrap();
    let mut client = managed.client(false).await;

    let reply = client.request(update("u4")).await;

    assert_eq!(reply["code"], "update_in_progress", "{reply}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
    drop(held);
    let retried = client.request(update("u5")).await;
    assert_eq!(retried["outcome"], "started", "鎖放開後可以更新：{retried}");
}

#[tokio::test]
async fn second_update_before_the_helper_takes_the_lock_is_in_progress() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let (allow_helper, helper_allowed) = mpsc::channel();
    *managed.helper.release.lock().unwrap() = Some(helper_allowed);
    let mut client = managed.client(false).await;

    let first = client.request(update("d1")).await;
    let second = client.request(update("d2")).await;

    assert_eq!(first["outcome"], "started", "{first}");
    assert_eq!(second["code"], "update_in_progress", "{second}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 1);
    allow_helper.send(()).unwrap();
    let helper = managed.helper.finished.lock().unwrap().take().unwrap();
    tokio::task::spawn_blocking(move || helper.join().unwrap()).await.unwrap();
    publish(&managed.server, "0.5.2", "");
    let after_helper = client.request(update("d3")).await;
    assert_eq!(after_helper["outcome"], "started", "更新程序接手後不再擋：{after_helper}");
}

#[tokio::test]
async fn update_reservation_expires_when_the_helper_never_takes_over() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;

    let first = client.request(update("e1")).await;
    let blocked = client.request(update("e2")).await;
    managed.advance_clock(Duration::from_secs(3 * 60));
    let after_expiry = client.request(update("e3")).await;

    assert_eq!(first["outcome"], "started", "{first}");
    assert_eq!(blocked["code"], "update_in_progress", "{blocked}");
    assert_eq!(after_expiry["outcome"], "started", "更新程序一直沒接手，標記過期後可再試：{after_expiry}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 2);
}

/// 下載比占位的有效時間久:更新程序拿著鎖就還在進行;沒有人拿著就是它中途不見了。
#[tokio::test]
async fn status_says_updating_while_the_helper_holds_the_lock_and_not_after_it_disappears() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;
    client.request(update("g1")).await;
    let mut helper = managed.location();
    let held = helper.lock().unwrap();
    managed.advance_clock(Duration::from_secs(3 * 60));

    let downloading = client.request(status("g2")).await;
    drop(held);
    let gone = client.request(status("g3")).await;

    assert_eq!(downloading["updating"], true, "{downloading}");
    assert_eq!(gone["updating"], false, "{gone}");
}

#[tokio::test]
async fn an_update_run_on_the_host_meanwhile_leaves_the_one_from_the_app_underway() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;
    client.request(update("m1")).await;
    let mut helper = managed.location();
    let _held = helper.lock().unwrap();

    let by_hand = Updater::new(HttpReleaseSource::at(&managed.server.url()), managed.location()).apply();
    let meanwhile = client.request(status("m2")).await;

    assert_eq!(by_hand, Err(UpdateError::InProgress));
    assert_eq!(meanwhile["updating"], true, "{meanwhile}");
    assert_eq!(meanwhile["last_update"]["result"], "update to 0.5.1 started", "{meanwhile}");
}

#[tokio::test]
async fn an_update_run_on_the_host_that_never_began_does_not_end_the_one_from_the_app() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(false).await;
    client.request(update("m1")).await;
    let unreachable = HttpReleaseSource::at("http://127.0.0.1:1");
    let mut by_hand = Updater::new(unreachable, managed.location()).by_hand();

    assert!(by_hand.apply().is_err());
    let after_failure = client.request(status("m2")).await;
    by_hand.failed_before_applying(&UpdateError::Io("no network".into()));
    let after_check = client.request(status("m3")).await;

    for meanwhile in [after_failure, after_check] {
        assert_eq!(meanwhile["updating"], true, "{meanwhile}");
        assert_eq!(meanwhile["last_update"]["result"], "update to 0.5.1 started", "{meanwhile}");
    }
}

#[tokio::test]
async fn an_update_that_ends_while_the_status_is_read_is_not_reported_as_over_with_the_old_result() {
    let managed = ManagedHost::start().await;
    let mut helper = managed.location();
    helper.reserve_launch().unwrap();
    helper.record_result(&UpdateRecord {
        checked_at: SystemTime::now(),
        result: "update to 0.5.1 started".into(),
        details: None,
    });
    let releases = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let release_url = format!("http://{}", releases.local_addr().unwrap());
    let asked = std::thread::spawn(move || {
        let _asked = releases.accept().unwrap();
        helper.record_result(&UpdateRecord {
            checked_at: SystemTime::now(),
            result: "update failed: no network".into(),
            details: None,
        });
        helper.release_launch();
    });
    let home = managed.host.home.0.clone();
    let management = InstalledServiceManagement::new(
        managed.host.environment(),
        move || FakeSystem::ready(&home),
        move || HttpReleaseSource::at(&release_url),
        |_: &InstalledService<FakeSystem>| -> Box<dyn UpdateLauncher> { panic!("讀狀態不啟動更新程序") },
    );

    let state = tokio::task::spawn_blocking(move || management.status().unwrap()).await.unwrap();

    asked.join().unwrap();
    assert_eq!(state.check.last_result.unwrap().result, "update to 0.5.1 started");
    assert!(state.updating);
}

#[tokio::test]
async fn update_without_release_source_fails_and_starts_nothing() {
    let managed = ManagedHost::start().await;
    let mut client = managed.client(false).await;

    let reply = client.request(update("u6")).await;

    assert_eq!(reply["code"], "update_failed", "{reply}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn read_only_device_cannot_update_and_the_attempt_is_audited() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, "0.5.1", "");
    let mut client = managed.client(true).await;

    let reply = client.request(update("u7")).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
    let audit = managed.service.audit_log();
    assert!(
        audit
            .lines()
            .any(|line| line.contains("host_service.update") && line.contains("\"allowed\":false")),
        "{audit}"
    );
}

fn set_auto_update(request_id: &str, enabled: bool) -> Value {
    json!({"type": "host_service.set_auto_update", "request_id": request_id, "enabled": enabled})
}

#[tokio::test]
async fn auto_update_can_be_turned_off_and_on_and_the_status_follows() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, INSTALLED, "");
    let mut client = managed.client(false).await;

    let turned_off = client.request(set_auto_update("a1", false)).await;
    let status_when_off = client.request(status("a2")).await;
    let record_when_off = managed.install_record();
    let turned_on = client.request(set_auto_update("a3", true)).await;

    assert_eq!(
        turned_off,
        json!({"type": "host_service.set_auto_update.result", "request_id": "a1", "auto_update": false})
    );
    assert_eq!(status_when_off["auto_update"], false, "{status_when_off}");
    assert_eq!(record_when_off["auto_update"], false, "{record_when_off}");
    assert_eq!(turned_on["auto_update"], true, "{turned_on}");
    assert_eq!(managed.install_record()["auto_update"], true);
}

#[tokio::test]
async fn read_only_device_cannot_change_auto_update() {
    let managed = ManagedHost::start().await;
    let mut client = managed.client(true).await;

    let reply = client.request(set_auto_update("a4", false)).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(managed.install_record()["auto_update"], true);
}

#[tokio::test]
async fn only_the_installed_copy_offers_management_to_the_app() {
    let managed = ManagedHost::start().await;
    let mut from_installed_copy = managed.host.environment();
    from_installed_copy.current_executable = managed.host.service_directory().join("bin").join(executable_names(PLATFORM)[0]);
    let not_installed_host = TestHost::new(PLATFORM);

    assert!(remote_management::for_installed_copy(from_installed_copy).is_some());
    assert!(
        remote_management::for_installed_copy(managed.host.environment()).is_none(),
        "下載資料夾裡的那份"
    );
    assert!(remote_management::for_installed_copy(not_installed_host.environment()).is_none());
}

#[tokio::test]
async fn host_service_that_is_not_the_installed_copy_cannot_be_managed() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let not_installed_host = TestHost::new(PLATFORM);
    let home = not_installed_host.home.0.clone();
    let not_installed = InstalledServiceManagement::new(
        not_installed_host.environment(),
        move || FakeSystem::ready(&home),
        || HttpReleaseSource::at("http://127.0.0.1:9"),
        |_: &InstalledService<FakeSystem>| -> Box<dyn UpdateLauncher> { panic!("沒有安裝時不啟動更新程序") },
    );
    let services = [
        start_service_with_management(herdr.socket.clone(), None).await,
        start_service_with_management(herdr.socket.clone(), Some(ServiceManagement::new(not_installed))).await,
    ];

    for service in &services {
        let mut client = TestClient::connect(service).await;
        client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
        for request in [
            status("n1"),
            json!({"type": "host_service.update", "request_id": "n1"}),
            json!({"type": "host_service.set_auto_update", "request_id": "n1", "enabled": false}),
        ] {
            let reply = client.request(request.clone()).await;
            assert_eq!(reply["code"], "host_service_not_installed", "{request}: {reply}");
        }
    }
}

fn set_channel(request_id: &str, channel: &str) -> Value {
    json!({"type": "host_service.set_channel", "request_id": request_id, "channel": channel})
}

#[tokio::test]
async fn channel_can_be_switched_to_beta_and_back_and_the_status_follows() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, INSTALLED, "");
    let mut client = managed.client(false).await;

    let to_beta = client.request(set_channel("c1", "beta")).await;
    let status_on_beta = client.request(status("c2")).await;
    let record_on_beta = managed.install_record();
    let to_stable = client.request(set_channel("c3", "stable")).await;

    assert_eq!(
        to_beta,
        json!({"type": "host_service.set_channel.result", "request_id": "c1", "channel": "beta"})
    );
    assert_eq!(status_on_beta["channel"], "beta", "{status_on_beta}");
    assert_eq!(record_on_beta["channel"], "beta", "{record_on_beta}");
    assert_eq!(to_stable["channel"], "stable", "{to_stable}");
    assert_eq!(managed.install_record()["channel"], "stable");
}

#[tokio::test]
async fn switching_back_to_stable_does_not_downgrade_the_host() {
    let managed = ManagedHost::start().await;
    publish(&managed.server, INSTALLED, "");
    let mut client = managed.client(false).await;
    client.request(set_channel("c1", "beta")).await;
    let installed_before = installed_executable(&managed);

    let reply = client.request(set_channel("c2", "stable")).await;

    assert_eq!(reply["type"], "host_service.set_channel.result", "{reply}");
    assert_eq!(installed_executable(&managed), installed_before);
    assert_eq!(managed.helper.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn read_only_device_cannot_switch_the_channel_and_the_attempt_is_audited() {
    let managed = ManagedHost::start().await;
    let mut client = managed.client(true).await;

    let reply = client.request(set_channel("c4", "beta")).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(managed.install_record()["channel"], "stable");
    let audit = managed.service.audit_log();
    assert!(
        audit
            .lines()
            .any(|line| line.contains("host_service.set_channel") && line.contains("\"allowed\":false")),
        "{audit}"
    );
}

#[tokio::test]
async fn unknown_channel_is_an_invalid_message_and_changes_nothing() {
    let managed = ManagedHost::start().await;
    let mut client = managed.client(false).await;

    let reply = client.request(set_channel("c5", "nightly")).await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
    assert_eq!(managed.install_record()["channel"], "stable");
}

#[tokio::test]
async fn welcome_announces_the_update_channel_feature() {
    let managed = ManagedHost::start().await;
    let mut client = TestClient::connect(&managed.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("update_channel")), "{welcome}");
}
