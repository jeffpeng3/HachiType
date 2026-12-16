//! 診斷紀錄與 COM 邊界的共用設施（T6 從 T7a 的過渡實作改接真正的 crate 層）。
//!
//! 只記事件與錯誤，不記任何輸入的文字（隱私）。Windows 上寫
//! `%LOCALAPPDATA%\hachitype\tsf.log`；目錄不存在時改送 OutputDebugString。
//! Linux host 上只保留去重語意，不產生輸出，讓 `cargo check --workspace` 能通過。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_core::{BOOL, HRESULT};

const MAX_BYTES: u64 = 4 << 20;
const ONCE_LIMIT: usize = 32;

// 測試用：這一條執行緒實際送進 [`log`] 的次數。
//
// 用 thread-local 是為了不讓平行測試互相干擾；正式版不存在。
#[cfg(test)]
thread_local! {
    static TEST_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 測試用：`0` 未設定、`1` 強制關閉、`2` 強制開啟。
#[cfg(test)]
static DEBUG_OVERRIDE: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
fn test_debug_override() -> Option<bool> {
    match DEBUG_OVERRIDE.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// 測試用：目前執行緒的實際寫入次數。
#[cfg(test)]
pub(crate) fn test_write_count() -> usize {
    TEST_WRITES.with(std::cell::Cell::get)
}

/// 目前仍然活著的 COM 物件數量，供 DLL 的 `DllCanUnloadNow` 判斷能否卸載。
/// LangBar 的背景工作與 edit session 也會計入，避免執行緒還在跑就被卸載。
pub static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

/// 建立一個 COM 物件時計入 DLL 參考。
pub fn object_created() {
    LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
}

/// 釋放一個 COM 物件時扣掉 DLL 參考。
pub fn object_destroyed() {
    LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
}

fn path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(base).join("hachitype");
    if dir.is_dir() {
        Some(dir.join("tsf.log"))
    } else {
        None
    }
}

/// 除錯紀錄是否開啟：只有 `%LOCALAPPDATA%\hachitype\tsf-debug` 這個檔案存在時才寫
/// （會記按鍵的虛擬鍵碼，等於記下輸入內容，日常不可開啟）。
///
/// SEC-12：**每次呼叫都重新檢查旗標檔**，不快取。舊版用 `OnceLock`
/// 在行程生命週期內固定，旗標檔刪掉也關不掉，宿主不重啟就一直記錄
/// 鍵碼。開啟時每個行程記一行警告，關閉後再開啟會再警告一次。
pub fn debug_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = test_debug_override() {
        return on;
    }
    debug_flag_present()
}

fn debug_flag_present() -> bool {
    use std::sync::atomic::AtomicBool;
    static WARNED: AtomicBool = AtomicBool::new(false);
    let enabled = std::env::var_os("LOCALAPPDATA")
        .map(|b| {
            PathBuf::from(b)
                .join("hachitype")
                .join("tsf-debug")
                .is_file()
        })
        .unwrap_or(false);
    if enabled {
        if !WARNED.swap(true, Ordering::Relaxed) {
            log("警告：tsf-debug 已開啟，診斷紀錄會包含按鍵虛擬鍵碼；用完請刪除 tsf-debug 旗標檔");
        }
    } else {
        WARNED.store(false, Ordering::Relaxed);
    }
    enabled
}

/// 寫一行事件紀錄（不含文字）。
pub fn log(msg: &str) {
    #[cfg(test)]
    TEST_WRITES.with(|count| count.set(count.get() + 1));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = format!("{} pid={} {}\n", now, std::process::id(), msg);
    if let Some(p) = path() {
        restrict_log_acl_once(&p);
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.len() > MAX_BYTES {
                let _ = std::fs::remove_file(&p);
            }
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
            let _ = f.write_all(line.as_bytes());
            return;
        }
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
        use windows_core::PCWSTR;
        let mut wide: Vec<u16> = format!("ht-tsf: {line}").encode_utf16().collect();
        wide.push(0);
        unsafe { OutputDebugStringW(PCWSTR::from_raw(wide.as_ptr())) };
    }
    #[cfg(not(windows))]
    {
        let _ = line;
    }
}

/// SEC-13（TSF 部分）：把 tsf.log 的 DACL 收緊為只有目前使用者。
///
/// log 可能含鍵碼（debug 開啟時），預設繼承目錄 ACL；目錄本身的 ACL
/// 屬安裝器／個人資料範圍（A／C 區），這裡只處理 log 檔本身：每個
/// 行程第一次寫入前設定一次 protected DACL。檔案由我們建立或已存在
/// 都適用；設定失敗不擋紀錄（log 不能反過來弄壞輸入），只放棄收緊。
/// PARTIAL：建立與收緊之間有短暫空窗，且目錄 ACL 不在此處理。
fn restrict_log_acl_once(path: &std::path::Path) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        restrict_private_file(path);
    });
}

/// 把一個可能含輸入文字的檔案（`tsf.log`、debug 錄製的 trace）權限收緊成
/// 只有目前使用者可讀寫：Windows 設 protected DACL（同 tsf.log 的 SEC-13），
/// Unix 測試環境設 0600。失敗不擋寫入（診斷／錄製不能反過來弄壞輸入）。
pub(crate) fn restrict_private_file(path: &std::path::Path) {
    #[cfg(windows)]
    restrict_log_acl(path);
    #[cfg(not(windows))]
    {
        // Unix 測試環境：0600。
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(windows)]
fn restrict_log_acl(path: &std::path::Path) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR,
    };

    let Some(sid) = ht_transport::current_user_sid() else {
        return;
    };
    // 先確保檔案存在，SetNamedSecurityInfoW 才有對象。
    if OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .is_err()
    {
        return;
    }
    let sddl = format!("D:P(A;;GA;;;{sid})");
    let wide_sddl: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: wide_sddl 以 NUL 結尾；descriptor／size 是輸出指標。
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR::from_raw(wide_sddl.as_ptr()),
            1,
            &mut descriptor,
            Some(&mut size),
        )
    };
    if converted.is_err() || descriptor.0.is_null() {
        return;
    }
    let mut dacl_present = windows_core::BOOL(0);
    let mut dacl = std::ptr::null_mut();
    let mut dacl_defaulted = windows_core::BOOL(0);
    // SAFETY: descriptor 由上面的轉換函式配置，DACL 指標指向其內部。
    let got = unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &mut dacl_present,
            &mut dacl,
            &mut dacl_defaulted,
        )
    };
    if got.is_ok() && dacl_present.as_bool() && !dacl.is_null() {
        let wide_path: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide_path 以 NUL 結尾；dacl 在 descriptor 釋放前有效。
        let _ = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR::from_raw(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl),
                None,
            )
        };
    }
    // SAFETY: descriptor 由 SDDL 轉換函式配置，只釋放一次。
    unsafe {
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(descriptor.0)));
    }
}

/// 同一則訊息每個行程只記一次，最多 [`ONCE_LIMIT`] 則。訊息不可含文字或鍵碼。
pub fn once(msg: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ONCE_LIMIT && !seen.iter().any(|m| m == msg) {
        seen.push(msg.to_owned());
        log(msg);
    }
}

/// 宿主程式的執行檔名稱（不含路徑）。
pub fn exe_name() -> &'static str {
    use std::sync::OnceLock;
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "?".into())
    })
}

/// panic 時記下發生位置（檔案:行號），再由 [`guarded`] 記下攔截到的入口。
///
/// ST-13：串接原本的 hook，不取代。宿主或 runtime 先裝的 hook（例如
/// 崩潰回報）照常收到通知；我們的 log 失敗也不能擋住它。只裝一次，
/// 重複呼叫不疊加。
pub fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "?".into());
            // log 本身 panic（例如磁碟錯誤路徑）不能吞掉原本的通知。
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                log(&format!("panic 位置：{at}"));
            }));
            previous(info);
        }));
    });
}

/// 攔截 panic：COM 邊界不得 unwind（漏一個，panic 穿過 FFI 就終止宿主）。
///
/// 一般 COM 方法用這個：panic 時回 `E_FAIL`。按鍵邊界要用 [`guarded_bool`]。
pub fn guarded<T, F: FnOnce() -> windows_core::Result<T>>(
    what: &str,
    f: F,
) -> windows_core::Result<T> {
    guarded_with(what, Err(e_fail()), || {}, f)
}

/// 按鍵邊界的攔截：panic 時降級成「這個鍵我不處理」（`Ok(FALSE)`）。
///
/// 回 `FALSE` 而不是 `E_FAIL`：TSF 對按鍵回錯誤碼的行為各家宿主不一致，
/// 「沒處理」是每一家都懂的意思，那一鍵會原樣送進文件。
pub fn guarded_bool<F: FnOnce() -> windows_core::Result<BOOL>>(
    what: &str,
    f: F,
) -> windows_core::Result<BOOL> {
    guarded_bool_with(what, || {}, f)
}

/// 同 [`guarded_bool`]，額外帶一個 panic 後的重設動作。
///
/// `service` 用這個把組字狀態歸零；`log.rs` 不依賴 `service`，避免循環。
pub fn guarded_bool_with<F, G>(what: &str, on_panic: G, f: F) -> windows_core::Result<BOOL>
where
    F: FnOnce() -> windows_core::Result<BOOL>,
    G: FnOnce(),
{
    guarded_with(what, Ok(BOOL(0)), on_panic, f)
}

/// 攔截 panic 並降級成 `fallback`；panic 後先執行 `on_panic` 再回降級值。
///
/// `on_panic` 是狀態重設，本身不得再 panic：這裡再包一層 `catch_unwind`，
/// 失敗只記 log，仍然回 `fallback`。
pub fn guarded_with<T, F, G>(what: &str, fallback: T, on_panic: G, f: F) -> T
where
    F: FnOnce() -> T,
    G: FnOnce(),
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 注入點一定要在閉包裡：放外面就等於沒有保護，panic 會直接穿過 COM 邊界。
        maybe_panic(what);
        f()
    })) {
        Ok(value) => value,
        Err(_) => {
            log(&format!("panic 已攔截：{what}"));
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(on_panic)).is_err() {
                log(&format!("panic 後重設失敗：{what}"));
            }
            fallback
        }
    }
}

/// `E_FAIL`：不依賴 windows crate 的 target-specific 常數。
fn e_fail() -> windows_core::Error {
    windows_core::Error::from_hresult(HRESULT(0x8000_4005u32 as i32))
}

/// `panic-test` 的注入點：`%LOCALAPPDATA%\hachitype\panic.on` 的內容是 `what` 的子字串時炸一次。
///
/// 只在 `panic-test` feature 開啟時編譯，預設關閉，release DLL 不受影響。
#[cfg(feature = "panic-test")]
fn maybe_panic(what: &str) {
    let Some(dir) = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|base| base.join("hachitype"))
    else {
        return;
    };
    if !take_panic_request(&dir, what) {
        return;
    }
    panic!("panic-test：在「{what}」故意炸一次（來自 panic.on）");
}

/// 讀 `dir/panic.on`：內容比對 `what` 的子字串，符合就**先刪檔**再回 true（只炸一次）。
#[cfg(feature = "panic-test")]
fn take_panic_request(dir: &std::path::Path, what: &str) -> bool {
    let file = dir.join("panic.on");
    let Ok(want) = std::fs::read_to_string(&file) else {
        return false;
    };
    let want = want.trim();
    if want.is_empty() || !what.contains(want) {
        return false;
    }
    // 先刪再炸：反過來就刪不掉，使用者會卡在每一鍵都炸的狀態。
    let _ = std::fs::remove_file(&file);
    true
}

/// 正式版什麼都不做，而且會被整個最佳化掉。
#[cfg(not(feature = "panic-test"))]
#[inline(always)]
fn maybe_panic(_what: &str) {}

#[allow(unused_macros)]
macro_rules! zlog {
    ($($arg:tt)*) => {
        if $crate::log::debug_enabled() {
            $crate::log::log(&format!($($arg)*))
        }
    };
}
/// 錯誤與狀態轉換用：不受 debug 旗標限制，一定要留下紀錄。
#[allow(unused_macros)]
macro_rules! zlog_always {
    ($($arg:tt)*) => { $crate::log::log(&format!($($arg)*)) };
}
#[allow(unused_macros)]
macro_rules! zdebug {
    ($($arg:tt)*) => {
        if $crate::log::debug_enabled() {
            $crate::log::log(&format!("debug {}", format!($($arg)*)))
        }
    };
}
#[allow(unused_imports)] // Linux 上只有 session 編譯，macro 沒有使用端。
pub(crate) use zdebug;
#[allow(unused_imports)]
pub(crate) use zlog;
#[allow(unused_imports)]
pub(crate) use zlog_always;

/// debug 診斷用的組字字串：最多 80 個字元，超過時補 `…`。
#[cfg(any(windows, test))]
fn clip_debug(text: &str) -> String {
    const MAX_CHARS: usize = 80;
    let mut chars = text.chars();
    let mut clipped: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        clipped.push('…');
    }
    clipped
}

/// 一次引擎回應的單行診斷（只在 `tsf-debug` 開啟時由呼叫端輸出）。
///
/// 只帶組字字串與候選狀態，不含視窗標題或文件內容。
#[cfg(any(windows, test))]
pub(crate) fn engine_reply_line(
    key: &str,
    handled: bool,
    preedit: &str,
    cursor: usize,
    candidates: usize,
    selected: i64,
    commit: &str,
) -> String {
    format!(
        "組字 key={} handled={} preedit={:?} cursor={} cands={} sel={} commit={:?}",
        key.replace(['\r', '\n'], " "),
        handled,
        clip_debug(preedit),
        cursor,
        candidates,
        selected,
        clip_debug(commit)
    )
}

/// 一次 idle 回應的單行診斷；idle 只關心目前組字內容。
#[cfg(any(windows, test))]
pub(crate) fn idle_reply_line(preedit: &str) -> String {
    format!("組字 idle 回應 preedit={:?}", clip_debug(preedit))
}

/// 把 Rust 字串轉成以 NUL 結尾的 UTF-16（給 Win32 的 PCWSTR 用）。
#[cfg(windows)]
pub(crate) fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 一般事件的閘門測試會改全域旗標；同一時間只能有一個。
    static GATE_LOCK: Mutex<()> = Mutex::new(());

    struct GateOverride(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl GateOverride {
        fn set(on: Option<bool>) -> Self {
            let guard = GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            DEBUG_OVERRIDE.store(
                match on {
                    Some(false) => 1,
                    Some(true) => 2,
                    None => 0,
                },
                Ordering::Relaxed,
            );
            Self(guard)
        }
    }

    impl Drop for GateOverride {
        fn drop(&mut self) {
            DEBUG_OVERRIDE.store(0, Ordering::Relaxed);
        }
    }

    /// 一般 `zlog!` 沒開 debug 時連 `log()` 都不呼叫，所以不會開檔。
    #[test]
    fn zlog_does_not_write_without_the_debug_flag() {
        let _gate = GateOverride::set(Some(false));
        let before = test_write_count();
        zlog!("一般事件：沒有 debug 旗標");
        assert_eq!(test_write_count(), before, "一般事件不得開檔或寫入");
    }

    #[test]
    fn zlog_writes_when_the_debug_flag_is_on() {
        let _gate = GateOverride::set(Some(true));
        let before = test_write_count();
        zlog!("一般事件：開了 debug");
        assert_eq!(test_write_count(), before + 1);
    }

    /// 錯誤與狀態轉換不受 debug 旗標影響：這是連線失敗唯一會留下的線索。
    #[test]
    fn zlog_always_writes_even_without_the_debug_flag() {
        let _gate = GateOverride::set(Some(false));
        let before = test_write_count();
        zlog_always!("連線失敗：測試");
        assert_eq!(test_write_count(), before + 1);
    }

    #[test]
    fn engine_reply_line_keeps_the_diagnostic_fields_on_one_line() {
        let line = engine_reply_line("Backspace", true, "わたし", 2, 5, 1, "");
        assert_eq!(
            line,
            "組字 key=Backspace handled=true preedit=\"わたし\" cursor=2 cands=5 sel=1 commit=\"\""
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn engine_reply_line_clips_preedit_and_commit_at_80_chars() {
        let long = "あ".repeat(81);
        let line = engine_reply_line("a", true, &long, 0, 0, 0, &long);
        let clipped = format!("\"{}\u{2026}\"", "あ".repeat(80));
        assert!(line.contains(&format!("preedit={clipped}")));
        assert!(line.contains(&format!("commit={clipped}")));

        let exactly = "い".repeat(80);
        let line = engine_reply_line("a", true, &exactly, 0, 0, 0, "");
        assert!(!line.contains('\u{2026}'), "80 個字元不截斷");
    }

    #[test]
    fn idle_reply_line_only_reports_the_preedit() {
        assert_eq!(
            idle_reply_line("わたし"),
            "組字 idle 回應 preedit=\"わたし\""
        );
        let line = idle_reply_line(&"あ".repeat(81));
        assert_eq!(
            line,
            format!("組字 idle 回應 preedit=\"{}\u{2026}\"", "あ".repeat(80))
        );
    }

    /// 按鍵邊界 panic 要降級成「沒處理」，不是 E_FAIL：那一鍵原樣送進文件。
    #[test]
    fn guarded_bool_panic_returns_false() {
        let r = guarded_bool("OnKeyDown", || panic!("裝的"));
        assert_eq!(r.unwrap(), BOOL(0), "panic 要回 Ok(FALSE)");
    }

    #[test]
    fn guarded_bool_passes_value_through() {
        let r = guarded_bool("OnKeyDown", || Ok(BOOL(1)));
        assert!(r.unwrap().as_bool(), "沒 panic 時原樣回傳");
    }

    /// 一般 COM 方法維持 E_FAIL，只有按鍵邊界降級成 FALSE。
    #[test]
    fn guarded_panic_returns_e_fail() {
        let r: windows_core::Result<()> = guarded("DoEditSession", || panic!("裝的"));
        assert_eq!(r.unwrap_err().code(), HRESULT(0x8000_4005u32 as i32));
    }

    /// panic 後要先重設狀態，才回降級值。
    #[test]
    fn guarded_bool_runs_reset_after_panic() {
        let reset = Cell::new(false);
        let r = guarded_bool_with("OnKeyDown", || reset.set(true), || panic!("裝的"));
        assert!(!r.unwrap().as_bool());
        assert!(reset.get(), "panic 後要呼叫重設");
    }

    #[test]
    fn reset_not_called_without_panic() {
        let reset = Cell::new(false);
        let r = guarded_bool_with("OnKeyDown", || reset.set(true), || Ok(BOOL(0)));
        assert!(!r.unwrap().as_bool());
        assert!(!reset.get(), "沒 panic 不該重設");
    }

    /// 重設本身 panic 也不能穿出去，降級值照樣回。
    #[test]
    fn reset_panic_does_not_escape() {
        let r = guarded_bool_with("OnKeyDown", || panic!("重設也炸"), || panic!("裝的"));
        assert!(!r.unwrap().as_bool(), "重設失敗仍要回 Ok(FALSE)");
    }

    #[cfg(feature = "panic-test")]
    fn panic_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ht-tsf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 注入只炸一次：先刪檔再炸，下一次按鍵才能驗「重設後還能組字」。
    #[cfg(feature = "panic-test")]
    #[test]
    fn panic_request_is_one_shot() {
        let dir = panic_dir("panic-once");
        std::fs::write(dir.join("panic.on"), "OnKey\n").unwrap();
        assert!(take_panic_request(&dir, "OnKeyDown"), "子字串比對要命中");
        assert!(
            !take_panic_request(&dir, "OnKeyDown"),
            "炸完就刪檔，只炸一次"
        );
        assert!(!dir.join("panic.on").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 沒命中的邊界不能把注入檔吃掉。
    #[cfg(feature = "panic-test")]
    #[test]
    fn panic_request_keeps_file_for_other_boundaries() {
        let dir = panic_dir("panic-keep");
        std::fs::write(dir.join("panic.on"), "OnKeyDown").unwrap();
        assert!(!take_panic_request(&dir, "OnSetFocus"));
        assert!(dir.join("panic.on").exists(), "沒命中不能刪檔");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
