//! 會移動的期限:平常就是一般的時限,等使用者在瀏覽器登入時放寬,登入完重新開始算,放棄時馬上結束。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::error::Error;

/// 等使用者登入的上限。
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// 複製出來的是同一個期限。
#[derive(Clone)]
pub struct Deadline {
    span: Duration,
    due: Arc<watch::Sender<Due>>,
    /// 有沒有人在等,可以請他登入。
    is_attended: bool,
}

#[derive(Clone, Copy)]
struct Due {
    at: Instant,
    /// 到了的話,原因是什麼。
    reason: Error,
}

impl Deadline {
    pub(crate) fn after(span: Duration) -> Self {
        let due = Due {
            at: Instant::now() + span,
            reason: Error::ConnectionFailed,
        };
        Deadline {
            span,
            due: Arc::new(watch::Sender::new(due)),
            is_attended: true,
        }
    }

    /// 在背景收拾用的:使用者已經走了,不請他登入。
    pub(crate) fn unattended(span: Duration) -> Self {
        Deadline {
            is_attended: false,
            ..Deadline::after(span)
        }
    }

    pub(crate) fn is_attended(&self) -> bool {
        self.is_attended
    }

    /// 等使用者登入;已經在等就不再延長。
    pub(crate) fn waits_for_sign_in(&self) {
        self.due.send_modify(|due| {
            if due.reason != Error::TailscaleSignInTimedOut {
                *due = Due {
                    at: Instant::now() + SIGN_IN_TIMEOUT,
                    reason: Error::TailscaleSignInTimedOut,
                };
            }
        });
    }

    pub(crate) fn starts_over(&self) {
        self.due.send_replace(Due {
            at: Instant::now() + self.span,
            reason: Error::ConnectionFailed,
        });
    }

    pub(crate) fn ends(&self, reason: Error) {
        self.due.send_replace(Due { at: Instant::now(), reason });
    }

    /// 期限到了就放掉 `work`,回那時的原因;單純逾時是 [`Error::ConnectionFailed`]。
    pub(crate) async fn limit<T>(&self, work: impl Future<Output = T>) -> Result<T, Error> {
        let mut changes = self.due.subscribe();
        let mut work = std::pin::pin!(work);
        loop {
            let due = *changes.borrow_and_update();
            tokio::select! {
                biased;
                done = &mut work => return Ok(done),
                _ = changes.changed() => {}
                () = sleep_until(due.at) => return Err(due.reason),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    const SPAN: Duration = Duration::from_secs(30);

    #[tokio::test(start_paused = true)]
    async fn waiting_for_a_sign_in_has_its_own_limit_and_then_the_usual_one_starts_over() {
        let began = Instant::now();
        assert_eq!(Deadline::after(SPAN).limit(pending::<()>()).await, Err(Error::ConnectionFailed));
        assert_eq!(began.elapsed().as_secs(), 30);

        let deadline = Deadline::after(SPAN);
        let began = Instant::now();
        let asked_twice = async {
            deadline.waits_for_sign_in();
            tokio::time::sleep(Duration::from_secs(60)).await;
            deadline.waits_for_sign_in();
            pending::<()>().await;
        };
        assert_eq!(deadline.limit(asked_twice).await, Err(Error::TailscaleSignInTimedOut));
        assert_eq!(began.elapsed().as_secs(), 600);

        let deadline = Deadline::after(SPAN);
        let began = Instant::now();
        let signed_in = async {
            deadline.waits_for_sign_in();
            tokio::time::sleep(Duration::from_secs(300)).await;
            deadline.starts_over();
            pending::<()>().await;
        };
        assert_eq!(deadline.limit(signed_in).await, Err(Error::ConnectionFailed));
        assert_eq!(began.elapsed().as_secs(), 330);
    }
}
