//! 主機服務前面的入口:client 連到這裡,再轉給目前的主機服務;測試可以切斷經過它的連線。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub struct Doorway {
    pub port: u16,
    target: Arc<Mutex<Option<SocketAddr>>>,
    cutting: broadcast::Sender<()>,
    serving: JoinHandle<()>,
}

impl Doorway {
    /// 到 [`Self::lead_to`] 才通。
    pub async fn open() -> Doorway {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = Arc::new(Mutex::new(None));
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
        Doorway {
            port,
            target,
            cutting,
            serving,
        }
    }

    /// 主機服務重新啟動之後,換到新的那一個。
    pub fn lead_to(&self, address: SocketAddr) {
        *self.target.lock().unwrap() = Some(address);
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
