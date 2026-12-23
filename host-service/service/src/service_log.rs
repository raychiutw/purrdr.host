//! 主機服務的 log(raychiutw/purrdr.host#42):服務自己寫進主機服務資料夾的 `logs/host-service.log`,
//! 不依賴 launchd、systemd 或 Windows 的輸出轉接,三個平台的位置相同,解除安裝時隨資料夾一起移除。

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 服務 log 的大小上限;超過就輪替成 `.1`。
pub const SERVICE_LOG_MAXIMUM_BYTES: u64 = 1024 * 1024;

/// 同一個程序裡所有 log 共用一把鎖:寫入與輪替不會交錯。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 逐行寫入、超過上限輪替成 `.1` 的 log 檔(只留一份舊檔)。
#[derive(Debug, Clone)]
pub struct RotatingLog {
    path: PathBuf,
    maximum_bytes: u64,
}

impl RotatingLog {
    pub fn new(path: impl Into<PathBuf>, maximum_bytes: u64) -> Self {
        RotatingLog {
            path: path.into(),
            maximum_bytes,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 寫入一行。這一行放不下(寫了會超過上限)而檔案不是空的，就先把檔案改名為 `.1`(覆蓋舊的)再寫。
    pub fn append_line(&self, line: &str) -> io::Result<()> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let size = std::fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
        if size > 0 && size + line.len() as u64 + 1 > self.maximum_bytes {
            std::fs::rename(&self.path, self.rotated_path())?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        writeln!(file, "{line}")
    }
}

impl RotatingLog {
    fn rotated_path(&self) -> PathBuf {
        let mut rotated = self.path.clone().into_os_string();
        rotated.push(".1");
        rotated.into()
    }

    pub fn for_each_line(&self, mut visit: impl FnMut(&str)) {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for path in [self.rotated_path(), self.path.clone()] {
            let Ok(file) = File::open(path) else { continue };
            for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
                visit(&String::from_utf8_lossy(&line));
            }
        }
    }

    /// 把舊位置的檔案併進這個 log:舊內容放在最前面，這個 log 已有的內容接在後面，再刪掉舊檔。
    /// 先寫成暫存檔再換名，中途失敗不會遺失任何一邊;舊檔不存在時什麼也不做。
    pub fn absorb(&self, legacy: &Path) -> io::Result<()> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut content = match std::fs::read(legacy) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        match std::fs::read(&self.path) {
            Ok(existing) => content.extend(existing),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut moving = self.path.clone().into_os_string();
        moving.push(".moving");
        std::fs::write(&moving, content)?;
        std::fs::rename(&moving, &self.path)?;
        std::fs::remove_file(legacy)
    }
}

/// 主機服務自己的 log:`<主機服務資料夾>/logs/host-service.log`。
#[derive(Debug, Clone)]
pub struct ServiceLog {
    file: RotatingLog,
}

impl ServiceLog {
    pub fn under(state_directory: &Path) -> Self {
        ServiceLog {
            file: RotatingLog::new(state_directory.join("logs").join("host-service.log"), SERVICE_LOG_MAXIMUM_BYTES),
        }
    }

    /// 記一行(開頭是時間)。前景執行(stderr 是終端機)時同時輸出一份給人看;stderr 被接到別處(launchd 的
    /// StandardErrorPath、舊版 systemd unit 的 journal)時不輸出，以免同一行在檔案裡出現兩次。
    /// 寫不進檔案時只剩 stderr,不能因為記 log 讓服務出錯。
    pub fn record(&self, message: &str) {
        let line = format!("{} {message}", humantime::format_rfc3339_seconds(SystemTime::now()));
        let terminal = std::io::stderr().is_terminal();
        if terminal {
            eprintln!("{line}");
        }
        if let Err(error) = self.file.append_line(&line) {
            // 檔案寫不進去時，這是唯一能看到的地方。
            eprintln!("cannot write service log {}: {error}", self.file.path().display());
        }
    }
}
