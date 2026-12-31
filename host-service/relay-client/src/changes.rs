//! 聊天的 Agent 工作資料夾裡改過的檔案與差異。只有讀取;內容與種類都由主機和最後一次 commit 比出來。

use std::collections::BTreeSet;
use std::time::Duration;

use purrdr_protocol::{ClientMessage, GitChangeKind, GitDiff, GitDiffOmitted, GitDiffResult, GitFileDiff, GitStatus, ServerMessage};

use crate::capability::Capability;
use crate::chats::Chat;
use crate::error::Error;
use crate::host::Host;
use crate::stop;

/// 差異可能有十幾 MiB,經中繼又慢時一般的時限不夠。
const DIFF_TIMEOUT: Duration = Duration::from_secs(60);

/// 改過的檔案,照路徑排。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Changes {
    /// 現在的分支;不在分支上時是空的。
    pub branch: Option<String>,
    pub files: Vec<ChangedFile>,
    /// 資料夾裡的項目太多,可能還有沒列出來的新檔;已經 `git add` 過的一定都在。
    pub is_incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChangedFile {
    /// 從專案的根開始,以 `/` 分隔。
    pub path: String,
    pub change: FileChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileChange {
    /// 新檔,已經 `git add`。
    Added,
    /// 新檔,還沒有 `git add`。
    Untracked,
    Modified,
    Deleted,
    /// 只是換了路徑,內容一樣。改名又改了內容的是一個 [`FileChange::Deleted`] 加一個新檔。
    Renamed {
        from: String,
    },
    /// 這個版本不認得的。
    Unrecognized,
}

impl FileChange {
    fn of(kind: GitChangeKind, renamed_from: Option<String>) -> Self {
        match (kind, renamed_from) {
            (_, Some(from)) => FileChange::Renamed { from },
            (GitChangeKind::Added, None) => FileChange::Added,
            (GitChangeKind::Untracked, None) => FileChange::Untracked,
            (GitChangeKind::Modified, None) => FileChange::Modified,
            (GitChangeKind::Deleted, None) => FileChange::Deleted,
            (GitChangeKind::Unrecognized, None) => FileChange::Unrecognized,
        }
    }
}

/// 每個檔案的差異,照路徑排。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diffs {
    pub files: Vec<FileDiff>,
    /// 全部加起來太大,有的檔案只剩 [`DiffContent::TooLarge`];用 [`Connection::diff`](crate::Connection::diff) 一次讀一個。
    pub truncated: bool,
    /// 同 [`Changes::is_incomplete`]。
    pub is_incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileDiff {
    pub path: String,
    pub change: FileChange,
    pub content: DiffContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffContent {
    /// 空的是內容沒有不同,例如只改了名或新檔是空的。
    Hunks(Vec<DiffHunk>),
    /// 不是文字。
    Binary,
    TooLarge {
        /// 差了幾行;空的是主機算不出來(檔案本身太大),或主機較舊而沒有說。
        lines: Option<ChangedLines>,
        /// 檔案本身太大時實際幾 bytes。
        size: Option<u64>,
    },
    /// 主機不給裝置看這個檔案,例如放密碼的。
    Withheld,
    /// 主機給了這個版本看不懂的內容。
    Unreadable,
}

/// 差異增加與刪除了幾行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChangedLines {
    pub added: u64,
    pub removed: u64,
}

/// 改過的一段,前後各帶幾行沒改的。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiffHunk {
    pub lines: Vec<DiffLine>,
}

/// 一行,不含換行字元;文字是原文,可能有控制字元。行號從 1 開始。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Same { before: u32, after: u32, text: String },
    Removed { before: u32, text: String },
    Added { after: u32, text: String },
}

fn first_line(range: &str) -> Option<u32> {
    range.split(',').next()?.parse().ok()
}

fn header(line: &str) -> Option<(u32, u32)> {
    let (before, rest) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (after, _) = rest.split_once(" @@")?;
    Some((first_line(before)?, first_line(after)?))
}

/// 主機給的 unified diff;有一行看不懂就整個不給。
fn hunks(diff: &str) -> Option<Vec<DiffHunk>> {
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let (mut before, mut after) = (0, 0);
    for line in diff.split_terminator('\n') {
        if line.starts_with("@@") {
            (before, after) = header(line)?;
            hunks.push(DiffHunk { lines: Vec::new() });
            continue;
        }
        let lines = &mut hunks.last_mut()?.lines;
        let text = || line.get(1..).map(str::to_owned);
        match line.as_bytes().first() {
            Some(b' ') => {
                lines.push(DiffLine::Same { before, after, text: text()? });
                (before, after) = (before + 1, after + 1);
            }
            Some(b'-') => {
                lines.push(DiffLine::Removed { before, text: text()? });
                before += 1;
            }
            Some(b'+') => {
                lines.push(DiffLine::Added { after, text: text()? });
                after += 1;
            }
            Some(b'\\') => {}
            _ => return None,
        }
    }
    Some(hunks)
}

impl FileDiff {
    fn of(file: GitFileDiff) -> Self {
        let count = |number: Option<i64>| number.and_then(|number| u64::try_from(number).ok());
        let content = match (file.diff, file.omitted) {
            _ if file.renamed_from.is_some() => DiffContent::Hunks(Vec::new()),
            (Some(diff), _) => hunks(&diff).map_or(DiffContent::Unreadable, DiffContent::Hunks),
            (None, Some(GitDiffOmitted::Binary)) => DiffContent::Binary,
            (None, Some(GitDiffOmitted::TooLarge)) => DiffContent::TooLarge {
                lines: count(file.added_lines)
                    .zip(count(file.removed_lines))
                    .map(|(added, removed)| ChangedLines { added, removed }),
                size: count(file.size),
            },
            (None, Some(GitDiffOmitted::Excluded)) => DiffContent::Withheld,
            (None, Some(GitDiffOmitted::Unrecognized) | None) => DiffContent::Unreadable,
        };
        FileDiff {
            path: file.path,
            change: FileChange::of(file.change, file.renamed_from),
            content,
        }
    }
}

/// 主機把改名的原路徑另外列成刪除,這裡只留新的那一筆。
fn once_per_rename<T>(files: Vec<T>, described: impl Fn(&T) -> (&String, &FileChange)) -> Vec<T> {
    let origin = |file: &T| match described(file).1 {
        FileChange::Renamed { from } => Some(from.clone()),
        _ => None,
    };
    let origins: BTreeSet<String> = files.iter().filter_map(origin).collect();
    files.into_iter().filter(|file| !origins.contains(described(file).0)).collect()
}

/// Agent 現在的工作資料夾;主機只讓裝置看有 Agent 在裡面的。
async fn folder(host: &Host, chat: &Chat) -> Result<String, Error> {
    host.require(Capability::Changes)?;
    stop::current(host, chat).await?.cwd.ok_or(Error::FolderUnknown)
}

pub(crate) async fn list(host: &Host, chat: &Chat) -> Result<Changes, Error> {
    let cwd = folder(host, chat).await?;
    let ask = |request_id| ClientMessage::GitStatus(GitStatus { request_id, cwd });
    let ServerMessage::GitStatusResult(status) = host.read(Capability::Changes, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let files = status.files.into_iter().map(|file| ChangedFile {
        path: file.path,
        change: FileChange::of(file.change, file.renamed_from),
    });
    Ok(Changes {
        branch: status.branch,
        is_incomplete: status.incomplete == Some(true),
        files: once_per_rename(files.collect(), |file| (&file.path, &file.change)),
    })
}

async fn ask_diff(host: &Host, chat: &Chat, path: Option<&str>) -> Result<GitDiffResult, Error> {
    let cwd = folder(host, chat).await?;
    let ask = |request_id| {
        ClientMessage::GitDiff(GitDiff {
            request_id,
            cwd,
            path: path.map(str::to_owned),
        })
    };
    match host.read_within(DIFF_TIMEOUT, Capability::Changes, Error::HostTooOld, ask).await? {
        ServerMessage::GitDiffResult(result) => Ok(result),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn diffs(host: &Host, chat: &Chat) -> Result<Diffs, Error> {
    let result = ask_diff(host, chat, None).await?;
    let files = result.files.into_iter().map(FileDiff::of).collect();
    let files = once_per_rename(files, |file| (&file.path, &file.change));
    Ok(Diffs {
        is_incomplete: result.incomplete == Some(true),
        truncated: result.truncated && files.iter().any(|file| matches!(file.content, DiffContent::TooLarge { .. })),
        files,
    })
}

pub(crate) async fn diff(host: &Host, chat: &Chat, path: &str) -> Result<Option<FileDiff>, Error> {
    let result = ask_diff(host, chat, Some(path)).await?;
    Ok(result.files.into_iter().find(|file| file.path == path).map(FileDiff::of))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_is_split_into_hunks_with_the_line_numbers_of_both_sides() {
        let diff = "@@ -2,3 +2,3 @@\n a\n-b\n+B\n c\n@@ -40 +40,2 @@\n z\n+\n\\ No newline at end of file\n";
        let text = str::to_owned;
        let expected = [
            vec![
                DiffLine::Same {
                    before: 2,
                    after: 2,
                    text: text("a"),
                },
                DiffLine::Removed { before: 3, text: text("b") },
                DiffLine::Added { after: 3, text: text("B") },
                DiffLine::Same {
                    before: 4,
                    after: 4,
                    text: text("c"),
                },
            ],
            vec![
                DiffLine::Same {
                    before: 40,
                    after: 40,
                    text: text("z"),
                },
                DiffLine::Added { after: 41, text: text("") },
            ],
        ];
        assert_eq!(hunks(diff).unwrap(), expected.map(|lines| DiffHunk { lines }));
        let new_file = hunks("@@ -0,0 +1 @@\n+one\n").unwrap();
        assert_eq!(new_file[0].lines, [DiffLine::Added { after: 1, text: text("one") }]);
    }

    #[test]
    fn a_diff_that_makes_no_sense_is_not_half_shown() {
        for diff in ["no hunk\n", "@@ what @@\n+a\n", "@@ -1 +1 @@\n+a\n?\n"] {
            assert_eq!(hunks(diff), None, "{diff}");
        }
        assert_eq!(hunks(""), Some(Vec::new()));
    }
}
