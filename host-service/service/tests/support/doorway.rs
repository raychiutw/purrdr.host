//! 主機服務在本機的入口:橋接依 `running.json` 連到這裡,再轉給目前的主機服務;測試可以切斷經過它的連線。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use purrdr_host_service::running_service;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::TestHostService;

pub struct Doorway {
    port: u16,
    target: Arc<Mutex<Option<SocketAddr>>>,
    cutting: broadcast::Sender<()>,
    serving: JoinHandle<()>,
}

impl Doorway {
    pub async fn open(service: &TestHostService) -> Doorway {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = Arc::new(Mutex::new(Some(service.local_addr())));
        let (cutting, _) = broadcast::channel(1);
        let (current, cut) = (target.clone(), cutting.clone());
        let serving = tokio::spawn(async move {
            while let Ok((mut inside, _)) = listener.accept().await {
                let Some(address) = *current.lock().unwrap() else { continue };
                let mut cut = cut.subscribe();
                tokio::spawn(async move {
                    if let Ok(mut outside) = TcpStream::connect(address).await {
                        tokio::select! {
                            _ = copy_bidirectional(&mut inside, &mut outside) => {}
                            _ = cut.recv() => {}
                        }
                    }
                });
            }
        });
        let doorway = Doorway {
            port,
            target,
            cutting,
            serving,
        };
        doorway.lead_to(service);
        doorway
    }

    /// 主機服務重新啟動之後,換到新的那一個。
    pub fn lead_to(&self, service: &TestHostService) {
        *self.target.lock().unwrap() = Some(service.local_addr());
        running_service::write(&service.state_path, self.port).unwrap();
    }

    /// 主機服務結束了:連著的斷掉,新的連不進來,到 [`Self::lead_to`] 為止。
    pub fn shut(&self) {
        *self.target.lock().unwrap() = None;
        self.cut();
    }

    pub fn cut(&self) {
        let _ = self.cutting.send(());
    }
}

impl Drop for Doorway {
    fn drop(&mut self) {
        self.serving.abort();
    }
}
