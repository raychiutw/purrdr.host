//! `purrdr https set <位址>` 的命令列。

use std::process::ExitCode;

/// 執行指令並回傳結束碼。
pub fn run(_arguments: &[String]) -> ExitCode {
    eprintln!("not implemented");
    ExitCode::from(2)
}
