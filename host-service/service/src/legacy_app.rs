//! 0.56.0 前的 app 只認得 `protocol/compat/0.55` 的列舉值(Swift 封閉列舉):送出前把新值換成舊 app 認得的。

use crate::protocol::{ErrorCode, ServerMessage};

/// 第一個認得 0.56.0 協定新列舉值的 app 版本。
const FIRST_CURRENT_APP_VERSION: (u64, u64, u64) = (0, 56, 0);

/// `hello.app_version` 比 0.56.0 舊、沒給或讀不懂時，視為舊 app。
pub fn is_legacy_app(app_version: Option<&str>) -> bool {
    app_version.and_then(parse_version).is_none_or(|version| version < FIRST_CURRENT_APP_VERSION)
}

/// 取開頭的 `主.次.修訂`;後面接的建置號(例如 `0.56.0 (123)`、`0.56.0-beta`)不看。
pub(crate) fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_digits: String = parts.next()?.chars().take_while(char::is_ascii_digit).collect();
    Some((major, minor, patch_digits.parse().ok()?))
}

/// 0.55.x schema 沒有的錯誤碼換成語意最接近的舊碼(對照寫在 schema 的 ErrorCode 說明);舊碼原樣。
pub fn legacy_error_code(code: ErrorCode) -> ErrorCode {
    match code {
        ErrorCode::ClaudeCliNotFound => ErrorCode::ClaudeNotFound,
        ErrorCode::DevicePendingApproval => ErrorCode::DeviceTokenInvalid,
        ErrorCode::DeviceApprovalClosed
        | ErrorCode::DeviceApprovalCodeMismatch
        | ErrorCode::AgentArgumentNotAllowed
        | ErrorCode::ValueNotOffered
        | ErrorCode::LaunchOptionsUnsupported
        | ErrorCode::BypassPermissionsDisabled
        | ErrorCode::AgentRequestTerminalOnly
        | ErrorCode::ShellLimitReached
        | ErrorCode::ShellNotFound => ErrorCode::InvalidMessage,
        ErrorCode::ClaudeNotSignedIn
        | ErrorCode::ClaudeUsageFailed
        | ErrorCode::AntigravityNotFound
        | ErrorCode::AntigravitySettingsNotJson
        | ErrorCode::AntigravityUnsupported
        | ErrorCode::CodexLauncherExists
        | ErrorCode::CodexLauncherUnsupported
        | ErrorCode::AgentSourceUnavailable
        | ErrorCode::AgentActionUnsupported
        | ErrorCode::AgentActionRefused
        | ErrorCode::AgentRequestChanged
        | ErrorCode::RequestInterrupted
        | ErrorCode::AgentRequestUnknown
        | ErrorCode::YouShouldKnowInvalidStore
        | ErrorCode::YouShouldKnowConflict
        | ErrorCode::YouShouldKnowNotFound
        | ErrorCode::YouShouldKnowNoteChanged
        | ErrorCode::AgentIntegrationHerdrNotFound
        | ErrorCode::AgentIntegrationHerdrTooOld
        | ErrorCode::AgentIntegrationAgentNotFound
        | ErrorCode::AgentIntegrationUnsupported
        | ErrorCode::AgentIntegrationPermissionDenied
        | ErrorCode::AgentIntegrationFailed
        | ErrorCode::CodexPaneTitleConfigNotFound
        | ErrorCode::CodexPaneTitleConfigUnsafe
        | ErrorCode::CodexPaneTitlePermissionDenied
        | ErrorCode::CodexPaneTitleFailed
        | ErrorCode::FilesOutOfScope
        | ErrorCode::FilesNotFound
        | ErrorCode::FilesAlreadyExists
        | ErrorCode::FilesVersionMismatch
        | ErrorCode::FilesTooLarge
        | ErrorCode::FilesNotUtf8
        | ErrorCode::FilesPermissionDenied
        | ErrorCode::FilesNotFile
        | ErrorCode::FilesNotDirectory
        | ErrorCode::FilesKindMismatch
        | ErrorCode::FilesProtected
        | ErrorCode::FilesDiskFull
        | ErrorCode::FilesInUse
        | ErrorCode::FilesUnsupported => ErrorCode::InternalError,
        other => other,
    }
}

/// 送給舊 app 前換掉訊息裡 0.55.x 沒有的錯誤碼。
pub fn for_legacy_app(message: ServerMessage) -> ServerMessage {
    match message {
        ServerMessage::ErrorMessage(mut error) => {
            error.code = legacy_error_code(error.code);
            ServerMessage::ErrorMessage(error)
        }
        ServerMessage::EventsEnded(mut ended) => {
            ended.code = ended.code.map(legacy_error_code);
            ServerMessage::EventsEnded(ended)
        }
        other => other,
    }
}
