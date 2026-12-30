//! 不經中繼、直接連到主機服務的一條連線:協定訊息就是 WebSocket 的文字訊息,沒有接回。

use std::time::Duration;

use tokio::time::timeout;

use crate::connector::{Incoming, Wire};
use crate::resume::Loss;

/// 等最後的訊息與關閉通知送出去的上限。
const LEAVE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) struct DirectWire(pub(crate) Wire<String>);

impl DirectWire {
    pub(crate) async fn send(&mut self, text: String) -> Result<(), Loss> {
        if self.0.outgoing.send(text).await.is_ok() {
            return Ok(());
        }
        while let Ok(incoming) = self.0.incoming.try_recv() {
            if let Incoming::Closed(code) = incoming {
                return Err(Loss::direct_closed(code));
            }
        }
        Err(Loss::DROPPED)
    }

    /// 主機送來的下一則;心跳是 `None`。可以被取消。
    pub(crate) async fn receive(&mut self) -> Result<Option<String>, Loss> {
        match self.0.incoming.recv().await {
            Some(Incoming::Text(text)) => Ok(Some(text)),
            Some(Incoming::Ping) => Ok(None),
            Some(Incoming::Closed(code)) => Err(Loss::direct_closed(code)),
            Some(Incoming::Binary(_)) | None => Err(Loss::DROPPED),
        }
    }

    /// 放掉連線,並等已交出的訊息與關閉通知送出去。
    pub(crate) async fn leave(self) {
        let Wire { mut incoming, outgoing } = self.0;
        drop(outgoing);
        let _ = timeout(LEAVE_TIMEOUT, async { while incoming.recv().await.is_some() {} }).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use purrdr_protocol::TabClose;
    use serde_json::{Value, json};
    use tokio::sync::{mpsc, oneshot};
    use tokio::time::{Instant, sleep};

    use super::*;
    use crate::connector::{BoxFuture, Connector, Dial, DialError, Place};
    use crate::credentials::Credentials;
    use crate::deadline::Deadline;
    use crate::error::Error;
    use crate::tailscale_sign_in::Caller;
    use crate::traffic::TrafficCounter;
    use crate::{Client, Connection};

    const TOKEN: &str = "device-token-value";
    /// 主機服務每這麼久送一次心跳。
    const HEARTBEAT: Duration = Duration::from_secs(15);

    /// 這台電腦:每次連線交出另一端;`joining` 是加入時的回答。
    struct Computer {
        lines: mpsc::UnboundedSender<Far>,
        joining: Mutex<Option<oneshot::Receiver<String>>>,
    }

    impl Connector for Computer {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            Box::pin(async { panic!("不該經中繼") })
        }

        fn join(&self, place: Place, device_name: String, _: Caller) -> BoxFuture<'_, Result<String, Error>> {
            assert_eq!((place, device_name.as_str()), (Place::ThisComputer, "Laptop"));
            let joining = self.joining.lock().unwrap().take();
            Box::pin(async { joining.unwrap().await.map_err(|_| Error::HostBusy) })
        }

        fn open(&self, _: Place, device_token: String, _: Deadline, _: TrafficCounter) -> BoxFuture<'_, Result<Wire<String>, Error>> {
            assert_eq!(device_token, TOKEN);
            let (to_client, incoming) = mpsc::channel(8);
            let (outgoing, from_client) = mpsc::channel(8);
            let _ = self.lines.send(Far {
                at: Instant::now(),
                to_client,
                from_client,
            });
            Box::pin(async { Ok(Wire { incoming, outgoing }) })
        }
    }

    struct Far {
        at: Instant,
        to_client: mpsc::Sender<Incoming>,
        from_client: mpsc::Receiver<String>,
    }

    impl Far {
        async fn heard(&mut self) -> Value {
            let text = timeout(Duration::from_secs(900), self.from_client.recv()).await.unwrap().unwrap();
            serde_json::from_str(&text).unwrap()
        }

        async fn say(&self, message: Value) {
            self.to_client.send(Incoming::Text(message.to_string())).await.unwrap();
        }

        async fn welcomes(&mut self) {
            let hello = self.heard().await;
            assert_eq!(hello["type"], "hello");
            self.say(json!({
                "type": "welcome", "request_id": hello["request_id"], "protocol_version": 1, "host_service_version": "0.30.0",
                "herdr": {"version": "0.9.5", "protocol": 1, "capabilities": []}, "read_only": false, "host_id": "studio"
            }))
            .await;
        }
    }

    fn computer() -> (Client, mpsc::UnboundedReceiver<Far>, oneshot::Sender<String>) {
        let (lines, dialed) = mpsc::unbounded_channel();
        let (answer, joining) = oneshot::channel();
        let computer = Computer {
            lines,
            joining: Mutex::new(Some(joining)),
        };
        (Client::with_connector(Arc::new(computer)), dialed, answer)
    }

    async fn connected() -> (Arc<Connection>, mpsc::UnboundedReceiver<Far>, Far) {
        let (client, mut dialed, _) = computer();
        let connecting = tokio::spawn(async move { client.connect(&Credentials::direct(Place::ThisComputer, TOKEN.to_owned())).await });
        let mut host = dialed.recv().await.unwrap();
        host.welcomes().await;
        (Arc::new(connecting.await.unwrap().unwrap()), dialed, host)
    }

    /// 要使用者先登入的主機;登入要這麼久,之後說裝置已經移除。
    struct WantsSignIn(Duration);

    impl Connector for WantsSignIn {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            Box::pin(async { panic!("不該經中繼") })
        }

        fn open(&self, _: Place, _: String, deadline: Deadline, _: TrafficCounter) -> BoxFuture<'_, Result<Wire<String>, Error>> {
            Box::pin(async move {
                deadline.waits_for_sign_in();
                sleep(self.0).await;
                deadline.starts_over();
                Err(Error::DeviceRevoked)
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn connecting_and_revoking_leave_time_for_a_sign_in() {
        let credentials = Credentials::direct(Place::ThisComputer, TOKEN.to_owned());
        for (minutes, connected, revoked) in [
            (5, Error::DeviceRevoked, Ok(())),
            (20, Error::TailscaleSignInTimedOut, Err(Error::TailscaleSignInTimedOut)),
        ] {
            let client = Client::with_connector(Arc::new(WantsSignIn(Duration::from_secs(minutes * 60))));
            assert_eq!(client.connect(&credentials).await.err(), Some(connected));
            assert_eq!(client.revoke(&credentials).await, revoked);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeats_keep_the_connection_and_silence_makes_a_new_one() {
        let (connection, mut dialed, host) = connected().await;
        assert_eq!(connection.host_id().as_deref(), Some("studio"));
        for _ in 0..20 {
            sleep(HEARTBEAT).await;
            host.to_client.send(Incoming::Ping).await.unwrap();
        }
        assert!(dialed.try_recv().is_err(), "還有心跳就不重連");

        let last_heard = Instant::now();
        let mut again = timeout(Duration::from_secs(900), dialed.recv()).await.unwrap().unwrap();
        assert_eq!(again.at - last_heard, crate::resume::HOST_SILENCE);
        again.welcomes().await;
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_drop_reads_are_asked_again_but_writes_are_not() {
        let (connection, mut dialed, mut host) = connected().await;
        let reading = connection.clone();
        let read = tokio::spawn(async move { reading.chats().await });
        assert_eq!(host.heard().await["type"], "agents.list");
        let writing = connection.clone();
        let write = tokio::spawn(async move {
            writing
                .host
                .request(|request_id| {
                    purrdr_protocol::ClientMessage::TabClose(TabClose {
                        request_id,
                        tab_id: "t".to_owned(),
                    })
                })
                .await
        });
        assert_eq!(host.heard().await["type"], "tab.close");
        drop(host);

        let mut again = dialed.recv().await.unwrap();
        again.welcomes().await;
        assert_eq!(write.await.unwrap().err(), Some(Error::OutcomeUnknown), "可能做過的寫入不重送");
        let asked = again.heard().await;
        assert_eq!(asked["type"], "agents.list");
        again
            .say(json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": []}))
            .await;
        assert_eq!(read.await.unwrap().unwrap().len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_removed_device_is_not_connected_again() {
        let (connection, mut dialed, host) = connected().await;
        host.to_client.send(Incoming::Closed(Some(4401))).await.unwrap();
        assert_eq!(connection.chats().await.err(), Some(Error::DeviceRevoked));
        sleep(Duration::from_secs(600)).await;
        assert!(dialed.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn joining_that_is_let_go_leaves_no_device_behind() {
        for answered_first in [false, true] {
            let (client, mut dialed, answer) = computer();
            let mut joining = Box::pin(client.join_this_computer("Laptop"));
            assert!(timeout(Duration::from_millis(1), &mut joining).await.is_err());
            if answered_first {
                answer.send(TOKEN.to_owned()).unwrap();
                sleep(Duration::from_millis(1)).await;
                drop(joining);
            } else {
                drop(joining);
                answer.send(TOKEN.to_owned()).unwrap();
            }

            let mut host = timeout(Duration::from_secs(900), dialed.recv()).await.unwrap().unwrap();
            host.welcomes().await;
            assert_eq!(host.heard().await["type"], "device.revoke_self", "{answered_first}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn joining_reports_why_it_failed_and_gives_credentials_when_it_works() {
        let (client, mut dialed, answer) = computer();
        answer.send(TOKEN.to_owned()).unwrap();
        let joined = client.join_this_computer("Laptop").await.unwrap();
        assert_eq!(joined.device_token(), TOKEN);
        sleep(Duration::from_secs(60)).await;
        assert!(dialed.try_recv().is_err(), "收下的憑證不會被撤銷");

        let (client, _dialed, answer) = computer();
        drop(answer);
        assert_eq!(client.join_this_computer("Laptop").await.err(), Some(Error::HostBusy));
    }
}
