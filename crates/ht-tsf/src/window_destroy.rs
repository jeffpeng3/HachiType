//! 把視窗與它的類別交回建立視窗的執行緒銷毀。
//!
//! Win32 的 `DestroyWindow`／`UnregisterClassW` 只能在建立視窗的執行緒上做；
//! TSF 的 COM 物件可能被宿主在別的執行緒放掉最後一個參考，`Drop` 就在那條
//! 執行緒上跑。這裡先確認執行緒，不同執行緒時用 `PostMessageW` 把工作送回
//! 建立執行緒，並等它完成（有上限，卸載不能卡死）。
//!
//! 建立執行緒的視窗程序收到 [`WM_DESTROY_OWNER_WINDOW`] 時呼叫 [`handle`]；
//! 請求本身只在等待端與處理端之間傳遞，處理完由等待端釋放。等待逾時時故意
//! 不釋放：處理端可能稍後才跑到，寧可漏一小塊記憶體，也不要 use-after-free。

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetWindowThreadProcessId, IsWindow, PostMessageW, SetWindowLongW,
    UnregisterClassW, GWLP_USERDATA, WM_APP,
};
use windows_core::PCWSTR;

use crate::log::zlog_always;

/// 私人訊息：建立執行緒收到後銷毀視窗、移除類別並通知等待端。
pub const WM_DESTROY_OWNER_WINDOW: u32 = WM_APP + 0x141;

/// 等建立執行緒收尾的上限；超過就記一行，不讓卸載卡住。
const DESTROY_TIMEOUT_MS: u32 = 2_000;

/// 一次跨執行緒銷毀請求；`done` 由處理端設定。
struct DestroyRequest {
    class: PCWSTR,
    instance: HINSTANCE,
    done: HANDLE,
    /// 處理端銷毀後寫入，等待端在事件 signaled 後讀取（事件提供同步）。
    destroyed: bool,
}

/// 銷毀視窗與它的類別：同一條執行緒直接做，否則交回建立執行緒並等待。
///
/// 回傳是否**確認**視窗已銷毀（ST-14）：同執行緒直接以 `IsWindow`
/// 核對，跨執行緒由處理端回報。逾時或送不出訊息回 `false` 並記 log，
/// 呼叫端據此知道 DLL 還不能卸載乾淨。
/// `class` 必須是靜態的類別名稱（`w!("...")`），它會在請求裡傳到另一條執行緒。
pub fn destroy_on_owner(hwnd: HWND, class: PCWSTR, instance: HINSTANCE, label: &str) -> bool {
    if hwnd.is_invalid() {
        return true;
    }
    unsafe {
        let mut pid = 0u32;
        let owner = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if owner == GetCurrentThreadId() {
            let destroyed = destroy_now(hwnd, class, instance);
            if !destroyed {
                zlog_always!(
                    "視窗：{label} 同執行緒銷毀未確認 hwnd={:#x}",
                    hwnd.0 as usize
                );
            }
            return destroyed;
        }
        let Ok(event) = CreateEventW(None, true, false, None) else {
            zlog_always!(
                "視窗：{label} 無法建立完成事件，改在目前執行緒銷毀 hwnd={:#x}",
                hwnd.0 as usize
            );
            return destroy_now(hwnd, class, instance);
        };
        let request = Box::into_raw(Box::new(DestroyRequest {
            class,
            instance,
            done: event,
            // 處理端銷毀後才寫入；事件 signaled 前等待端不會讀。
            destroyed: false,
        }));
        let posted = PostMessageW(
            Some(hwnd),
            WM_DESTROY_OWNER_WINDOW,
            WPARAM(0),
            LPARAM(request as isize),
        );
        if let Err(error) = posted {
            zlog_always!(
                "視窗：{label} 無法把銷毀工作送回建立執行緒 hwnd={:#x} owner={owner}：{error}",
                hwnd.0 as usize
            );
            let _ = CloseHandle(event);
            drop(Box::from_raw(request));
            return false;
        }
        let waited = WaitForSingleObject(event, DESTROY_TIMEOUT_MS);
        if waited != WAIT_OBJECT_0 {
            // 處理端可能稍後才跑到：請求與事件刻意不釋放。
            zlog_always!(
                "視窗：{label} 等建立執行緒銷毀逾時 hwnd={:#x} owner={owner} wait={:?}",
                hwnd.0 as usize,
                waited
            );
            return false;
        }
        let destroyed = (*request).destroyed;
        drop(Box::from_raw(request));
        let _ = CloseHandle(event);
        if destroyed {
            zlog_always!(
                "視窗：{label} 已由建立執行緒銷毀並確認 hwnd={:#x} owner={owner}",
                hwnd.0 as usize
            );
        } else {
            zlog_always!(
                "視窗：{label} 建立執行緒回報銷毀未確認 hwnd={:#x} owner={owner}",
                hwnd.0 as usize
            );
        }
        destroyed
    }
}

/// 建立執行緒的視窗程序收到 [`WM_DESTROY_OWNER_WINDOW`] 時呼叫。
unsafe fn destroy_now(hwnd: HWND, class: PCWSTR, instance: HINSTANCE) -> bool {
    let _ = SetWindowLongW(hwnd, GWLP_USERDATA, 0);
    let _ = DestroyWindow(hwnd);
    // 同一行程還有多個 service 時會失敗，留給最後一個離開才移除。
    let _ = UnregisterClassW(class, Some(instance));
    !IsWindow(Some(hwnd)).as_bool()
}

/// 視窗程序分支：銷毀視窗、移除類別，最後通知等待端。
///
/// # Safety
///
/// `lparam` 必須是 [`destroy_on_owner`] 送出的 [`WM_DESTROY_OWNER_WINDOW`]
/// 請求指標，且同一請求只能處理一次；`hwnd` 必須是該請求要銷毀的視窗。
pub unsafe fn handle(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let request = lparam.0 as *mut DestroyRequest;
    if request.is_null() {
        return LRESULT(0);
    }
    let class = (*request).class;
    let instance = (*request).instance;
    (*request).destroyed = destroy_now(hwnd, class, instance);
    let _ = SetEvent((*request).done);
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_core::w;

    /// 無效的視窗（HWND 為 null）不需要真的呼叫 Win32 就算銷毀完成。
    #[test]
    fn invalid_window_needs_no_owner_round_trip() {
        let hwnd = HWND(std::ptr::null_mut());
        assert!(destroy_on_owner(
            hwnd,
            w!("htTestWindowClass"),
            HINSTANCE::default(),
            "test"
        ));
    }

    /// 視窗程序收到空的 request 指標時直接回 0，不解參考。
    #[test]
    fn owner_window_message_ignores_null_request() {
        let result = unsafe { handle(HWND(std::ptr::null_mut()), LPARAM(0)) };
        assert_eq!(result.0, 0);
    }
}
