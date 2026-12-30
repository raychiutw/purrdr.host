//! 會移動的期限:平常就是一般的時限,等使用者在瀏覽器登入時放寬,登入完重新開始算,放棄時馬上結束。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::error::Error;

/// 等使用者登入的上限,從第一次要求登入算起;再要求幾次都不延長。
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 一次操作最多請使用者登入幾次:經跳板機時每一台都可能要。
const SIGN_IN_LIMIT: u8 = 3;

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
    sign_ins: u8,
    /// 等登入最晚等到這裡;還沒要求過登入時是空的。
    sign_in_by: Option<Instant>,
}

impl Deadline {
    pub(crate) fn after(span: Duration) -> Self {
        let due = Due {
            at: Instant::now() + span,
            reason: Error::ConnectionFailed,
            sign_ins: 0,
            sign_in_by: None,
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

    /// 可不可以請使用者登入:有人在等,而且還沒請過太多次。
    pub(crate) fn may_ask_to_sign_in(&self) -> bool {
        self.is_attended && self.due.borrow().sign_ins < SIGN_IN_LIMIT
    }

    /// 請使用者登入了一次,等他登入。
    pub(crate) fn waits_for_sign_in(&self) {
        self.due.send_modify(|due| {
            due.sign_ins += 1;
            due.at = *due.sign_in_by.get_or_insert_with(|| Instant::now() + SIGN_IN_TIMEOUT);
            due.reason = Error::TailscaleSignInTimedOut;
        });
    }

    pub(crate) fn starts_over(&self) {
        self.is_due_at(Instant::now() + self.span, Error::ConnectionFailed);
    }

    pub(crate) fn ends(&self, reason: Error) {
        self.is_due_at(Instant::now(), reason);
    }

    fn is_due_at(&self, at: Instant, reason: Error) {
        self.due.send_modify(|due| (due.at, due.reason) = (at, reason));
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

    #[tokio::test(start_paused = true)]
    async fn asking_for_a_sign_in_again_and_again_does_not_wait_longer_and_ends() {
        let deadline = Deadline::after(SPAN);
        let began = Instant::now();
        let asked_again = async {
            deadline.waits_for_sign_in();
            tokio::time::sleep(Duration::from_secs(590)).await;
            deadline.starts_over();
            deadline.waits_for_sign_in();
            pending::<()>().await;
        };
        assert_eq!(deadline.limit(asked_again).await, Err(Error::TailscaleSignInTimedOut));
        assert_eq!(began.elapsed().as_secs(), 600);

        assert!(deadline.may_ask_to_sign_in());
        deadline.waits_for_sign_in();
        deadline.starts_over();
        assert!(!deadline.may_ask_to_sign_in());
        assert!(!Deadline::unattended(SPAN).may_ask_to_sign_in());
    }
}
