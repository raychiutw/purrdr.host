//! 聊天列表上每個對話的最後一句。與列表分開讀,讀得慢或讀不到都不影響列表。

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use purrdr_protocol::{ClientMessage, ConversationPreview, ConversationPreviews, ServerMessage, TranscriptPreviewChange, TranscriptPreviewEntry};
use tokio::time::{Instant, sleep_until};

use crate::capability::Capability;
use crate::chats::{Chat, ChatStatus, LastMessage, printable};
use crate::conversation::{self, ConversationId, Located};
use crate::error::Error;
use crate::host::Host;

/// 工作中的聊天隔多久再讀一次;剛停下來的也在這時補讀一次,停下來的當下最後一句可能還沒寫完。
const REFRESH: Duration = Duration::from_secs(30);
/// 同時請主機定位幾個對話。
const LOCATING: usize = 4;

/// 每筆聊天(以 Pane 分)最後一句的現況。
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
    /// 主機上的對話紀錄;只在主機還記得這條連線時有效。
    path: Option<String>,
    /// 上次讀到哪裡;主機產生的,原樣帶回。
    version: Option<String>,
    message: Option<LastMessage>,
}

struct Wanted {
    pane: String,
    conversation: ConversationId,
    path: Option<String>,
    version: Option<String>,
}

/// 一次讀取的結果。
struct Reading {
    /// 定位得到的;`path` 都有值。
    asked: Vec<Wanted>,
    previews: Result<Vec<ConversationPreview>, Error>,
    /// 主機忙或連線有問題,沒辦法定位的。
    unanswered: Vec<Wanted>,
}

impl Previews {
    /// 主機可能不記得這條連線了:路徑要重新定位,每一個都再讀一次。已經知道的最後一句留著。
    /// 主機可能剛更新過,之前沒有判斷機密的不帶版本,整句重讀才拿得到判斷。
    pub(crate) fn start_over(&mut self) {
        for known in self.known.values_mut() {
            known.path = None;
            if known.message.as_ref().is_some_and(|message| message.may_contain_secret.is_none()) {
                known.version = None;
            }
        }
        self.reading = None;
        self.due = self.known.keys().cloned().collect();
    }

    /// 依最新的列表決定要讀哪些。
    pub(crate) fn notice(&mut self, chats: &[Chat]) {
        self.known.retain(|pane, known| {
            let chat = chats.iter().find(|chat| chat.id.0 == *pane);
            chat.is_some_and(|chat| chat.conversation.as_ref() == Some(&known.conversation))
        });
        for chat in chats {
            let Some(conversation) = &chat.conversation else { continue };
            let pane = &chat.id.0;
            let before = self.known.get_mut(pane).map(|known| std::mem::replace(&mut known.status, chat.status));
            if before == Some(chat.status) {
                continue;
            }
            self.known.entry(pane.clone()).or_insert_with(|| Known {
                conversation: conversation.clone(),
                status: chat.status,
                path: None,
                version: None,
                message: None,
            });
            self.due.insert(pane.clone());
            if before.is_some() || chat.status == ChatStatus::Working {
                self.later.insert(pane.clone());
            }
        }
        self.due.retain(|pane| self.known.contains_key(pane));
        self.later.retain(|pane| self.known.contains_key(pane));
        self.schedule();
    }

    /// 把知道的最後一句放進列表。
    pub(crate) fn fill(&self, chats: &mut [Chat]) {
        for chat in chats {
            chat.last_message = self.known.get(&chat.id.0).and_then(|known| known.message.clone());
        }
    }

    /// 等到有最後一句變了。隨時可以打斷,下次接著做。
    pub(crate) async fn changed(&mut self, host: &Host) {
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
                    if self.take(reading) {
                        return;
                    }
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
                    path: known.path.clone(),
                    version: known.version.clone(),
                    pane,
                })
            })
            .collect()
    }

    /// 收下結果;回有沒有哪一句變了。
    fn take(&mut self, reading: Reading) -> bool {
        let mut retry: Vec<Wanted> = reading.unanswered;
        let mut changed = false;
        match reading.previews {
            Ok(previews) => {
                for asked in reading.asked {
                    let Some(known) = self.known.get_mut(&asked.pane).filter(|known| known.conversation == asked.conversation) else {
                        continue;
                    };
                    let preview = previews.iter().find(|preview| preview.key == asked.pane);
                    // 讀不到的不在結果裡;檔案可能換了地方。
                    known.path = preview.and(asked.path);
                    if let Some(preview) = preview {
                        changed |= known.update(preview);
                    }
                }
            }
            Err(_) => {
                for asked in &reading.asked {
                    if let Some(known) = self.known.get_mut(&asked.pane) {
                        known.path = None;
                    }
                }
                retry.extend(reading.asked);
            }
        }
        let known = &self.known;
        self.later
            .extend(retry.into_iter().map(|wanted| wanted.pane).filter(|pane| known.contains_key(pane)));
        self.schedule();
        changed
    }
}

impl Known {
    fn update(&mut self, preview: &ConversationPreview) -> bool {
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
            (None, _) => return false,
        };
        let changed = self.message != message;
        self.message = message;
        changed
    }
}

async fn read(host: Host, wanted: Vec<Wanted>) -> Reading {
    let located: Vec<(Wanted, Result<String, Error>)> = stream::iter(wanted)
        .map(|wanted| {
            let host = &host;
            async move {
                let path = match &wanted.path {
                    Some(path) => Ok(path.clone()),
                    None => match conversation::locate(host, &wanted.conversation).await {
                        Ok(Located::Path(path)) => Ok(path),
                        Ok(Located::Reference(_)) => Err(Error::ConversationUnavailable),
                        Err(error) => Err(error),
                    },
                };
                (wanted, path)
            }
        })
        .buffer_unordered(LOCATING)
        .collect()
        .await;
    let (mut asked, mut unanswered) = (Vec::new(), Vec::new());
    for (mut wanted, path) in located {
        match path {
            Ok(path) => {
                wanted.path = Some(path);
                asked.push(wanted);
            }
            Err(Error::ConversationUnavailable) => {}
            Err(_) => unanswered.push(wanted),
        }
    }
    let previews = if asked.is_empty() { Ok(Vec::new()) } else { ask(&host, &asked).await };
    Reading { asked, previews, unanswered }
}

async fn ask(host: &Host, asked: &[Wanted]) -> Result<Vec<ConversationPreview>, Error> {
    let entries = asked
        .iter()
        .map(|wanted| TranscriptPreviewEntry {
            key: wanted.pane.clone(),
            path: wanted.path.clone(),
            conversation: None,
            known_version: wanted.version.clone(),
        })
        .collect();
    match host
        .request(|request_id| ClientMessage::ConversationPreviews(ConversationPreviews { request_id, entries }))
        .await?
    {
        ServerMessage::ConversationPreviewsResult(result) => Ok(result.previews),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}
