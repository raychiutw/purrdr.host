//! `purrdr-host-service ssh-pair [--state-dir <資料夾>]`:SSH 登入後換裝置權杖(purrdr.ios#ADR-0018),不必掃 QR code。
//! stdin 讀 `SshPairRequest`(裝置名稱不經 shell 引號),stdout 回 `PairResponse`;失敗時 stdout 是 `ErrorMessage`。

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::SystemTime;

use crate::audit_log::{AuditEvent, AuditLog};
use crate::device_store::DeviceStore;
use crate::herdr_socket::{Platform, SocketEnvironment};
use crate::protocol::{ErrorCode, PairResponse, SshPairRequest};

const USAGE: &str = "usage: purrdr-host-service ssh-pair [--state-dir <dir>]  (reads {\"device_name\": …, \"read_only\": …} from stdin)";

/// 讀 stdin、發權杖並印出結果。
pub fn run(arguments: &[String], platform: Platform, environment: &SocketEnvironment) -> ExitCode {
    let state_directory = match parse_state_directory(arguments) {
        Ok(Some(state_directory)) => state_directory,
        Ok(None) => match crate::state_directory::resolve_state_directory(platform, environment) {
            Some(state_directory) => state_directory,
            None => return fail(ErrorCode::InternalError, "cannot find the home directory; pass --state-dir", ExitCode::FAILURE),
        },
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut request_text = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut request_text) {
        return fail(ErrorCode::InvalidMessage, &format!("cannot read stdin: {error}"), ExitCode::from(2));
    }
    let Ok(request) = serde_json::from_str::<SshPairRequest>(&request_text) else {
        return fail(ErrorCode::InvalidMessage, "stdin must be an SSH pairing request", ExitCode::from(2));
    };
    let device_name = crate::http::sanitized_device_name(&request.device_name);
    let read_only = request.read_only.unwrap_or(false);
    let now = SystemTime::now();
    match DeviceStore::new(&state_directory).issue_device(&device_name, read_only, now) {
        Ok(issued) => {
            AuditLog::new(&state_directory).record(
                AuditEvent::PairedOverSsh {
                    device_id: issued.device.device_id.clone(),
                    device_name: issued.device.name.clone(),
                    read_only,
                },
                now,
            );
            let response = PairResponse {
                device_id: issued.device.device_id,
                device_token: issued.device_token,
                read_only,
                approval: None,
            };
            println!("{}", serde_json::to_string(&response).expect("協定訊息可序列化"));
            ExitCode::SUCCESS
        }
        Err(error) => fail(
            ErrorCode::InternalError,
            &format!("cannot save the device in {}: {error}", state_directory.display()),
            ExitCode::FAILURE,
        ),
    }
}

fn parse_state_directory(arguments: &[String]) -> Result<Option<PathBuf>, String> {
    match arguments {
        [] => Ok(None),
        [flag, directory] if flag == "--state-dir" => Ok(Some(PathBuf::from(directory))),
        [flag] if flag == "--state-dir" => Err("--state-dir needs a value".to_owned()),
        [other, ..] => Err(format!("unknown argument: {other}")),
    }
}

/// stdout 印 `ErrorMessage`(與 HTTPS 配對失敗的本文相同),stderr 印給人看的說明。
fn fail(code: ErrorCode, message: &str, exit_code: ExitCode) -> ExitCode {
    eprintln!("{message}");
    let error = crate::connection::error(None, code, message);
    println!("{}", serde_json::to_string(&error).expect("協定訊息可序列化"));
    exit_code
}
