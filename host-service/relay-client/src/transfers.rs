//! 在這台電腦與主機允許的根目錄之間傳檔案與資料夾。內容分塊傳,不整個放進記憶體;放掉就取消。

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_protocol::{
    ClientMessage, FilesDownload, FilesDownloadResult, FolderReplaceFinish, FolderReplaceStart, FolderUploadChunk, FolderUploadStart, ServerMessage,
};
use tokio::runtime::Handle;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::sleep;

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::file_management::{self, BATCH_TIMEOUT, ItemOutcome, Placed, SameName, SameNameOutcome, entries, may_choose};
use crate::files::{CHUNK_BYTES, CHUNK_TIMEOUT};
use crate::folders::{child, is_absolute, name_of};
use crate::host::Host;
use crate::local_files::{self, NAMES, Partial, blocking, failed, is_name, numbered};

/// 直接連線時一個檔案最多幾 bytes。上傳到舊主機時更小,看 [`Connection::upload_limit`](crate::Connection::upload_limit)。
pub const DIRECT_TRANSFER_LIMIT: u64 = 200 << 20;
/// 經中繼時一個檔案最多幾 bytes。
pub const RELAY_TRANSFER_LIMIT: u64 = 50 << 20;
/// 經中繼時超過這麼多 bytes 的檔案要先問使用者。
pub const RELAY_CONFIRMATION: u64 = 10 << 20;

/// 主機還在收尾時,暫存的資料夾一時刪不掉。
const DISCARD_TRIES: u32 = 5;
const DISCARD_DELAY: Duration = Duration::from_millis(500);

/// 經中繼傳大檔案會用掉中繼的額度,使用者同意了沒有。直接連線時沒有差別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayQuota {
    /// 有檔案超過 [`RELAY_CONFIRMATION`] 時先不傳,回 [`Error::RelayQuotaUnconfirmed`]。
    Ask,
    /// 使用者看過說明,同意了。
    Confirmed,
}

/// 傳到哪裡了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct TransferProgress {
    /// 處理完幾 bytes,包括沒有傳成的。
    pub done: u64,
    /// 總共幾 bytes;資料夾是裡面要傳的檔案加起來。
    pub total: u64,
}

/// 傳完的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Transferred<P> {
    /// 目的那邊實際的完整路徑。
    pub path: P,
    /// 沒有遇到同名的時是空的。略過或沒有換上時,`path` 是原來就在那裡的。
    pub same_name: Option<SameNameOutcome>,
    /// 資料夾裡沒有傳的;一個檔案時是空的。
    pub skipped: Vec<Skipped>,
    /// 資料夾裡換了名稱的:兩邊的系統分大小寫的規則不同,在那邊和別的同名。
    pub renamed: Vec<RenamedInside>,
}

impl<P> Transferred<P> {
    fn one(path: P, same_name: Option<SameNameOutcome>) -> Self {
        Transferred {
            path,
            same_name,
            skipped: Vec::new(),
            renamed: Vec::new(),
        }
    }
}

/// 傳過去的資料夾裡換了名稱的一個項目。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RenamedInside {
    /// 原來的,寫法同 [`Skipped::path`]。
    pub path: String,
    /// 目的那邊實際的名稱。
    pub name: String,
}

/// 資料夾裡沒有傳的一個項目;是資料夾時,裡面的也都沒有傳。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Skipped {
    /// 從所傳的資料夾算起的路徑,以 `/` 分隔;一行,已去掉控制字元。
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// 是連結;不跟著它走。
    Link,
    Failed(Error),
}

/// 大小的規則;和手機 app 用同樣的數字。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rule {
    pub(crate) through_relay: bool,
    pub(crate) quota: RelayQuota,
    /// 主機自己收得比連線方式的上限少時,它的上限。
    pub(crate) host_limit: Option<u64>,
}

impl Rule {
    fn by_route(self) -> u64 {
        if self.through_relay { RELAY_TRANSFER_LIMIT } else { DIRECT_TRANSFER_LIMIT }
    }

    pub(crate) fn limit(self) -> u64 {
        self.host_limit.unwrap_or(u64::MAX).min(self.by_route())
    }

    fn check(self, size: u64) -> Result<(), Error> {
        if self.host_limit.is_some_and(|limit| size > limit) {
            return Err(Error::FileTooLarge { size: Some(size) });
        }
        if size > self.by_route() {
            return Err(Error::TransferTooLarge { size: Some(size) });
        }
        if self.through_relay && self.quota == RelayQuota::Ask && size > RELAY_CONFIRMATION {
            return Err(Error::RelayQuotaUnconfirmed);
        }
        Ok(())
    }
}

fn shown(parts: &[String]) -> String {
    printable(&parts.join("/"))
}

/// 要傳的一個項目,`S` 是來源的位置。上層一定排在前面。
struct Item<S> {
    source: S,
    /// 從所傳的資料夾算起。
    parts: Vec<String>,
    /// 資料夾是空的。
    size: Option<u64>,
}

struct Plan<S> {
    items: Vec<Item<S>>,
    skipped: Vec<Skipped>,
    renamed: Vec<RenamedInside>,
}

impl<S> Plan<S> {
    fn new() -> Self {
        Plan {
            items: Vec::new(),
            skipped: Vec::new(),
            renamed: Vec::new(),
        }
    }

    fn rename(&mut self, parts: &[String], name: &str) {
        self.renamed.push(RenamedInside {
            path: shown(parts),
            name: printable(name),
        });
    }

    /// 有沒傳成的;連結不算。
    fn is_missing_some(&self) -> bool {
        self.skipped.iter().any(|item| matches!(item.reason, SkipReason::Failed(_)))
    }

    fn finished(self, placed: Placed) -> Transferred<String> {
        self.landed(placed.path, placed.same_name)
    }

    fn not_replacing(self, folder: &str, name: &str) -> Transferred<String> {
        self.landed(child(folder, name), Some(SameNameOutcome::NotReplaced))
    }

    fn landed<P>(self, path: P, same_name: Option<SameNameOutcome>) -> Transferred<P> {
        Transferred {
            path,
            same_name,
            skipped: self.skipped,
            renamed: self.renamed,
        }
    }

    fn skip(&mut self, parts: &[String], reason: SkipReason) {
        self.skipped.push(Skipped { path: shown(parts), reason });
    }

    /// 太大的略過;要先問使用者的整個不傳。
    fn add_file(&mut self, rule: Rule, source: S, parts: Vec<String>, size: u64) -> Result<(), Error> {
        match rule.check(size) {
            Ok(()) => self.items.push(Item {
                source,
                parts,
                size: Some(size),
            }),
            Err(Error::RelayQuotaUnconfirmed) => return Err(Error::RelayQuotaUnconfirmed),
            Err(reason) => self.skip(&parts, SkipReason::Failed(reason)),
        }
        Ok(())
    }

    /// 是這一個項目自己的問題就記下來,其他的繼續;連線之類的問題就不用再試了。
    fn give_up_on(&mut self, parts: &[String], reason: Error) -> Result<(), Error> {
        let about_item = matches!(
            reason,
            Error::FileTooLarge { .. }
                | Error::TransferTooLarge { .. }
                | Error::InvalidName
                | Error::InvalidFolder
                | Error::FileAccessDenied
                | Error::FolderUnreadable
                | Error::OutsideAllowedRoots
                | Error::FileNotFound
                | Error::FolderNotFound
                | Error::FileChanged
                | Error::FileExists
                | Error::HostDiskFull
                | Error::FileInUse
                | Error::NotAFile
                | Error::NotAFolder
                | Error::LocalFile
                | Error::UploadFailed
                | Error::HostBusy
                | Error::OutcomeUnknown
        );
        if !about_item {
            return Err(reason);
        }
        self.skip(parts, SkipReason::Failed(reason));
        Ok(())
    }
}

/// 整次傳輸的進度;沒傳成的檔案也算處理完。
struct Meter<F> {
    done: u64,
    total: u64,
    told: u64,
    tell: F,
}

impl<F: FnMut(TransferProgress)> Meter<F> {
    fn new(total: u64, tell: F) -> Self {
        Meter { done: 0, total, told: 0, tell }
    }

    /// 現在這個檔案傳了多少。途中變大的檔案不讓進度倒退或超過總數。
    fn at(&mut self, sent: u64) {
        self.told = self.told.max(self.done + sent).min(self.total);
        (self.tell)(TransferProgress {
            done: self.told,
            total: self.total,
        });
    }

    fn finish(&mut self, size: u64) {
        self.at(size);
        self.done += size;
    }
}

pub(crate) async fn upload(
    host: &Host,
    from: &Path,
    folder: &str,
    rule: Rule,
    same_name: Option<SameName>,
    progress: impl FnMut(TransferProgress),
) -> Result<Transferred<String>, Error> {
    host.may_write()?;
    host.require(Capability::FolderUploads)?;
    may_choose(host, same_name)?;
    if !is_absolute(folder) {
        return Err(Error::InvalidFolder);
    }
    let name = from.file_name().and_then(|name| name.to_str()).ok_or(Error::InvalidName)?.to_owned();
    let source = from.to_owned();
    let about = blocking(move || fs::metadata(source).map_err(failed)).await?;
    if about.is_dir() {
        return upload_folder(host, from, folder, &name, rule, same_name, progress).await;
    }
    if !about.is_file() {
        return Err(Error::NotAFile);
    }
    rule.check(about.len())?;
    let mut meter = Meter::new(about.len(), progress);
    let placed = upload_file(host, from, folder, &name, about.len(), same_name, &mut meter).await?;
    Ok(Transferred::one(placed.path, placed.same_name))
}

async fn upload_folder(
    host: &Host,
    from: &Path,
    folder: &str,
    name: &str,
    rule: Rule,
    same_name: Option<SameName>,
    progress: impl FnMut(TransferProgress),
) -> Result<Transferred<String>, Error> {
    host.require(Capability::FileManagement)?;
    let source = from.to_owned();
    let mut plan = blocking(move || look_through(&source, rule)).await?;
    let mut meter = Meter::new(plan.items.iter().filter_map(|item| item.size).sum(), progress);
    let is_staged = host.require(Capability::WholeFolderUploads).is_ok();
    let place = match same_name {
        _ if is_staged => {
            let choice = match same_name {
                Some(SameName::Replace) if plan.is_missing_some() => SameName::Skip,
                choice => choice.unwrap_or(SameName::KeepBoth),
            };
            match start_replacing(host, folder, name, Some(choice)).await? {
                Some(waiting) => FolderPlace::Waiting(waiting),
                None if same_name == Some(SameName::Replace) => return Ok(plan.not_replacing(folder, name)),
                None => return Ok(Transferred::one(child(folder, name), Some(SameNameOutcome::Skipped))),
            }
        }
        None | Some(SameName::KeepBoth) => FolderPlace::Final(create_on_host(host, folder, name).await?),
        Some(choice) => match file_management::create_folder(host, folder, name).await {
            Ok(path) => FolderPlace::Final(Placed { path, same_name: None }),
            Err(Error::FileExists) if choice == SameName::Skip => {
                return Ok(Transferred::one(child(folder, name), Some(SameNameOutcome::Skipped)));
            }
            Err(Error::FileExists) if plan.is_missing_some() => return Ok(plan.not_replacing(folder, name)),
            Err(Error::FileExists) => match start_replacing(host, folder, name, None).await? {
                Some(waiting) => FolderPlace::Waiting(waiting),
                None => return Err(Error::UploadFailed),
            },
            Err(reason) => return Err(reason),
        },
    };
    let path = place.path().to_owned();
    let mut folders = HashMap::from([(Vec::new(), path.clone())]);
    for item in std::mem::take(&mut plan.items) {
        let Some((item_name, above)) = item.parts.split_last() else { continue };
        let into = folders.get(above);
        let result = match (into, item.size) {
            (None, size) => {
                meter.finish(size.unwrap_or_default());
                continue;
            }
            (Some(into), None) => create_on_host(host, into, item_name).await.inspect(|created| {
                folders.insert(item.parts.clone(), created.path.clone());
            }),
            (Some(into), Some(size)) => {
                let uploaded = upload_file(host, &item.source, into, item_name, size, None, &mut meter).await;
                meter.finish(size);
                uploaded
            }
        };
        match result {
            Ok(Placed { path, same_name: Some(_) }) => plan.rename(&item.parts, name_of(&path).unwrap_or_default()),
            Ok(_) => {}
            Err(reason) => {
                if is_staged && matches!(reason, Error::FileNotFound | Error::FolderNotFound) {
                    still_there(host, &path).await?;
                }
                plan.give_up_on(&item.parts, reason)?;
            }
        }
        if matches!(&place, FolderPlace::Waiting(waiting) if waiting.replaces) && plan.is_missing_some() {
            return Ok(plan.not_replacing(folder, name));
        }
    }
    let waiting = match place {
        FolderPlace::Final(placed) => return Ok(plan.finished(placed)),
        FolderPlace::Waiting(waiting) => waiting,
    };
    let is_partial_replacement = is_staged && same_name == Some(SameName::Replace) && plan.is_missing_some();
    let placed = waiting.put_in_place(is_partial_replacement.then_some(SameName::Skip)).await?;
    if is_partial_replacement && placed.same_name == Some(SameNameOutcome::Skipped) {
        return Ok(plan.landed(placed.path, Some(SameNameOutcome::NotReplaced)));
    }
    Ok(plan.finished(placed))
}

/// 暫存位置在連線中斷或主機重新啟動後就沒有了;那樣整個都沒有傳成,不是一個項目的問題。
async fn still_there(host: &Host, stage: &str) -> Result<(), Error> {
    match entries(host, stage, None).await {
        Err(Error::FileNotFound) => Err(Error::UploadFailed),
        _ => Ok(()),
    }
}

/// 上傳的資料夾在主機上的哪裡。
enum FolderPlace {
    /// 就在它自己的位置。
    Final(Placed),
    /// 傳完才放到正式的位置。
    Waiting(Replacing),
}

impl FolderPlace {
    fn path(&self) -> &str {
        match self {
            FolderPlace::Final(placed) => &placed.path,
            FolderPlace::Waiting(replacing) => &replacing.path,
        }
    }
}

/// 主機替上傳的資料夾準備的暫存位置;沒換上就放掉時請主機刪掉它。
struct Replacing {
    host: Host,
    path: String,
    /// 現在就有同名的,會取代它。
    replaces: bool,
    is_over: bool,
    place: Option<OwnedSemaphorePermit>,
}

impl Replacing {
    /// 暫存位置只屬於開始時的那條連線,換過連線主機就說沒有它。
    async fn put_in_place(mut self, instead: Option<SameName>) -> Result<Placed, Error> {
        self.is_over = true;
        let path = self.path.clone();
        let finish = |request_id| {
            ClientMessage::FolderReplaceFinish(FolderReplaceFinish {
                request_id,
                path,
                on_conflict: instead.map(SameName::asked),
            })
        };
        match self.host.change(Capability::SameNameChoices, BATCH_TIMEOUT, Error::UploadFailed, finish).await {
            Ok(ServerMessage::FolderReplaceFinishResult(finished)) => Ok(Placed {
                path: finished.path,
                same_name: SameNameOutcome::of(finished.conflict)?,
            }),
            Ok(_) | Err(Error::OutcomeUnknown) => Err(Error::OutcomeUnknown),
            Err(Error::FileNotFound) => Err(Error::UploadFailed),
            Err(reason) => Err(not_uploaded(reason)),
        }
    }
}

impl Drop for Replacing {
    fn drop(&mut self) {
        let Ok(runtime) = Handle::try_current() else { return };
        if self.is_over {
            return;
        }
        let (host, path, place) = (self.host.clone(), std::mem::take(&mut self.path), self.place.take());
        runtime.spawn(async move {
            for _ in 0..DISCARD_TRIES {
                match file_management::delete(&host, std::slice::from_ref(&path)).await.as_deref() {
                    Ok([ItemOutcome { result: Err(reason), .. }]) if *reason != Error::FileNotFound => sleep(DISCARD_DELAY).await,
                    _ => break,
                }
            }
            drop(place);
        });
    }
}

/// 沒有指定同名的怎麼處理時是取代。要略過而且已經有同名的是 `None`。
async fn start_replacing(host: &Host, folder: &str, name: &str, same_name: Option<SameName>) -> Result<Option<Replacing>, Error> {
    let (host, folder, name) = (host.clone(), folder.to_owned(), name.to_owned());
    let starting = tokio::spawn(async move {
        let place = host.replacements.clone().acquire_owned().await.ok();
        let start = |request_id| {
            ClientMessage::FolderReplaceStart(FolderReplaceStart {
                request_id,
                folder,
                name,
                on_conflict: same_name.map(SameName::asked),
            })
        };
        match host.change(Capability::SameNameChoices, CHUNK_TIMEOUT, Error::InvalidName, start).await {
            Ok(ServerMessage::FolderReplaceStartResult(started)) => {
                let there = SameNameOutcome::of(started.conflict).unwrap_or_default();
                Ok((there != Some(SameNameOutcome::Skipped)).then(|| Replacing {
                    host,
                    path: started.path,
                    replaces: same_name.is_none() || there == Some(SameNameOutcome::Replaced),
                    is_over: false,
                    place,
                }))
            }
            Ok(_) => Err(Error::UploadFailed),
            Err(reason) => Err(not_uploaded(reason)),
        }
    });
    starting.await.unwrap_or(Err(Error::UploadFailed))
}

/// 這台電腦上一個資料夾裡的全部;連結不跟著走。
fn look_through(folder: &Path, rule: Rule) -> Result<Plan<PathBuf>, Error> {
    let mut plan = Plan::new();
    let mut waiting = vec![(folder.to_owned(), Vec::new())];
    while let Some((folder, above)) = waiting.pop() {
        let inside = match fs::read_dir(&folder) {
            Ok(inside) => inside,
            Err(error) if above.is_empty() => return Err(failed(error)),
            Err(error) => {
                plan.skip(&above, SkipReason::Failed(failed(error)));
                continue;
            }
        };
        for entry in inside {
            let entry = entry.map_err(failed)?;
            let mut parts = above.clone();
            parts.push(entry.file_name().to_string_lossy().into_owned());
            let about = entry.file_type().and_then(|kind| Ok((kind, entry.metadata()?.len())));
            let is_text = entry.file_name().to_str().is_some();
            match about {
                Ok((kind, _)) if kind.is_symlink() => plan.skip(&parts, SkipReason::Link),
                Ok(_) if !is_text => plan.skip(&parts, SkipReason::Failed(Error::InvalidName)),
                Ok((kind, _)) if kind.is_dir() => {
                    waiting.push((entry.path(), parts.clone()));
                    plan.items.push(Item {
                        source: entry.path(),
                        parts,
                        size: None,
                    });
                }
                Ok((kind, size)) if kind.is_file() => plan.add_file(rule, entry.path(), parts, size)?,
                Ok(_) => plan.skip(&parts, SkipReason::Failed(Error::NotAFile)),
                Err(error) => plan.skip(&parts, SkipReason::Failed(failed(error))),
            }
        }
    }
    Ok(plan)
}

fn kept_both(is_renamed: bool) -> Option<SameNameOutcome> {
    is_renamed.then_some(SameNameOutcome::KeptBoth)
}

/// 在主機上建一個新的資料夾;同名的已經在時加上編號。
async fn create_on_host(host: &Host, folder: &str, name: &str) -> Result<Placed, Error> {
    for number in 0..NAMES {
        match file_management::create_folder(host, folder, &numbered(name, number)).await {
            Err(Error::FileExists) => {}
            created => {
                let same_name = kept_both(number > 0);
                return created.map(|path| Placed { path, same_name });
            }
        }
    }
    Err(Error::FileExists)
}

/// 主機收到一半的上傳;沒收完就放掉時請主機丟掉它,不佔著同時上傳的名額。
struct Unfinished {
    host: Host,
    upload_id: Option<String>,
    place: Option<OwnedSemaphorePermit>,
}

impl Unfinished {
    /// 等主機丟掉它:資料夾裡還有收到一半的,主機不會放到正式的位置。
    async fn discard(mut self) {
        if let Some(upload_id) = &self.upload_id {
            give_up(&self.host, upload_id).await;
        }
        self.upload_id = None;
    }
}

/// 位置對不上的一塊會讓主機丟掉整個上傳。
async fn give_up(host: &Host, upload_id: &str) {
    let _ = send_chunk(host, upload_id, i64::MAX, &[]).await;
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        let (Some(upload_id), Ok(runtime)) = (self.upload_id.take(), Handle::try_current()) else {
            return;
        };
        let (host, place) = (self.host.clone(), self.place.take());
        runtime.spawn(async move {
            give_up(&host, &upload_id).await;
            drop(place);
        });
    }
}

/// 要略過同名的而且已經有了是 `None`。
async fn start_upload(host: Host, folder: String, name: String, size: u64, same_name: Option<SameName>) -> Result<Option<Unfinished>, Error> {
    let place = host.uploads.clone().acquire_owned().await.ok();
    let start = |request_id| {
        ClientMessage::FolderUploadStart(FolderUploadStart {
            request_id,
            folder,
            name,
            size: size as i64,
            encoding: None,
            transfer_size: None,
            on_conflict: same_name.map(SameName::asked),
        })
    };
    match host.change(Capability::FolderUploads, CHUNK_TIMEOUT, Error::InvalidName, start).await {
        Ok(ServerMessage::FolderUploadStartResult(started)) => match SameNameOutcome::of(started.conflict) {
            Ok(None) => Ok(Some(Unfinished {
                host,
                upload_id: Some(started.upload_id),
                place,
            })),
            Ok(Some(SameNameOutcome::Skipped)) => Ok(None),
            _ => Err(Error::UploadFailed),
        },
        Ok(_) => Err(Error::UploadFailed),
        Err(reason) => Err(not_uploaded(reason)),
    }
}

/// 這台電腦上要上傳的一個檔案;傳到一半被改過就不算數。
struct Source {
    file: File,
    size: u64,
    modified: Option<SystemTime>,
}

impl Source {
    fn open(path: &Path, size: u64) -> Result<Self, Error> {
        let file = File::open(path).map_err(failed)?;
        let modified = file.metadata().map_err(failed)?.modified().ok();
        Source { file, size, modified }.unchanged()
    }

    fn unchanged(self) -> Result<Self, Error> {
        let now = self.file.metadata().map_err(failed)?;
        if (now.len(), now.modified().ok()) == (self.size, self.modified) {
            Ok(self)
        } else {
            Err(Error::FileChanged)
        }
    }

    fn read(mut self, length: usize) -> Result<(Self, Vec<u8>), Error> {
        let bytes = local_files::read(&mut self.file, length)?;
        Ok((self.unchanged()?, bytes))
    }
}

async fn upload_file(
    host: &Host,
    from: &Path,
    folder: &str,
    name: &str,
    size: u64,
    same_name: Option<SameName>,
    meter: &mut Meter<impl FnMut(TransferProgress)>,
) -> Result<Placed, Error> {
    let there = || Placed {
        path: child(folder, name),
        same_name: Some(SameNameOutcome::Skipped),
    };
    let source = from.to_owned();
    let mut source = blocking(move || Source::open(&source, size)).await?;
    let starting = tokio::spawn(start_upload(host.clone(), folder.to_owned(), name.to_owned(), size, same_name));
    let Some(mut unfinished) = starting.await.unwrap_or(Err(Error::UploadFailed))? else {
        return Ok(there());
    };
    let upload_id = unfinished.upload_id.clone().unwrap_or_default();
    let mut sent = 0;
    loop {
        let length = (size - sent).min(CHUNK_BYTES as u64);
        let (rest, chunk) = match blocking(move || source.read(length as usize)).await {
            Ok(read) => read,
            Err(reason) => {
                unfinished.discard().await;
                return Err(reason);
            }
        };
        source = rest;
        let is_last = sent + length == size;
        let received = send_chunk(host, &upload_id, sent as i64, &chunk).await;
        if !is_last {
            received.map_err(not_uploaded)?;
            sent += length;
            meter.at(sent);
            continue;
        }
        let stored = match received {
            Ok(ServerMessage::FolderUploadChunkResult(stored)) => stored,
            Ok(_) | Err(Error::OutcomeUnknown) => return Err(Error::OutcomeUnknown),
            Err(reason) => return Err(not_uploaded(reason)),
        };
        unfinished.upload_id = None;
        meter.at(size);
        let same_name = SameNameOutcome::of(stored.conflict)?.or(kept_both(stored.renamed == Some(true)));
        return match stored.path {
            Some(path) => Ok(Placed { path, same_name }),
            None if same_name == Some(SameNameOutcome::Skipped) => Ok(there()),
            None => Err(Error::OutcomeUnknown),
        };
    }
}

async fn send_chunk(host: &Host, upload_id: &str, offset: i64, bytes: &[u8]) -> Result<ServerMessage, Error> {
    let send = |request_id| {
        ClientMessage::FolderUploadChunk(FolderUploadChunk {
            request_id,
            upload_id: upload_id.to_owned(),
            offset,
            bytes: STANDARD.encode(bytes),
        })
    };
    host.change(Capability::FolderUploads, CHUNK_TIMEOUT, Error::UploadFailed, send).await
}

/// 還沒收完的上傳不會留下東西,所以結果不明也只是沒有傳成。
fn not_uploaded(reason: Error) -> Error {
    match reason {
        Error::OutcomeUnknown | Error::HostBusy => Error::UploadFailed,
        Error::FolderNotAllowed => Error::FileAccessDenied,
        reason => reason,
    }
}

pub(crate) async fn download(host: &Host, path: &str, into: &Path, rule: Rule, progress: impl FnMut(TransferProgress)) -> Result<Transferred<PathBuf>, Error> {
    host.require(Capability::FileManagement)?;
    let name = name_of(path).filter(|name| is_name(name)).ok_or(Error::InvalidName)?;
    let found = match read_chunk(host, path, 0, 1, None).await {
        Err(Error::NotAFile) => return download_folder(host, path, into, name, rule, progress).await,
        found => found?,
    };
    let mut meter = Meter::new(size_of(&found), progress);
    let (path, is_renamed) = download_file(host, path, Some(found), into, name, rule, &mut meter).await?;
    Ok(Transferred::one(path, kept_both(is_renamed)))
}

async fn download_folder(
    host: &Host,
    from: &str,
    into: &Path,
    name: &str,
    rule: Rule,
    progress: impl FnMut(TransferProgress),
) -> Result<Transferred<PathBuf>, Error> {
    let mut plan = look_through_host(host, from, rule).await?;
    let mut meter = Meter::new(plan.items.iter().filter_map(|item| item.size).sum(), progress);
    let create = |folder: &Path, name: &str| {
        let (folder, name) = (folder.to_owned(), name.to_owned());
        blocking(move || local_files::create_folder(&folder, &name))
    };
    let (path, is_renamed) = create(into, name).await?;
    let mut folders = HashMap::from([(Vec::new(), path.clone())]);
    for item in std::mem::take(&mut plan.items) {
        let Some((name, above)) = item.parts.split_last() else { continue };
        let result = match (folders.get(above), item.size) {
            (None, size) => {
                meter.finish(size.unwrap_or_default());
                continue;
            }
            (Some(into), None) => create(into, name).await.inspect(|(path, _)| {
                folders.insert(item.parts.clone(), path.clone());
            }),
            (Some(into), Some(size)) => {
                let downloaded = download_file(host, &item.source, None, into, name, rule, &mut meter).await;
                meter.finish(size);
                downloaded.map_err(|reason| if reason == Error::RelayQuotaUnconfirmed { Error::FileChanged } else { reason })
            }
        };
        match result {
            Ok((path, true)) => plan.rename(&item.parts, &path.file_name().unwrap_or_default().to_string_lossy()),
            Ok(_) => {}
            Err(reason) => plan.give_up_on(&item.parts, reason)?,
        }
    }
    Ok(plan.landed(path, kept_both(is_renamed)))
}

/// 主機上一個資料夾裡的全部。連結不跟著走;名稱不是單純的一個檔名的不要,不能讓主機決定寫到別的地方。
async fn look_through_host(host: &Host, folder: &str, rule: Rule) -> Result<Plan<String>, Error> {
    let mut plan = Plan::new();
    let mut waiting = vec![(folder.to_owned(), Vec::new())];
    while let Some((folder, above)) = waiting.pop() {
        let mut cursor = None;
        loop {
            let (inside, next) = match entries(host, &folder, cursor).await {
                Ok(page) => page,
                Err(reason) if above.is_empty() => return Err(reason),
                Err(reason) => {
                    plan.give_up_on(&above, reason)?;
                    break;
                }
            };
            for entry in inside {
                let mut parts = above.clone();
                parts.push(entry.name.clone());
                let source = child(&folder, &entry.name);
                if entry.is_symlink == Some(true) {
                    plan.skip(&parts, SkipReason::Link);
                } else if !is_name(&entry.name) {
                    plan.skip(&parts, SkipReason::Failed(Error::InvalidName));
                } else if entry.is_directory {
                    waiting.push((source.clone(), parts.clone()));
                    plan.items.push(Item { source, parts, size: None });
                } else {
                    let size = entry.size.and_then(|size| u64::try_from(size).ok()).unwrap_or_default();
                    plan.add_file(rule, source, parts, size)?;
                }
            }
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
    }
    Ok(plan)
}

/// `found` 是已經問到的大小與版本,內容不用。
async fn download_file(
    host: &Host,
    from: &str,
    found: Option<FilesDownloadResult>,
    into: &Path,
    name: &str,
    rule: Rule,
    meter: &mut Meter<impl FnMut(TransferProgress)>,
) -> Result<(PathBuf, bool), Error> {
    if let Some(found) = &found {
        rule.check(size_of(found))?;
    }
    let into = into.to_owned();
    let mut partial = blocking(move || Partial::create(&into)).await?;
    let mut version = found.map(|found| found.version);
    let mut written = 0;
    loop {
        let chunk = read_chunk(host, from, written, CHUNK_BYTES, version).await?;
        let size = size_of(&chunk);
        rule.check(size)?;
        let bytes = STANDARD.decode(&chunk.bytes).map_err(|_| Error::ConnectionFailed)?;
        written += bytes.len() as u64;
        if written > size || (bytes.is_empty() && written < size) {
            return Err(Error::FileChanged);
        }
        partial = blocking(move || partial.write(&bytes).map(|()| partial)).await?;
        meter.at(written);
        if written == size {
            break;
        }
        version = Some(chunk.version);
    }
    let name = name.to_owned();
    blocking(move || partial.keep(&name)).await
}

async fn read_chunk(host: &Host, path: &str, offset: u64, length: usize, version: Option<String>) -> Result<FilesDownloadResult, Error> {
    let ask = |request_id| {
        ClientMessage::FilesDownload(FilesDownload {
            request_id,
            path: path.to_owned(),
            offset: offset as i64,
            length: length as i64,
            version,
        })
    };
    match host.read_within(CHUNK_TIMEOUT, Capability::FileManagement, Error::InvalidFolder, ask).await {
        Ok(ServerMessage::FilesDownloadResult(chunk)) => Ok(chunk),
        Ok(_) => Err(Error::ConnectionFailed),
        Err(Error::FileTooLarge { size }) => Err(Error::TransferTooLarge { size }),
        Err(reason) => Err(reason),
    }
}

fn size_of(chunk: &FilesDownloadResult) -> u64 {
    u64::try_from(chunk.size).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allowance_a_large_file_uses_is_a_daily_one() {
        assert!(Error::RelayQuotaUnconfirmed.to_string().contains("daily allowance"));
    }

    #[test]
    fn large_files_follow_the_way_they_go() {
        let rule = |through_relay, quota| Rule {
            through_relay,
            quota,
            host_limit: None,
        };
        let old = |rule| Rule {
            host_limit: Some(crate::FILE_LIMIT),
            ..rule
        };
        let mib = 1 << 20;
        let by_route: fn(u64) -> Error = |size| Error::TransferTooLarge { size: Some(size) };
        let by_host: fn(u64) -> Error = |size| Error::FileTooLarge { size: Some(size) };
        let unconfirmed: fn(u64) -> Error = |_| Error::RelayQuotaUnconfirmed;
        for (rule, size, expected) in [
            (rule(false, RelayQuota::Ask), 200 * mib, Ok(())),
            (rule(false, RelayQuota::Ask), 200 * mib + 1, Err(by_route)),
            (rule(true, RelayQuota::Ask), 10 * mib, Ok(())),
            (rule(true, RelayQuota::Ask), 10 * mib + 1, Err(unconfirmed)),
            (rule(true, RelayQuota::Confirmed), 50 * mib, Ok(())),
            (rule(true, RelayQuota::Confirmed), 50 * mib + 1, Err(by_route)),
            (rule(true, RelayQuota::Ask), 50 * mib + 1, Err(by_route)),
            (old(rule(false, RelayQuota::Ask)), 25 * mib, Ok(())),
            (old(rule(false, RelayQuota::Ask)), 25 * mib + 1, Err(by_host)),
            (old(rule(false, RelayQuota::Ask)), 200 * mib + 1, Err(by_host)),
            (old(rule(true, RelayQuota::Ask)), 25 * mib, Err(unconfirmed)),
            (old(rule(true, RelayQuota::Ask)), 25 * mib + 1, Err(by_host)),
        ] {
            let expected = expected.map_err(|expected: fn(u64) -> Error| expected(size));
            assert_eq!(rule.check(size), expected, "{rule:?} {size}");
        }
    }
}
