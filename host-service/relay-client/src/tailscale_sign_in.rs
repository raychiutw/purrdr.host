//! Tailscale SSH 要使用者先在瀏覽器登入時:從 `ssh` 印出的橫幅讀出登入頁,交給使用端,登入完自動繼續(ADR-0045)。

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::sleep;

use crate::deadline::Deadline;
use crate::error::Error;
use crate::ssh_destination::SshDestination;

const SIGN_IN_PAGE: &str = "https://login.tailscale.com/a/";
const SIGN_IN_CODE_LIMIT: usize = 128;
const SIGNED_IN: &str = "Authentication checked with Tailscale SSH";
/// 橫幅的一行最長看到這裡;更長的不看。
const LINE_LIMIT: usize = 4 << 10;
/// 橫幅的最後一行可能沒有換行;停這麼久沒有下文就當成說完了。
const LINE_PAUSE: Duration = Duration::from_millis(300);

/// 等著使用者處理的 Tailscale 登入;由 [`SshSettings::with_tailscale_sign_ins`](crate::SshSettings::with_tailscale_sign_ins) 取得。放掉它就等於不處理,等著的會取消。
#[derive(Debug)]
pub struct TailscaleSignIns(mpsc::UnboundedReceiver<TailscaleSignIn>);

impl TailscaleSignIns {
    /// 下一個還等著登入的;已經結束的跳過。用同一份設定的 client 都放掉之後是空的。可以被取消。
    pub async fn next(&mut self) -> Option<TailscaleSignIn> {
        loop {
            let sign_in = self.0.recv().await?;
            if !sign_in.is_over() {
                return Some(sign_in);
            }
        }
    }
}

/// 主機的 Tailscale SSH 要使用者在瀏覽器登入才讓這次 SSH 繼續。登入完成後自動繼續,不必重新呼叫。期限是 10 分鐘,同一次連線又要求登入時不延長,而且最多三次。
///
/// 不要自動打開登入頁:先顯示是哪一台主機要求的([`destination`](Self::destination)),使用者按下才打開。任何使用者已信任的 SSH 主機都能要求登入,
/// 被入侵的主機可能藉此騙使用者把別人的裝置加進自己的 tailnet。
///
/// 放掉它就取消那次操作,以 [`Error::TailscaleSignInRequired`] 結束,所以登入完成之前要留著。
pub struct TailscaleSignIn {
    destination: SshDestination,
    url: String,
    waiting: watch::Receiver<()>,
}

/// 登入頁的網址能讓打開的人代為登入,不印出來。
impl std::fmt::Debug for TailscaleSignIn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("TailscaleSignIn").finish_non_exhaustive()
    }
}

impl TailscaleSignIn {
    /// 要求登入的那次操作要連的主機;打開登入頁之前一定要讓使用者看到。
    pub fn destination(&self) -> &SshDestination {
        &self.destination
    }

    /// 登入頁,一定在 `https://login.tailscale.com`。使用者按下才打開,不要寫進記錄。
    pub fn url(&self) -> &str {
        &self.url
    }

    /// 等到不必再登入:登入好了,或那次操作結束了。結果由原本的操作回報。可以被取消。
    pub async fn over(&self) {
        let _ = self.waiting.clone().changed().await;
    }

    fn is_over(&self) -> bool {
        self.waiting.has_changed().is_err()
    }
}

/// 登入要交給誰;複製出來的是同一個。
#[derive(Debug, Clone)]
pub(crate) struct Prompts(mpsc::UnboundedSender<TailscaleSignIn>);

impl PartialEq for Prompts {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

impl Eq for Prompts {}

pub(crate) fn prompts() -> (Prompts, TailscaleSignIns) {
    let (prompts, waiting) = mpsc::unbounded_channel();
    (Prompts(prompts), TailscaleSignIns(waiting))
}

/// 要求加入的人還在不在等。
#[derive(Clone)]
pub struct Caller(watch::Receiver<()>);

impl Caller {
    /// 放掉交出的那一端就是不等了。
    pub(crate) fn present() -> (watch::Sender<()>, Self) {
        let (present, caller) = watch::channel(());
        (present, Caller(caller))
    }

    async fn left(&mut self) {
        let _ = self.0.changed().await;
    }
}

/// 一次 `ssh` 要登入時問誰;沒有人可以問就直接結束。
pub(crate) struct Asking {
    pub(crate) destination: SshDestination,
    pub(crate) prompts: Option<Prompts>,
    pub(crate) caller: Option<Caller>,
}

/// 橫幅說了什麼。`asked_to_sign_in` 是要求登入之後,沒有說登入好了。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    pub(crate) asked_to_sign_in: bool,
    pub(crate) rejection: Option<Rejection>,
}

/// Tailscale 在橫幅裡說為什麼不讓登入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// 這個帳號或存取規則不允許。
    NotAllowed,
    /// 它自己的錯誤。
    Broken,
}

/// 讀完 `ssh` 的標準錯誤輸出;`logged_in` 之後是遠端程式的,只讀掉不看。
pub(crate) async fn listen(asking: Asking, deadline: Deadline, errors: impl AsyncRead + Unpin, logged_in: oneshot::Receiver<()>) -> Heard {
    let listener = Listener {
        asking,
        deadline,
        waiting: None,
        heard: Heard::default(),
    };
    listener.run(errors, logged_in).await
}

struct Listener {
    asking: Asking,
    deadline: Deadline,
    waiting: Option<Waiting>,
    heard: Heard,
}

/// 交給使用端、還等著登入的那一頁;放掉就是不必再登入。
struct Waiting {
    url: String,
    over: watch::Sender<()>,
}

impl Listener {
    async fn run(mut self, mut errors: impl AsyncRead + Unpin, mut logged_in: oneshot::Receiver<()>) -> Heard {
        let mut line = Vec::new();
        let mut chunk = [0; 1024];
        loop {
            let read = tokio::select! {
                biased;
                _ = &mut logged_in => {
                    self.stops_waiting();
                    let _ = tokio::io::copy(&mut errors, &mut tokio::io::sink()).await;
                    return self.heard;
                }
                () = given_up(&self.waiting, &mut self.asking.caller) => {
                    self.waiting = None;
                    self.asking.prompts = None;
                    self.deadline.ends(Error::TailscaleSignInRequired);
                    continue;
                }
                read = errors.read(&mut chunk) => read.unwrap_or(0),
                () = sleep(LINE_PAUSE), if !line.is_empty() => {
                    self.hear(&std::mem::take(&mut line));
                    continue;
                }
            };
            if read == 0 {
                self.hear(&line);
                self.stops_waiting();
                return self.heard;
            }
            for byte in &chunk[..read] {
                if *byte == b'\n' {
                    self.hear(&std::mem::take(&mut line));
                } else if line.len() < LINE_LIMIT {
                    line.push(*byte);
                }
            }
        }
    }

    fn hear(&mut self, line: &[u8]) {
        if line.len() >= LINE_LIMIT {
            return;
        }
        let line = String::from_utf8_lossy(line);
        if let Some(url) = sign_in_page(&line) {
            self.heard.asked_to_sign_in = true;
            self.ask(url);
        } else if line.contains(SIGNED_IN) {
            self.heard.asked_to_sign_in = false;
            self.stops_waiting();
        } else if let Some(rejection) = rejection(&line) {
            self.heard.rejection = Some(rejection);
        }
    }

    fn ask(&mut self, url: &str) {
        if self.waiting.as_ref().is_some_and(|waiting| waiting.url == url) {
            return;
        }
        let (over, waiting) = watch::channel(());
        let sign_in = TailscaleSignIn {
            destination: self.asking.destination.clone(),
            url: url.to_owned(),
            waiting,
        };
        let prompts = self.asking.prompts.as_ref().filter(|_| self.deadline.may_ask_to_sign_in());
        if prompts.is_some_and(|prompts| prompts.0.send(sign_in).is_ok()) {
            self.deadline.waits_for_sign_in();
            self.waiting = Some(Waiting { url: url.to_owned(), over });
        } else {
            self.deadline.ends(Error::TailscaleSignInRequired);
        }
    }

    /// 登入好了,或 `ssh` 結束了;之後照原本的時限。
    fn stops_waiting(&mut self) {
        if self.waiting.take().is_some() {
            self.deadline.starts_over();
        }
    }
}

/// 使用端放掉了登入,或要求的人不等了;沒有在等登入時一直不結束。
async fn given_up(waiting: &Option<Waiting>, caller: &mut Option<Caller>) {
    let Some(waiting) = waiting else {
        return std::future::pending().await;
    };
    let left = async {
        match caller {
            Some(caller) => caller.left().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = waiting.over.closed() => {}
        () = left => {}
    }
}

/// 這一行裡 Tailscale 登入頁的網址;其他網址都不算。
fn sign_in_page(line: &str) -> Option<&str> {
    let is_page = |word: &&str| {
        word.strip_prefix(SIGN_IN_PAGE).is_some_and(|code| {
            (1..=SIGN_IN_CODE_LIMIT).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
    };
    line.split_whitespace().find(is_page)
}

fn rejection(line: &str) -> Option<Rejection> {
    let message = line.trim().strip_prefix("tailscale: ")?;
    let not_allowed = ["access denied", "tailnet policy does not permit you to SSH", "failed to look up local user \""];
    let is_not_allowed = not_allowed.iter().any(|rejection| message.starts_with(rejection));
    Some(if is_not_allowed { Rejection::NotAllowed } else { Rejection::Broken })
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;
    use tokio::time::Instant;

    use super::*;

    const URL: &str = "https://login.tailscale.com/a/l1a2b3c4d5";
    const SPAN: Duration = Duration::from_secs(30);

    fn asking(prompts: Option<Prompts>) -> Asking {
        Asking {
            destination: SshDestination::parse("me@studio").unwrap(),
            prompts,
            caller: None,
        }
    }

    #[test]
    fn only_the_sign_in_page_of_tailscale_counts() {
        assert_eq!(sign_in_page(&format!("# To authenticate, visit: {URL}\r")), Some(URL));
        for line in [
            "Welcome to studio! See https://example.com/a/l1a2b3c4d5",
            "http://login.tailscale.com/a/l1a2b3c4d5",
            "https://login.tailscale.com.example.com/a/l1a2b3c4d5",
            "https://login.tailscale.com@example.com/a/l1a2b3c4d5",
            "https://login.tailscale.com:8443/a/l1a2b3c4d5",
            "https://me@login.tailscale.com/a/l1a2b3c4d5",
            "https://login.tailscale.com/a/",
            "https://login.tailscale.com/admin/machines",
            "https://login.tailscale.com/a/../admin",
            "https://login.tailscale.com/a/x?next=https://example.com",
            "javascript:https://login.tailscale.com/a/l1a2b3c4d5",
            "",
        ] {
            assert_eq!(sign_in_page(line), None, "{line}");
        }
        let long = format!("{SIGN_IN_PAGE}{}", "x".repeat(SIGN_IN_CODE_LIMIT + 1));
        assert_eq!(sign_in_page(&long), None);
    }

    #[test]
    fn a_rejection_is_told_from_tailscale_having_a_problem_of_its_own() {
        for line in [
            "tailscale: access denied",
            "tailscale: tailnet policy does not permit you to SSH to this node\r",
            "tailscale: tailnet policy does not permit you to SSH as user \"root\"",
            "tailscale: failed to look up local user \"me\"",
        ] {
            assert_eq!(rejection(line), Some(Rejection::NotAllowed), "{line}");
        }
        for line in [
            "tailscale: failed to fetch next SSH action",
            "tailscale: failed to look up local user's group IDs",
        ] {
            assert_eq!(rejection(line), Some(Rejection::Broken), "{line}");
        }
        for line in ["access denied", "# tailscale: access denied is what you may see"] {
            assert_eq!(rejection(line), None, "{line}");
        }
    }

    /// 網址後面沒有換行,而且分成兩段送到。
    #[tokio::test(start_paused = true)]
    async fn a_sign_in_that_never_happens_ends_after_its_own_limit_and_one_that_does_starts_the_usual_limit_over() {
        for signs_in in [false, true] {
            let (mut ssh, errors) = tokio::io::duplex(1024);
            let (prompts, mut sign_ins) = prompts();
            let (_logged_in, not_yet) = oneshot::channel();
            let deadline = Deadline::after(SPAN);
            let listening = tokio::spawn(listen(asking(Some(prompts)), deadline.clone(), errors, not_yet));
            let began = Instant::now();
            let (first, second) = URL.split_at(20);
            ssh.write_all(format!("# Tailscale SSH requires an additional check.\n# To authenticate, visit: {first}").as_bytes())
                .await
                .unwrap();
            ssh.write_all(second.as_bytes()).await.unwrap();

            let using = async {
                let sign_in = sign_ins.next().await.unwrap();
                assert_eq!((sign_in.url(), sign_in.destination().target()), (URL, "me@studio"));
                assert!(!format!("{sign_in:?} {sign_ins:?}").contains("l1a2b3c4d5"));
                sleep(Duration::from_secs(120)).await;
                if signs_in {
                    ssh.write_all(b"# Authentication checked with Tailscale SSH.\r\n").await.unwrap();
                }
                sign_in.over().await;
                assert!(signs_in);
                std::future::pending::<()>().await;
            };
            let (expected, seconds) = if signs_in {
                (Error::ConnectionFailed, 150)
            } else {
                (Error::TailscaleSignInTimedOut, 600)
            };
            assert_eq!(deadline.limit(using).await, Err(expected));
            assert_eq!(began.elapsed().as_secs(), seconds);
            listening.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_keeps_asking_for_a_sign_in_is_given_up() {
        let (mut ssh, errors) = tokio::io::duplex(4096);
        let (prompts, mut sign_ins) = prompts();
        let (_logged_in, not_yet) = oneshot::channel();
        let deadline = Deadline::after(SPAN);
        let listening = tokio::spawn(listen(asking(Some(prompts)), deadline.clone(), errors, not_yet));
        for round in 0..10 {
            ssh.write_all(format!("{URL}{round}\n# {SIGNED_IN}\n").as_bytes()).await.unwrap();
        }
        assert_eq!(deadline.limit(std::future::pending::<()>()).await, Err(Error::TailscaleSignInRequired));
        drop(ssh);
        listening.await.unwrap();
        let mut asked = 0;
        while sign_ins.0.recv().await.is_some() {
            asked += 1;
        }
        assert_eq!(asked, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn when_ssh_ends_while_waiting_the_usual_limit_is_back() {
        let (mut ssh, errors) = tokio::io::duplex(1024);
        let (prompts, mut sign_ins) = prompts();
        let (_logged_in, not_yet) = oneshot::channel();
        let deadline = Deadline::after(SPAN);
        let listening = tokio::spawn(listen(asking(Some(prompts)), deadline.clone(), errors, not_yet));
        let began = Instant::now();
        ssh.write_all(format!("{URL}\n").as_bytes()).await.unwrap();
        let using = async {
            let sign_in = sign_ins.next().await.unwrap();
            drop(ssh);
            sign_in.over().await;
            assert!(listening.await.unwrap().asked_to_sign_in);
            std::future::pending::<()>().await;
        };
        assert_eq!(deadline.limit(using).await, Err(Error::ConnectionFailed));
        assert_eq!(began.elapsed(), SPAN);
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_is_asked_to_sign_in_for_what_is_cleaned_up_in_the_background() {
        let (mut ssh, errors) = tokio::io::duplex(1024);
        let (prompts, mut sign_ins) = prompts();
        let (_logged_in, not_yet) = oneshot::channel();
        let deadline = Deadline::unattended(SPAN);
        ssh.write_all(format!("{URL}\n").as_bytes()).await.unwrap();
        let listening = tokio::spawn(listen(asking(Some(prompts)), deadline.clone(), errors, not_yet));
        assert_eq!(deadline.limit(std::future::pending::<()>()).await, Err(Error::TailscaleSignInRequired));
        drop(ssh);
        listening.await.unwrap();
        assert!(sign_ins.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_remote_program_says_after_logging_in_is_not_a_banner() {
        let (mut ssh, errors) = tokio::io::duplex(1024);
        let (prompts, mut sign_ins) = prompts();
        let (logged_in, is_logged_in) = oneshot::channel();
        logged_in.send(()).unwrap();
        let deadline = Deadline::after(SPAN);
        ssh.write_all(format!("{URL}\ntailscale: access denied\n").as_bytes()).await.unwrap();
        drop(ssh);

        assert_eq!(listen(asking(Some(prompts)), deadline, errors, is_logged_in).await, Heard::default());
        assert!(sign_ins.next().await.is_none());
    }
}
