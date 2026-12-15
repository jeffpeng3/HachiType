//! #209：模擬自己實作 TSF 文字儲存的宿主（Unreal Engine 的 UnrealWindow）。文字儲存不支援任何文字屬性，
//! 讀 InputScope 回 E_FAIL；焦點視窗是自訂類別、不是標準編輯框，也不是 IMM32 的暫時 context 或 UI-less。
//! 以真的視窗（本測試執行緒的焦點）配假的 context／property／range，走一次 privacy::field。
use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{E_NOTIMPL, LRESULT, S_OK};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemAlloc, IDataObject, IDispatch, IDispatch_Impl, ITypeInfo,
    COINIT_APARTMENTTHREADED, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{IAccessible_Impl, LresultFromObject};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowLongW, ShowWindow,
    HCURSOR, HICON, HMENU, OBJID_CLIENT, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_GETOBJECT, WNDCLASSW, WS_POPUP, WS_VISIBLE,
};
use windows_core::{w, IUnknown, OutRef, Ref, BOOL, BSTR, GUID, HRESULT, PCWSTR, PWSTR};

type R<T> = windows_core::Result<T>;
fn no<T>() -> R<T> {
    Err(E_NOTIMPL.into())
}

/// 宿主讀 InputScope 時怎麼回。
#[derive(Clone)]
enum Scope {
    /// GetAppProperty 成功，GetValue 回這個錯誤（UE5 是 E_FAIL）。
    Fail(HRESULT),
    /// 回這些 InputScope。
    Scopes(Vec<InputScope>),
    /// 沒有 InputScope 屬性（GetAppProperty 失敗）。
    NoProperty,
    /// 宿主拒絕 edit session（例如 TF_E_SYNCHRONOUS），DoEditSession 根本不會被呼叫。
    Refuse(HRESULT),
    /// 宿主選擇非同步：回 `hr`（TF_S_ASYNC），把 edit session 交給 `session`，
    /// 測試稍後呼叫 DoEditSession；那時候讀到的 InputScope 是 `scopes`。
    Async {
        hr: HRESULT,
        scopes: Vec<InputScope>,
        session: Rc<RefCell<Option<ITfEditSession>>>,
    },
}

struct Host {
    view: HWND,
    /// 用 RefCell 讓測試在同一個 context 上改宿主行為，驗證 cache 命中與失效。
    scope: Rc<RefCell<Scope>>,
    static_flags: u32,
    dynamic_flags: u32,
}

#[implement(ITfContext)]
struct Ctx {
    host: Rc<Host>,
}
impl ITfContext_Impl for Ctx_Impl {
    fn RequestEditSession(
        &self,
        _: u32,
        session: Ref<ITfEditSession>,
        _: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    ) -> R<HRESULT> {
        let scope = self.host.scope.borrow().clone();
        match scope {
            Scope::Refuse(hr) => Ok(hr),
            Scope::Async {
                hr, session: slot, ..
            } => {
                *slot.borrow_mut() = Some(session.ok()?.clone());
                Ok(hr)
            }
            _ => Ok(match unsafe { session.ok()?.DoEditSession(1) } {
                Ok(()) => S_OK,
                Err(e) => e.code(),
            }),
        }
    }
    fn InWriteSession(&self, _: u32) -> R<BOOL> {
        no()
    }
    fn GetSelection(
        &self,
        _: u32,
        _: u32,
        count: u32,
        out: *mut TF_SELECTION,
        fetched: *mut u32,
    ) -> R<()> {
        if count == 0 {
            return no();
        }
        let range: ITfRange = ComObject::new(Range).into_interface();
        unsafe {
            out.write(TF_SELECTION {
                range: std::mem::ManuallyDrop::new(Some(range)),
                style: TF_SELECTIONSTYLE::default(),
            });
            fetched.write(1);
        }
        Ok(())
    }
    fn SetSelection(&self, _: u32, _: u32, _: *const TF_SELECTION) -> R<()> {
        no()
    }
    fn GetStart(&self, _: u32) -> R<ITfRange> {
        no()
    }
    fn GetEnd(&self, _: u32) -> R<ITfRange> {
        no()
    }
    fn GetActiveView(&self) -> R<ITfContextView> {
        Ok(ComObject::new(View {
            hwnd: self.host.view,
        })
        .into_interface())
    }
    fn EnumViews(&self) -> R<IEnumTfContextViews> {
        no()
    }
    fn GetStatus(&self) -> R<TS_STATUS> {
        Ok(TS_STATUS {
            dwDynamicFlags: self.host.dynamic_flags,
            dwStaticFlags: self.host.static_flags,
        })
    }
    fn GetProperty(&self, _: *const GUID) -> R<ITfProperty> {
        no()
    }
    fn GetAppProperty(&self, guid: *const GUID) -> R<ITfReadOnlyProperty> {
        if unsafe { *guid } != GUID_PROP_INPUTSCOPE {
            return no();
        }
        let scope = match &*self.host.scope.borrow() {
            Scope::Async { scopes, .. } => Scope::Scopes(scopes.clone()),
            Scope::NoProperty => return no(),
            scope => scope.clone(),
        };
        Ok(ComObject::new(Property { scope }).into_interface())
    }
    fn TrackProperties(
        &self,
        _: *const *const GUID,
        _: u32,
        _: *const *const GUID,
        _: u32,
    ) -> R<ITfReadOnlyProperty> {
        no()
    }
    fn EnumProperties(&self) -> R<IEnumTfProperties> {
        no()
    }
    fn GetDocumentMgr(&self) -> R<ITfDocumentMgr> {
        no()
    }
    fn CreateRangeBackup(&self, _: u32, _: Ref<ITfRange>) -> R<ITfRangeBackup> {
        no()
    }
}

#[implement(ITfContextView)]
struct View {
    hwnd: HWND,
}
impl ITfContextView_Impl for View_Impl {
    fn GetRangeFromPoint(
        &self,
        _: u32,
        _: *const windows::Win32::Foundation::POINT,
        _: u32,
    ) -> R<ITfRange> {
        no()
    }
    fn GetTextExt(
        &self,
        _: u32,
        _: Ref<ITfRange>,
        _: *mut windows::Win32::Foundation::RECT,
        _: *mut BOOL,
    ) -> R<()> {
        no()
    }
    fn GetScreenExt(&self) -> R<windows::Win32::Foundation::RECT> {
        no()
    }
    fn GetWnd(&self) -> R<HWND> {
        Ok(self.hwnd)
    }
}

#[implement(ITfReadOnlyProperty)]
struct Property {
    scope: Scope,
}
impl ITfReadOnlyProperty_Impl for Property_Impl {
    fn GetType(&self) -> R<GUID> {
        Ok(GUID_PROP_INPUTSCOPE)
    }
    fn EnumRanges(&self, _: u32, _: OutRef<IEnumTfRanges>, _: Ref<ITfRange>) -> R<()> {
        no()
    }
    fn GetValue(&self, _: u32, _: Ref<ITfRange>) -> R<VARIANT> {
        match &self.scope {
            Scope::Fail(hr) => Err((*hr).into()),
            Scope::Scopes(scopes) => {
                let scope: IUnknown = ComObject::new(Scopes(scopes.clone())).into_interface();
                Ok(VARIANT::from(scope))
            }
            Scope::NoProperty | Scope::Refuse(_) | Scope::Async { .. } => no(),
        }
    }
    fn GetContext(&self) -> R<ITfContext> {
        no()
    }
}

#[implement(ITfInputScope)]
struct Scopes(Vec<InputScope>);
impl ITfInputScope_Impl for Scopes_Impl {
    fn GetInputScopes(&self, out: *mut *mut InputScope, count: *mut u32) -> R<()> {
        unsafe {
            let size = std::mem::size_of::<InputScope>() * self.0.len().max(1);
            let buf = CoTaskMemAlloc(size) as *mut InputScope;
            std::ptr::copy_nonoverlapping(self.0.as_ptr(), buf, self.0.len());
            out.write(buf);
            count.write(self.0.len() as u32);
        }
        Ok(())
    }
    fn GetPhrase(&self, _: *mut *mut BSTR, _: *mut u32) -> R<()> {
        no()
    }
    fn GetRegularExpression(&self) -> R<BSTR> {
        no()
    }
    fn GetSRGS(&self) -> R<BSTR> {
        no()
    }
    fn GetXML(&self) -> R<BSTR> {
        no()
    }
}

/// 選取範圍：欄位政策只把它交給 GetValue。
#[implement(ITfRange)]
struct Range;
impl ITfRange_Impl for Range_Impl {
    fn GetText(&self, _: u32, _: u32, _: PWSTR, _: u32, _: *mut u32) -> R<()> {
        no()
    }
    fn SetText(&self, _: u32, _: u32, _: &PCWSTR, _: i32) -> R<()> {
        no()
    }
    fn GetFormattedText(&self, _: u32) -> R<IDataObject> {
        no()
    }
    fn GetEmbedded(&self, _: u32, _: *const GUID, _: *const GUID) -> R<IUnknown> {
        no()
    }
    fn InsertEmbedded(&self, _: u32, _: u32, _: Ref<IDataObject>) -> R<()> {
        no()
    }
    fn ShiftStart(&self, _: u32, _: i32, _: *mut i32, _: *const TF_HALTCOND) -> R<()> {
        no()
    }
    fn ShiftEnd(&self, _: u32, _: i32, _: *mut i32, _: *const TF_HALTCOND) -> R<()> {
        no()
    }
    fn ShiftStartToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<()> {
        no()
    }
    fn ShiftEndToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<()> {
        no()
    }
    fn ShiftStartRegion(&self, _: u32, _: TfShiftDir) -> R<BOOL> {
        no()
    }
    fn ShiftEndRegion(&self, _: u32, _: TfShiftDir) -> R<BOOL> {
        no()
    }
    fn IsEmpty(&self, _: u32) -> R<BOOL> {
        no()
    }
    fn Collapse(&self, _: u32, _: TfAnchor) -> R<()> {
        no()
    }
    fn IsEqualStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<BOOL> {
        no()
    }
    fn IsEqualEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<BOOL> {
        no()
    }
    fn CompareStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<i32> {
        no()
    }
    fn CompareEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> R<i32> {
        no()
    }
    fn AdjustForInsert(&self, _: u32, _: u32) -> R<BOOL> {
        no()
    }
    fn GetGravity(&self, _: *mut TfGravity, _: *mut TfGravity) -> R<()> {
        no()
    }
    fn SetGravity(&self, _: u32, _: TfGravity, _: TfGravity) -> R<()> {
        no()
    }
    fn Clone(&self) -> R<ITfRange> {
        no()
    }
    fn GetContext(&self) -> R<ITfContext> {
        no()
    }
}

/// 自訂視窗的 MSAA：角色 TEXT、有焦點，另外帶 `extra` 狀態（例如 STATE_SYSTEM_PROTECTED，自訂的密碼欄）。
#[implement(IAccessible)]
struct Accessible {
    extra: u32,
}
impl IDispatch_Impl for Accessible_Impl {
    fn GetTypeInfoCount(&self) -> R<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> R<ITypeInfo> {
        no()
    }
    fn GetIDsOfNames(
        &self,
        _: *const GUID,
        _: *const PCWSTR,
        _: u32,
        _: u32,
        _: *mut i32,
    ) -> R<()> {
        no()
    }
    fn Invoke(
        &self,
        _: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        _: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> R<()> {
        no()
    }
}
impl IAccessible_Impl for Accessible_Impl {
    fn accParent(&self) -> R<IDispatch> {
        no()
    }
    fn accChildCount(&self) -> R<i32> {
        Ok(0)
    }
    fn get_accChild(&self, _: &VARIANT) -> R<IDispatch> {
        no()
    }
    fn get_accName(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn get_accValue(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn get_accDescription(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn get_accRole(&self, _: &VARIANT) -> R<VARIANT> {
        Ok(VARIANT::from(ROLE_SYSTEM_TEXT as i32))
    }
    fn get_accState(&self, _: &VARIANT) -> R<VARIANT> {
        Ok(VARIANT::from(
            (STATE_SYSTEM_FOCUSED | STATE_SYSTEM_FOCUSABLE | self.extra) as i32,
        ))
    }
    fn get_accHelp(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn get_accHelpTopic(&self, _: *mut BSTR, _: &VARIANT) -> R<i32> {
        no()
    }
    fn get_accKeyboardShortcut(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn accFocus(&self) -> R<VARIANT> {
        no()
    }
    fn accSelection(&self) -> R<VARIANT> {
        no()
    }
    fn get_accDefaultAction(&self, _: &VARIANT) -> R<BSTR> {
        no()
    }
    fn accSelect(&self, _: i32, _: &VARIANT) -> R<()> {
        no()
    }
    fn accLocation(
        &self,
        _: *mut i32,
        _: *mut i32,
        _: *mut i32,
        _: *mut i32,
        _: &VARIANT,
    ) -> R<()> {
        no()
    }
    fn accNavigate(&self, _: i32, _: &VARIANT) -> R<VARIANT> {
        no()
    }
    fn accHitTest(&self, _: i32, _: i32) -> R<VARIANT> {
        no()
    }
    fn accDoDefaultAction(&self, _: &VARIANT) -> R<()> {
        no()
    }
    fn put_accName(&self, _: &VARIANT, _: &BSTR) -> R<()> {
        no()
    }
    fn put_accValue(&self, _: &VARIANT, _: &BSTR) -> R<()> {
        no()
    }
}

/// 回報 MSAA 為受保護（密碼）的自訂視窗。
unsafe extern "system" fn protected_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_GETOBJECT && lparam.0 as i32 == OBJID_CLIENT.0 {
        let accessible: IAccessible = ComObject::new(Accessible {
            extra: STATE_SYSTEM_PROTECTED,
        })
        .into_interface();
        return LresultFromObject(&IAccessible::IID, wparam, &accessible);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn register(class: PCWSTR, proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC) {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: GetModuleHandleW(None).unwrap().into(),
            lpszClassName: class,
            hCursor: HCURSOR::default(),
            hIcon: HICON::default(),
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        // 同一個行程的其他測試可能已經註冊過。
        let _ = RegisterClassW(&wc);
    }
}

unsafe extern "system" fn plain_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn window(class: PCWSTR, style: u32) -> HWND {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0 | style),
            -32000,
            -32000,
            200,
            40,
            None,
            None::<HMENU>,
            None,
            None,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }
}

/// 以本執行緒的焦點視窗為 view 的假 context；`focus` 是要給焦點的視窗（預設同 view）。
fn host(
    view: HWND,
    focus: HWND,
    scope: Scope,
    static_flags: u32,
    dynamic_flags: u32,
) -> ITfContext {
    host_ctrl(view, focus, scope, static_flags, dynamic_flags).0
}

/// 同 [`host`]，另外回傳宿主行為的控制柄，讓測試在同一個 context 上切換 probe 結果。
fn host_ctrl(
    view: HWND,
    focus: HWND,
    scope: Scope,
    static_flags: u32,
    dynamic_flags: u32,
) -> (ITfContext, Rc<RefCell<Scope>>) {
    // 測試執行緒之間共用 module-level cache；新 context 前先清空，避免指標重用命中舊結果。
    invalidate();
    unsafe {
        let _ = SetFocus(Some(focus));
        assert_eq!(GetFocus(), focus, "測試執行緒拿不到焦點");
    }
    let scope = Rc::new(RefCell::new(scope));
    let ctx = ComObject::new(Ctx {
        host: Rc::new(Host {
            view,
            scope: scope.clone(),
            static_flags,
            dynamic_flags,
        }),
    })
    .into_interface();
    (ctx, scope)
}

/// 給其他模組的宿主測試（#217）：本執行緒焦點所在、InputScope 是一般欄位的假 context（`field` 為 Open）。
/// 回傳的視窗由呼叫端 DestroyWindow。T8 的 focus／imm32 host tests 才會用到。
#[allow(dead_code)]
pub(crate) fn open_field() -> (HWND, ITfContext) {
    init();
    let view = window(w!("UnrealWindow"), 0);
    let ctx = host(
        view,
        view,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    (view, ctx)
}

/// 給其他模組的宿主測試（#112）：IMM32 程式經系統相容層的暫時 context（只有 TS_SS_TRANSITORY），焦點視窗沒有系統插入點
/// （自繪的編輯器、Photoshop 的畫布）。欄位政策是 Open，英文模式按鍵整個交給程式（#210）。回傳的視窗由呼叫端 DestroyWindow。
/// T8 的 imm32 host tests 才會用到。
#[allow(dead_code)]
pub(crate) fn imm32_window_without_caret() -> (HWND, ITfContext) {
    init();
    let view = window(w!("UnrealWindow"), 0);
    let ctx = host(
        view,
        view,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    assert!(english_passthrough(&ctx, 0));
    (view, ctx)
}

fn init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    register(w!("UnrealWindow"), Some(plain_proc));
    register(w!("ZcProtectedField"), Some(protected_proc));
}

#[test]
fn refused_sync_edit_session_fails_closed() {
    let _serial = crate::host_test_lock::serial();
    // host 正在處理按鍵（InputScope probe 在按鍵 callback 內），
    // RequestEditSession 回 TF_E_SYNCHRONOUS（0x80040208）。讀不到是不確定：
    // fail-closed 視為 Private，第一鍵擋下不送引擎，之後 Private 組字（SEC-11）。
    init();
    let unreal = window(w!("UnrealWindow"), 0);
    let ctx = host(
        unreal,
        unreal,
        Scope::Refuse(TF_E_SYNCHRONOUS),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "不確定第一鍵不送引擎"
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    assert!(
        hotkey_allowed(Some(&ctx), 1, false),
        "熱鍵切換不送鍵，照常允許"
    );
    unsafe {
        let _ = DestroyWindow(unreal);
    }
}

#[test]
fn unreal_text_store_without_inputscope_composes_privately() {
    let _serial = crate::host_test_lock::serial();
    init();
    let unreal = window(w!("UnrealWindow"), 0);
    // WARDOGS 的 tsf.log：scope=E_FAIL status=0x8/0x0 focus=UnrealWindow view=UnrealWindow same=true。
    // 修正前是 Blocked，每一鍵都直接以英文交給遊戲。
    for hr in [E_FAIL, E_NOTIMPL] {
        for ui_less in [false, true] {
            let ctx = host(unreal, unreal, Scope::Fail(hr), TS_SS_NOHIDDENTEXT, 0);
            assert_eq!(
                field(Some(&ctx), 1, ui_less),
                Field::Private,
                "{hr:?} ui_less={ui_less}"
            );
            assert!(hotkey_allowed(Some(&ctx), 1, ui_less));
            assert!(!blocked_in_edit(&ctx, 1, ui_less));
        }
    }
    // IMM32 程式的暫時 context（#86）照舊。
    let ctx = host(unreal, unreal, Scope::Fail(E_FAIL), TS_SS_TRANSITORY, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    // 讀得到 InputScope 時照 InputScope：密碼、PIN 一定擋，私人照私人，一般欄位照常。
    for secret in [IS_PASSWORD, IS_NUMERIC_PIN] {
        let ctx = host(
            unreal,
            unreal,
            Scope::Scopes(vec![secret]),
            TS_SS_NOHIDDENTEXT,
            0,
        );
        assert_eq!(field(Some(&ctx), 1, false), Field::Blocked, "{secret:?}");
        assert!(blocked_in_edit(&ctx, 1, false));
    }
    let ctx = host(
        unreal,
        unreal,
        Scope::Scopes(vec![IS_PRIVATE]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    let ctx = host(
        unreal,
        unreal,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    let ctx = host(unreal, unreal, Scope::NoProperty, TS_SS_NOHIDDENTEXT, 0);
    // 沒有 scope 屬性不是不確定：原生／MSAA 判定是自訂欄位，直接以私人方式
    // 組字，不吃掉第一鍵（吃鍵會讓 `ji3` 只剩 `i3`）。
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Private,
        "無 scope 屬性的自訂欄位以私人方式組字，不擋第一鍵"
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    unsafe {
        let _ = DestroyWindow(unreal);
    }
}

#[test]
fn missing_inputscope_still_blocks_readonly_unfocused_and_protected_fields() {
    let _serial = crate::host_test_lock::serial();
    init();
    let unreal = window(w!("UnrealWindow"), 0);
    let other = window(w!("UnrealWindow"), 0);
    // context 唯讀。
    let ctx = host(
        unreal,
        unreal,
        Scope::Fail(E_FAIL),
        TS_SS_NOHIDDENTEXT,
        TF_SD_READONLY,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    // 焦點不在這個 context 的視窗：不知道按鍵會進哪裡。
    let ctx = host(unreal, other, Scope::Fail(E_FAIL), TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    // MSAA 標成受保護（自訂的密碼欄）。
    let protected = window(w!("ZcProtectedField"), 0);
    let ctx = host(
        protected,
        protected,
        Scope::Fail(E_FAIL),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert!(blocked_in_edit(&ctx, 1, false));
    // 停用的視窗。
    let ctx = host(unreal, unreal, Scope::Fail(E_FAIL), TS_SS_NOHIDDENTEXT, 0);
    unsafe {
        let _ = EnableWindow(unreal, false);
    }
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    unsafe {
        let _ = DestroyWindow(protected);
        let _ = DestroyWindow(other);
        let _ = DestroyWindow(unreal);
    }
}

#[test]
fn missing_inputscope_on_a_native_edit_checks_the_password_style() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE};
    init();
    let edit = window(w!("Edit"), 0);
    // 一般的 EDIT（記事本類）照常組字；密碼樣式的 EDIT 不論 context 旗標一律擋下。
    let ctx = host(edit, edit, Scope::Fail(E_FAIL), TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
        assert_ne!(GetWindowLongW(edit, GWL_STYLE) & ES_PASSWORD, 0);
    }
    for flags in [TS_SS_NOHIDDENTEXT, TS_SS_TRANSITORY] {
        let ctx = host(edit, edit, Scope::Fail(E_FAIL), flags, 0);
        assert_eq!(field(Some(&ctx), 1, true), Field::Blocked, "{flags:#x}");
    }
    unsafe {
        let _ = DestroyWindow(edit);
    }
}

/// 傳統文字框（記事本類的 `Edit`、CUAS 橋接欄位）沒有 InputScope 屬性：
/// 那是舊程式，不是不確定，第一鍵必須照常進引擎。
///
/// 修正前這裡回 `Blocked`：`ji3` 的第一鍵 `j` 直接進到文件，組字只剩 `i3`
/// （`ㄛˇ`），install-smoke 檢查 13 的候選窗探針就是這樣看到 EDIT 裡的字面 `j`。
#[test]
fn missing_inputscope_property_on_a_plain_edit_is_not_blocked() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_CHILD};
    invalidate();
    init();
    let edit = window(w!("Edit"), 0);
    // 一般 EDIT：照常組字，第一鍵不被擋。
    let ctx = host(edit, edit, Scope::NoProperty, TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Open,
        "沒有 InputScope 屬性的 EDIT 要照常組字，第一鍵不擋"
    );
    // 連續兩鍵都是 Open：第一鍵沒有被當成「不確定第一鍵」吃掉。
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    assert!(hotkey_allowed(Some(&ctx), 1, false));
    // 同一個視窗改成密碼樣式：屬性仍然沒有，但原生樣式擋下，每一鍵都擋。
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
    }
    let ctx = host(edit, edit, Scope::NoProperty, TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "密碼樣式的 EDIT 沒有 InputScope 也要擋"
    );
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let _ = DestroyWindow(edit);
    }

    // install-smoke 探針的形狀：EDIT 是自訂 host 的子視窗，context 的 view
    // 可能是 host 而不是 EDIT；`focused_window` 用 `IsChild` 認得這種情況。
    let parent = window(w!("UnrealWindow"), 0);
    let child = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("Edit"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            0,
            0,
            120,
            24,
            Some(parent),
            None::<HMENU>,
            None,
            None,
        )
        .unwrap()
    };
    let ctx = host(parent, child, Scope::NoProperty, TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Open,
        "view 是 host、焦點在子 EDIT：一樣照常組字"
    );
    unsafe {
        let _ = DestroyWindow(parent);
    }
}

/// IMM32 程式經系統相容層（CUAS）的暫時 context：active view 是系統的 IME 視窗，
/// 不是文字框，焦點才是 host 的子 EDIT。install-smoke 第 13 項的探針就是這個形狀。
///
/// 0.4.11 的 tsf.log（`install-smoke-logs-0.4.11`）：
/// `文件：IMM32 程式經系統相容層 status=0x4 focus=Edit field=Blocked`，
/// 下一鍵 `field=Private`。`focused_window` 的 view／焦點比對對不上，欄位被當成
/// 不確定：第一鍵 `j` 直接進到 EDIT（組字只剩 `i3`、送出「嚄」）。修正後以焦點的
/// 原生樣式判定欄位類別。
#[test]
fn imm32_cuas_transient_context_judges_the_focused_edit() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_CHILD};
    invalidate();
    init();
    register(w!("MSCTFIME UI"), Some(plain_proc));
    let parent = window(w!("UnrealWindow"), 0);
    let edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("Edit"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            0,
            0,
            120,
            24,
            Some(parent),
            None::<HMENU>,
            None,
            None,
        )
        .unwrap()
    };
    // view 是系統的 IME 視窗：不是 EDIT、也不是它的上層。
    let ime = window(w!("MSCTFIME UI"), 0);
    // 沒有 InputScope 屬性（系統 EDIT）與讀取回 E_FAIL（部分 RichEdit）兩條路都算。
    for scope in [Scope::NoProperty, Scope::Fail(E_FAIL)] {
        let ctx = host(ime, edit, scope, TS_SS_TRANSITORY, 0);
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Open,
            "第一鍵要進引擎，不能變成字面 j"
        );
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Open,
            "連續兩鍵都照常組字"
        );
        assert!(hotkey_allowed(Some(&ctx), 1, false));
        assert!(!blocked_in_edit(&ctx, 1, false));
    }
    // 密碼樣式的 EDIT：屬性仍然沒有，但原生樣式擋下，每一鍵都擋、熱鍵也不切換。
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
    }
    let ctx = host(ime, edit, Scope::NoProperty, TS_SS_TRANSITORY, 0);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "密碼樣式的 IMM32 EDIT 要擋"
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "命中 NativeEditStyle 快取也要重新核對樣式"
    );
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style & !ES_PASSWORD);
    }
    // 不是 IMM32／CUAS 的暫時 context（UE 的自訂視窗、Chromium 的 0xc）：view 對不上
    // 焦點時不拿焦點視窗猜欄位，維持 SEC-11 的 fail-closed。
    for flags in [TS_SS_NOHIDDENTEXT, TS_SS_TRANSITORY | TS_SS_NOHIDDENTEXT] {
        let ctx = host(ime, edit, Scope::NoProperty, flags, 0);
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Blocked,
            "{flags:#x}：不確定第一鍵不送引擎"
        );
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Private,
            "{flags:#x}：之後以私人方式組字"
        );
    }
    // 焦點不是原生 EDIT（IMM32 程式的畫布）：不知道欄位類別時仍擋第一鍵。
    let ctx = host(ime, parent, Scope::NoProperty, TS_SS_TRANSITORY, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    unsafe {
        let _ = DestroyWindow(ime);
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn imm32_cuas_transient_missing_scope_result_judges_the_focused_edit() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_CHILD};
    invalidate();
    init();
    register(w!("MSCTFIME UI"), Some(plain_proc));
    let parent = window(w!("UnrealWindow"), 0);
    let edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("Edit"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            0,
            0,
            120,
            24,
            Some(parent),
            None::<HMENU>,
            None,
            None,
        )
        .unwrap()
    };
    // view 是系統的 IME 視窗：不是 EDIT、也不是它的上層。
    let ime = window(w!("MSCTFIME UI"), 0);
    // install-smoke 第 13 項的形狀：CUAS 的 EDIT context 對同步唯讀 edit session 回
    // TF_S_ASYNC，DoEditSession 稍後才跑。焦點的原生樣式同步讀得到，第一鍵不能等排水。
    let slot = Rc::new(RefCell::new(None));
    let (ctx, _control) = host_ctrl(
        ime,
        edit,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_DEFAULT],
            session: slot.clone(),
        },
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Open,
        "TF_S_ASYNC 不等於不確定：IMM32 的一般 EDIT 第一鍵要進引擎，不能變成字面 j"
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Open,
        "連續兩鍵都照常組字"
    );
    assert!(hotkey_allowed(Some(&ctx), 1, false));
    assert!(!blocked_in_edit(&ctx, 1, false));
    // 非同步結果回來後仍然依 generation 寫 cache；IS_DEFAULT 是 Open 不快取，下一鍵照舊
    // 用焦點的原生樣式判定。
    let session = slot.borrow_mut().take().expect("host 應持有 edit session");
    unsafe { session.DoEditSession(1) }.unwrap();
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);

    // 非同步結果是密碼欄：焦點的原生樣式先放行（一般 EDIT），結果回來後 cache 就是
    // Blocked，之後每一鍵都擋。
    let slot = Rc::new(RefCell::new(None));
    let (ctx, control) = host_ctrl(
        ime,
        edit,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_PASSWORD],
            session: slot.clone(),
        },
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    let session = slot.borrow_mut().take().expect("host 應持有 edit session");
    unsafe { session.DoEditSession(1) }.unwrap();
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "非同步結果（密碼欄）仍要寫回 cache"
    );

    // 負控制：密碼樣式的 EDIT 不必等排水，每一鍵都擋、熱鍵也不切換。
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
    }
    let slot = Rc::new(RefCell::new(None));
    let (ctx, _control) = host_ctrl(
        ime,
        edit,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_DEFAULT],
            session: slot.clone(),
        },
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "密碼樣式的 IMM32 EDIT 要擋"
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked, "每一鍵都擋");
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style & !ES_PASSWORD);
    }
    // 負控制：不是 IMM32／CUAS 的暫時 context（UE、Chromium 的 0xc）：焦點對不上 view
    // 時仍是不確定，第一鍵 Blocked、之後 Private。
    for flags in [TS_SS_NOHIDDENTEXT, TS_SS_TRANSITORY | TS_SS_NOHIDDENTEXT] {
        let slot = Rc::new(RefCell::new(None));
        let (ctx, _control) = host_ctrl(
            ime,
            edit,
            Scope::Async {
                hr: TF_S_ASYNC,
                scopes: vec![IS_DEFAULT],
                session: slot.clone(),
            },
            flags,
            0,
        );
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Blocked,
            "{flags:#x}：不確定第一鍵不送引擎"
        );
        assert_eq!(
            field(Some(&ctx), 1, false),
            Field::Private,
            "{flags:#x}：之後以私人方式組字"
        );
    }
    // 負控制：焦點不是原生 EDIT（IMM32 程式的畫布）：不知道欄位類別時仍擋第一鍵。
    let slot = Rc::new(RefCell::new(None));
    let (ctx, _control) = host_ctrl(
        ime,
        parent,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_DEFAULT],
            session: slot.clone(),
        },
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    // 宿主直接拒絕 edit session（TF_E_SYNCHRONOUS／讀不到）：焦點的原生樣式同樣同步讀得到，
    // IMM32 的一般 EDIT 不必吃第一鍵；密碼樣式仍然每一鍵都擋。
    let (ctx, control) = host_ctrl(ime, edit, Scope::NoProperty, TS_SS_TRANSITORY, 0);
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Open,
        "宿主不給 edit session 時改用焦點的原生樣式"
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
    }
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "密碼樣式不受 edit session 結果影響"
    );
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style & !ES_PASSWORD);
        let _ = DestroyWindow(ime);
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn native_edit_password_style_is_rechecked_within_the_same_context() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE};
    invalidate();
    init();
    let edit = window(w!("Edit"), 0);
    let ctx = host(edit, edit, Scope::Fail(E_FAIL), TS_SS_NOHIDDENTEXT, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style | ES_PASSWORD);
        assert_ne!(GetWindowLongW(edit, GWL_STYLE) & ES_PASSWORD, 0);
    }
    // Open 不快取：沒有選取變更，下一次按鍵也要重查原生樣式，看到密碼欄並擋下。
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    unsafe {
        let style = GetWindowLongW(edit, GWL_STYLE);
        SetWindowLongW(edit, GWL_STYLE, style & !ES_PASSWORD);
        assert_eq!(GetWindowLongW(edit, GWL_STYLE) & ES_PASSWORD, 0);
    }
    // 這個 Blocked 來自原生樣式；樣式拿掉後，同一個 context 再查要回 Open。
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    unsafe {
        let _ = DestroyWindow(edit);
    }
}

#[test]
fn imm32_context_without_caret_passes_english_keys_to_the_app() {
    let _serial = crate::host_test_lock::serial();
    use windows::Win32::UI::WindowsAndMessaging::{CreateCaret, DestroyCaret};
    init();
    // #210：IMM32 程式的暫時 context（系統相容層）在焦點不是文字框時也有；Photoshop 的畫布沒有系統插入點。
    let canvas = window(w!("UnrealWindow"), 0);
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_TRANSITORY,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    assert!(
        english_passthrough(&ctx, 0),
        "沒有插入點：英文模式按鍵交給程式"
    );
    assert!(
        !english_passthrough(&ctx, 0x4000_0040),
        "程式自己呼叫 ActivateEx（Windows Terminal）：照常補字"
    );
    // 文字框有焦點時有插入點（EDIT、PuTTY）：照常英文補字。
    unsafe { CreateCaret(canvas, None, 1, 16) }.unwrap();
    assert!(!english_passthrough(&ctx, 0), "有插入點：照常補字");
    unsafe {
        let _ = DestroyCaret();
    }
    assert!(english_passthrough(&ctx, 0));
    // 自己實作 TSF 的程式沒有系統插入點也照常補字。
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert!(!english_passthrough(&ctx, 0));
    // #242：Chromium 的文字框（Edge、Chrome、Electron）也標暫時 context，同時標 TS_SS_NOHIDDENTEXT。
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_TRANSITORY | TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    assert!(!english_passthrough(&ctx, 0), "Chromium 的文字框：照常補字");
    unsafe {
        let _ = DestroyWindow(canvas);
    }
}

// T8b：補足 0c `privacy.rs:544-752` 的九個政策案例在假宿主上的等價檢查。
// 原本的 host tests 只跑 Unreal 文字儲存、缺 InputScope、原生 EDIT 與 IMM32 插入點四條路徑；
// 這裡用同一個假 context 覆蓋 InputScope 三態、IMM32 context 判定、WinUI island 與 OneNote 文件畫布。

#[test]
fn host_secret_scopes_block_keys_and_hotkeys() {
    let _serial = crate::host_test_lock::serial();
    init();
    let view = window(w!("UnrealWindow"), 0);
    for secret in [
        IS_PASSWORD,
        IS_NUMERIC_PASSWORD,
        IS_NUMERIC_PIN,
        IS_ALPHANUMERIC_PIN,
        IS_ALPHANUMERIC_PIN_SET,
    ] {
        // 無痕視窗同時標 IS_PRIVATE：秘密欄位優先，仍舊繞過引擎。
        for scopes in [vec![secret], vec![IS_PRIVATE, secret]] {
            let ctx = host(
                view,
                view,
                Scope::Scopes(scopes.clone()),
                TS_SS_NOHIDDENTEXT,
                0,
            );
            assert_eq!(field(Some(&ctx), 1, false), Field::Blocked, "{scopes:?}");
            assert!(!hotkey_allowed(Some(&ctx), 1, false), "{scopes:?}");
            assert!(blocked_in_edit(&ctx, 1, false), "{scopes:?}");
        }
    }
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn host_private_scopes_compose_without_learning() {
    let _serial = crate::host_test_lock::serial();
    init();
    let view = window(w!("UnrealWindow"), 0);
    for scopes in [
        vec![IS_PRIVATE],
        vec![IS_DEFAULT, IS_PRIVATE],
        vec![IS_PRIVATE, IS_URL],
    ] {
        let ctx = host(
            view,
            view,
            Scope::Scopes(scopes.clone()),
            TS_SS_NOHIDDENTEXT,
            0,
        );
        assert_eq!(field(Some(&ctx), 1, false), Field::Private, "{scopes:?}");
        assert!(hotkey_allowed(Some(&ctx), 1, false), "{scopes:?}");
        assert!(!blocked_in_edit(&ctx, 1, false), "{scopes:?}");
    }
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn host_open_scopes_accept_keys_and_hotkeys() {
    let _serial = crate::host_test_lock::serial();
    init();
    let view = window(w!("UnrealWindow"), 0);
    for scopes in [
        vec![IS_DEFAULT],
        vec![IS_TEXT],
        vec![IS_EMAIL_SMTPEMAILADDRESS],
        vec![IS_NUMBER],
        vec![],
    ] {
        let ctx = host(
            view,
            view,
            Scope::Scopes(scopes.clone()),
            TS_SS_NOHIDDENTEXT,
            0,
        );
        assert_eq!(field(Some(&ctx), 1, false), Field::Open, "{scopes:?}");
        assert!(hotkey_allowed(Some(&ctx), 1, false), "{scopes:?}");
        assert!(!blocked_in_edit(&ctx, 1, false), "{scopes:?}");
    }
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn host_imm32_context_requires_transitory_without_nohiddentext() {
    let _serial = crate::host_test_lock::serial();
    init();
    let canvas = window(w!("UnrealWindow"), 0);
    // 系統相容層的暫時 context：只有 TS_SS_TRANSITORY，啟用旗標為 0。
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_TRANSITORY,
        0,
    );
    assert!(imm32_context(&ctx, 0));
    assert!(!imm32_context(&ctx, 0x4000_0040));
    // Chromium 同時標 0xc，touch/TSF 自己處理，不算 IMM32 相容層（#242）。
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_TRANSITORY | TS_SS_NOHIDDENTEXT,
        0,
    );
    assert!(!imm32_context(&ctx, 0));
    assert!(!imm32_context(&ctx, 0x4000_0040));
    // 自己實作 TSF 文字儲存的程式不是暫時 context。
    let ctx = host(
        canvas,
        canvas,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert!(!imm32_context(&ctx, 0));
    unsafe {
        let _ = DestroyWindow(canvas);
    }
}

#[test]
fn host_winui_island_without_scope_uses_static_flags() {
    let _serial = crate::host_test_lock::serial();
    init();
    register(w!("InputSiteWindowClass"), Some(plain_proc));
    let view = window(w!("InputSiteWindowClass"), 0);
    // #105：相片搜尋框實測 0x32（REGIONS＋觸控鍵盤預測＋自動校正），照一般欄位組字。
    let ctx = host(view, view, Scope::Fail(E_FAIL), 0x32, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    // 宿主關掉預測與校正：仍可組字，但不學習、不讀前文。
    let ctx = host(view, view, Scope::Fail(E_FAIL), TS_SS_REGIONS, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    let ctx = host(view, view, Scope::Fail(E_FAIL), 0, 0);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn host_onenote_canvas_without_scope_is_an_open_field() {
    let _serial = crate::host_test_lock::serial();
    init();
    register(w!("OneNote::DocumentCanvas"), Some(plain_proc));
    let view = window(w!("OneNote::DocumentCanvas"), 0);
    // #163：OneNote 桌面版的頁面讀 InputScope 回 E_FAIL，但沒有密碼／唯讀／停用。
    for flags in [TS_SS_NOHIDDENTEXT, TS_SS_TRANSITORY] {
        let ctx = host(view, view, Scope::Fail(E_FAIL), flags, 0);
        assert_eq!(field(Some(&ctx), 1, false), Field::Open, "{flags:#x}");
    }
    unsafe {
        let _ = DestroyWindow(view);
    }
}

// rc.19：ITfContext 欄位政策 cache + 非同步 probe。

#[test]
fn cache_is_separate_for_each_context() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let a = host(
        view,
        view,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    let b = host(
        view,
        view,
        Scope::Scopes(vec![IS_PASSWORD]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&a), 1, false), Field::Open);
    assert_eq!(field(Some(&b), 1, false), Field::Blocked);
    // 再問一次：各自命中自己的 cache，帳號欄的 Open 不會污染密碼欄的 Blocked。
    assert_eq!(field(Some(&a), 1, false), Field::Open);
    assert_eq!(field(Some(&b), 1, false), Field::Blocked);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn unreadable_probe_rechecks_fields_that_are_not_blocked() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Scopes(vec![IS_PRIVATE]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    // Private 不快取：host 開始拒絕 edit session 後只能重查，讀不到是不確定：
    // 第一鍵擋下，之後 Private。
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn async_edit_session_updates_the_cache() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let slot = Rc::new(RefCell::new(None));
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_PASSWORD],
            session: slot.clone(),
        },
        TS_SS_NOHIDDENTEXT,
        0,
    );
    // RequestEditSession 回 TF_S_ASYNC：還沒有結果是不確定，第一鍵擋下不送引擎。
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    // 模擬 host 稍後在非同步 callback 裡跑 DoEditSession，讀到密碼欄。
    let session = slot.borrow_mut().take().expect("host 應持有 edit session");
    unsafe { session.DoEditSession(1) }.unwrap();
    // 改成拒絕 edit session，逼下一次按鍵只能查 cache。
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn stale_async_result_is_discarded_after_generation_changes() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let slot = Rc::new(RefCell::new(None));
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Async {
            hr: TF_S_ASYNC,
            scopes: vec![IS_PASSWORD],
            session: slot.clone(),
        },
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "async 未回是不確定，第一鍵擋下"
    );
    // 焦點已經換掉／Deactivate：generation 增加，稍後回來的結果必須丟掉。
    invalidate();
    let session = slot.borrow_mut().take().expect("host 應持有 edit session");
    unsafe { session.DoEditSession(1) }.unwrap();
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(
        field(Some(&ctx), 1, false),
        Field::Blocked,
        "新 epoch 的不確定第一鍵再擋一次"
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Private);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn general_field_to_password_field_is_blocked_on_the_next_probe() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Scopes(vec![IS_DEFAULT]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    // 同一個 context 把游標移到密碼欄：Open 不快取，下一次按鍵就重查並擋下。
    *control.borrow_mut() = Scope::Scopes(vec![IS_PASSWORD]);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn selection_change_invalidates_the_field_cache() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Scopes(vec![IS_PASSWORD]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    // 同一個 context 把游標移到一般欄位：選取還沒有變更通知前仍命中 Blocked 快取。
    *control.borrow_mut() = Scope::Scopes(vec![IS_DEFAULT]);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    // 宿主結束 edit session 且回報選取變更（ITfTextEditSink::OnEndEdit）：
    // 快取必須作廢，下一次按鍵重查就會看到一般欄位。
    selection_changed(&ctx);
    assert_eq!(field(Some(&ctx), 1, false), Field::Open);
    unsafe {
        let _ = DestroyWindow(view);
    }
}

#[test]
fn cached_secret_field_still_blocks_the_hotkey() {
    let _serial = crate::host_test_lock::serial();
    invalidate();
    init();
    let view = window(w!("UnrealWindow"), 0);
    let (ctx, control) = host_ctrl(
        view,
        view,
        Scope::Scopes(vec![IS_PASSWORD]),
        TS_SS_NOHIDDENTEXT,
        0,
    );
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    // 即使 host 之後讀不到，cache 裡的明確 Blocked 仍要讓熱鍵不切換。
    *control.borrow_mut() = Scope::Refuse(TF_E_SYNCHRONOUS);
    assert_eq!(field(Some(&ctx), 1, false), Field::Blocked);
    assert!(!hotkey_allowed(Some(&ctx), 1, false));
    unsafe {
        let _ = DestroyWindow(view);
    }
}
