//! 從終端機讀一行但不回顯(貼上設定碼用,raychiutw/purrdr.host#331);讀完或失敗都還原終端機模式。
//! 需要真的終端機(關回顯是對 tty 設模式),無法自動測試;注入 stdin 的路徑由管理指令層的測試涵蓋。

use std::io::{self, BufRead};

/// 關掉 stdin 終端機的回顯,讀一行(含換行)後還原。
pub fn read_hidden_line() -> io::Result<String> {
    let _restore = EchoOff::new()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line)
}

#[cfg(unix)]
struct EchoOff {
    original: libc::termios,
}

#[cfg(unix)]
#[allow(unsafe_code)] // 只有這個型別:termios 的讀取與設定。
impl EchoOff {
    fn new() -> io::Result<Self> {
        // SAFETY: tcgetattr 只寫入我們給的 termios;失敗時不使用它。
        let original = unsafe {
            let mut original: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut original) != 0 {
                return Err(io::Error::last_os_error());
            }
            original
        };
        let mut hidden = original;
        hidden.c_lflag &= !libc::ECHO;
        // SAFETY: `hidden` 是有效的 termios。
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &hidden) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(EchoOff { original })
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: `original` 是 new 時讀到的有效 termios。
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
        }
    }
}

#[cfg(windows)]
struct EchoOff {
    handle: windows_sys::Win32::Foundation::HANDLE,
    original: u32,
}

#[cfg(windows)]
#[allow(unsafe_code)] // 只有這個型別:主控台模式的讀取與設定。
impl EchoOff {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::Console::{ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode};
        // SAFETY: 標準輸入 handle 與模式變數都有效;失敗時不使用。
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut original = 0;
            if GetConsoleMode(handle, &mut original) == 0 {
                return Err(io::Error::last_os_error());
            }
            if SetConsoleMode(handle, original & !ENABLE_ECHO_INPUT) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(EchoOff { handle, original })
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: `handle` 是 new 時取得的標準輸入 handle。
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleMode(self.handle, self.original);
        }
    }
}
