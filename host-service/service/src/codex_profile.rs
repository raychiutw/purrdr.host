//! Windows 的 Codex 啟動器(raychiutw/purrdr.host#165、ADR-0023):在 PowerShell profile 加一段 `codex` 函式。
//!
//! 只增刪自己的標記區塊,使用者其他內容不動。PowerShell 7 與 Windows PowerShell 5.1 的 profile 都寫(不存在就建立並記錄)。
//! 安裝紀錄 `~/.purrdr/codex-launcher/journal.json` 記每個 profile 的區塊內容雜湊,以及這次建立的檔案與資料夾。

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_file::write_atomically;
use crate::claude_usage::{FileState, hex_digest, home_relative_path};
use crate::codex_launcher::CodexLauncherFailure;

const BLOCK_BEGIN: &str = "# >>> Purrdr Codex launcher >>>";
const BLOCK_END: &str = "# <<< Purrdr Codex launcher <<<";
const FEATURE_DIRECTORY: &str = ".purrdr/codex-launcher";
const JOURNAL_FILE: &str = "journal.json";
const PROFILE_FILE: &str = "Microsoft.PowerShell_profile.ps1";
/// 兩種 PowerShell 在「文件」底下的 profile 資料夾。
const PROFILE_DIRECTORIES: [&str; 2] = ["PowerShell", "WindowsPowerShell"];

/// 不會改 pane 標題的非互動子命令;sh 與 PowerShell 兩份啟動器腳本都由這份清單組出。
pub(crate) const NON_INTERACTIVE_SUBCOMMANDS: [&str; 29] = [
    "exec",
    "e",
    "review",
    "login",
    "logout",
    "mcp",
    "mcp-server",
    "plugin",
    "app-server",
    "remote-control",
    "app",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "apply",
    "a",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "migrate-nfs-db",
    "unarchive",
    "cloud",
    "exec-server",
    "features",
    "proxy",
    "help",
];

/// 標記區塊(純 ASCII,5.1 讀 profile 不會因編碼出錯)。只在 herdr Pane 裡才定義 `codex` 函式。
/// 找真正的 codex 時排除函式本身,`.cmd` 優先換成同資料夾的 `.ps1`;其餘參數原樣傳下去。
/// 預設確保有且只有一個 `--no-daemon`(`--` 之後不動);非提升權限且 Codex 的標題設定含 `thread-id` 時改連共用 daemon,
/// 並在背景確認標題真的帶 thread ID,沒有就寫標記,下次回到 `--no-daemon`(raychiutw/purrdr.host#261、ADR-0028)。
const BLOCK_TEMPLATE: &str = r##"# >>> Purrdr Codex launcher >>>
# Installed by Purrdr. Remove it with "Codex launcher" in the Purrdr app.
# Inside a herdr pane, run Codex with --no-daemon so herdr attributes its session to this pane, unless
# Codex's title shows the thread ID (Purrdr maps panes by title) and the terminal is not elevated.
if ($env:HERDR_ENV -eq '1') {
    # Real elevation check; a failed check counts as elevated (keeps --no-daemon). Tests redefine this function, no setting turns it off.
    function Test-PurrdrElevated {
        try { ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) } catch { $true }
    }
    function codex {
        $real = Get-Command codex -CommandType Application, ExternalScript -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($real -and $real.Extension -eq '.cmd') {
            $sibling = [System.IO.Path]::ChangeExtension($real.Source, '.ps1')
            if (Test-Path -LiteralPath $sibling) { $real = Get-Command $sibling -ErrorAction SilentlyContinue }
        }
        if (-not $real) {
            [Console]::Error.WriteLine("codex: Purrdr's Codex launcher couldn't find Codex on PATH.")
            $global:LASTEXITCODE = 127
            return
        }
        $forwarded = New-Object System.Collections.Generic.List[object]
        $seenNoDaemon = $false
        $afterSeparator = $false
        # The first argument that is not a flag, when it is a known non-interactive subcommand (exec, review, mcp, login, ... from
        # `codex --help`), never changes the pane title, so it starts no title watcher and writes no marker. Everything else
        # (none, resume, fork, flags and their values such as `--model x`, a prompt) is treated as the interactive TUI.
        $firstCommand = $null
        foreach ($argument in $args) {
            if (-not $afterSeparator) {
                if ($argument -eq '--') { $afterSeparator = $true }
                elseif ($null -eq $firstCommand -and -not ([string]$argument).StartsWith('-')) { $firstCommand = [string]$argument }
                elseif ($argument -eq '--no-daemon') {
                    if ($seenNoDaemon) { continue }
                    $seenNoDaemon = $true
                }
            }
            $forwarded.Add($argument)
        }
        $stateDirectory = Join-Path $env:USERPROFILE '.purrdr\codex-launcher'
        $marker = Join-Path $stateDirectory 'title-unverified'
        $shareDaemon = $false
        if (-not $seenNoDaemon) {
            # An elevated terminal cannot start the Windows daemon (Codex refuses), so it keeps --no-daemon.
            $elevated = Test-PurrdrElevated
            $codexHome = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $env:USERPROFILE '.codex' }
            $config = Join-Path $codexHome 'config.toml'
            if (-not $elevated -and (Test-Path -LiteralPath $config -PathType Leaf)) {
                # [tui] terminal_title (or a root tui.terminal_title) is an array with a "thread-id" item.
                $inTui = $false; $inTable = $false; $collecting = $false; $text = ''
                foreach ($raw in [System.IO.File]::ReadAllLines($config)) {
                    $line = $raw -creplace '\s*#.*$', ''
                    if (-not $collecting -and $line -cmatch '^\s*\[') { $inTui = $line -cmatch '^\s*\[\s*tui\s*\]\s*$'; $inTable = $true; continue }
                    if (-not $collecting -and (($inTui -and $line -cmatch '^\s*terminal_title\s*=') -or (-not $inTable -and $line -cmatch '^\s*tui\s*\.\s*terminal_title\s*='))) {
                        if (($line -creplace '^[^=]*=\s*', '') -cmatch '^\[') { $collecting = $true; $text = '' }
                    }
                    if ($collecting) {
                        $text += $line
                        if ($line -cmatch '\]') {
                            if (($text -creplace "'", '"') -cmatch '"thread-id"') { $shareDaemon = $true }
                            $collecting = $false
                        }
                    }
                }
                # The title did not show a thread ID last time; try again only after the setting or Codex changed.
                if ($shareDaemon -and (Test-Path -LiteralPath $marker)) {
                    $markedAt = (Get-Item -LiteralPath $marker).LastWriteTimeUtc
                    if ((Get-Item -LiteralPath $config).LastWriteTimeUtc -le $markedAt -and (Get-Item -LiteralPath $real.Source).LastWriteTimeUtc -le $markedAt) { $shareDaemon = $false }
                }
            }
            if (-not $shareDaemon) { $forwarded.Insert(0, '--no-daemon') }
        }
        if ($real.Extension -eq '.exe' -and -not (Get-Variable PSNativeCommandArgumentPassing -ErrorAction SilentlyContinue)) {
            $forwarded = @(foreach ($argument in $forwarded) { ([string]$argument) -replace '"', '\"' })
        }
        $launch = $null
        $interactive = -not ($firstCommand -cin @(@NON_INTERACTIVE_SUBCOMMANDS@))
        if ($shareDaemon -and $interactive) {
            # Watch the pane title in the background for up to PURRDR_CODEX_TITLE_WAIT seconds (default 30); without a
            # thread ID, write the marker so the next launch goes back to --no-daemon. A launch file tells the watcher
            # Codex is still running; Codex ending or the pane or herdr going missing leaves no conclusion. While the
            # title is still the shell's (Codex waits on a startup menu such as "Update available"), the clock stops.
            $wait = 30
            if ($env:PURRDR_CODEX_TITLE_WAIT -cmatch '^\d+$') { $wait = [int]$env:PURRDR_CODEX_TITLE_WAIT }
            $herdr = if ($env:HERDR_BIN_PATH) { $env:HERDR_BIN_PATH } else { 'herdr' }
            $null = New-Item -ItemType Directory -Force -Path $stateDirectory
            $launch = Join-Path $stateDirectory ('launch-' + [guid]::NewGuid().ToString('N'))
            [System.IO.File]::WriteAllText($launch, '')
            $shellTitle = try { [string]$Host.UI.RawUI.WindowTitle } catch { '' }
            # The clock stops only for so long: a title that never leaves the shell's is capped (4x $wait, at least 120 s).
            $pauseCap = [Math]::Max(120, 4 * $wait)
            $null = Start-Job -ArgumentList $herdr, $env:HERDR_PANE_ID, $launch, $marker, $wait, $shellTitle, $pauseCap -ScriptBlock {
                param($herdr, $pane, $launch, $marker, $wait, $shellTitle, $pauseCap)
                $elapsed = 0
                $paused = 0
                while ($true) {
                    if (-not (Test-Path -LiteralPath $launch)) { return }
                    $global:LASTEXITCODE = 0
                    try { $output = & $herdr pane get $pane 2>$null } catch { return }
                    if ($LASTEXITCODE -ne 0 -or -not $output) { return }
                    try { $title = [string](($output | Out-String | ConvertFrom-Json).result.pane.terminal_title) } catch { return }
                    if ($title -cmatch '[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{5}') {
                        Remove-Item -LiteralPath $marker -Force -ErrorAction SilentlyContinue
                        [System.IO.File]::WriteAllText("$launch.seen", '')
                        return
                    }
                    if (-not $shellTitle -or $title -cne $shellTitle) {
                        if ($elapsed -ge $wait) { break }
                        $elapsed++
                    } else {
                        $paused++
                        if ($paused -gt $pauseCap) { break }
                    }
                    Start-Sleep -Seconds 1
                }
                if (Test-Path -LiteralPath $launch) { [System.IO.File]::WriteAllText($marker, '') }
            }
        }
        $global:LASTEXITCODE = 0
        try {
            & $real.Source @forwarded
        }
        finally {
            if ($launch) {
                # Codex failing before any thread ID title (for example a Codex without the daemon package) also goes back to --no-daemon.
                if ($LASTEXITCODE -ne 0 -and -not (Test-Path -LiteralPath "$launch.seen")) { [System.IO.File]::WriteAllText($marker, '') }
                Remove-Item -LiteralPath $launch, "$launch.seen" -Force -ErrorAction SilentlyContinue
            }
        }
    }
}
# <<< Purrdr Codex launcher <<<
"##;

/// 安裝紀錄。
#[derive(Debug, Serialize, Deserialize)]
struct ProfileJournal {
    version: u32,
    entries: Vec<ProfileEntry>,
    #[serde(rename = "createdDirectories", default)]
    created_directories: Vec<String>,
}

/// 一個 profile 的紀錄:`path` 相對家目錄(用 `/`)。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProfileEntry {
    path: String,
    /// 區塊內容(換行統一成 LF)的 SHA-256。
    #[serde(rename = "installedDigest")]
    installed_digest: String,
    /// 這個 profile 檔是安裝時才建立的(還原時內容空了就刪掉)。
    #[serde(rename = "createdFile", default)]
    created_file: bool,
    /// 安裝時替沒有結尾換行的檔案補了一個換行(還原時一併拿掉)。
    #[serde(rename = "leadingNewline", default)]
    leading_newline: bool,
}

/// profile 檔的寫法(測試用來模擬寫入失敗)。
pub(crate) type ProfileWriter<'a> = dyn Fn(&Path, &[u8]) -> Result<(), CodexLauncherFailure> + 'a;

/// 寫 PowerShell profile 的啟動器。
#[derive(Debug, Clone)]
pub(crate) struct ProfileLauncher {
    home: PathBuf,
    documents: PathBuf,
}

impl ProfileLauncher {
    /// `documents` 是「文件」資料夾(可能被重新導向到家目錄以外);問不到時用 `~/Documents`。
    pub(crate) fn new(home: PathBuf, documents: Option<PathBuf>) -> Self {
        let documents = documents.unwrap_or_else(|| home.join("Documents"));
        ProfileLauncher { home, documents }
    }

    fn journal_path(&self) -> PathBuf {
        self.home.join(FEATURE_DIRECTORY).join(JOURNAL_FILE)
    }

    /// 兩個 profile 的紀錄鍵(PowerShell 7 在前)。
    fn profile_keys(&self) -> Vec<String> {
        PROFILE_DIRECTORIES
            .iter()
            .map(|directory| self.key_for(&self.documents.join(directory).join(PROFILE_FILE)))
            .collect()
    }

    /// 紀錄裡的路徑寫法:在家目錄底下用相對路徑(`/` 分隔),否則用絕對路徑。
    fn key_for(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            _ => path.to_string_lossy().into_owned(),
        }
    }

    fn read_journal(&self) -> Result<Option<ProfileJournal>, CodexLauncherFailure> {
        let unreadable = || CodexLauncherFailure::WriteFailed("the install journal is unreadable".to_owned());
        match FileState::read(&self.journal_path()) {
            FileState::File(bytes) => {
                let journal = serde_json::from_slice::<ProfileJournal>(&bytes).map_err(|_| unreadable())?;
                let safe = journal.entries.iter().all(|entry| {
                    self.relative(&entry.path)
                        .is_some_and(|path| path.file_name().is_some_and(|name| name == PROFILE_FILE))
                }) && journal.created_directories.iter().all(|directory| self.relative(directory).is_some());
                if safe { Ok(Some(journal)) } else { Err(unreadable()) }
            }
            FileState::Unusable => Err(unreadable()),
            FileState::Missing | FileState::MissingDirectory => Ok(None),
        }
    }

    /// 紀錄裡的路徑還原成實際路徑:家目錄底下的相對路徑，或不含 `.`／`..` 的絕對路徑。
    fn relative(&self, text: &str) -> Option<PathBuf> {
        home_relative_path(Some(&self.home), text).or_else(|| {
            let path = Path::new(text);
            (path.is_absolute() && path.components().all(|part| !matches!(part, Component::ParentDir | Component::CurDir))).then(|| path.to_owned())
        })
    }

    /// 安裝紀錄裡每個 profile 的區塊都還在、內容還是安裝時寫入的。
    pub(crate) fn installed(&self) -> Result<bool, CodexLauncherFailure> {
        let Some(journal) = self.read_journal()? else {
            return Ok(false);
        };
        let keys = self.profile_keys();
        if !journal.entries.iter().any(|entry| entry.path == keys[0]) {
            return Ok(false);
        }
        for entry in &journal.entries {
            let Some(path) = self.relative(&entry.path) else {
                return Ok(false);
            };
            let FileState::File(bytes) = FileState::read(&path) else {
                return Ok(false);
            };
            match find_block(&bytes) {
                Some(range) if digest_of_block(&bytes[range.clone()]).eq_ignore_ascii_case(&entry.installed_digest) => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    /// 安裝;已裝好(區塊相同)不改任何檔案,區塊內容舊了就換成新的。
    pub(crate) fn install(&self, write_profile: &ProfileWriter) -> Result<(), CodexLauncherFailure> {
        let journal = self.read_journal()?;
        let block = block_bytes();
        let wanted_digest = digest_of_block(&block);
        let keys = self.profile_keys();
        if let Some(journal) = &journal {
            for stale in journal.entries.iter().filter(|entry| !keys.contains(&entry.path)) {
                self.restore_entry(stale)?;
            }
        }

        let mut plans: Vec<Plan> = Vec::new();
        for (position, key) in keys.iter().enumerate() {
            let path = self
                .relative(key)
                .ok_or_else(|| CodexLauncherFailure::Internal("unsafe profile path".to_owned()))?;
            let previous_entry = journal
                .as_ref()
                .and_then(|journal| journal.entries.iter().find(|entry| &entry.path == key))
                .cloned();
            let state = FileState::read(&path);
            let plan = match &state {
                FileState::Unusable => return Err(CodexLauncherFailure::WriteFailed(format!("{key} is not a regular file"))),
                FileState::File(bytes) => {
                    if looks_like_utf16(bytes) {
                        return Err(CodexLauncherFailure::WriteFailed(format!("{key} is UTF-16, which Purrdr does not edit")));
                    }
                    match find_block(bytes) {
                        Some(range) if digest_of_block(&bytes[range.clone()]).eq_ignore_ascii_case(&wanted_digest) && previous_entry.is_some() => {
                            Plan::keep(key, &path, previous_entry, wanted_digest.clone())
                        }
                        Some(range) => {
                            let Some(entry) = previous_entry else {
                                return Err(CodexLauncherFailure::Exists);
                            };
                            let mut updated = bytes[..range.start].to_vec();
                            updated.extend_from_slice(&block);
                            updated.extend_from_slice(&bytes[range.end..]);
                            Plan::write(key, &path, Some(bytes.clone()), updated, entry, &wanted_digest)
                        }
                        None => {
                            let leading_newline = !bytes.is_empty() && !bytes.ends_with(b"\n");
                            let mut updated = bytes.clone();
                            if leading_newline {
                                updated.extend_from_slice(b"\r\n");
                            }
                            updated.extend_from_slice(&block);
                            let created_file = previous_entry.as_ref().is_some_and(|entry| entry.created_file) && bytes.is_empty();
                            let entry = ProfileEntry {
                                path: key.clone(),
                                installed_digest: wanted_digest.clone(),
                                created_file,
                                leading_newline,
                            };
                            Plan::write(key, &path, Some(bytes.clone()), updated, entry, &wanted_digest)
                        }
                    }
                }
                FileState::Missing | FileState::MissingDirectory => {
                    if position != 0 {
                        continue;
                    }
                    let entry = ProfileEntry {
                        path: key.clone(),
                        installed_digest: wanted_digest.clone(),
                        created_file: true,
                        leading_newline: false,
                    };
                    Plan::write(key, &path, None, block.clone(), entry, &wanted_digest)
                }
            };
            plans.push(plan);
        }

        if plans.iter().all(|plan| plan.updated.is_none()) && journal.is_some() {
            return Ok(());
        }

        let prior_directories: Vec<String> = journal.as_ref().map(|journal| journal.created_directories.clone()).unwrap_or_default();
        let mut created_directories = prior_directories.clone();
        for plan in plans.iter().filter(|plan| plan.updated.is_some()) {
            let mut missing: Vec<&Path> = Vec::new();
            let mut current = plan.path.parent();
            while let Some(directory) = current {
                match fs::metadata(directory) {
                    Ok(metadata) if metadata.is_dir() => break,
                    Ok(_) => return Err(CodexLauncherFailure::WriteFailed(format!("{} is not a directory", directory.display()))),
                    Err(failure) if failure.kind() == ErrorKind::NotFound => {
                        missing.push(directory);
                        current = directory.parent();
                    }
                    Err(failure) => return Err(failure.into()),
                }
            }
            for directory in missing.into_iter().rev() {
                let name = self.key_for(directory);
                if !created_directories.contains(&name) {
                    created_directories.push(name);
                }
            }
        }
        let newly_created: Vec<String> = created_directories.iter().filter(|name| !prior_directories.contains(name)).cloned().collect();

        let previous_journal = fs::read(self.journal_path()).ok();
        let new_journal = ProfileJournal {
            version: 1,
            entries: plans.iter().map(|plan| plan.entry.clone()).collect(),
            created_directories: created_directories.clone(),
        };
        let journal_bytes = serde_json::to_vec(&new_journal).map_err(|failure| CodexLauncherFailure::Internal(failure.to_string()))?;

        let mut written_paths: Vec<usize> = Vec::new();
        let outcome = (|| {
            write_atomically(&self.journal_path(), &journal_bytes)?;
            for (index, plan) in plans.iter().enumerate() {
                if let Some(updated) = &plan.updated {
                    if !plan.unchanged_since_read() {
                        return Err(CodexLauncherFailure::WriteFailed(format!("{} changed since it was read", plan.entry.path)));
                    }
                    write_profile(&plan.path, updated)?;
                    written_paths.push(index);
                }
            }
            Ok::<(), CodexLauncherFailure>(())
        })();
        if let Err(failure) = outcome {
            self.roll_back(&plans, &written_paths, previous_journal.as_deref(), &newly_created);
            return Err(failure);
        }
        Ok(())
    }

    /// 安裝失敗:寫過的 profile 換回原樣(原本不存在就刪掉),這次才建的資料夾與安裝紀錄一併移除。
    fn roll_back(&self, plans: &[Plan], written: &[usize], previous_journal: Option<&[u8]>, newly_created: &[String]) {
        for index in written {
            let plan = &plans[*index];
            match &plan.original {
                Some(original) => {
                    let _ = write_atomically(&plan.path, original);
                }
                None => {
                    let _ = fs::remove_file(&plan.path);
                }
            }
        }
        for name in newly_created.iter().rev() {
            if let Some(path) = self.relative(name) {
                let _ = fs::remove_dir(path);
            }
        }
        match previous_journal {
            Some(previous) => {
                let _ = write_atomically(&self.journal_path(), previous);
            }
            None => {
                let _ = fs::remove_dir_all(self.home.join(FEATURE_DIRECTORY));
            }
        }
    }

    /// 還原一個 profile:區塊還是安裝寫入的樣子就拿掉(檔案是安裝時建的而且空了就刪掉);使用者改過區塊就保留。
    fn restore_entry(&self, entry: &ProfileEntry) -> Result<(), CodexLauncherFailure> {
        let Some(path) = self.relative(&entry.path) else {
            return Ok(());
        };
        match FileState::read(&path) {
            FileState::File(bytes) => {
                let Some(range) = find_block(&bytes) else {
                    return Ok(());
                };
                if !digest_of_block(&bytes[range.clone()]).eq_ignore_ascii_case(&entry.installed_digest) {
                    return Ok(());
                }
                let mut before = bytes[..range.start].to_vec();
                let after = &bytes[range.end..];
                if entry.leading_newline && after.is_empty() {
                    if before.ends_with(b"\r\n") {
                        before.truncate(before.len() - 2);
                    } else if before.ends_with(b"\n") {
                        before.truncate(before.len() - 1);
                    }
                }
                before.extend_from_slice(after);
                if before.is_empty() && entry.created_file {
                    fs::remove_file(&path)?;
                } else {
                    write_atomically(&path, &before)?;
                }
                Ok(())
            }
            FileState::Missing | FileState::MissingDirectory => Ok(()),
            FileState::Unusable => Err(CodexLauncherFailure::WriteFailed(format!(
                "{} is not a regular file or cannot be read",
                entry.path
            ))),
        }
    }

    /// 還原:區塊還是安裝寫入的樣子就拿掉(檔案是安裝時建的而且空了就刪掉);使用者改過區塊就保留。
    /// 再移除安裝時建的空資料夾與 `~/.purrdr/codex-launcher/`。沒有安裝紀錄時什麼都不做。
    pub(crate) fn restore(&self) -> Result<(), CodexLauncherFailure> {
        let Some(journal) = self.read_journal()? else {
            return Ok(());
        };
        for entry in &journal.entries {
            self.restore_entry(entry)?;
        }
        for directory in journal.created_directories.iter().rev() {
            if let Some(path) = self.relative(directory) {
                let _ = fs::remove_dir(path);
            }
        }
        match fs::remove_dir_all(self.home.join(FEATURE_DIRECTORY)) {
            Ok(()) => Ok(()),
            Err(failure) if failure.kind() == ErrorKind::NotFound => Ok(()),
            Err(failure) => Err(failure.into()),
        }
    }
}

/// 一個 profile 這次要做的事。
struct Plan {
    path: PathBuf,
    /// 寫入前的內容(`None` 表示原本不存在)。
    original: Option<Vec<u8>>,
    /// 要寫入的新內容;不用改時是 `None`。
    updated: Option<Vec<u8>>,
    entry: ProfileEntry,
}

impl Plan {
    /// 檔案現在還是讀取時的樣子(原本不存在的還是不存在)。
    fn unchanged_since_read(&self) -> bool {
        match (&self.original, FileState::read(&self.path)) {
            (Some(original), FileState::File(current)) => *original == current,
            (None, FileState::Missing | FileState::MissingDirectory) => true,
            _ => false,
        }
    }

    fn keep(key: &str, path: &Path, previous: Option<ProfileEntry>, digest: String) -> Plan {
        let mut entry = previous.unwrap_or(ProfileEntry {
            path: key.to_owned(),
            installed_digest: digest.clone(),
            created_file: false,
            leading_newline: false,
        });
        entry.installed_digest = digest;
        Plan {
            path: path.to_owned(),
            original: None,
            updated: None,
            entry,
        }
    }

    fn write(key: &str, path: &Path, original: Option<Vec<u8>>, updated: Vec<u8>, mut entry: ProfileEntry, digest: &str) -> Plan {
        entry.path = key.to_owned();
        entry.installed_digest = digest.to_owned();
        Plan {
            path: path.to_owned(),
            original,
            updated: Some(updated),
            entry,
        }
    }
}

/// 寫進 profile 的區塊(CRLF 換行)。
pub(crate) fn block_bytes() -> Vec<u8> {
    let list = NON_INTERACTIVE_SUBCOMMANDS.iter().map(|name| format!("'{name}'")).collect::<Vec<_>>().join(",");
    BLOCK_TEMPLATE
        .replace("@NON_INTERACTIVE_SUBCOMMANDS@", &list)
        .replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .into_bytes()
}

/// 區塊內容的雜湊,換行統一成 LF(編輯器改了換行格式不算被改過)。
fn digest_of_block(block: &[u8]) -> String {
    let normalized: Vec<u8> = block.iter().copied().filter(|byte| *byte != b'\r').collect();
    hex_digest(&normalized)
}

fn looks_like_utf16(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) || bytes.contains(&0)
}

/// 標記區塊在檔案裡的位元組範圍(從開頭標記那一行到結尾標記那一行的換行為止)。
fn find_block(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    let start = find_marker_line(bytes, 0, BLOCK_BEGIN.as_bytes())?;
    let end_line = find_marker_line(bytes, start, BLOCK_END.as_bytes())?;
    let end = bytes[end_line..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |offset| end_line + offset + 1);
    Some(start..end)
}

/// 從 `from` 起、以 `marker` 開頭的那一行的起點。
fn find_marker_line(bytes: &[u8], from: usize, marker: &[u8]) -> Option<usize> {
    let mut line_start = from;
    while line_start < bytes.len() {
        let line_end = bytes[line_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |offset| line_start + offset);
        let line = &bytes[line_start..line_end];
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed == marker {
            return Some(line_start);
        }
        line_start = line_end + 1;
    }
    None
}

/// 只在 `home` 就是這個使用者的 profile 資料夾時才採用系統的「文件」資料夾;
/// 測試或指定其他家目錄時不去碰真正使用者的 profile。
#[cfg_attr(not(windows), allow(dead_code))]
fn documents_for_home(home: &Path, profile: Option<PathBuf>, documents: Option<PathBuf>) -> Option<PathBuf> {
    let normalize = |path: &Path| path.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase();
    let is_own_profile = profile.is_some_and(|profile| normalize(&profile) == normalize(home));
    if is_own_profile { documents } else { None }
}

/// 「文件」資料夾(Known Folder,含 OneDrive 重新導向或指到其他磁碟);`home` 不是使用者的 profile 資料夾或取不到就 `None`。
#[cfg(windows)]
pub(crate) fn known_documents_directory(home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    documents_for_home(
        home,
        known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Profile),
        known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Documents),
    )
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn known_folder(folder: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `raw` 由 SHGetKnownFolderPath 配置、以 NUL 結尾,讀完以 CoTaskMemFree 釋放;失敗時同樣要釋放。
    unsafe {
        let status = SHGetKnownFolderPath(folder, 0, std::ptr::null_mut(), &mut raw);
        if raw.is_null() {
            return None;
        }
        let path = if status == 0 {
            let mut length = 0;
            while *raw.add(length) != 0 {
                length += 1;
            }
            Some(PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, length))))
        } else {
            None
        };
        CoTaskMemFree(raw.cast());
        path
    }
}

#[cfg(not(windows))]
pub(crate) fn known_documents_directory(_home: Option<&Path>) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE_7: &str = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";
    const PROFILE_5: &str = "Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1";

    fn launcher(home: &Path) -> ProfileLauncher {
        ProfileLauncher::new(home.to_owned(), None)
    }

    fn install(launcher: &ProfileLauncher) -> Result<(), CodexLauncherFailure> {
        launcher.install(&|path, contents| Ok(write_atomically(path, contents)?))
    }

    fn read(home: &Path, relative: &str) -> String {
        fs::read_to_string(home.join(relative)).unwrap()
    }

    fn write(home: &Path, relative: &str, contents: &str) {
        let path = home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn install_creates_only_the_powershell_7_profile_and_remove_deletes_everything_it_made() {
        let home = tempfile::tempdir().unwrap();
        let launcher = launcher(home.path());

        install(&launcher).unwrap();

        assert!(launcher.installed().unwrap());
        let text = read(home.path(), PROFILE_7);
        assert!(
            text.starts_with(BLOCK_BEGIN) && text.contains("'--no-daemon'") && !text.contains("shell_environment_policy"),
            "{text}"
        );
        assert!(text.contains("\r\n") && text.is_ascii());
        assert!(
            !home.path().join(PROFILE_5).exists(),
            "5.1 的 profile 原本不存在就不建(預設 Restricted 會讓每次開 PowerShell 報錯)"
        );
        assert!(!home.path().join("Documents/WindowsPowerShell").exists());
        launcher.restore().unwrap();
        assert!(!launcher.installed().unwrap());
        assert!(!home.path().join("Documents").exists(), "安裝時建的資料夾空了就移除");
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn existing_profile_content_is_untouched_and_comes_back_byte_for_byte() {
        let home = tempfile::tempdir().unwrap();
        let without_newline = "Set-Alias ll Get-ChildItem\r\n# 中文註解 no trailing newline";
        write(home.path(), PROFILE_7, "$env:A = 'b'\n");
        write(home.path(), PROFILE_5, without_newline);
        let launcher = launcher(home.path());

        install(&launcher).unwrap();

        assert!(read(home.path(), PROFILE_7).starts_with("$env:A = 'b'\n# >>> Purrdr"));
        assert!(read(home.path(), PROFILE_5).starts_with(&format!("{without_newline}\r\n# >>> Purrdr")));
        launcher.restore().unwrap();
        assert_eq!(read(home.path(), PROFILE_7), "$env:A = 'b'\n");
        assert_eq!(read(home.path(), PROFILE_5), without_newline);
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn lines_the_user_added_before_and_after_the_block_survive_a_remove() {
        let home = tempfile::tempdir().unwrap();
        let launcher = launcher(home.path());
        install(&launcher).unwrap();
        let installed = read(home.path(), PROFILE_7);
        write(home.path(), PROFILE_7, &format!("# mine before\r\n{installed}# mine after\r\n"));

        launcher.restore().unwrap();

        assert_eq!(read(home.path(), PROFILE_7), "# mine before\r\n# mine after\r\n");
        assert!(!home.path().join(PROFILE_5).exists());
    }

    #[test]
    fn installing_twice_changes_nothing_and_a_stale_block_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let launcher = launcher(home.path());
        install(&launcher).unwrap();
        let first = read(home.path(), PROFILE_7);

        install(&launcher).unwrap();
        assert_eq!(read(home.path(), PROFILE_7), first);

        let stale_block = format!("{BLOCK_BEGIN}\r\nold content\r\n{BLOCK_END}\r\n");
        let stale_digest = digest_of_block(stale_block.as_bytes());
        write(home.path(), PROFILE_7, &format!("# keep\r\n{stale_block}"));
        let journal_path = home.path().join(".purrdr/codex-launcher/journal.json");
        let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        journal["entries"][0]["installedDigest"] = stale_digest.into();
        fs::write(&journal_path, journal.to_string()).unwrap();

        install(&launcher).unwrap();

        assert_eq!(read(home.path(), PROFILE_7), format!("# keep\r\n{}", String::from_utf8(block_bytes()).unwrap()));
        assert!(launcher.installed().unwrap());
    }

    #[test]
    fn a_block_the_user_edited_after_installing_is_not_installed_and_is_kept_on_remove() {
        let home = tempfile::tempdir().unwrap();
        let launcher = launcher(home.path());
        install(&launcher).unwrap();
        let edited = read(home.path(), PROFILE_7).replace("Installed by Purrdr", "Edited by me");
        write(home.path(), PROFILE_7, &edited);

        assert!(!launcher.installed().unwrap());
        launcher.restore().unwrap();

        assert_eq!(read(home.path(), PROFILE_7), edited);
        assert!(!home.path().join(PROFILE_5).exists());
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn an_lf_only_copy_of_the_block_still_counts_as_installed() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), PROFILE_5, "# five\r\n");
        let launcher = launcher(home.path());
        install(&launcher).unwrap();
        for profile in [PROFILE_7, PROFILE_5] {
            write(home.path(), profile, &read(home.path(), profile).replace("\r\n", "\n"));
        }

        assert!(launcher.installed().unwrap());
        launcher.restore().unwrap();
        assert!(!home.path().join(PROFILE_7).exists());
    }

    #[test]
    fn a_block_without_an_install_journal_is_not_overwritten() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), PROFILE_7, &format!("{BLOCK_BEGIN}\r\nmine\r\n{BLOCK_END}\r\n"));
        let launcher = launcher(home.path());

        let failure = install(&launcher);

        assert!(matches!(failure, Err(CodexLauncherFailure::Exists)));
        assert!(read(home.path(), PROFILE_7).contains("mine"));
        assert!(!home.path().join(PROFILE_5).exists() && !home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn remove_without_an_install_changes_nothing() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), PROFILE_7, "# mine\r\n");
        let launcher = launcher(home.path());

        launcher.restore().unwrap();

        assert_eq!(read(home.path(), PROFILE_7), "# mine\r\n");
    }

    #[test]
    fn a_failed_install_leaves_every_profile_directory_and_journal_as_before() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), PROFILE_7, "# mine\r\n");
        write(home.path(), PROFILE_5, "# five\r\n");
        let launcher = launcher(home.path());
        let failing_second = std::cell::Cell::new(0);

        let failure = launcher.install(&|path, contents| {
            failing_second.set(failing_second.get() + 1);
            if failing_second.get() == 2 {
                return Err(CodexLauncherFailure::WriteFailed("simulated".to_owned()));
            }
            Ok(write_atomically(path, contents)?)
        });

        assert!(matches!(failure, Err(CodexLauncherFailure::WriteFailed(_))));
        assert_eq!(read(home.path(), PROFILE_7), "# mine\r\n");
        assert_eq!(read(home.path(), PROFILE_5), "# five\r\n");
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
        assert!(!launcher.installed().unwrap());
        assert!(install(&launcher).is_ok(), "失敗後重試要能成功");
    }

    #[test]
    fn a_utf16_profile_is_refused_without_touching_anything() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(PROFILE_5);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [0xFF, 0xFE, b'#', 0]).unwrap();
        let launcher = launcher(home.path());

        let failure = install(&launcher);

        assert!(matches!(failure, Err(CodexLauncherFailure::WriteFailed(_))));
        assert_eq!(fs::read(&path).unwrap(), [0xFF, 0xFE, b'#', 0]);
        assert!(!home.path().join(PROFILE_7).exists() && !home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn a_broken_journal_is_reported_instead_of_guessing() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), ".purrdr/codex-launcher/journal.json", "{not json");
        let launcher = launcher(home.path());

        assert!(launcher.installed().is_err());
        assert!(install(&launcher).is_err());
    }

    #[test]
    fn a_redirected_documents_folder_under_the_home_is_used() {
        let home = tempfile::tempdir().unwrap();
        let documents = home.path().join("OneDrive").join("文件");
        let launcher = ProfileLauncher::new(home.path().to_owned(), Some(documents));

        install(&launcher).unwrap();

        assert!(home.path().join("OneDrive/文件/PowerShell/Microsoft.PowerShell_profile.ps1").is_file());
        assert!(!home.path().join("Documents").exists());
        launcher.restore().unwrap();
        assert!(!home.path().join("OneDrive").exists());
    }

    #[test]
    fn the_system_documents_folder_is_only_used_for_the_users_own_profile_folder() {
        let documents = Some(PathBuf::from(r"D:\Docs"));

        let own = documents_for_home(Path::new(r"C:\Users\Ray"), Some(PathBuf::from(r"C:\Users\Ray")), documents.clone());
        let own_other_case = documents_for_home(Path::new(r"c:\users\ray\"), Some(PathBuf::from(r"C:\Users\Ray")), documents.clone());
        let test_home = documents_for_home(Path::new(r"C:\Temp\home"), Some(PathBuf::from(r"C:\Users\Ray")), documents.clone());
        let unknown_profile = documents_for_home(Path::new(r"C:\Users\Ray"), None, documents.clone());

        assert_eq!(own, documents);
        assert_eq!(own_other_case, documents);
        assert_eq!(test_home, None, "測試用的家目錄不能寫到真正的 profile");
        assert_eq!(unknown_profile, None);
    }

    #[test]
    fn a_documents_folder_outside_the_home_is_used_as_is_and_restored() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let documents = elsewhere.path().join("Docs");
        let launcher = ProfileLauncher::new(home.path().to_owned(), Some(documents.clone()));

        install(&launcher).unwrap();

        assert!(documents.join("PowerShell/Microsoft.PowerShell_profile.ps1").is_file());
        assert!(!home.path().join("Documents").exists(), "不能寫在 PowerShell 不讀的 ~/Documents");
        assert!(launcher.installed().unwrap());
        launcher.restore().unwrap();
        assert!(!documents.exists());
        assert!(!launcher.installed().unwrap());
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn a_profile_path_that_moved_after_install_is_not_installed_and_the_old_block_is_still_removed() {
        let home = tempfile::tempdir().unwrap();
        install(&launcher(home.path())).unwrap();
        let moved = ProfileLauncher::new(home.path().to_owned(), Some(home.path().join("OneDrive").join("Documents")));

        assert!(!moved.installed().unwrap(), "紀錄裡的路徑不是現在的 profile 路徑");
        moved.restore().unwrap();

        assert!(!home.path().join(PROFILE_7).exists());
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn installing_after_the_profile_path_moved_cleans_the_old_block() {
        let home = tempfile::tempdir().unwrap();
        install(&launcher(home.path())).unwrap();
        let moved = ProfileLauncher::new(home.path().to_owned(), Some(home.path().join("OneDrive").join("Documents")));

        install(&moved).unwrap();

        assert!(moved.installed().unwrap());
        assert!(!home.path().join(PROFILE_7).exists(), "舊路徑的區塊要清掉");
        assert!(home.path().join("OneDrive/Documents/PowerShell/Microsoft.PowerShell_profile.ps1").is_file());
    }

    #[test]
    fn a_profile_changed_between_reading_and_writing_is_not_overwritten() {
        let home = tempfile::tempdir().unwrap();
        write(
            home.path(),
            PROFILE_7,
            "# seven
",
        );
        write(
            home.path(),
            PROFILE_5,
            "# five
",
        );
        let launcher = launcher(home.path());
        let seen_five = std::cell::Cell::new(false);

        let failure = launcher.install(&|path, contents| {
            if !seen_five.replace(true) {
                fs::write(
                    home.path().join(PROFILE_5),
                    "# edited meanwhile
",
                )
                .unwrap();
            }
            Ok(write_atomically(path, contents)?)
        });

        assert!(matches!(failure, Err(CodexLauncherFailure::WriteFailed(_))));
        assert_eq!(
            read(home.path(), PROFILE_5),
            "# edited meanwhile
"
        );
        assert_eq!(
            read(home.path(), PROFILE_7),
            "# seven
",
            "寫過的要換回原樣"
        );
        assert!(!home.path().join(".purrdr/codex-launcher").exists());
    }

    #[test]
    fn the_title_watcher_caps_the_time_the_title_may_stay_the_shell_title() {
        let block = String::from_utf8(block_bytes()).unwrap().replace("\r\n", "\n");

        // 上限以有名字的變數表達:$wait 的 4 倍、至少 120 秒。
        assert!(block.contains("$pauseCap = [Math]::Max(120, 4 * $wait)"), "缺少暫停上限變數");
        // 標題等於 shell 標題時累計暫停,超過上限就 break(落到寫標記)。
        let shell_branch = block.split("$elapsed++").nth(1).unwrap_or("");
        assert!(
            shell_branch.contains("$paused++") && shell_branch.contains("if ($paused -gt $pauseCap) { break }"),
            "標題等於 shell 標題的分支沒有累計並檢查上限"
        );
        // 既有行為:未到上限時仍不遞增 $elapsed(選單期間不誤判)。
        assert!(shell_branch.find("$paused++").unwrap() < shell_branch.find("Start-Sleep").unwrap());
    }

    #[test]
    fn the_elevation_check_does_not_read_any_user_settable_environment_variable() {
        let block = String::from_utf8(block_bytes()).unwrap();
        assert!(!block.contains("PURRDR_CODEX_ELEVATED"), "使用者設環境變數不該關掉提升權限保護");
        assert!(block.contains("function Test-PurrdrElevated"), "提升狀態由可被測試覆寫的函式判斷");
        // 偵測失敗時視為提升權限(保守:維持 --no-daemon)
        let helper = block
            .split("function Test-PurrdrElevated")
            .nth(1)
            .unwrap()
            .split("function codex")
            .next()
            .unwrap();
        assert!(helper.contains("IsInRole") && helper.contains("catch { $true }"), "{helper}");
    }
}
