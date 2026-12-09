//! 主機檔案管理 `files.*` 的處理(raychiutw/purrdr.host#295、ADR-0031)。#297 只實作 `files.roots`;其餘訊息(schema 已定稿)
//! 在後續票(#298–#302)各自接上,在那之前一律回 `files_unsupported`。所有路徑一律經 `file_scope::FileScope`,不自己碰檔案系統。
//! `welcome.features` 的 `file_management` 旗標等 `files.*` 全部可用後(#303)才宣告。

use std::path::Path;

use crate::connection::error;
use crate::file_roots;
use crate::protocol::{ErrorCode, FilesLimits, FilesRoot, FilesRootsResult, ServerMessage};

/// `files.list` 單頁筆數上限。
pub const LIST_PAGE_SIZE: u64 = 500;
/// `files.download` 單塊上限(原始內容;base64 後遠小於中繼的 64 MiB 單一訊息上限)。
pub const DOWNLOAD_CHUNK_BYTES: u64 = 1024 * 1024;
/// 文字檔讀寫上限。
pub const TEXT_MAXIMUM_BYTES: u64 = 1024 * 1024;
/// 主機端單檔硬上限(避免被當成無限讀取工具;app 的 200 MiB／中繼 10、50 MiB 額度規則由 app 判斷)。
pub const FILE_MAXIMUM_BYTES: u64 = 1024 * 1024 * 1024;

pub fn limits() -> FilesLimits {
    FilesLimits {
        list_page_size: LIST_PAGE_SIZE as i64,
        download_chunk_bytes: DOWNLOAD_CHUNK_BYTES as i64,
        text_maximum_bytes: TEXT_MAXIMUM_BYTES as i64,
        file_maximum_bytes: FILE_MAXIMUM_BYTES as i64,
    }
}

/// `files.roots`:目前允許的根目錄(每次重讀設定檔,主機上改了馬上生效)。
pub fn roots(request_id: String, state_directory: &Path, home: Option<&Path>) -> ServerMessage {
    ServerMessage::FilesRootsResult(FilesRootsResult {
        request_id,
        roots: file_roots::load(state_directory, home)
            .into_iter()
            .map(|root| FilesRoot {
                path: root.path.to_string_lossy().into_owned(),
                is_default: root.is_default,
            })
            .collect(),
        add_command_example: file_roots::add_command_example().to_owned(),
        limits: limits(),
    })
}

/// 還沒實作的 `files.*` 訊息:認得、但這個版本還不能執行。
/// 目前 `files.*` 都已實作,保留給 #303(沒有 `file_management` 旗標時的一致回應)使用。
#[allow(dead_code)]
pub fn unsupported(request_id: String) -> ServerMessage {
    error(Some(request_id), ErrorCode::FilesUnsupported, "this files.* message is not available yet")
}
