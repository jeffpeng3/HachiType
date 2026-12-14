//! 設定檔路徑解析。
//!
//! 對照前身 `internal/settings/paths.go`。前身直接讀 `runtime.GOOS` 與使用者
//! 家目錄；本 crate 改成由呼叫端傳入資料根目錄，Linux 以外的平台照傳入值使用。

use std::path::{Path, PathBuf};

/// 設定檔名。
pub const FILE_NAME: &str = "settings.json";

/// 回傳資料根目錄下的設定檔路徑。
///
/// Linux 的標準資料目錄是 `~/.local/share/hachitype`，`settings.json` 就直接
/// 放在資料根目錄；其他自訂目錄照用，避免隔離測試或自訂設定互相影響。
pub fn settings_path(data_root: &Path) -> PathBuf {
    data_root.join(FILE_NAME)
}

/// 由個人詞庫檔（例如 `user.json`）推算設定檔路徑。
///
/// 呼叫端傳的是資料根目錄內的檔案時，設定檔與它放在同一個資料根目錄。
pub fn settings_path_for_store(user_store: &Path) -> PathBuf {
    match user_store.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => settings_path(dir),
        _ => settings_path(Path::new(".")),
    }
}
