//! 聊天列表、其他來源的聊天列表與 Workspace 列表上每個對話的最後一句。與列表分開讀,讀得慢或讀不到都不影響列表。

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use purrdr_protocol::{ClientMessage, ConversationPreview, ConversationPreviews, ServerMessage, TranscriptPreviewChange, TranscriptPreviewEntry};
use tokio::time::{Instant, sleep_until};

use crate::capability::Capability;
use crate::chats::{ChatStatus, LastMessage, printable};
use crate::conversation::{ConversationId, Located, locate};
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};

/// 工作中的聊天隔多久再讀一次;剛停下來的也在這時補讀一次,停下來的當下最後一句可能還沒寫完。
const REFRESH: Duration = Duration::from_secs(30);
/// 同時請主機定位幾個對話。
const LOCATING: usize = 4;
/// 其他來源的對話連續幾次讀不到之後,等到有變化才再讀。
const MISSES: u32 = 3;
/// 等其他來源的上限:主機自己最多等工具 20 秒,才把讀得到的先給,要等得比它久。
const SOURCE_TIMEOUT: Duration = Duration::from_secs(30);

/// 列表上一個有 Agent 的 Pane,或其他來源的一段聊天。一份 [`Previews`] 只放其中一種:主機不收混在一起的請求。
pub(crate) struct Talk<'a> {
    pub(crate) pane: &'a str,
    pub(crate) status: ChatStatus,
    pub(crate) conversation: Option<&'a ConversationId>,
}

/// 每筆聊天(以 Pane 或其他來源的識別分)最後一句的現況。
#[derive(Default)]
pub(crate) struct Previews {
    known: BTreeMap<String, Known>,
    /// 下一次就要讀的。
    due: BTreeSet<String>,
    /// 到 `refresh_at` 再讀的。
    later: BTreeSet<String>,
    refresh_at: Option<Instant>,
    reading: Option<Pin<Box<dyn Future<Output = Reading> + Send>>>,
}

struct Known {
    conversation: ConversationId,
    status: ChatStatus,
    /// 主機上的對話;只在主機還記得這條連線時有效。
    place: Option<Located>,
    /// 上次讀到哪裡;主機產生的,原樣帶回。
    version: Option<String>,
    message: Option<LastMessage>,
    /// 上一次讀取時主機沒有回答的原因。
    failed: Option<Error>,
    /// 連續幾次沒讀到。
    misses: u32,
}

struct Wanted {
    pane: String,
    conversation: ConversationId,
    place: Option<Located>,
    version: Option<String>,
}

/// 一次讀取的結果。
struct Reading {
    /// 主機回答了的;讀不到最後一句的是空的。
    answered: Vec<(Wanted, Option<ConversationPreview>)>,
    /// 主機忙或連線有問題,沒有回答的。
    unanswered: Vec<(Wanted, Error)>,
}

impl Previews {
    /// 主機可能不記得這條連線了:路徑要重新定位,每一個都再讀一次。已經知道的最後一句留著。
    /// 主機可能剛更新過,之前沒有判斷機密的不帶版本,整句重讀才拿得到判斷。
    pub(crate) fn start_over(&mut self) {
        for known in self.known.values_mut() {
            known.place = None;
            known.misses = 0;
            if known.message.as_ref().is_some_and(|message| message.may_contain_secret.is_none()) {
                known.version = None;
            }
        }
        self.reading = None;
        self.due = self.known.keys().cloned().collect();
    }

    /// 有事件提到的聊天:帶著已知的版本再核對一次。當下可能還沒寫完,之後再補讀一次。
    pub(crate) fn check(&mut self, pane: Option<&str>) {
        let Some((pane, known)) = pane.and_then(|pane| Some((pane, self.known.get_mut(pane)?))) else {
            return;
        };
        known.misses = 0;
        self.due.insert(pane.to_owned());
        self.later.insert(pane.to_owned());
        self.schedule();
    }

    /// 每一個都再核對一次。
    pub(crate) fn check_all(&mut self) {
        for known in self.known.values_mut() {
            known.misses = 0;
        }
        self.due = self.known.keys().cloned().collect();
    }

    /// 有變化但不確定只有哪幾個:到下一次定時再讀時都核對一次,不馬上每個都讀。
    pub(crate) fn check_all_later(&mut self) {
        self.later = self.known.keys().cloned().collect();
        self.schedule();
    }

    /// 該讀的都讀完了的結果;還沒讀完是 `None`。
    pub(crate) fn settled(&self, host: &Host) -> Option<Result<(), Error>> {
        if !host.greeting.supports(Capability::Conversations) {
            return Some(Ok(()));
        }
        (self.reading.is_none() && self.due.is_empty()).then(|| self.known.values().find_map(|known| known.failed).map_or(Ok(()), Err))
    }

    /// 依最新的列表決定要讀哪些。
    pub(crate) fn notice(&mut self, talks: &[Talk<'_>]) {
        self.known.retain(|pane, known| {
            let talk = talks.iter().find(|talk| talk.pane == pane);
            talk.is_some_and(|talk| talk.conversation == Some(&known.conversation))
        });
        for talk in talks {
            let Some(conversation) = talk.conversation else { continue };
            let pane = talk.pane;
            let before = self.known.get_mut(pane).map(|known| std::mem::replace(&mut known.status, talk.status));
            if before == Some(talk.status) {
                continue;
            }
            self.known.entry(pane.to_owned()).or_insert_with(|| Known {
                conversation: conversation.clone(),
                status: talk.status,
                place: None,
                version: None,
                message: None,
                failed: None,
                misses: 0,
            });
            self.due.insert(pane.to_owned());
            if before.is_some() || talk.status == ChatStatus::Working {
                self.later.insert(pane.to_owned());
            }
        }
        self.due.retain(|pane| self.known.contains_key(pane));
        self.later.retain(|pane| self.known.contains_key(pane));
        self.schedule();
    }

    /// 這個 Pane 的對話已經知道的最後一句。
    pub(crate) fn message(&self, pane: &str) -> Option<LastMessage> {
        self.known.get(pane)?.message.clone()
    }

    /// 等到讀完一次。隨時可以打斷,下次接著做。
    pub(crate) async fn progress(&mut self, host: &Host) {
        if !host.greeting.supports(Capability::Conversations) {
            return std::future::pending().await;
        }
        loop {
            if self.reading.is_none() && !self.due.is_empty() {
                self.reading = Some(Box::pin(read(host.clone(), self.wanted())));
            }
            match (&mut self.reading, self.refresh_at) {
                (Some(reading), _) => {
                    let reading = reading.await;
                    self.reading = None;
                    self.take(reading);
                    return;
                }
                (None, Some(at)) => {
                    sleep_until(at).await;
                    self.refresh_at = None;
                    self.due = std::mem::take(&mut self.later);
                    let working = self.known.iter().filter(|(_, known)| known.status == ChatStatus::Working);
                    self.later = working.map(|(pane, _)| pane.clone()).collect();
                    self.schedule();
                }
                (None, None) => std::future::pending().await,
            }
        }
    }

    fn schedule(&mut self) {
        if !self.later.is_empty() && self.refresh_at.is_none() {
            self.refresh_at = Some(Instant::now() + REFRESH);
        }
    }

    fn wanted(&mut self) -> Vec<Wanted> {
        let due = std::mem::take(&mut self.due);
        due.into_iter()
            .filter_map(|pane| {
                let known = self.known.get(&pane)?;
                Some(Wanted {
                    conversation: known.conversation.clone(),
                    place: known.place.clone(),
                    version: known.version.clone(),
                    pane,
                })
            })
            .collect()
    }

    fn take(&mut self, reading: Reading) {
        for (asked, preview) in reading.answered {
            if let Some(known) = self.still(&asked) {
                known.failed = None;
                // 讀不到時檔案可能換了地方。
                known.place = preview.as_ref().and(asked.place);
                if let Some(preview) = preview {
                    known.misses = 0;
                    known.update(&preview);
                } else if known.conversation.is_reference() {
                    known.forget();
                    known.misses += 1;
                    if known.misses < MISSES {
                        self.later.insert(asked.pane);
                    }
                }
            }
        }
        for (asked, error) in reading.unanswered {
            if let Some(known) = self.still(&asked) {
                known.failed = Some(error);
                known.place = None;
                known.forget();
                self.later.insert(asked.pane);
            }
        }
        self.schedule();
    }

    /// 問的那個對話還在的話,它的現況。
    fn still(&mut self, asked: &Wanted) -> Option<&mut Known> {
        self.known.get_mut(&asked.pane).filter(|known| known.conversation == asked.conversation)
    }
}

impl Known {
    /// 這次讀不到:其他來源的不留著舊的一句,工具可能已經不在了。
    fn forget(&mut self) {
        if self.conversation.is_reference() {
            self.message = None;
            self.version = None;
        }
    }

    fn update(&mut self, preview: &ConversationPreview) {
        self.version = Some(preview.version.clone());
        let message = match (&preview.text, preview.change) {
            (Some(text), _) => Some(LastMessage {
                text: printable(text),
                sent_at: preview.date.clone(),
                from_user: preview.is_from_user.unwrap_or_default(),
                may_contain_secret: preview.may_contain_secret,
            }),
            (None, TranscriptPreviewChange::Whole) => None,
            // 只看了附加的部分,裡面沒有新的話。
            (None, _) => return,
        };
        self.message = message;
    }
}

async fn read(host: Host, wanted: Vec<Wanted>) -> Reading {
    let located: Vec<(Wanted, Result<Located, Error>)> = stream::iter(wanted)
        .map(|wanted| {
            let host = &host;
            async move {
                let place = match &wanted.place {
                    Some(place) => Ok(place.clone()),
                    None => locate(host, &wanted.conversation).await,
                };
                (wanted, place)
            }
        })
        .buffer_unordered(LOCATING)
        .collect()
        .await;
    let (mut asked, mut answered, mut unanswered) = (Vec::new(), Vec::new(), Vec::new());
    for (mut wanted, place) in located {
        match place {
            Ok(place) => {
                wanted.place = Some(place);
                asked.push(wanted);
            }
            Err(Error::ConversationUnavailable) => answered.push((wanted, None)),
            Err(error) => unanswered.push((wanted, error)),
        }
    }
    if !asked.is_empty() {
        match ask(&host, &asked).await {
            Ok(previews) => answered.extend(asked.into_iter().map(|wanted| {
                let preview = previews.iter().find(|preview| preview.key == wanted.pane).cloned();
                (wanted, preview)
            })),
            Err(error) => unanswered.extend(asked.into_iter().map(|wanted| (wanted, error))),
        }
    }
    Reading { answered, unanswered }
}

async fn ask(host: &Host, asked: &[Wanted]) -> Result<Vec<ConversationPreview>, Error> {
    let entries = asked
        .iter()
        .map(|wanted| TranscriptPreviewEntry {
            key: wanted.pane.clone(),
            path: wanted.place.as_ref().and_then(Located::path),
            conversation: wanted.place.as_ref().and_then(Located::reference),
            known_version: wanted.version.clone(),
        })
        .collect();
    let limit = if asked.iter().any(|wanted| wanted.conversation.is_reference()) {
        SOURCE_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    };
    let read = |request_id| ClientMessage::ConversationPreviews(ConversationPreviews { request_id, entries });
    match host.ask(limit, &Arc::default(), read).await? {
        ServerMessage::ConversationPreviewsResult(result) => Ok(result.previews),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}
