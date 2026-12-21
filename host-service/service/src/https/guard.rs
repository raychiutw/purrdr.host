//! TLS 對外監聽的連線防護(ADR-0036):hello 時限、連線名額、依來源 IP 的限速。

use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::Sleep;

use crate::rate_limit::{AttemptLimiterConfig, PerSourceLimiter};

/// 這條連線送過有效的 `hello`(或配對請求)了。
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

/// 未驗證入口(配對、配對狀態)各自依來源 IP 分桶的限流器。
pub(crate) struct SourceLimiters {
    pub(crate) pair: PerSourceLimiter,
    pub(crate) pair_status: PerSourceLimiter,
}

impl SourceLimiters {
    pub(crate) fn new(config: AttemptLimiterConfig) -> Self {
        SourceLimiters {
            pair: PerSourceLimiter::new(config),
            pair_status: PerSourceLimiter::new(config),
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

/// 握手完成的連線:持有連線名額,`hello` 時限到了還沒送出有效請求就讓讀取失敗(連線隨之關閉)。
pub(crate) struct GuardedStream<S> {
    inner: S,
    deadline: Option<Pin<Box<Sleep>>>,
    hello: HelloProof,
    _slot: OwnedSemaphorePermit,
}

impl<S> GuardedStream<S> {
    pub(crate) fn new(inner: S, slot: OwnedSemaphorePermit, hello_timeout: Duration, hello: HelloProof) -> Self {
        GuardedStream {
            inner,
            deadline: Some(Box::pin(tokio::time::sleep(hello_timeout))),
            hello,
            _slot: slot,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for GuardedStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.hello.is_marked() {
            this.deadline = None;
        }
        if let Some(deadline) = this.deadline.as_mut()
            && deadline.as_mut().poll(context).is_ready()
        {
            if !this.hello.is_marked() {
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "no valid hello before the deadline")));
            }
            this.deadline = None;
        }
        Pin::new(&mut this.inner).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for GuardedStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}
