//! 對主機送請求與開訂閱的把手,給連線上的各個操作用;拿著它不會讓連線活著。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use purrdr_protocol::{ClientMessage, ErrorCode, ErrorMessage, ServerMessage};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::capability::{Capability, Greeting};
use crate::error::Error;
use crate::status::Trouble;

/// 一個請求等回應的上限,包括途中重新連線。
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// 一個訂閱最多積著多少沒處理的推送;超過就當成斷了,重新同步。
const PUSHES: usize = 256;
/// 使用者還沒取走的更新最多幾筆;滿了就等。
const UPDATES: usize = 16;
/// 還沒送出、不等回應的訊息最多幾則。
pub(crate) const TELLS: usize = 256;
/// 主機一條連線最多同時收幾個放進資料夾的上傳。
pub(crate) const FOLDER_UPLOADS: usize = 8;
/// 主機一條連線最多同時準備幾個要取代同名的資料夾。
pub(crate) const FOLDER_REPLACEMENTS: usize = 8;
const RETRY: Duration = Duration::from_secs(1);
const RETRY_LIMIT: Duration = Duration::from_secs(30);

/// 主機可能做過、但沒拿到回應時怎麼辦。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    /// 沒有副作用,重新送。
    Read,
    /// 帶識別碼:重送時主機不會再做一次。
    Repeatable,
    /// 不可重送,以 [`Error::OutcomeUnknown`] 結束。
    Once,
}

impl Effect {
    fn of(message: &ClientMessage) -> Self {
        match message {
            ClientMessage::AgentPrompt(prompt) if prompt.idempotency_key.is_some() => Effect::Repeatable,
            ClientMessage::AgentStart(start) if start.idempotency_key.is_some() => Effect::Repeatable,
            message if message.is_write() => Effect::Once,
            _ => Effect::Read,
        }
    }
}

pub(crate) struct Request {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) effect: Effect,
    /// 開始送給主機了:主機可能已經收到。
    pub(crate) attempted: Arc<AtomicBool>,
    /// 最後一則是回應,前面是主機分段送的內容。
    pub(crate) reply: oneshot::Sender<Result<Vec<String>, Error>>,
    pub(crate) stream: Option<Subscription>,
}

/// 主機推送的收件處;編號就是開它的請求的編號。
#[derive(Clone)]
pub(crate) struct Subscription {
    pub(crate) pushes: mpsc::Sender<ServerMessage>,
    /// 不要了時送給主機的訊息;協定沒有這種訊息的訂閱是空的,之後送來的不理會。
    pub(crate) close: Option<String>,
}

/// 給一個訂閱、不等回應的訊息;主機不記得那個訂閱時就不送了。
pub(crate) struct Tell {
    pub(crate) stream: u64,
    pub(crate) text: String,
}

/// 主機推送的一串訊息;放掉就請主機停止。主機不記得它、或來不及處理時結束。
pub(crate) struct Stream {
    id: u64,
    pushes: mpsc::Receiver<ServerMessage>,
    leaving: mpsc::UnboundedSender<u64>,
}

impl Stream {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) async fn next(&mut self) -> Option<ServerMessage> {
        self.pushes.recv().await
    }

    /// 已經送到的下一則;不等。
    pub(crate) fn ready(&mut self) -> Option<ServerMessage> {
        self.pushes.try_recv().ok()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.leaving.send(self.id);
    }
}

#[derive(Clone)]
pub(crate) struct Host {
    pub(crate) requests: mpsc::WeakSender<Request>,
    pub(crate) leaving: mpsc::UnboundedSender<u64>,
    pub(crate) tells: mpsc::Sender<Tell>,
    pub(crate) next_id: Arc<AtomicU64>,
    pub(crate) trouble: Trouble,
    /// 收到過主機的東西幾次,包括 ping。
    pub(crate) heard: Arc<AtomicU64>,
    pub(crate) greeting: Greeting,
    /// 同時上傳到資料夾的名額;主機一條連線最多收 [`FOLDER_UPLOADS`] 個。
    pub(crate) uploads: Arc<Semaphore>,
    pub(crate) replacements: Arc<Semaphore>,
}

impl Host {
    /// 沒有這項功能就回錯誤,什麼都不用送。
    pub(crate) fn require(&self, capability: Capability) -> Result<(), Error> {
        if self.greeting.supports(capability) { Ok(()) } else { Err(Error::HostTooOld) }
    }

    /// 唯讀裝置就回錯誤,什麼都不用送。
    pub(crate) fn may_write(&self) -> Result<(), Error> {
        if self.greeting.is_read_only() { Err(Error::ReadOnly) } else { Ok(()) }
    }

    /// 等到 `due`;連線先不在了就不等了。
    pub(crate) async fn until(&self, due: Instant) {
        tokio::select! {
            () = sleep_until(due) => {}
            () = self.leaving.closed() => {}
        }
    }

    /// 連線放掉了,或再也連不上。
    fn is_gone(&self) -> bool {
        self.requests.upgrade().is_none_or(|requests| requests.is_closed())
    }

    /// 等到連線不在了。
    pub(crate) async fn gone(&self) {
        self.leaving.closed().await;
    }

    pub(crate) async fn request(&self, message: impl FnOnce(String) -> ClientMessage) -> Result<ServerMessage, Error> {
        self.ask(REQUEST_TIMEOUT, &Arc::default(), message).await
    }

    /// 主機有這項功能才送的讀取;主機以錯誤回應時就是那個原因。功能有而主機仍說訊息不合格時是 `rejected`。
    pub(crate) async fn read(&self, capability: Capability, rejected: Error, message: impl FnOnce(String) -> ClientMessage) -> Result<ServerMessage, Error> {
        self.read_within(REQUEST_TIMEOUT, capability, rejected, message).await
    }

    /// 同 [`Host::read`],給主機自己就要花一段時間的讀取。
    pub(crate) async fn read_within(
        &self,
        limit: Duration,
        capability: Capability,
        rejected: Error,
        message: impl FnOnce(String) -> ClientMessage,
    ) -> Result<ServerMessage, Error> {
        self.require(capability)?;
        match self.ask(limit, &Arc::default(), message).await? {
            ServerMessage::ErrorMessage(error) if error.code == ErrorCode::InvalidMessage => Err(rejected),
            ServerMessage::ErrorMessage(error) => Err(Error::reason(&error)),
            reply => Ok(reply),
        }
    }

    /// 會改變主機的請求:唯讀裝置與沒有這項功能的主機都不送。herdr 不能用時,主機說確定沒送到就回原因,可能送到或主機沒說就是結果不明。功能有而主機仍說訊息不合格時是 `rejected`。
    pub(crate) async fn change(
        &self,
        capability: Capability,
        limit: Duration,
        rejected: Error,
        message: impl FnOnce(String) -> ClientMessage,
    ) -> Result<ServerMessage, Error> {
        self.try_change(capability, limit, rejected, message).await.map_err(|(reason, _)| reason)
    }

    /// 同 [`Host::change`],失敗時連同主機的回答。
    pub(crate) async fn try_change(
        &self,
        capability: Capability,
        limit: Duration,
        rejected: Error,
        message: impl FnOnce(String) -> ClientMessage,
    ) -> Result<ServerMessage, (Error, Option<Box<ErrorMessage>>)> {
        let unsent = |reason| (reason, None);
        self.may_write().map_err(unsent)?;
        self.require(capability).map_err(unsent)?;
        match self.ask(limit, &Arc::default(), message).await.map_err(unsent)? {
            ServerMessage::ErrorMessage(error) => {
                let reason = Error::of_change(&error, |error| match error.code {
                    ErrorCode::InvalidMessage => Error::told(error.reason).unwrap_or(rejected),
                    ErrorCode::HerdrUnavailable => Error::OutcomeUnknown,
                    _ if Error::leaves_doubt(error) => Error::OutcomeUnknown,
                    _ => Error::reason(error),
                });
                Err((reason, Some(Box::new(error))))
            }
            reply => Ok(reply),
        }
    }

    /// 開始送給主機之後 `attempted` 就是真的。
    pub(crate) async fn ask(
        &self,
        limit: Duration,
        attempted: &Arc<AtomicBool>,
        message: impl FnOnce(String) -> ClientMessage,
    ) -> Result<ServerMessage, Error> {
        last(self.exchange(self.take_id(), limit, attempted, None, message).await?)
    }

    /// 主機分段回應的請求;最後一則是回應,前面是各段。
    pub(crate) async fn gather(&self, message: impl FnOnce(String) -> ClientMessage) -> Result<Vec<ServerMessage>, Error> {
        self.exchange(self.take_id(), REQUEST_TIMEOUT, &Arc::default(), None, message).await
    }

    /// 送給一個訂閱,不等回應也不重送;排不進去時一則都不送。
    pub(crate) fn tell(&self, stream: u64, messages: &[ClientMessage]) -> Result<(), Error> {
        let texts: Result<Vec<String>, _> = messages.iter().map(serde_json::to_string).collect();
        let texts = texts.map_err(|_| Error::ConnectionFailed)?;
        let places = self
            .tells
            .try_reserve_many(texts.len())
            .map_err(|_| self.trouble.get().unwrap_or(Error::HostBusy))?;
        for (place, text) in places.zip(texts) {
            place.send(Tell { stream, text });
        }
        Ok(())
    }

    /// 開一個訂閱,回主機的回應與之後的推送。`open` 與 `close` 收到請求編號與訂閱編號。
    pub(crate) async fn open<C: Into<Option<ClientMessage>>>(
        &self,
        open: impl FnOnce(String, String) -> ClientMessage,
        close: impl FnOnce(String, String) -> C,
    ) -> Result<(ServerMessage, Stream), Error> {
        let (replies, stream) = self.open_in_parts(open, close).await?;
        Ok((last(replies)?, stream))
    }

    /// 同 [`Host::open`],給主機分段回應的;前面是各段,最後一則是回應。
    pub(crate) async fn open_in_parts<C: Into<Option<ClientMessage>>>(
        &self,
        open: impl FnOnce(String, String) -> ClientMessage,
        close: impl FnOnce(String, String) -> C,
    ) -> Result<(Vec<ServerMessage>, Stream), Error> {
        let id = self.take_id();
        let close: Option<ClientMessage> = close(self.take_id().to_string(), id.to_string()).into();
        let close = close
            .map(|close| serde_json::to_string(&close))
            .transpose()
            .map_err(|_| Error::ConnectionFailed)?;
        let (sender, pushes) = mpsc::channel(PUSHES);
        let stream = Stream {
            id,
            pushes,
            leaving: self.leaving.clone(),
        };
        let subscription = Subscription { pushes: sender, close };
        let message = |request_id: String| open(request_id.clone(), request_id);
        let replies = self.exchange(id, REQUEST_TIMEOUT, &Arc::default(), Some(subscription), message).await?;
        Ok((replies, stream))
    }

    fn take_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn exchange(
        &self,
        id: u64,
        limit: Duration,
        attempted: &Arc<AtomicBool>,
        stream: Option<Subscription>,
        message: impl FnOnce(String) -> ClientMessage,
    ) -> Result<Vec<ServerMessage>, Error> {
        let message = message(id.to_string());
        let effect = Effect::of(&message);
        let text = serde_json::to_string(&message).map_err(|_| Error::ConnectionFailed)?;
        let (reply, answer) = oneshot::channel();
        let request = Request {
            id,
            text,
            effect,
            attempted: attempted.clone(),
            reply,
            stream,
        };
        let exchange = async {
            self.requests.upgrade()?.send(request).await.ok()?;
            answer.await.ok()
        };
        let writes = effect != Effect::Read;
        match timeout(limit, exchange).await.ok().flatten() {
            Some(answer) => {
                let answer: Result<_, _> = answer?.iter().map(|text| serde_json::from_str(text)).collect();
                answer.map_err(|_| if writes { Error::OutcomeUnknown } else { Error::ConnectionFailed })
            }
            None if writes && attempted.load(Ordering::Relaxed) => Err(Error::OutcomeUnknown),
            None => Err(self.trouble.get().unwrap_or(Error::ConnectionFailed)),
        }
    }
}

fn last(mut answer: Vec<ServerMessage>) -> Result<ServerMessage, Error> {
    answer.pop().ok_or(Error::ConnectionFailed)
}

/// 一項持續更新的內容送給使用者的出口。
pub(crate) struct Outlet<T> {
    updates: mpsc::Sender<Result<T, Error>>,
    told: Option<Error>,
}

impl<T> Outlet<T> {
    pub(crate) async fn publish(&mut self, update: T) {
        self.told = None;
        let _ = self.updates.send(Ok(update)).await;
    }

    /// 上一次說的是錯誤。
    pub(crate) fn is_in_trouble(&self) -> bool {
        self.told.is_some()
    }

    /// 同一個原因連續發生只說一次。
    pub(crate) async fn trouble(&mut self, error: Error) {
        if self.told != Some(error) {
            self.told = Some(error);
            let _ = self.updates.send(Err(error)).await;
        }
    }
}

/// 要持續跟著主機的一項內容。
pub(crate) trait Follow: Send + 'static {
    type Update: Send + 'static;

    /// 從頭同步並跟著,直到主機那一端的訂閱沒了(回 `Ok`,要重新同步)或出錯(說明原因,過一會兒再試)。
    fn follow(&mut self, host: &Host, outlet: &mut Outlet<Self::Update>) -> impl Future<Output = Result<(), Error>> + Send;

    /// 等著重試時,有人要求現在就試。
    fn hurried(&mut self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}

/// 在背景跟著主機,放掉就停止。
pub(crate) struct Feed<T> {
    updates: mpsc::Receiver<Result<T, Error>>,
    keeping: JoinHandle<()>,
}

impl<T: Send + 'static> Feed<T> {
    pub(crate) fn start(host: Host, following: impl Follow<Update = T>) -> Self {
        let (sender, updates) = mpsc::channel(UPDATES);
        Feed {
            updates,
            keeping: tokio::spawn(keep_up(host, Outlet { updates: sender, told: None }, following)),
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Result<T, Error>> {
        self.updates.recv().await
    }
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        self.keeping.abort();
    }
}

/// 連續第幾次(從零算起)重試之前等多久。
pub(crate) fn backoff(retries: u32) -> Duration {
    (RETRY * (1 << retries.min(5))).min(RETRY_LIMIT)
}

/// 重新同步直到連線不在了。
async fn keep_up<F: Follow>(host: Host, mut outlet: Outlet<F::Update>, mut following: F) {
    let mut retries = 0;
    loop {
        let started = Instant::now();
        let result = following.follow(&host, &mut outlet).await;
        if host.is_gone() {
            if let Some(reason) = host.trouble.get() {
                outlet.trouble(reason).await;
            }
            return;
        }
        if started.elapsed() >= RETRY_LIMIT {
            retries = 0;
        }
        let failed = result.is_err();
        if let Err(error) = result {
            outlet.trouble(error).await;
        }
        if failed || retries > 0 {
            tokio::select! {
                () = sleep(backoff(retries)) => {}
                () = following.hurried() => continue,
                () = host.leaving.closed() => {}
            }
        }
        retries += 1;
    }
}
