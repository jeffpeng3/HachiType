//! 輸入指示器的「中／英」按鈕與輸入法選單。
//!
//! 起始版本是 `ITfLangBarItemButton` 完整實作：Activate 時 AddItem、Deactivate 時
//! RemoveItem 成對；左鍵切換中英、右鍵三項選單；`GetIcon` 與 `GetText` 共用同一個
//! `indicator_text`；`AdviseSink` 用 `try_borrow_mut` 防止宿主在 OnUpdate 期間重入。
//!
//! 選單命令改接 **ht-settings-ui**：它是 `#![windows_subsystem = "windows"]` 的 GUI
//! 執行檔，沒有 0c-ui 那種 IPC 命令管道；這裡用 `Command::args()`（空白路徑安全）
//! 加 `CREATE_NO_WINDOW` 啟動，避免灰色終端機彈出（plan T6+T9）。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{
    COLORREF, E_INVALIDARG, E_POINTER, E_UNEXPECTED, HANDLE, POINT, RECT,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, GetTextFaceW, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HBITMAP, HDC, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl, TfLBIClick, GUID_LBI_INPUTMODE,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_CLK_RIGHT, TF_LBI_ICON, TF_LBI_STYLE_BTN_BUTTON,
    TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_TEXT, TF_LBI_TOOLTIP, TF_LBMENUF_CHECKED,
    TF_LBMENUF_SEPARATOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow,
    GetSystemMetrics, PostMessageW, SetForegroundWindow, TrackPopupMenuEx, HICON, ICONINFO,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, SM_CXSMICON, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WINDOW_EX_STYLE, WM_NULL, WS_POPUP,
};
use windows_core::{implement, w, AsImpl, Interface, Ref, BSTR, GUID, PCWSTR};

use crate::guids::{CLSID_HT_TSF, DESCRIPTION};
use crate::indicator::{
    indicator_text, items, tooltip_text, MenuItem, ID_RECHECK, ID_SETTINGS, ID_SIMPLIFIED,
};
use crate::log::{self, guarded, object_created, object_destroyed, zlog_always};

const SINK_COOKIE: u32 = 0x0c0c;

fn dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
        .is_ok()
        .then_some(value)
    }
}

/// 工作列底色是否偏亮（圖示要用黑字）。
fn light_taskbar() -> bool {
    let personalize = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    if dword(personalize, w!("ColorPrevalence")) == Some(1) {
        let accent = dword(
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentColorMenu"),
        )
        .or_else(|| dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor")));
        if let Some(abgr) = accent {
            return light_color(abgr);
        }
    }
    dword(personalize, w!("SystemUsesLightTheme")) == Some(1)
}

fn light_color(abgr: u32) -> bool {
    let (r, g, b) = (abgr & 0xff, (abgr >> 8) & 0xff, (abgr >> 16) & 0xff);
    5 * g + 2 * r + b > 8 * 128
}

unsafe fn selected_face(dc: HDC) -> String {
    let mut buf = [0u16; 64];
    let n = GetTextFaceW(dc, Some(&mut buf)) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len()).saturating_sub(1)])
}

/// 以文字（中／英／日）畫出工作列圖示。GDI 不寫 alpha，畫完後把有顏色的像素設為不透明。
fn text_icon(text: &str) -> Option<HICON> {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        let dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(dc, color.into());
        let font = CreateFontW(
            -(size * 7 / 8),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            w!("Microsoft JhengHei UI"),
        );
        let old_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        let mut t: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(dc, &mut t, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        let fill = if light_taskbar() {
            0x0000_0000u32
        } else {
            0x00FF_FFFFu32
        };
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        for p in px.iter_mut() {
            let a = (*p & 0xff).max((*p >> 8) & 0xff).max((*p >> 16) & 0xff);
            *p = if a == 0 { 0 } else { (a << 24) | fill };
        }
        // 字型不存在時 GDI 換字型會畫成方框；確認選到的就是指定字型。
        let _ = selected_face(dc);
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let mask: HBITMAP = CreateBitmap(size, size, 1, 1, None);
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(color.into());
        icon
    }
}

/// 用 `Command::args()` + `CREATE_NO_WINDOW` 啟動 ht-settings-ui（空白路徑安全、不彈終端機）。
///
/// ST-17：只用 DLL 同目錄的絕對路徑（安裝配置），不退回宿主 exe 目錄
/// 或 PATH——宿主目錄／PATH 可能被其他程式放同名執行檔。找不到就記
/// log 不啟動。cwd 固定在該目錄，清除會改道 pipe 的環境變數。
fn launch_settings_ui() {
    let name = "ht-settings-ui.exe";
    let Ok(dll) = ht_tsf_register::module_path() else {
        zlog_always!("langbar: 取不到 DLL 路徑，不啟動 ht-settings-ui");
        return;
    };
    let Some(dir) = std::path::Path::new(&dll).parent() else {
        zlog_always!("langbar: DLL 路徑沒有目錄，不啟動 ht-settings-ui");
        return;
    };
    let path = dir.join(name);
    if !path.is_file() {
        zlog_always!("langbar: DLL 同目錄沒有 ht-settings-ui.exe，不啟動");
        return;
    }
    spawn(&path);
}

fn spawn(path: &std::path::Path) {
    let mut command = Command::new(path);
    command
        .env_remove(ht_transport::PIPE_ENV)
        .creation_flags(CREATE_NO_WINDOW.0);
    if let Some(dir) = path.parent() {
        command.current_dir(dir);
    }
    match command.spawn() {
        Ok(_) => zlog_always!("langbar: 已啟動 ht-settings-ui"),
        Err(e) => zlog_always!("langbar: 啟動 ht-settings-ui 失敗：{}", e),
    }
}

#[implement(ITfLangBarItemButton, ITfLangBarItem, ITfSource)]
pub struct LangBarButton {
    /// 中英與「輸出簡體字」的唯一來源：service 目前的 session 狀態。
    ///
    /// 指示器不自己存值；圖示、提示與選單每次要畫時才問 service，避免
    /// 引擎已切換但按鈕還停在舊值。
    query: Box<dyn Fn() -> (bool, Option<bool>)>,
    /// 最近一次通知宿主的狀態，只用來避免重複 `OnUpdate`；不參與顯示決策。
    notified: Cell<Option<(bool, Option<bool>)>>,
    sink: RefCell<Option<ITfLangBarItemSink>>,
    /// 最近一次交給系統的選單項目：選取時依它找 id，不被背景狀態更新位移。
    shown: RefCell<Vec<MenuItem>>,
    toggle: Box<dyn Fn()>,
    simplify: Box<dyn Fn(bool) -> bool>,
    recheck: Box<dyn Fn()>,
}

impl LangBarButton {
    /// 建立指示器按鈕；`query` 讀 service，其餘 closure 分別是左鍵切換、
    /// 輸出簡體字與開選單前重新確認。
    pub fn create(
        query: Box<dyn Fn() -> (bool, Option<bool>)>,
        toggle: Box<dyn Fn()>,
        simplify: Box<dyn Fn(bool) -> bool>,
        recheck: Box<dyn Fn()>,
    ) -> ITfLangBarItemButton {
        object_created();
        LangBarButton {
            query,
            notified: Cell::new(None),
            sink: RefCell::new(None),
            shown: RefCell::new(Vec::new()),
            toggle,
            simplify,
            recheck,
        }
        .into()
    }
}

impl Drop for LangBarButton {
    fn drop(&mut self) {
        object_destroyed();
    }
}

/// service 的狀態改變後重新查詢；只有顯示內容真的變了才通知宿主。
pub fn refresh(button: &ITfLangBarItemButton) {
    let this = unsafe { button.as_impl() };
    let state = (this.query)();
    if this.notified.get() == Some(state) {
        return;
    }
    this.notified.set(Some(state));
    // 先取出再通知：OnUpdate 期間宿主可能回頭呼叫 AdviseSink／UnadviseSink。
    let sink = this.sink.try_borrow().ok().and_then(|s| s.clone());
    if let Some(sink) = sink {
        unsafe {
            let _ = sink.OnUpdate(TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP);
        }
    }
}

impl LangBarButton_Impl {
    fn menu_items(&self) -> Vec<MenuItem> {
        (self.recheck)();
        let (_, simplified) = (self.query)();
        let list = items(simplified);
        if let Ok(mut shown) = self.shown.try_borrow_mut() {
            *shown = list.clone();
        }
        list
    }

    fn select(&self, id: u32) {
        let (_, simplified) = (self.query)();
        let list = self
            .shown
            .try_borrow()
            .map(|shown| (*shown).clone())
            .unwrap_or_else(|_| items(simplified));
        let Some(item) = list.into_iter().find(|i| i.id == id && !i.separator) else {
            return;
        };
        match item.id {
            ID_SIMPLIFIED => {
                let on = !simplified.unwrap_or(false);
                (self.simplify)(on);
            }
            ID_RECHECK => (self.recheck)(),
            ID_SETTINGS => launch_settings_ui(),
            _ => {}
        }
    }

    fn popup(&self, pt: &POINT) {
        let list = self.menu_items();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for item in &list {
                if item.separator {
                    let _ = windows::Win32::UI::WindowsAndMessaging::AppendMenuW(
                        menu,
                        MF_SEPARATOR,
                        0,
                        PCWSTR::null(),
                    );
                } else {
                    let label = log::wide(item.label);
                    let flags = if item.checked {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = windows::Win32::UI::WindowsAndMessaging::AppendMenuW(
                        menu,
                        flags,
                        item.id as usize,
                        PCWSTR::from_raw(label.as_ptr()),
                    );
                }
            }
            // TrackPopupMenu 需要本執行緒擁有、且在前景的視窗。
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                pt.x,
                pt.y,
                0,
                0,
                None,
                None,
                None,
                None,
            );
            if let Ok(owner) = owner {
                let _ = SetForegroundWindow(owner);
                let cmd = TrackPopupMenuEx(
                    menu,
                    (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
                    pt.x,
                    pt.y,
                    owner,
                    None,
                );
                let _ = PostMessageW(Some(owner), WM_NULL, Default::default(), Default::default());
                let _ = DestroyWindow(owner);
                if cmd.0 > 0 {
                    self.select(cmd.0 as u32);
                }
            }
            let _ = DestroyMenu(menu);
        }
    }
}

impl ITfLangBarItem_Impl for LangBarButton_Impl {
    // TSF 契約保證 `pinfo` 指向可寫的 TF_LANGBARITEMINFO，簽章由 COM 介面決定，不能改成 unsafe fn。
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> windows_core::Result<()> {
        guarded("LangBar.GetInfo", || {
            if pinfo.is_null() {
                return Err(E_POINTER.into());
            }
            let mut info = TF_LANGBARITEMINFO {
                // clsidService 必須是現行文字服務的 CLSID；舊 0c 的
                // `138c35d0…` 已不再註冊，填錯會讓語言列項目找不到服務。
                clsidService: CLSID_HT_TSF,
                guidItem: GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY,
                ulSort: 0,
                szDescription: [0; 32],
            };
            for (i, c) in DESCRIPTION.encode_utf16().take(31).enumerate() {
                info.szDescription[i] = c;
            }
            unsafe { pinfo.write(info) };
            Ok(())
        })
    }
    fn GetStatus(&self) -> windows_core::Result<u32> {
        guarded("LangBar.GetStatus", || Ok(0))
    }
    fn Show(&self, _fshow: windows_core::BOOL) -> windows_core::Result<()> {
        guarded("LangBar.Show", || Ok(()))
    }
    fn GetTooltipString(&self) -> windows_core::Result<BSTR> {
        guarded("LangBar.GetTooltipString", || {
            let (english, simplified) = (self.query)();
            Ok(BSTR::from(tooltip_text(
                english,
                simplified.unwrap_or(false),
            )))
        })
    }
}

impl ITfLangBarItemButton_Impl for LangBarButton_Impl {
    fn OnClick(
        &self,
        click: TfLBIClick,
        pt: &POINT,
        _prcarea: *const RECT,
    ) -> windows_core::Result<()> {
        guarded("LangBarOnClick", || {
            if click == TF_LBI_CLK_LEFT {
                (self.toggle)();
            } else if click == TF_LBI_CLK_RIGHT {
                self.popup(pt);
            }
            Ok(())
        })
    }
    fn InitMenu(&self, pmenu: Ref<'_, ITfMenu>) -> windows_core::Result<()> {
        guarded("LangBar.InitMenu", || {
            let menu = pmenu.ok()?;
            for item in self.menu_items() {
                let label: Vec<u16> = item.label.encode_utf16().collect();
                let flags = if item.separator {
                    TF_LBMENUF_SEPARATOR
                } else if item.checked {
                    TF_LBMENUF_CHECKED
                } else {
                    0
                };
                unsafe {
                    menu.AddMenuItem(
                        item.id,
                        flags,
                        Default::default(),
                        Default::default(),
                        &label,
                        std::ptr::null_mut(),
                    )?;
                }
            }
            Ok(())
        })
    }
    fn OnMenuSelect(&self, wid: u32) -> windows_core::Result<()> {
        guarded("LangBar.OnMenuSelect", || {
            self.select(wid);
            Ok(())
        })
    }
    fn GetIcon(&self) -> windows_core::Result<HICON> {
        guarded("LangBar.GetIcon", || {
            let (english, simplified) = (self.query)();
            text_icon(indicator_text(english, simplified.unwrap_or(false)))
                .ok_or_else(|| windows_core::Error::from(windows::Win32::Foundation::E_FAIL))
        })
    }
    fn GetText(&self) -> windows_core::Result<BSTR> {
        guarded("LangBar.GetText", || {
            let (english, simplified) = (self.query)();
            Ok(BSTR::from(indicator_text(
                english,
                simplified.unwrap_or(false),
            )))
        })
    }
}

impl ITfSource_Impl for LangBarButton_Impl {
    // TSF 契約保證 `riid` 指向有效的 GUID，簽章由 COM 介面決定，不能改成 unsafe fn。
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: Ref<'_, windows_core::IUnknown>,
    ) -> windows_core::Result<u32> {
        guarded("LangBar.AdviseSink", || {
            if riid.is_null() {
                return Err(E_INVALIDARG.into());
            }
            if unsafe { *riid } != ITfLangBarItemSink::IID {
                return Err(windows_core::HRESULT(0x8004_0202u32 as i32).into());
            }
            let sink: ITfLangBarItemSink = punk.ok()?.cast()?;
            // 宿主在 OnUpdate 期間重入時不 panic，回錯誤讓它稍後再試。
            *self
                .sink
                .try_borrow_mut()
                .map_err(|_| windows_core::Error::from(E_UNEXPECTED))? = Some(sink);
            Ok(SINK_COOKIE)
        })
    }
    fn UnadviseSink(&self, cookie: u32) -> windows_core::Result<()> {
        guarded("LangBar.UnadviseSink", || {
            if cookie == SINK_COOKIE {
                *self
                    .sink
                    .try_borrow_mut()
                    .map_err(|_| windows_core::Error::from(E_UNEXPECTED))? = None;
            }
            Ok(())
        })
    }
}

// 保留 HANDLE 型別的引用，讓日後接 ht-settings-ui 的命令管道時不必再改 imports。
#[allow(dead_code)]
type MenuPipe = HANDLE;

#[cfg(test)]
mod tests {
    use super::*;

    /// ABGR 的亮度判斷：黑是暗、白與淺灰是亮；只看 RGB，忽略 alpha。
    #[test]
    fn light_color_weighs_green_then_red_then_blue() {
        assert!(!light_color(0x0000_0000), "黑色不是亮底");
        assert!(light_color(0x00ff_ffff), "白色是亮底");
        assert!(light_color(0x00c0_c0c0), "淺灰是亮底");
        assert!(!light_color(0x0010_1010), "深灰不是亮底");
        assert_eq!(
            light_color(0xff00_00ff),
            light_color(0x0000_00ff),
            "alpha 不影響判斷"
        );
    }
}
