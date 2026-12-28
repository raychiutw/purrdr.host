//! 遠端的登入 shell 可能先印歡迎文字,主機服務的回答跟在後面。

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, ReadBuf};

const ANSWER_START: &[u8] = b"HTTP/1.";
/// 歡迎文字的上限;超過還沒有回答就當成讀不到。
const GREETING_LIMIT: usize = 64 << 10;

/// 丟掉 HTTP 回答之前的內容,之後原樣讀。
pub(crate) struct AfterGreeting<R> {
    output: R,
    held: Vec<u8>,
    answered: bool,
}

impl<R> AfterGreeting<R> {
    pub(crate) fn new(output: R) -> Self {
        AfterGreeting {
            output,
            held: Vec::new(),
            answered: false,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for AfterGreeting<R> {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while !this.answered {
            let mut chunk = [0; 4096];
            let mut chunk = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.output).poll_read(context, &mut chunk))?;
            if chunk.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
            this.held.extend_from_slice(chunk.filled());
            if let Some(start) = this.held.windows(ANSWER_START.len()).position(|window| window == ANSWER_START) {
                this.held.drain(..start);
                this.answered = true;
            } else if this.held.len() > GREETING_LIMIT {
                return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
            }
        }
        if this.held.is_empty() {
            return Pin::new(&mut this.output).poll_read(context, buffer);
        }
        let length = this.held.len().min(buffer.remaining());
        buffer.put_slice(&this.held[..length]);
        this.held.drain(..length);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn only_what_comes_before_the_answer_is_dropped() {
        let output = (&b"Welcome! HT"[..]).chain(&b"TP/1.1 101 ok\r\n\r\n"[..]).chain(&b"HTTP/1. again"[..]);
        let mut read = String::new();
        AfterGreeting::new(output).read_to_string(&mut read).await.unwrap();
        assert_eq!(read, "HTTP/1.1 101 ok\r\n\r\nHTTP/1. again");
    }

    #[tokio::test]
    async fn endless_greetings_are_given_up_on() {
        let mut read = Vec::new();
        assert!(AfterGreeting::new(tokio::io::repeat(b'x')).read_to_end(&mut read).await.is_err());
    }
}
