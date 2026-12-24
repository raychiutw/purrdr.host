//! 行程內真的主機服務加假中繼,以及經它配對、核准好的 client;中繼 client 的操作測試共用。

use std::sync::Arc;
use std::time::SystemTime;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::device_store::ApprovalDecision;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey, RelayRuntime, handshake};
use purrdr_relay_client::{Client, Connection, Credentials, Stage};
use serde_json::json;
use tempfile::TempDir;

use super::fake_relay::{FakeConnection, FakeRelay};
use super::relay_app::pairing_app_key_of_link;
use super::{FakeHerdr, HANG_LIMIT, TestHostService, start_and_pair, test_config};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";

type Configure = Box<dyn Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync>;

pub struct RelayHost {
    pub service: TestHostService,
    pub herdr: FakeHerdr,
    relay: FakeRelay,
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
        let service = launch(&herdr, &directory, &relay, &configure).await;
        RelayHost {
            service,
            connection: within(relay.wait_for_connection(1)).await,
            client: Client::with_connector(Arc::new(relay.clone())),
            herdr,
            relay,
            directory,
            configure,
        }
    }

    /// 主機服務重新啟動:配對過的裝置還在,等待接回的 session 與它的訂閱不在了。
    pub async fn restart(self) -> RelayHost {
        let connections = self.relay.connection_count();
        drop(self.service);
        let service = launch(&self.herdr, &self.directory, &self.relay, &self.configure).await;
        let connection = within(self.relay.wait_for_connection(connections + 1)).await;
        RelayHost { service, connection, ..self }
    }

    /// 中繼服務沒有說明就切斷 client;主機還留著它的 session。
    pub async fn drop_client(&self) {
        self.connection.drop_apps(None).await;
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("logs/host-service.log")).unwrap_or_default()
    }

    /// 配對、核准並連上。
    pub async fn connect(&self) -> Connection {
        let credentials = self.pair(&[]).await;
        within(self.client.connect(&credentials)).await.unwrap()
    }

    pub async fn connect_read_only(&self) -> Connection {
        let credentials = self.pair(&["--read-only"]).await;
        within(self.client.connect(&credentials)).await.unwrap()
    }

    async fn pair(&self, flags: &[&str]) -> Credentials {
        let state = self.directory.path().to_string_lossy().into_owned();
        let arguments: Vec<String> = ["pair", "--address", "https://studio.example.ts.net", "--state-dir", &state]
            .iter()
            .chain(flags)
            .map(|argument| (*argument).to_owned())
            .collect();
        let run = move || management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now());
        let output = within(tokio::task::spawn_blocking(run)).await.unwrap().unwrap();
        let link = output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned();
        within(self.connection.wait_until_app_key_is_listed(&pairing_app_key_of_link(&link), true)).await;

        let mut pairing = self.client.pair(&link, "Laptop").unwrap();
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

async fn launch(herdr: &FakeHerdr, directory: &TempDir, relay: &FakeRelay, configure: &Configure) -> TestHostService {
    let config = HostServiceConfig {
        relay: RelayRuntime {
            backend: relay.backend(),
            handshake: Some(handshake::handshake(HOST_SECRET)),
            pairing_clock: None,
        },
        ..test_config(herdr.socket.clone(), directory.path().to_owned())
    };
    start_and_pair(configure(config), tempfile::tempdir().unwrap()).await
}
