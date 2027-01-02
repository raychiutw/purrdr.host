//! 行程內真的主機服務加假中繼、本機入口與 HTTPS 入口,以及經它們加入的 client;client 的操作測試共用。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::device_store::ApprovalDecision;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::https::{self, HttpsOptions};
use purrdr_host_service::management;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey, RelayRuntime, handshake};
use purrdr_host_service::running_service;
use purrdr_relay_client::{Client, Connection, Credentials, HostInstallation, Stage};
#[cfg(unix)]
use purrdr_relay_client::{SshDestination, SshJoin};
use serde_json::json;
use tempfile::TempDir;

use super::doorway::Doorway;
use super::fake_relay::{FakeConnection, FakeRelay};
#[cfg(unix)]
use super::fake_ssh::FakeSsh;
use super::relay_app::pairing_app_key_of_link;
use super::{APPROVAL_POLL, FakeHerdr, HANG_LIMIT, TestHostService, start_and_pair, test_config};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";

/// 怎麼連到同一台主機。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Relay,
    ThisComputer,
    Https,
    #[cfg(unix)]
    Ssh,
}

impl Way {
    pub const ALL: &[Way] = &[
        Way::Relay,
        Way::ThisComputer,
        Way::Https,
        #[cfg(unix)]
        Way::Ssh,
    ];
}

type Configure = Box<dyn Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync>;

pub struct RelayHost {
    pub service: TestHostService,
    pub herdr: FakeHerdr,
    #[cfg(unix)]
    pub ssh: FakeSsh,
    relay: FakeRelay,
    doorway: Doorway,
    https_doorway: Doorway,
    connection: FakeConnection,
    client: Client,
    directory: TempDir,
    configure: Configure,
}

pub async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_LIMIT, future).await.expect("等太久")
}

impl RelayHost {
    pub async fn start(herdr: FakeHerdr) -> RelayHost {
        RelayHost::start_with(herdr, |config| config).await
    }

    pub async fn start_with(herdr: FakeHerdr, configure: impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static) -> RelayHost {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("host-identity.json"),
            json!({"noise_secret": "42".repeat(32), "signing_seed": "17".repeat(32)}).to_string(),
        )
        .unwrap();
        PairingStore::new(directory.path())
            .save(&Pairing {
                key: RelayKey::parse(KEY).unwrap(),
                relay_url: "https://relay.example".to_owned(),
            })
            .unwrap();
        let relay = FakeRelay::new();
        let configure: Configure = Box::new(configure);
        let (doorway, https_doorway) = (Doorway::open().await, Doorway::open().await);
        https::set(directory.path(), &format!("https://127.0.0.1:{}", https_doorway.port), 0).unwrap();
        let service = launch(&herdr, &directory, &relay, &configure).await;
        lead(&doorway, &https_doorway, &service).await;
        RelayHost {
            service,
            doorway,
            https_doorway,
            connection: within(relay.wait_for_connection(1)).await,
            client: Client::with_connector(Arc::new(relay.clone())).checking_approval_every(APPROVAL_POLL),
            herdr,
            #[cfg(unix)]
            ssh: FakeSsh::to_host_at(directory.path()),
            relay,
            directory,
            configure,
        }
    }

    /// 主機服務重新啟動:配對過的裝置還在,等待接回的 session 與它的訂閱不在了。
    pub async fn restart(self) -> RelayHost {
        let connections = self.relay.connection_count();
        self.doorway.shut();
        self.https_doorway.shut();
        drop(self.service);
        let service = launch(&self.herdr, &self.directory, &self.relay, &self.configure).await;
        lead(&self.doorway, &self.https_doorway, &service).await;
        let connection = within(self.relay.wait_for_connection(connections + 1)).await;
        RelayHost { service, connection, ..self }
    }

    /// 沒有說明就切斷 client;經中繼時主機還留著它的 session。
    pub async fn drop_client(&self) {
        self.doorway.cut();
        self.https_doorway.cut();
        self.connection.drop_apps(None).await;
    }

    /// HTTPS 監聽重開之後(換了金鑰),HTTPS 入口改轉到新的那一個。
    pub async fn follow_new_https_listener(&self) {
        let before = self.service.service.https_addresses();
        within(async {
            loop {
                let now = self.service.service.https_addresses();
                if !now.is_empty() && now != before {
                    break self.https_doorway.lead_to(now[0]);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("logs/host-service.log")).unwrap_or_default()
    }

    /// 加入並連上。
    pub async fn connect(&self, way: Way) -> Connection {
        self.connect_with(way, |client| client).await
    }

    /// 同 [`RelayHost::connect`],也要 herdr 以外來源的聊天。
    pub async fn connect_including_other_sources(&self, way: Way) -> Connection {
        self.connect_with(way, Client::including_other_sources).await
    }

    /// 同 [`RelayHost::connect_including_other_sources`],也分得出 Agent 之間的訊息。
    pub async fn connect_reading_agent_messages(&self, way: Way) -> Connection {
        self.connect_with(way, |client| client.including_other_sources().reading_agent_messages()).await
    }

    async fn connect_with(&self, way: Way, prepared: impl FnOnce(Client) -> Client) -> Connection {
        let credentials = self.join(way).await;
        within(prepared(self.client(way)).connect(&credentials)).await.unwrap()
    }

    /// 加入,還不連上。
    pub async fn join(&self, way: Way) -> Credentials {
        match way {
            Way::Relay => self.pair(&[]).await,
            Way::Https => self.pair_over_https(&[]).await,
            Way::ThisComputer => within(self.client(way).join_this_computer("Laptop")).await.unwrap(),
            #[cfg(unix)]
            Way::Ssh => {
                let destination = SshDestination::parse("me@studio").unwrap();
                match within(self.client(way).join_ssh(&destination, "Laptop")).await.unwrap() {
                    SshJoin::Joined(credentials) => credentials,
                    other => panic!("沒有加入:{other:?}"),
                }
            }
        }
    }

    /// 重新開啟的 app:同一份憑證,新的連線。
    pub async fn reopen(&self, way: Way, credentials: &Credentials) -> Connection {
        within(self.client(way).connect(credentials)).await.unwrap()
    }

    fn client(&self, way: Way) -> Client {
        match way {
            Way::Relay => self.client_over_relay(),
            Way::Https => self.client_over_https(),
            Way::ThisComputer => self.client_on_this_computer(),
            #[cfg(unix)]
            Way::Ssh => self.client_over_ssh(),
        }
    }

    pub async fn connect_read_only(&self, way: Way) -> Connection {
        self.connect_read_only_with(way, |client| client).await
    }

    /// 同 [`RelayHost::connect_read_only`],也要 herdr 以外來源的聊天。
    pub async fn connect_read_only_including_other_sources(&self, way: Way) -> Connection {
        self.connect_read_only_with(way, Client::including_other_sources).await
    }

    async fn connect_read_only_with(&self, way: Way, prepared: impl FnOnce(Client) -> Client) -> Connection {
        match way {
            Way::Relay => {
                let credentials = self.pair(&["--read-only"]).await;
                let client = prepared(self.client_over_relay());
                within(client.connect(&credentials)).await.unwrap()
            }
            Way::Https => {
                let credentials = self.pair_over_https(&["--read-only"]).await;
                within(prepared(self.client_over_https()).connect(&credentials)).await.unwrap()
            }
            Way::ThisComputer => {
                let device_token = self.service.pair_device("Laptop", true).device_token;
                let stored = json!({"version": 1, "kind": "this_computer", "device_token": device_token});
                let credentials = Credentials::from_secret_string(&stored.to_string()).unwrap();
                within(prepared(self.client_on_this_computer()).connect(&credentials)).await.unwrap()
            }
            #[cfg(unix)]
            Way::Ssh => {
                let device_token = self.service.pair_device("Laptop", true).device_token;
                let stored =
                    json!({"version": 1, "kind": "ssh", "destination": "me@studio", "system": "unix", "host_key": "user", "device_token": device_token});
                let credentials = Credentials::from_secret_string(&stored.to_string()).unwrap();
                within(prepared(self.client_over_ssh()).connect(&credentials)).await.unwrap()
            }
        }
    }

    /// 和主機服務在同一台電腦上的 client。
    pub fn client_on_this_computer(&self) -> Client {
        Client::with_installation(self.installation(env!("CARGO_BIN_EXE_purrdr-host-service")))
    }

    /// 在另一台電腦上,以 SSH 登入主機的 client。
    #[cfg(unix)]
    pub fn client_over_ssh(&self) -> Client {
        Client::with_ssh(None, self.ssh.settings())
    }

    /// 只以憑證經中繼連線的 client。
    pub fn client_over_relay(&self) -> Client {
        Client::with_connector(Arc::new(self.relay.clone())).checking_approval_every(APPROVAL_POLL)
    }

    /// 等中繼服務認得(或不再認得)這把 app 金鑰。
    pub async fn wait_until_relay_knows(&self, app_key: &str, known: bool) {
        within(self.connection.wait_until_app_key_is_listed(app_key, known)).await;
    }

    /// 主機不再有中繼的設定。
    pub fn forget_relay(&self) {
        PairingStore::new(self.directory.path()).remove().unwrap();
    }

    /// 主機服務的執行檔換成 `program`。
    pub fn installation(&self, program: impl Into<PathBuf>) -> HostInstallation {
        HostInstallation::at(program).with_state_directory(self.directory.path())
    }

    /// 主機公布的 HTTPS 位址。
    pub fn https_address(&self) -> String {
        format!("https://127.0.0.1:{}", self.https_doorway.port)
    }

    /// 只有正式的連線方式,不接假中繼。
    pub fn client_over_https(&self) -> Client {
        Client::with_installation(self.installation("no-such-program")).checking_approval_every(APPROVAL_POLL)
    }

    async fn pair_over_https(&self, flags: &[&str]) -> Credentials {
        let link = self.link(&self.https_address(), flags).await;
        self.approved(self.client_over_https().pair(&link, "Laptop").unwrap()).await
    }

    async fn pair(&self, flags: &[&str]) -> Credentials {
        let link = self.link("https://studio.example.ts.net", flags).await;
        within(self.connection.wait_until_app_key_is_listed(&pairing_app_key_of_link(&link), true)).await;
        let mut gone = self.connection.pairings_gone();
        let before = *gone.borrow();
        let credentials = self.approved(self.client.pair_over_relay(&link, "Laptop").unwrap()).await;
        within(gone.wait_for(|gone| *gone > before)).await.unwrap();
        credentials
    }

    /// 主機上 `purrdr pair` 印出的連結:`address` 與中繼。
    pub async fn link(&self, address: &str, flags: &[&str]) -> String {
        let state = self.directory.path().to_string_lossy().into_owned();
        let arguments: Vec<String> = ["pair", "--address", address, "--state-dir", &state]
            .iter()
            .chain(flags)
            .map(|argument| (*argument).to_owned())
            .collect();
        let run = move || management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now());
        let output = within(tokio::task::spawn_blocking(run)).await.unwrap().unwrap();
        output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned()
    }

    /// 主機端輸入新裝置畫面上的驗證碼,直到核准。
    pub async fn approved(&self, mut pairing: purrdr_relay_client::Pairing) -> Credentials {
        loop {
            match within(pairing.next()).await.expect("還有下一個階段").unwrap() {
                Stage::Connecting => {}
                Stage::WaitingForApproval { verification_code } => {
                    let store = self.service.store();
                    // client 自己算出驗證碼,可能比主機記下請求早。
                    let pending = within(async {
                        loop {
                            let pending = store.pending_approvals(SystemTime::now()).unwrap();
                            if !pending.is_empty() {
                                break pending;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    })
                    .await;
                    store
                        .answer_approval(pending[0].approval_id(), &ApprovalDecision::Approve { verification_code }, SystemTime::now())
                        .unwrap();
                }
                Stage::Approved(credentials) => return credentials,
                other => panic!("沒預期的階段:{other:?}"),
            }
        }
    }
}

async fn lead(doorway: &Doorway, https_doorway: &Doorway, service: &TestHostService) {
    doorway.lead_to(service.local_addr());
    running_service::write(&service.state_path, doorway.port).unwrap();
    https_doorway.lead_to(within(service.service.wait_for_https_listener()).await[0]);
}

async fn launch(herdr: &FakeHerdr, directory: &TempDir, relay: &FakeRelay, configure: &Configure) -> TestHostService {
    let config = HostServiceConfig {
        relay: RelayRuntime {
            backend: relay.backend(),
            handshake: Some(handshake::handshake(HOST_SECRET)),
            device_poll: Some(APPROVAL_POLL),
            ..RelayRuntime::default()
        },
        https: HttpsOptions {
            bind: vec![std::net::Ipv4Addr::LOCALHOST.into()],
            reload_interval: std::time::Duration::from_millis(50),
            ..HttpsOptions::default()
        },
        ..test_config(herdr.socket.clone(), directory.path().to_owned())
    };
    start_and_pair(configure(config), tempfile::tempdir().unwrap()).await
}

/// 每個測試經每種連線方式各跑一次。
#[macro_export]
macro_rules! each_way {
    ($($test:ident)*) => { $crate::each_way!(@ over_relay Relay $($test)*); $crate::each_way!(@ on_this_computer ThisComputer $($test)*); $crate::each_way!(@ over_https Https $($test)*); #[cfg(unix)] $crate::each_way!(@ over_ssh Ssh $($test)*); };
    (@ $module:ident $way:ident $($test:ident)*) => {
        mod $module {
            use $crate::support::relay_host::Way;
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $test() {
                super::$test(Way::$way).await;
            })*
        }
    };
}
