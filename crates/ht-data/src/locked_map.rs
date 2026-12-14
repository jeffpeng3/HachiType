//! DATA-5：唯讀開檔並在持有期間防止資料檔被替換。
//!
//! 三個資料檔（日文 pack、注音 lexicon、注音 lm）都用 mmap 零拷貝讀取，
//! 前提是映射期間檔案不被截斷或改寫。開啟時：
//!
//! * Windows 以 `FILE_SHARE_READ` 開啟：其他行程不能以寫入或刪除方式開啟
//!   同一個檔，映射期間不會被截斷或改寫。
//! * Linux 以 `flock(LOCK_SH)` 取共享鎖：合作寫入端（更新器）要先拿專用鎖，
//!   被拒就代表引擎正在使用。非合作寫入仍由 manifest 的 SHA-256 驗證與
//!   ProgramData ACL 擋下。
//!
//! 呼叫端必須把回傳的 [`File`] 留在資料結構裡，鎖才會跟著存活到關閉。

use std::fs::File;
use std::path::Path;

/// 以唯讀開啟 `path`，並依平台取得「期間不被替換」的保證。
pub(crate) fn open_read_locked(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ：只要讀取共享，寫入與刪除都被拒。
        options.share_mode(0x0000_0001);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: fd 由 file 持有，呼叫期間有效；LOCK_NB 不阻塞。
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(file)
}
