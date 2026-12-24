//! TLS 對外監聽的連線防護(ADR-0036):hello 時限、連線名額、依來源 IP 的限速。

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_util::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, watch};

use crate::rate_limit::{AttemptLimiterConfig, FailureBudget, FailureBudgetConfig, PerSourceLimiter, source_bucket};

/// 這條連線以有效的裝置權杖完成了 WebSocket `hello`;未驗證的請求(配對、配對狀態、撤銷)不算。
#[derive(Clone, Default)]
pub(crate) struct HelloProof(Arc<AtomicBool>);

impl HelloProof {
    pub(crate) fn mark(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn is_marked(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// 未驗證入口(配對、配對狀態)各自依來源 IP 分桶的限流器,加上不分來源的錯誤配對碼額度。
pub(crate) struct SourceLimiters {
    pub(crate) pair: PerSourceLimiter,
    pub(crate) pair_status: PerSourceLimiter,
    pub(crate) pairing_failures: FailureBudget,
}

impl SourceLimiters {
    pub(crate) fn new(config: AttemptLimiterConfig, pairing_failures: FailureBudgetConfig) -> Self {
        SourceLimiters {
            pair: PerSourceLimiter::new(config),
            pair_status: PerSourceLimiter::new(config),
            pairing_failures: FailureBudget::new(pairing_failures),
        }
    }
}

/// 一條 TLS 連線的來源與防護狀態(axum 的 `ConnectInfo`)。
#[derive(Clone)]
pub(crate) struct PeerInfo {
    pub(crate) source_ip: IpAddr,
    pub(crate) hello: HelloProof,
    pub(crate) limiters: Arc<SourceLimiters>,
}

impl std::fmt::Debug for PeerInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PeerInfo").field("source_ip", &self.source_ip).finish_non_exhaustive()
    }
}

/// 依來源(IPv6 以 /64 計)的同時連線數。
pub(crate) struct SourceConnections {
    max_per_source: usize,
    counts: Mutex<HashMap<IpAddr, usize>>,
}

impl SourceConnections {
    pub(crate) fn new(max_per_source: usize) -> Arc<Self> {
        Arc::new(SourceConnections {
            max_per_source,
            counts: Mutex::default(),
        })
    }

    /// 佔一個這個來源的名額;已達上限回 None。
    pub(crate) fn try_acquire(self: &Arc<Self>, source: IpAddr) -> Option<SourceSlot> {
        let key = source_bucket(source);
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(key).or_default();
        if *count >= self.max_per_source {
            return None;
        }
        *count += 1;
        Some(SourceSlot {
            connections: self.clone(),
            key,
        })
    }
}

/// 一個來源的連線名額;drop 時還回。
pub(crate) struct SourceSlot {
    connections: Arc<SourceConnections>,
    key: IpAddr,
}

impl Drop for SourceSlot {
    fn drop(&mut self) {
        let mut counts = self.connections.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

/// 一條連線佔的名額(全域與來源各一);連線結束時一起還回。
pub(crate) struct ConnectionSlot {
    pub(crate) _global: OwnedSemaphorePermit,
    pub(crate) _source: SourceSlot,
}

/// `hello` 時限的狀態;到期的 future 不能再 poll,所以另外記下。
enum HelloDeadline {
    Waiting(BoxFuture<'static, ()>),
    Passed,
    /// 已證明 `hello`,不再有時限。
    Lifted,
}

/// 握手完成的連線:`hello` 時限(從接受 TCP 起算)到了還沒證明就讓讀寫失敗;監聽停止(`rotate`、`off`)時也是。
pub(crate) struct GuardedStream<S> {
    inner: S,
    deadline: HelloDeadline,
    hello: HelloProof,
    /// 監聽停止時完成;`None` 是已經停止(完成的 future 不能再 poll)。
    listener_running: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    _slot: ConnectionSlot,
}

impl<S> GuardedStream<S> {
    pub(crate) fn new(inner: S, slot: ConnectionSlot, hello_deadline: BoxFuture<'static, ()>, hello: HelloProof, mut stop: watch::Receiver<()>) -> Self {
        GuardedStream {
            inner,
            deadline: HelloDeadline::Waiting(hello_deadline),
            hello,
            // 監聽那端只會 drop 發送端,`changed` 隨之回錯誤。
            listener_running: Some(Box::pin(async move { while stop.changed().await.is_ok() {} })),
            _slot: slot,
        }
    }

    /// 這條連線該關了就回錯誤(同時註冊喚醒,閒置的連線也會被叫醒)。
    fn refusal(&mut self, context: &mut Context<'_>) -> Option<io::Error> {
        if self.listener_running.as_mut().is_none_or(|running| running.as_mut().poll(context).is_ready()) {
            self.listener_running = None;
            return Some(io::Error::new(io::ErrorKind::ConnectionAborted, "the TLS listener stopped"));
        }
        if self.hello.is_marked() {
            self.deadline = HelloDeadline::Lifted;
        }
        if let HelloDeadline::Waiting(deadline) = &mut self.deadline
            && deadline.as_mut().poll(context).is_ready()
        {
            self.deadline = HelloDeadline::Passed;
        }
        if matches!(self.deadline, HelloDeadline::Passed) {
            return Some(io::Error::new(io::ErrorKind::TimedOut, "no valid hello before the deadline"));
        }
        None
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for GuardedStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if let Some(error) = self.refusal(context) {
            return Poll::Ready(Err(error));
        }
        Pin::new(&mut self.inner).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for GuardedStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        if let Some(error) = self.refusal(context) {
            return Poll::Ready(Err(error));
        }
        Pin::new(&mut self.inner).poll_write(context, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Semaphore;

    use super::*;

    #[tokio::test]
    async fn a_stopped_listener_keeps_refusing_reads_and_writes() {
        let (stopper, stop) = watch::channel(());
        let slot = ConnectionSlot {
            _global: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
            _source: SourceConnections::new(1).try_acquire(IpAddr::from([203, 0, 113, 5])).unwrap(),
        };
        let (_other_end, inner) = tokio::io::duplex(64);
        let mut stream = GuardedStream::new(inner, slot, Box::pin(std::future::pending()), HelloProof::default(), stop);
        drop(stopper);

        for _ in 0..2 {
            assert_eq!(stream.read_u8().await.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
            assert_eq!(stream.write_u8(1).await.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        }
    }
}
