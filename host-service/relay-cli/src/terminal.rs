//! 從終端機讀一次貼上而不回顯,之後到結束都不回顯。貼上的其餘內容若留給 shell,會被回顯、執行並寫進歷史:
//! 讀到換行後繼續讀到安靜下來,還原終端機時再丟掉還沒讀的。

use std::io;

#[cfg(unix)]
use unix::Console;
#[cfg(windows)]
use windows::Console;

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const MAXIMUM_BYTES: usize = 16 * 1024;

#[derive(PartialEq, Eq)]
pub enum Typed {
    Line(String),
    MultipleLines,
}

/// 不回顯的終端機;放掉就丟掉還沒讀的輸入並還原。
pub struct Hidden(Console);

impl Hidden {
    /// 先關回顯再顯示提示,讀到使用者按 Enter 而且沒有後續輸入為止。Ctrl-C 回 `Interrupted`。
    pub fn read(prompt: &str) -> io::Result<(Self, Typed)> {
        let mut console = Console::open()?;
        console.show(prompt)?;
        let typed = read_all(&mut console)?;
        Ok((Hidden(console), typed))
    }

    /// 仍不回顯,但一次交一行,Ctrl-C 也恢復成訊號。
    pub fn accept_lines(&mut self) -> io::Result<()> {
        self.0.accept_lines()
    }
}

trait Input {
    /// 下一批輸入。`draining` 時等一小段時間沒有輸入就回 `None`,否則一直等;輸入結束也回 `None`。
    fn read(&mut self, draining: bool) -> io::Result<Option<Vec<u8>>>;
}

fn read_all(input: &mut impl Input) -> io::Result<Typed> {
    let mut paste = Paste::default();
    while let Some(bytes) = input.read(paste.is_complete())? {
        for byte in bytes {
            paste.push(byte)?;
        }
    }
    Ok(paste.finish())
}

#[derive(Default)]
struct Paste {
    bytes: Vec<u8>,
    bracketed: bool,
    line_ended: bool,
    too_long: bool,
}

impl Paste {
    /// 終端機標出貼上範圍時,範圍結束前的換行不算結束。
    fn is_complete(&self) -> bool {
        self.line_ended && !self.bracketed
    }

    fn push(&mut self, byte: u8) -> io::Result<()> {
        match byte {
            0x03 => return Err(io::ErrorKind::Interrupted.into()),
            0x04 => self.line_ended = true,
            0x08 | 0x7f => {
                self.bytes.pop();
            }
            0x15 => self.bytes.clear(),
            _ => self.bytes.push(byte),
        }
        self.line_ended |= matches!(byte, b'\r' | b'\n');
        for (marker, bracketed) in [(PASTE_START, true), (PASTE_END, false)] {
            if self.bytes.ends_with(marker) {
                self.bytes.truncate(self.bytes.len() - marker.len());
                self.bracketed = bracketed;
            }
        }
        if self.bytes.len() > MAXIMUM_BYTES {
            self.too_long = true;
            self.bytes.drain(..MAXIMUM_BYTES / 2);
        }
        Ok(())
    }

    fn finish(self) -> Typed {
        let text = String::from_utf8_lossy(&self.bytes);
        let text = text.trim();
        if text.contains(['\r', '\n']) {
            Typed::MultipleLines
        } else if self.too_long {
            Typed::Line(String::new())
        } else {
            Typed::Line(text.to_owned())
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::io::{self, Write};

    use rustix::io::Errno;
    use rustix::stdio::stdin;
    use rustix::termios::{LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr};

    /// 沒有新輸入多久算貼完,單位 0.1 秒。
    const QUIET_DECISECONDS: u8 = 10;

    pub(super) struct Console {
        original: Termios,
        hidden: Termios,
        marks_pastes: bool,
    }

    impl Console {
        pub(super) fn open() -> io::Result<Self> {
            let original = tcgetattr(stdin())?;
            let mut hidden = original.clone();
            hidden.local_modes &= !(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ICANON | LocalModes::ISIG);
            hidden.special_codes[SpecialCodeIndex::VMIN] = 1;
            hidden.special_codes[SpecialCodeIndex::VTIME] = 0;
            tcsetattr(stdin(), OptionalActions::Now, &hidden)?;
            Ok(Console {
                original,
                hidden,
                marks_pastes: std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb"),
            })
        }

        pub(super) fn accept_lines(&mut self) -> io::Result<()> {
            let mut quiet = self.original.clone();
            quiet.local_modes &= !(LocalModes::ECHO | LocalModes::ECHONL);
            quiet.local_modes |= LocalModes::ICANON | LocalModes::ISIG;
            Ok(tcsetattr(stdin(), OptionalActions::Now, &quiet)?)
        }

        pub(super) fn show(&mut self, prompt: &str) -> io::Result<()> {
            let mut output = io::stdout();
            if self.marks_pastes {
                output.write_all(b"\x1b[?2004h")?;
            }
            output.write_all(prompt.as_bytes())?;
            output.flush()
        }
    }

    impl super::Input for Console {
        fn read(&mut self, draining: bool) -> io::Result<Option<Vec<u8>>> {
            let (minimum, quiet) = if draining { (0, QUIET_DECISECONDS) } else { (1, 0) };
            if self.hidden.special_codes[SpecialCodeIndex::VMIN] != minimum {
                self.hidden.special_codes[SpecialCodeIndex::VMIN] = minimum;
                self.hidden.special_codes[SpecialCodeIndex::VTIME] = quiet;
                tcsetattr(stdin(), OptionalActions::Now, &self.hidden)?;
            }
            let mut buffer = [0; 1024];
            loop {
                match rustix::io::read(stdin(), &mut buffer) {
                    Ok(0) => return Ok(None),
                    Ok(length) => return Ok(Some(buffer[..length].to_vec())),
                    Err(Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            if self.marks_pastes {
                let mut output = io::stdout();
                let _ = output.write_all(b"\x1b[?2004l").and_then(|()| output.flush());
            }
            let _ = tcsetattr(stdin(), OptionalActions::Flush, &self.original);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)] // 只有這個模組:主控台模式與按鍵的讀取。
mod windows {
    use std::io::{self, Write};

    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, FlushConsoleInputBuffer, GetConsoleMode, GetStdHandle, INPUT_RECORD, KEY_EVENT,
        ReadConsoleInputW, STD_INPUT_HANDLE, SetConsoleMode,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

    /// 沒有新輸入多久算貼完。
    const QUIET_MILLISECONDS: u32 = 1000;

    pub(super) struct Console {
        handle: HANDLE,
        original: u32,
    }

    impl Console {
        pub(super) fn open() -> io::Result<Self> {
            // SAFETY: 標準輸入 handle 與模式變數都有效;失敗時不使用。
            unsafe {
                let handle = GetStdHandle(STD_INPUT_HANDLE);
                let mut original = 0;
                if GetConsoleMode(handle, &mut original) == 0
                    || SetConsoleMode(handle, original & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT)) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(Console { handle, original })
            }
        }

        pub(super) fn accept_lines(&mut self) -> io::Result<()> {
            let quiet = (self.original & !ENABLE_ECHO_INPUT) | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
            // SAFETY: `handle` 是 open 時確認過的主控台輸入。
            if unsafe { SetConsoleMode(self.handle, quiet) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn show(&mut self, prompt: &str) -> io::Result<()> {
            let mut output = io::stdout();
            output.write_all(prompt.as_bytes())?;
            output.flush()
        }
    }

    impl super::Input for Console {
        fn read(&mut self, draining: bool) -> io::Result<Option<Vec<u8>>> {
            let wait = if draining { QUIET_MILLISECONDS } else { INFINITE };
            loop {
                // SAFETY: `handle` 是 open 時確認過的主控台輸入。
                match unsafe { WaitForSingleObject(self.handle, wait) } {
                    WAIT_OBJECT_0 => {}
                    WAIT_TIMEOUT => return Ok(None),
                    _ => return Err(io::Error::last_os_error()),
                }
                // SAFETY: INPUT_RECORD 是純資料,全零有效;長度與緩衝區一致。
                let (records, count) = unsafe {
                    let mut records: [INPUT_RECORD; 128] = std::mem::zeroed();
                    let mut count = 0;
                    if ReadConsoleInputW(self.handle, records.as_mut_ptr(), records.len() as u32, &mut count) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    (records, count as usize)
                };
                let mut bytes = Vec::new();
                for record in &records[..count] {
                    if u32::from(record.EventType) != u32::from(KEY_EVENT as u16) {
                        continue;
                    }
                    // SAFETY: EventType 是 KEY_EVENT 時 union 裡就是 KeyEvent。
                    let (pressed, repeat, unit) = unsafe {
                        let key = record.Event.KeyEvent;
                        (key.bKeyDown != 0, key.wRepeatCount, key.uChar.UnicodeChar)
                    };
                    if pressed && unit != 0 {
                        let byte = u8::try_from(unit).ok().filter(u8::is_ascii).unwrap_or(b'?');
                        bytes.extend(std::iter::repeat_n(byte, usize::from(repeat.max(1))));
                    }
                }
                if !bytes.is_empty() {
                    return Ok(Some(bytes));
                }
            }
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            // SAFETY: `handle` 是 open 時確認過的主控台輸入。
            unsafe {
                FlushConsoleInputBuffer(self.handle);
                SetConsoleMode(self.handle, self.original);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// 依序交出各批輸入;`None` 是一段安靜。沒讀完的留在 `batches`,等於會流回 shell。
    struct Batches {
        batches: VecDeque<Option<&'static str>>,
    }

    impl Input for Batches {
        fn read(&mut self, draining: bool) -> io::Result<Option<Vec<u8>>> {
            loop {
                match self.batches.pop_front() {
                    Some(Some(text)) => return Ok(Some(text.as_bytes().to_vec())),
                    Some(None) if !draining => {}
                    Some(None) | None => return Ok(None),
                }
            }
        }
    }

    fn read(batches: &[Option<&'static str>]) -> (io::Result<Typed>, usize) {
        let mut input = Batches {
            batches: batches.iter().copied().collect(),
        };
        let typed = read_all(&mut input);
        (typed, input.batches.len())
    }

    fn assert_line(batches: &[Option<&'static str>], expected: &str) {
        let (typed, left) = read(batches);
        assert!(typed.unwrap() == Typed::Line(expected.to_owned()), "{batches:?}");
        assert_eq!(left, 0, "{batches:?}");
    }

    fn assert_multiple(batches: &[Option<&'static str>]) {
        let (typed, left) = read(batches);
        assert!(typed.unwrap() == Typed::MultipleLines, "{batches:?}");
        assert_eq!(left, 0, "沒讀完:{batches:?}");
    }

    #[test]
    fn one_line_is_returned_however_it_arrives() {
        assert_line(&[Some("link\n")], "link");
        assert_line(&[Some("li"), None, Some("nk"), None, Some("\r")], "link");
        assert_line(&[Some("\x1b[200~link\x1b[201~"), None, Some("\n")], "link");
        assert_line(&[Some("\x1b[200~link\n\x1b[201~")], "link");
        assert_line(&[Some("x\x15lino\x7fk\n")], "link");
        assert_line(&[Some("\n")], "");
    }

    #[test]
    fn later_batches_of_the_same_paste_are_read_and_reported() {
        assert_multiple(&[Some("first\n"), Some("second\n"), Some("third")]);
    }

    #[test]
    fn a_marked_paste_is_read_to_its_end_even_across_a_quiet_period() {
        assert_multiple(&[Some("\x1b[20"), Some("0~first\n"), None, Some("second\n"), None, Some("third\x1b[201~")]);
    }

    #[test]
    fn control_c_interrupts() {
        let (typed, _) = read(&[Some("li\x03")]);
        assert_eq!(typed.err().unwrap().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn an_oversized_line_is_read_to_the_end_but_not_used() {
        let long: &'static str = Box::leak("x".repeat(3 * MAXIMUM_BYTES).into_boxed_str());
        assert_line(&[Some(long), Some("\n")], "");
    }
}
