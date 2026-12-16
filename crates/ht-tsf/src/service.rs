//! TextService：TSF 的 text input processor。
//!
//! 只接事件、送協定、依快照更新組字區；狀態集中在 [`State`]，所有 COM 回呼都包在
//! [`crate::guarded`] 裡，可能重入的位置用 `try_borrow_mut` 回錯而非 panic。
//!
//! 兩條硬要求（verify-su-port 發現，不可違反）：
//!
//! 1. **不補 Down**：[`TextService::handle_key`] 照 0c 的做法把數字直接送給核心。
//!    舊 `ht-tsf` 的 `needs_selection_prefix()` 會在單一數字前插入 `KeyCode::Down`，
//!    讓 `su` + `3` 被當成選字鍵；核心 su 修復已 cherry-pick，補 Down 就會舊病復發。
//! 2. **英文模式文字輸入**：沒有組字時 printable、Tab、方向鍵、Enter、Backspace
//!    與修飾鍵都不送引擎請求、不建組字、不顯示候選窗，直接交還宿主；唯一例外
//!    是已註冊的全域 chord（選單快捷鍵），它會送一個 `Request::Key` 讓 engine
//!    依 keymap 執行 command。組字中（例如切英文前已開始的注音）printable 改送
//!    `Request::Literal`，由 engine 接在既有組字後面，宿主端組字不中斷。
//!
//! 與 ht 現行外殼的另一個關鍵差異：Activate 保留 idempotent guard；Deactivate 只清
//! UI／composition／callback，保留 `session` 與它持有的 IPC client，避免第二次
//! Activate 的 `TF_E_NOLOCK` 又把 worker 拆掉。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ht_proto::host::{FieldClass, FocusObs, HostEvent, HostKey};
use ht_settings::keybinds::Keybinds;
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Ole::CONNECT_E_ADVISELIMIT;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_I4};
use windows::Win32::UI::TextServices::{
    ITfCompartment, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfCompartmentMgr,
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext, ITfContextView,
    ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfEditRecord,
    ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton,
    ITfLangBarItemMgr, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl, ITfTextInputProcessor,
    ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl,
    ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadMgr, ITfThreadMgrEventSink,
    ITfThreadMgrEventSink_Impl, ITfUIElementMgr, TfLayoutCode, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    TF_INVALID_COOKIE, TF_LC_DESTROY, TF_TMAE_COMLESS, TF_TMAE_CONSOLE, TF_TMAE_SECUREMODE,
    TF_TMAE_UIELEMENTENABLEDONLY, TF_TMF_IMMERSIVEMODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsChild,
};
use windows_core::{implement, ComObject, IUnknownImpl, Interface, Ref, BOOL, GUID, PWSTR};

use crate::candidate;
use crate::candidate_layout;
use crate::caret;
use crate::cuas::{Cuas, Win32Cuas};
use crate::displayattr::{AttributeEnum, InputAttribute, KINDS};
use crate::edit;
use crate::focus_clear::{cleared_fields, FocusClear};
use crate::hotkey_focus;
use crate::keys;
use crate::langbar;
use crate::log::{self, zdebug, zlog, zlog_always};
use crate::privacy;
use crate::session::{HostOutcome, IdleOutcome, IdleTicket, Session, Snapshot};
use crate::ui::{self, UiCandidate, UiMessage};

/// 按鍵路徑 debug log 用：vk 轉可讀字元（可列印 ASCII 才轉，其餘顯示 `-`）。
fn vk_label(vk: u32) -> String {
    if (0x20..=0x7e).contains(&vk) {
        ((vk as u8) as char).to_string()
    } else {
        "-".to_owned()
    }
}

/// 每次收到引擎回應後留一行組字診斷（只有 `tsf-debug` 開啟時才寫）。
///
/// 只記組字字串與候選狀態，不記視窗標題或文件內容。
fn log_engine_reply(key: impl std::fmt::Display, snapshot: &Snapshot) {
    zdebug!(
        "{}",
        log::engine_reply_line(
            &key.to_string(),
            snapshot.handled,
            &snapshot.text(),
            snapshot.cursor_rune,
            snapshot.candidates.len(),
            snapshot.highlight,
            &snapshot.commit
        )
    );
}

/// `AdviseKeyEventSink` 失敗時，把 HRESULT 轉成可執行的原因說明。
///
/// `E_INVALIDARG` 可能來自 client_id 不是已激活 TIP 的 id、client_id=0，或
/// sink 的 `ITfKeyEventSink` QI 失敗；日誌要能直接指出這三種可能。
fn advise_failure_hint(code: windows_core::HRESULT) -> &'static str {
    if code == E_INVALIDARG {
        "msctf 不認得這個 client_id（不是已激活 TIP 的 TIP client id）、client_id=0，或 key sink 的 QI 失敗"
    } else if code == CONNECT_E_ADVISELIMIT {
        "這個 client_id 已經有 key sink；TIP 已由 msctf 激活"
    } else {
        "見 HRESULT"
    }
}

/// 同一個畫面版本最多因 OnLayoutChange 重查幾次。
const MAX_REQUERIES: u32 = 8;
/// 換欄位時，這段時間內已從引擎得知「輸出簡體字」就不再問（一次點擊常連著多次焦點變化）。
const SIMPLIFIED_FRESH: Duration = Duration::from_secs(1);
/// 標記 `edit::apply` 進行中；宿主可能在我們寫入時送 OnLayoutChange，這時 shown 與 revision
/// 還是上一鍵的，不能拿來重送。離開（含 panic）時恢復。
struct Applying<'a>(&'a Cell<u32>);
impl<'a> Applying<'a> {
    fn enter(depth: &'a Cell<u32>, missed: &Cell<bool>) -> Self {
        if depth.get() == 0 {
            missed.set(false);
        }
        depth.set(depth.get() + 1);
        Applying(depth)
    }
}
impl Drop for Applying<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// 請系統相容層完成組字的期間（#66）：進入時記下那時的組字，離開（含 panic）時解除。
/// 相容層有沒有終止這個組字是觀察到的：OnCompositionTerminated 對上守衛的組字時記在 `terminated`。
struct Completing<'a>(&'a RefCell<State>);
impl<'a> Completing<'a> {
    fn enter(state: &'a RefCell<State>, composition: Option<ITfComposition>) -> Self {
        state.borrow_mut().completing = Some(CompletingState {
            composition,
            terminated: false,
        });
        Completing(state)
    }
    /// 相容層同步終止了守衛記下的那個組字（OnCompositionTerminated 看到的）。
    fn terminated(&self) -> bool {
        self.0
            .borrow()
            .completing
            .as_ref()
            .is_some_and(|state| state.terminated)
    }
}
impl Drop for Completing<'_> {
    fn drop(&mut self) {
        // 用 try：unwind 中不該再 panic（正常離開時沒有人借用 state）。
        if let Ok(mut state) = self.0.try_borrow_mut() {
            state.completing = None;
        }
    }
}

/// 建立 TIP 的 session。
///
/// Windows 上接真正的 named pipe transport；連不上時它會自己啟動引擎。
/// 其他平台（Linux 的 `cargo test`）只有 `NullTransport`，沒有引擎可連。
fn new_session() -> Session {
    #[cfg(windows)]
    {
        Session::with_client(crate::session::Client::with_transport(Box::new(
            crate::ipc_transport::PipeTransport::engine(),
        )))
    }
    #[cfg(not(windows))]
    {
        Session::new()
    }
}

/// `State.completing`：守衛記下的組字，與相容層是否終止了它。
struct CompletingState {
    composition: Option<ITfComposition>,
    terminated: bool,
}

/// 已經攔下、重排給程式的快捷鍵（#66）：重排的鍵回來之前，同一個 (vk, lParam) 的 TestKeyDown 就是它回來了。
struct PendingRepost {
    vk: u32,
    lparam: isize,
    /// 這一鍵的 OnKeyDown 已經來過（吃下，只吃一次）。
    key_down_seen: bool,
}

/// `complete_via_cuas` 的結果：組字是相容層終止的，還是外殼自己收尾的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Completed {
    ByCuas,
    BySelf,
}

/// 候選窗最近一次的呈現：OnLayoutChange 時重查游標位置並補送。
struct Shown {
    ctx: ITfContext,
    cursor: usize,
    owner: Option<HWND>,
    document: Option<ITfDocumentMgr>,
    /// 位置來自 GetTextExt（不是退路）。
    exact: bool,
    /// 這個畫面版本已經因 OnLayoutChange 重查幾次。
    requeries: u32,
    /// 最近一次送給候選窗的訊息；版面變了要改座標後原樣重送。
    message: UiMessage,
}

/// 執行緒的焦點文件改變時，進行中的組字怎麼辦（改寫自 0c `service.rs` 的做法）。
#[derive(Debug, PartialEq, Eq)]
enum FocusChange {
    /// 焦點落在組字所在的文件（Excel 的儲存格從「就緒」進入編輯），繼續組字。
    CompositionMoved,
    /// 組字中焦點移到 NULL：可能是宿主正在交接，稍後再確認。
    Undecided,
    /// 換到別的文件，或沒在組字：送出組字。
    Left,
}

fn focus_change<T: PartialEq>(focus: Option<&T>, owner: Option<&T>) -> FocusChange {
    match (focus, owner) {
        (_, None) => FocusChange::Left,
        (Some(focus), Some(owner)) if focus == owner => FocusChange::CompositionMoved,
        (None, Some(_)) => FocusChange::Undecided,
        (Some(_), Some(_)) => FocusChange::Left,
    }
}

/// 焦點變化之後要做什麼。
#[derive(Debug, PartialEq, Eq)]
enum FocusStep<C> {
    Keep,
    Wait(Option<C>),
    Leave(Option<C>),
}

fn focus_step<T: PartialEq, C>(
    focus: Option<&T>,
    owner: Option<&T>,
    previous: Option<C>,
    can_wait: bool,
) -> FocusStep<C> {
    match focus_change(focus, owner) {
        FocusChange::CompositionMoved => FocusStep::Keep,
        FocusChange::Undecided if can_wait => FocusStep::Wait(previous),
        _ => FocusStep::Leave(previous),
    }
}

fn settle_step<T: PartialEq, C>(current: Option<&T>, owner: Option<&T>) -> FocusStep<C> {
    match focus_change(current, owner) {
        FocusChange::CompositionMoved => FocusStep::Keep,
        _ => FocusStep::Leave(None),
    }
}

/// 全域快捷鍵轉送視窗的最小操作介面。
///
/// 正式實作是 [`crate::hotkey::HotkeyWindow`]（專用執行緒＋message-only window）；
/// 測試換成記錄用的假物件，驗證 `OnSetFocus` 的 enable／drain／release 與失敗路徑，
/// 不必真的呼叫 `RegisterHotKey` 或開執行緒。
trait HotkeyControl {
    /// 取得前景：重載設定並補註冊。
    fn enable(&self);
    /// 失去前景：全部反註冊。
    fn disable(&self);
    /// 取出熱鍵執行緒排進佇列的 chord。
    fn take_pending(&self) -> Vec<crate::hotkey::Hotkey>;
    /// 狀態忙碌而沒處理時把 chord 排回佇列。
    fn requeue(&self, hotkey: crate::hotkey::Hotkey);
}

impl HotkeyControl for crate::hotkey::HotkeyWindow {
    fn enable(&self) {
        crate::hotkey::HotkeyWindow::enable(self);
    }
    fn disable(&self) {
        crate::hotkey::HotkeyWindow::disable(self);
    }
    fn take_pending(&self) -> Vec<crate::hotkey::Hotkey> {
        crate::hotkey::HotkeyWindow::take_pending(self)
    }
    fn requeue(&self, hotkey: crate::hotkey::Hotkey) {
        crate::hotkey::HotkeyWindow::requeue(self, hotkey);
    }
}

/// 測試：換掉全域快捷鍵視窗的建立（一次有效）；工廠回 `Err` 走建立失敗分支。
#[cfg(test)]
type HotkeyFactory = Box<dyn Fn(&TextService_Impl) -> Result<Box<dyn HotkeyControl>, String>>;

#[cfg(test)]
thread_local! {
    static HOTKEY_FACTORY: RefCell<Option<HotkeyFactory>> = RefCell::new(None);
}

/// 測試：設定下一次 `create_hotkey_window` 的工廠（`None` 還原正式路徑）。
#[cfg(test)]
fn set_hotkey_factory(factory: Option<HotkeyFactory>) {
    HOTKEY_FACTORY.with(|slot| *slot.borrow_mut() = factory);
}

/// 建立全域快捷鍵轉送視窗；測試可經 [`set_hotkey_factory`] 注入假物件。
fn create_hotkey_control(service: &TextService_Impl) -> Result<Box<dyn HotkeyControl>, String> {
    #[cfg(test)]
    if let Some(factory) = HOTKEY_FACTORY.with(|slot| slot.borrow_mut().take()) {
        return factory(service);
    }
    crate::hotkey::HotkeyWindow::new(service).map(|window| window as Box<dyn HotkeyControl>)
}

/// `callback` 是候選窗的訊息視窗（Activate 建立、Deactivate 拆除）；它決定焦點 `Undecided`
/// 能不能等非同步確認，也接收 `WM_SELECT_CANDIDATE`。建立失敗時照 0c 立即送出。
#[implement(
    ITfTextInputProcessorEx,
    ITfTextInputProcessor,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfThreadMgrEventSink,
    ITfDisplayAttributeProvider,
    ITfTextLayoutSink,
    ITfTextEditSink,
    ITfCompartmentEventSink
)]
pub struct TextService {
    state: RefCell<State>,
    /// `edit::apply` 進行中的巢狀深度。
    applying: Cell<u32>,
    /// apply 進行中收到、被略過的版面通知。
    layout_missed: Cell<bool>,
    /// Activate/Deactivate 成對的 idempotent guard（ht 既有做法）。
    activated: Cell<bool>,
    /// panic 之後 `state` 剛好被借用、重設做不完時留下旗標，下一次按鍵先補做。
    needs_reset: Cell<bool>,
}

struct State {
    thread_mgr: Option<ITfThreadMgr>,
    /// `ITfThreadMgrEventSink::OnSetFocus` 留下的焦點文件；失焦或 Deactivate 清掉。
    /// 熱鍵當下 `GetFocus` 回空時用它，避免對舊文件開選單。
    focused_doc: Option<ITfDocumentMgr>,
    client_id: u32,
    thread_mgr_cookie: u32,
    composition: Option<ITfComposition>,
    /// 文件端是否真的建立了組字；由 `edit::apply` 的回傳決定，與引擎的 `composing` 分開。
    composition_applied: bool,
    ending_composition: Rc<Cell<bool>>,
    /// IPC session 與它與 client 的連線：Deactivate 不清掉，跨重新啟用存活。
    session: Session,
    /// 系統相容層的操作（#66）；測試換成假的。呼叫前先 clone，呼叫期間不持有 state 的借用。
    cuas: Rc<dyn Cuas>,
    /// 正在請相容層完成組字（Completing 守衛，#66）：記著那時的組字。相容層同步終止的正是這個組字時，
    /// OnCompositionTerminated 只清外殼狀態、不送取消。
    completing: Option<CompletingState>,
    /// 攔下重排的快捷鍵，等它從訊息佇列回來（#66）。
    pending_repost: Option<PendingRepost>,
    /// 最近一次套用到文件的快照。`composing`／`menu_open`／`navigating`
    /// 都從這裡推導，不再各存一份布林。
    presented: Snapshot,
    attr_atoms: [u32; KINDS.len()],
    eaten: HashSet<u32>,
    /// `OnTestKeyDown` 已經為了 commit_first 送出過 Key 的鍵：`OnKeyDown`
    /// 不能再送一次，否則引擎會收到兩個同鍵事件。
    pre_sent: HashSet<u32>,
    /// 最近一次送給引擎的焦點／欄位觀察，與當時的連線世代。
    ///
    /// 只在欄位類別變了（或被擋下）時送 `HostEvent::Focus`；重連後引擎是新的
    /// host frontend，世代一變就要重送一次。
    focus_obs: Option<FocusObs>,
    focus_generation: u32,
    /// 引擎最近一次回覆的畫面版本；候選點選要帶回同一個値。
    engine_revision: u32,
    secure: bool,
    ui_less: bool,
    activate_flags: u32,
    /// 候選窗的訊息視窗（0c 的 CandidateWindow）；收 `WM_SELECT_CANDIDATE` 與延後焦點確認。
    callback: Option<candidate::CandidateWindow>,
    /// 全域快捷鍵的 message-only window（Activate 建立、Deactivate 拆除）。
    hotkey: Option<Box<dyn HotkeyControl>>,
    /// settings 的 chord 表；`RegisterHotKey` 失敗時 key sink 用同一份表比對。
    keybinds: Keybinds,
    /// 候選窗訊息用戶端，持有 UI-less 宿主的候選清單元件。
    ui: ui::UiClient,
    revision: u32,
    /// 候選窗目前的 context、可點選的候選 id，以及引擎的畫面版本。
    selection: Option<(ITfContext, Vec<i64>, u32)>,
    langbar: Option<(ITfLangBarItemMgr, ITfLangBarItemButton)>,
    shown: Option<Shown>,
    anchor: Option<RECT>,
    recent: Option<(HWND, RECT)>,
    layout_sink: Option<(ITfContext, u32)>,
    /// 焦點 context 的 `ITfTextEditSink`：選取變更時作廢隱私快取（不靠 TTL）。
    focus_sink: Option<(ITfContext, u32)>,
    notes: caret::Notes,
    openclose: Option<(ITfCompartment, u32)>,
    openclose_value: i32,
    left_from: Option<ITfContext>,
    hotkey_tested: keys::Tested,
    key_tested: keys::Tested,
    /// 已送出、還在等回應的非同步 idle；WM_TIMER 每 10ms 輪詢一次。
    idle_ticket: Option<(IdleTicket, Instant)>,
}

/// 按鍵判斷的 helper 都放在 `State` 上（與 0c 相同）：呼叫端持有單一 `borrow_mut()`
/// 就能連續問 convert_key／styled_key／vocab_keys，不會對同一個 RefCell 重入借用。
impl State {
    /// 最近一次套用的快照是否在組字。
    fn composing(&self) -> bool {
        self.presented.composing()
    }

    /// 最近一次套用的快照是否開著符號／表情選單。
    fn menu_open(&self) -> bool {
        self.presented.menu.is_some()
    }

    /// 候選窗或選單開著（`navigating` 或 `menu`）。英文 printable 在這個
    /// 狀態要走 Key，數字選字、字母選項才進得了 engine。
    fn navigating(&self) -> bool {
        self.presented.navigating || self.presented.menu.is_some()
    }

    /// 測試：模擬最近一次套用的快照在組字／不在組字。
    #[cfg(test)]
    fn set_composing_for_test(&mut self, composing: bool) {
        self.presented.preedit = if composing {
            vec![crate::session::Segment {
                text: "ㄋ".into(),
                style: "normal".into(),
            }]
        } else {
            Vec::new()
        };
        self.presented.cursor_rune = usize::from(composing);
        self.presented.cursor_utf16 = usize::from(composing);
    }

    /// 測試：模擬最近一次套用的快照開著候選窗或選單。
    #[cfg(test)]
    fn set_navigation_for_test(&mut self, menu_open: bool, navigating: bool) {
        self.presented.navigating = navigating;
        self.presented.menu = menu_open.then(crate::session::MenuState::default);
    }

    /// 清掉與目前焦點綁定的狀態；清除集合由 `focus_clear::cleared_fields` 決定。
    fn clear_focus_scope(&mut self, reason: FocusClear) {
        let cleared = cleared_fields(reason);
        if cleared.eaten {
            self.eaten.clear();
        }
        if cleared.selection {
            self.selection = None;
        }
        if cleared.left_from {
            self.left_from = None;
        }
        if cleared.right_shift || cleared.left_shift {
            // Shift 單按狀態已由引擎持有；下一次焦點觀察會把欄位重送。
            self.focus_obs = None;
        }
        if cleared.focused_doc {
            self.focused_doc = None;
        }
        if cleared.revision {
            // 讓還在飛的非同步重查作廢。
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        if cleared.composition {
            self.composition = None;
        }
        if cleared.composition_applied {
            self.composition_applied = false;
        }
        if cleared.presented {
            self.presented = Snapshot::default();
        }
        if cleared.presented_navigation {
            // 只清候選窗／選單；組字本身由 finish 收尾。
            self.presented.navigating = false;
            self.presented.menu = None;
        }
        if cleared.shown {
            self.shown = None;
        }
        if cleared.callback {
            self.callback = None;
        }
        if cleared.completing {
            self.completing = None;
        }
        if cleared.pending_repost {
            self.pending_repost = None;
        }
        if cleared.session_reset {
            // pending commit 與引擎端組字狀態：關掉 session，保留 IPC client。
            self.session.reset();
        }
        if cleared.ui_hide {
            // UI-less 宿主的候選清單。
            self.ui.hide();
        }
        if cleared.callback_cancel_settle {
            if let Some(window) = self.callback.as_ref() {
                window.cancel_settle_focus();
            }
        }
    }

    /// 切換「輸出簡體字」的快捷鍵是否可用。
    ///
    /// 這個鍵要 zhconv 能力，引擎沒有對應的 host 事件，留在 adapter。
    fn simplified_hotkey(&mut self, vk: u32) -> bool {
        keys::simplified_hotkey(vk) && self.session.available() && self.session.simplified_hotkey()
    }
}

/// 欄位政策 → 協定的欄位類別。
fn field_class(field: privacy::Field) -> FieldClass {
    match field {
        privacy::Field::Blocked => FieldClass::Blocked,
        privacy::Field::Private => FieldClass::Private,
        privacy::Field::Open => FieldClass::Normal,
    }
}

impl TextService {
    /// 建立文字服務物件；還沒有任何 TSF 資源。
    // 文字服務是 COM 物件，由 ClassFactory 建立；Default 會讓「建立物件」看起來像隨手可得。
    #[allow(clippy::new_without_default)]
    pub fn new() -> TextService {
        log::object_created();
        TextService {
            state: RefCell::new(State {
                thread_mgr: None,
                focused_doc: None,
                client_id: 0,
                thread_mgr_cookie: TF_INVALID_COOKIE,
                composition: None,
                composition_applied: false,
                ending_composition: Rc::new(Cell::new(false)),
                session: new_session(),
                cuas: Rc::new(Win32Cuas),
                completing: None,
                pending_repost: None,
                presented: Snapshot::default(),
                attr_atoms: [0; KINDS.len()],
                eaten: HashSet::new(),
                pre_sent: HashSet::new(),
                focus_obs: None,
                focus_generation: 0,
                engine_revision: 0,
                secure: false,
                ui_less: false,
                activate_flags: 0,
                callback: None,
                hotkey: None,
                keybinds: Keybinds::default(),
                ui: ui::UiClient::new(),
                revision: 0,
                selection: None,
                langbar: None,
                shown: None,
                anchor: None,
                recent: None,
                layout_sink: None,
                focus_sink: None,
                notes: caret::Notes::default(),
                openclose: None,
                openclose_value: 0,
                left_from: None,
                hotkey_tested: keys::Tested::default(),
                key_tested: keys::Tested::default(),
                idle_ticket: None,
            }),
            applying: Cell::new(0),
            layout_missed: Cell::new(false),
            activated: Cell::new(false),
            needs_reset: Cell::new(false),
        }
    }
}

/// 助手方法放在 `TextService_Impl`：COM 回呼都在這一側，`to_interface()`／`to_object()`
/// 由 windows-core 的 `IUnknownImpl` 提供（T0 的 API 對照：`Ref<'_,T>` → `Ref<T>`）。
#[allow(dead_code)] // 有些方法留給 candidate window 與 host test 接線後才會被呼叫。
impl TextService_Impl {
    fn composition_sink(&self) -> ITfCompositionSink {
        self.to_interface()
    }

    /// 按鍵邊界：panic 時降級成「這個鍵沒處理」（`Ok(FALSE)`），並在降級前重設組字狀態。
    ///
    /// 只有四個按鍵方法用它；其他 COM 方法維持 `crate::guarded` 的 `E_FAIL`。
    fn guarded_key<F>(
        &self,
        what: &str,
        ctx: Option<&ITfContext>,
        f: F,
    ) -> windows_core::Result<BOOL>
    where
        F: FnOnce() -> windows_core::Result<BOOL>,
    {
        self.consume_needs_reset(ctx);
        log::guarded_bool_with(
            what,
            || self.reset_after_panic(ctx),
            || {
                // 熱鍵執行緒可能已經把 chord 排進佇列，但轉送訊息還在等這條
                // UI 執行緒的訊息迴圈；每次按鍵入口先補處理。
                self.drain_hotkeys();
                f()
            },
        )
    }

    /// 上一次 panic 沒能把狀態重設完（`state` 被借用）時，下一次按鍵先補做。
    fn consume_needs_reset(&self, ctx: Option<&ITfContext>) {
        if !self.needs_reset.replace(false) {
            return;
        }
        log::log("panic 後重設：上一次未完成，這次按鍵先重設");
        self.reset_after_panic(ctx);
    }

    /// panic 之後把組字狀態歸零：組字／preedit、pending commit、候選窗、edit session 參照。
    ///
    /// 重設本身不得 panic：`state` 借不到就留下 `needs_reset` 給下一次按鍵；途中出錯只記 log，
    /// 同樣留下旗標再試一次。
    fn reset_after_panic(&self, ctx: Option<&ITfContext>) {
        let reset = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.reset_after_panic_inner(ctx)
        }));
        if reset.is_err() {
            log::log("panic 後重設失敗，下一次按鍵再試");
            self.needs_reset.set(true);
        }
    }

    /// [`Self::reset_after_panic`] 的本體；每一段都用 `try_borrow_mut`，借不到就延後。
    fn reset_after_panic_inner(&self, ctx: Option<&ITfContext>) {
        if self.state.try_borrow_mut().is_err() {
            self.needs_reset.set(true);
            return;
        }
        // 先清掉守衛狀態，讓 finish 走正常路徑收掉文件裡的組字（panic 已經 unwind 出去，
        // 相容層的呼叫不會再回來）。
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.completing = None;
            st.pending_repost = None;
        }
        // 引擎端取消組字：未送出的 commit 丟掉，組字區與底線一併收掉。
        // 沒有 context 或引擎沒回應時只剩下面幾行的外殼狀態重設。
        let _ = self.finish(ctx, "cancel");
        // 候選窗與版面通知（edit session 參照）。
        self.forget_candidates();
        let Ok(mut st) = self.state.try_borrow_mut() else {
            self.needs_reset.set(true);
            return;
        };
        st.clear_focus_scope(FocusClear::Panic);
        log::log("panic 後已重設組字狀態");
    }

    /// 目前 thread focus 的文件管理員；沒有 thread manager 或沒有焦點回 `None`。
    fn focus_document(&self) -> Option<ITfDocumentMgr> {
        let tm = self.state.borrow().thread_mgr.clone()?;
        unsafe { tm.GetFocus().ok() }
    }

    /// 焦點內的最上層 context。
    fn focused_context(&self) -> Option<ITfContext> {
        unsafe { self.focus_document()?.GetTop().ok() }
    }

    /// `GetFocus` 沒有文件時，列舉這條執行緒的文件管理員，挑 view 對得上
    /// 前景鍵盤焦點視窗的那一個。回傳文件與它的最上層 context；找不到回
    /// `None`，由呼叫端記「宿主沒有 focus」。
    fn context_by_foreground_window(
        &self,
        tm: &ITfThreadMgr,
    ) -> Option<(ITfDocumentMgr, ITfContext)> {
        let Some(window) = candidate::foreground_focus_window() else {
            zlog_always!("hotkey 列舉文件：讀不到前景焦點視窗");
            return None;
        };
        unsafe {
            let docs = match tm.EnumDocumentMgrs() {
                Ok(docs) => docs,
                Err(error) => {
                    zlog_always!("hotkey 列舉文件：EnumDocumentMgrs 失敗：{error}");
                    return None;
                }
            };
            let mut checked = 0usize;
            let mut buffer = [None; 1];
            loop {
                let mut fetched = 0u32;
                if docs.Next(&mut buffer, &mut fetched).is_err() || fetched == 0 {
                    break;
                }
                let Some(doc) = buffer[0].take() else {
                    continue;
                };
                checked += 1;
                let Ok(top) = doc.GetTop() else {
                    continue;
                };
                let Ok(view) = top.GetActiveView() else {
                    continue;
                };
                let Ok(view_window) = view.GetWnd() else {
                    continue;
                };
                if view_window.is_invalid() {
                    continue;
                }
                if view_window == window
                    || IsChild(view_window, window).as_bool()
                    || IsChild(window, view_window).as_bool()
                {
                    zlog!(
                        "hotkey 列舉文件：第 {checked} 個文件的 view 對上前景焦點視窗 {:#x}",
                        window.0 as usize
                    );
                    return Some((doc, top));
                }
            }
            zlog!(
                "hotkey 列舉文件：檢查 {checked} 個文件，都沒有對上前景焦點視窗 {:#x}",
                window.0 as usize
            );
            None
        }
    }

    /// debug 錄製器：把原始按鍵觀察（vk／scan／text／modifiers／caps／repeat／
    /// keypad／time、欄位類別）附在下一則 `HostEvent` 的事件行上。
    ///
    /// 欄位類別取自最近一次 `sync_focus` 的 [`FocusObs`]；`Blocked` 時
    /// [`crate::recorder::key_context`] 會改成固定摘要（不含按鍵內容）。
    #[cfg(debug_assertions)]
    fn trace_key_context(&self, callback: &'static str, vk: u32, lparam: isize, key: &HostKey) {
        let field = self
            .state
            .try_borrow()
            .ok()
            .and_then(|st| st.focus_obs.map(|obs| obs.field))
            .unwrap_or(FieldClass::Normal);
        crate::recorder::set_event_context(crate::recorder::key_context(
            field,
            Some(crate::recorder::RawKey {
                callback,
                vk,
                scan: crate::recorder::scan_code(lparam),
                key: *key,
            }),
        ));
    }

    /// 把快照套用到 context：更新組字區／提交。回傳是否吞掉按鍵。
    fn present(&self, ctx: Option<&ITfContext>, snapshot: &Snapshot) -> bool {
        let eaten = self.present_in_edit(ctx, snapshot, None);
        self.sync_langbar();
        eaten
    }

    /// 送一個 host 事件，不套用畫面（Probe、KeyUp、切換模式）。
    ///
    /// 中英模式以引擎回覆為準：鏡像變了才刷新輸入指示器。
    fn send_host(&self, event: HostEvent) -> HostOutcome {
        let before = self.state.borrow().session.english();
        let outcome = match self.state.try_borrow_mut() {
            Ok(mut st) => st.session.host(event),
            Err(_) => return HostOutcome::unavailable(),
        };
        if let Some(frame) = outcome.frame.as_ref() {
            self.state.borrow_mut().engine_revision = frame.revision;
            zlog!(
                "host 事件 route={} action={:?} ok={}",
                frame.route.as_str(),
                frame.action,
                outcome.snapshot.ok
            );
        } else {
            zlog_always!("host 事件沒有回應：交還宿主（fail-open）");
        }
        if before != self.state.borrow().session.english() {
            self.sync_langbar();
        }
        outcome
    }

    /// 送一個 host 事件並把回覆的畫面套用到文件。
    fn apply_host(&self, ctx: Option<&ITfContext>, event: HostEvent) -> HostOutcome {
        let outcome = self.send_host(event);
        if outcome.available() {
            log_engine_reply("host", &outcome.snapshot);
            self.present(ctx, &outcome.snapshot);
            self.schedule_ja_live_idle(&outcome.snapshot);
        }
        outcome
    }

    /// 把目前的欄位觀察送給引擎；類別沒變就不重送。
    ///
    /// `HostEvent::Focus` 只帶欄位類別、安全模式與焦點，不含任何按鍵內容；
    /// 被擋下的欄位也只是「這個欄位不能用」，印字內容不外洩。
    fn sync_focus(&self, ctx: Option<&ITfContext>, obs: FocusObs) {
        let generation = self.state.borrow().session.connection_generation();
        {
            let st = self.state.borrow();
            if st.focus_obs == Some(obs) && st.focus_generation == generation {
                return;
            }
        }
        let before = self.state.borrow().session.english();
        let outcome = match self.state.try_borrow_mut() {
            Ok(mut st) => {
                st.focus_obs = Some(obs);
                st.focus_generation = generation;
                // debug 錄製器：焦點事件的事件行要帶欄位類別（不含任何文字）。
                #[cfg(debug_assertions)]
                crate::recorder::set_event_context(crate::recorder::focus_context(obs));
                st.session.host(HostEvent::Focus(obs))
            }
            Err(_) => return,
        };
        if let Some(frame) = outcome.frame.as_ref() {
            self.state.borrow_mut().engine_revision = frame.revision;
        }
        if before != self.state.borrow().session.english() {
            self.sync_langbar();
        }
        // 欄位恢復成可用時引擎會把保留的組字重新呈現；空畫面不覆蓋本地組字
        // （重連後引擎是新的 host frontend，畫面本來就是空的）。
        if outcome.snapshot.composing() {
            log_engine_reply("focus", &outcome.snapshot);
            self.present(ctx, &outcome.snapshot);
        }
    }

    /// 設定「這一刻不在組字」的焦點觀察：讓下一次按鍵把焦點重新送給引擎。
    fn refocus_next_key(&self) {
        self.state.borrow_mut().focus_obs = None;
    }

    /// 輸入指示器按鈕的左鍵：切換中英。
    ///
    /// 中英模式由引擎的 host frontend 持有，這裡只送 [`HostEvent::Toggle`]；
    /// 回覆的 `english` 才是權威値（`send_host` 會在變了時刷新指示器）。
    pub(crate) fn toggle_mode(&self) {
        #[cfg(debug_assertions)]
        crate::recorder::set_event_context(serde_json::json!({ "kind": "langbar_toggle" }));
        let _ = self.send_host(HostEvent::Toggle);
    }

    /// 選單的「輸出簡體字」：請引擎即時切換，組字不動。
    pub(crate) fn set_output_simplified(&self, on: bool) -> bool {
        let ctx = self.focused_context();
        let (snapshot, live, available) = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                zlog_always!("langbar: 輸出簡體 → {on} 失敗：state 被借用");
                return false;
            };
            let available = st.session.available();
            let live = st.session.simplified().is_some();
            let snapshot = if available {
                st.session.output_simplified(on)
            } else {
                Snapshot::default()
            };
            (snapshot, live, available)
        };
        log_engine_reply("output_simplified", &snapshot);
        zlog!(
            "langbar: 輸出簡體 → {on} available={available} simplified_live={live} \
             ok={} handled={}",
            snapshot.ok,
            snapshot.handled
        );
        if !snapshot.ok || !snapshot.handled {
            return false;
        }
        self.present(ctx.as_ref(), &snapshot);
        true
    }

    /// 開選單前重新確認「輸出簡體字」。
    pub(crate) fn recheck_simplified(&self) {
        let changed = match self.state.try_borrow_mut() {
            Ok(mut st) => st.session.refresh_simplified(),
            Err(_) => false,
        };
        if changed {
            self.sync_langbar();
        }
    }

    fn keyboard_openclose_changed(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        let Some((compartment, _)) = st.openclose.clone() else {
            return;
        };
        let value = compartment_i32(&compartment).unwrap_or(0);
        let previous = std::mem::replace(&mut st.openclose_value, value);
        drop(st);
        if value == previous {
            return;
        }
        let hotkey = keys::ctrl_space_down();
        zdebug!(
            "鍵盤開關 {} -> {}{}",
            previous,
            value,
            if hotkey { "（Ctrl＋Space）" } else { "" }
        );
        if !hotkey {
            return;
        }
        let ctx = self.focused_context();
        let (secure, client, ui_less) = {
            let st = self.state.borrow();
            (st.secure, st.client_id, st.ui_less)
        };
        if !secure && privacy::hotkey_allowed(ctx.as_ref(), client, ui_less) {
            self.toggle_mode();
        }
    }

    /// 通知指示器重新查詢 service 的狀態。
    ///
    /// 先複製按鈕再放掉 `state` 借用：`langbar::refresh` 會回呼
    /// [`TextService::langbar_state`]，同一條執行緒不能再持有 `RefCell`。
    fn sync_langbar(&self) {
        let button = self.state.borrow().langbar.as_ref().map(|(_, b)| b.clone());
        if let Some(button) = button {
            langbar::refresh(&button);
        }
    }

    /// 指示器要顯示的中英與「輸出簡體字」狀態；唯一來源是目前的 session。
    pub(crate) fn langbar_state(&self) -> (bool, Option<bool>) {
        match self.state.try_borrow() {
            Ok(st) => (st.session.english(), st.session.simplified()),
            // 重入時不 panic；下一次 sync 會再查一次。
            Err(_) => (false, None),
        }
    }

    /// 接 T5 的 `edit::apply`：更新組字區／提交、放置游標、回傳是否吞掉按鍵。
    fn present_in_edit(
        &self,
        ctx: Option<&ITfContext>,
        snapshot: &Snapshot,
        cookie: Option<u32>,
    ) -> bool {
        if !snapshot.ok {
            return false;
        }
        let (composition, client_id, atom, ending) = {
            let st = self.state.borrow();
            (
                st.composition.clone(),
                st.client_id,
                st.attr_atoms,
                st.ending_composition.clone(),
            )
        };
        // 選單開著時一律顯示，不受 `navigating` 影響；其他情形沿用「組字中且
        // 使用者已進入選取」的規則。每次按鍵都彈一個框會蓋住上下文。
        let show = snapshot.wants_candidate_window()
            && (!snapshot.candidates.is_empty() || !snapshot.suggestion.is_empty());
        let applied = match ctx {
            Some(ctx) => {
                let _applying = Applying::enter(&self.applying, &self.layout_missed);
                edit::apply(
                    ctx,
                    client_id,
                    composition,
                    self.composition_sink(),
                    snapshot,
                    atom,
                    cookie,
                    ending,
                    show,
                )
            }
            None => {
                if !snapshot.commit.is_empty() {
                    zlog_always!("沒有 context 可提交，提交文字遺失");
                }
                edit::Applied {
                    composition: None,
                    caret: Err(edit::Miss::NoContext),
                }
            }
        };
        let view = ctx.and_then(|c| unsafe { c.GetActiveView() }.ok());
        let owner = view.as_ref().and_then(|v| unsafe { v.GetWnd() }.ok());
        if let Ok(rect) = applied.caret {
            let mut st = self.state.borrow_mut();
            st.anchor = Some(rect);
            if let Some(h) = owner.filter(|h| !h.is_invalid()) {
                st.recent = Some((h, rect));
            }
        }
        zdebug!(
            "located {:?}",
            applied.caret.map(|r| (r.left, r.top, r.right, r.bottom))
        );
        let placed = if show {
            self.place(&applied.caret, owner)
        } else {
            None
        };
        // 排查用：引擎已進入選取（navigating）卻沒有顯示，把三個條件印出來。
        // 只在這個異常組合寫一行，正常打字不會洗版。
        if snapshot.navigating && !show {
            zlog!(
                "present: navigating 但 show=false composing={} cands={} suggestion={}",
                snapshot.composing(),
                snapshot.candidates.len(),
                snapshot.suggestion.is_empty()
            );
        }
        let (target, revision) = {
            let mut st = self.state.borrow_mut();
            st.revision = st.revision.wrapping_add(1).max(1);
            let engine_revision = st.engine_revision;
            st.selection = if show {
                ctx.map(|c| {
                    (
                        c.clone(),
                        snapshot.candidates.iter().map(|c| c.0).collect(),
                        engine_revision,
                    )
                })
            } else {
                None
            };
            (
                st.callback
                    .as_ref()
                    .map(|window| window.handle())
                    .unwrap_or(0),
                st.revision,
            )
        };
        let caret = placed.map(|(rect, _)| rect);
        // 一頁最多十列；橫向四欄時一頁四十項。反白所在的頁就是顯示頁，
        // 外殼不再自行猜欄數或列數。
        let page = candidate_layout::page_bounds(
            snapshot.candidates.len(),
            snapshot.columns,
            snapshot.rows,
            snapshot.highlight,
        );
        let page_start = page.start;
        let visible: Vec<UiCandidate> = snapshot.candidates[page.clone()]
            .iter()
            .enumerate()
            .map(|(offset, (id, text))| {
                let index = page_start + offset;
                UiCandidate {
                    id: *id,
                    text: text.clone(),
                    note: snapshot
                        .candidate_notes
                        .get(index)
                        .cloned()
                        .unwrap_or_default(),
                    key: Some(
                        snapshot
                            .candidate_keys
                            .get(index)
                            .cloned()
                            .unwrap_or_default(),
                    ),
                }
            })
            .collect();
        let page_size = (snapshot.rows * snapshot.columns).max(1);
        let pages = snapshot.candidates.len().div_ceil(page_size);
        let menu = snapshot.menu.as_ref();
        let message = UiMessage {
            show: show && caret.is_some(),
            x: caret.map(|rect| rect.left).unwrap_or(0),
            y: caret.map(|rect| rect.top).unwrap_or(0),
            w: caret.map(|rect| rect.right - rect.left).unwrap_or(0),
            h: caret.map(|rect| rect.bottom - rect.top).unwrap_or(0),
            candidates: visible,
            highlight: snapshot.highlight - page_start as i64,
            page: (page_start / page_size + 1) as i64,
            pages: pages as i64,
            columns: snapshot.columns,
            menu_title: menu.map(|menu| menu.title.clone()).unwrap_or_default(),
            menu_tabs: menu.map(|menu| menu.tabs.clone()).unwrap_or_default(),
            menu_tab: menu.map(|menu| menu.tab).unwrap_or(0),
            suggestion: snapshot.suggestion.clone(),
            target,
            revision,
        };
        let document = ctx.and_then(|c| unsafe { c.GetDocumentMgr() }.ok());
        // 文件端是否真的建立了組字，只看 `edit::apply` 的回傳；引擎的 composing
        // 可能因同步 edit session 失敗而與文件不同步。
        let composition_applied = applied.composition.is_some();
        {
            let mut st = self.state.borrow_mut();
            // 核心已經是快照的狀態；文件端沒套用成功時保留原組字物件，下一鍵再同步。
            st.presented = snapshot.clone();
            st.composition = applied.composition;
            st.composition_applied = composition_applied;
            st.ui.present(&message, document.clone());
            if !st.composing() {
                st.anchor = None;
                st.left_from = None;
            }
            st.shown = ctx.filter(|_| show).map(|ctx| Shown {
                ctx: ctx.clone(),
                cursor: snapshot.cursor_utf16,
                owner,
                document,
                exact: placed.is_some_and(|(_, source)| source == caret::Source::Exact),
                requeries: 0,
                message,
            });
        }
        self.watch_layout(if show { ctx } else { None });
        let exact = placed.is_some_and(|(_, source)| source == caret::Source::Exact);
        if self.layout_missed.take() && show && !exact && self.applying.get() == 0 {
            self.requery(ctx);
        }
        // debug 錄製器：adapter 動作摘要（組字／候選窗狀態變更），不含任何文字。
        #[cfg(debug_assertions)]
        crate::recorder::note_system(serde_json::json!({
            "kind": "present",
            "composition_applied": composition_applied,
            "candidate_window": show && caret.is_some(),
            "composing": snapshot.composing(),
            "navigating": snapshot.navigating,
            "candidate_count": snapshot.candidates.len(),
            "highlight": snapshot.highlight,
        }));
        snapshot.handled
    }

    /// 候選窗的位置：`GetTextExt` 的結果，拿不到就退到系統插入點、同一次組字上一次的位置、
    /// 這個視窗上一次的位置（0c `caret.rs` 的退化策略）。
    fn place(
        &self,
        located: &edit::Located,
        view_window: Option<HWND>,
    ) -> Option<(RECT, caret::Source)> {
        let (previous, recent) = {
            let st = self.state.borrow();
            let recent = st
                .recent
                .filter(|(h, _)| Some(*h) == view_window)
                .map(|(_, r)| r);
            (st.anchor, recent)
        };
        let placed = caret::choose(*located, caret::system_caret, previous, || {
            caret::around_field(recent)
        });
        let st = self.state.borrow();
        if let Err(miss) = located {
            let to = placed.map(|(_, source)| source.name()).unwrap_or("none");
            st.notes.once(&format!("{}→{}", miss.class(), to), || {
                Some(format!(
                    "{}，改用 {}（view {:#x}）",
                    miss,
                    to,
                    view_window.map(|h| h.0 as usize).unwrap_or(0)
                ))
            });
        }
        placed
    }

    /// 在有候選窗的 context 上註冊 ITfTextLayoutSink；換 context 或沒有候選時取消。
    fn watch_layout(&self, ctx: Option<&ITfContext>) {
        let current = self.state.borrow_mut().layout_sink.take();
        if let Some((watched, cookie)) = current {
            if Some(&watched) == ctx {
                self.state.borrow_mut().layout_sink = Some((watched, cookie));
                return;
            }
            if let Ok(source) = watched.cast::<ITfSource>() {
                let _ = unsafe { source.UnadviseSink(cookie) };
            }
        }
        let Some(ctx) = ctx else { return };
        let sink: ITfTextLayoutSink = self.to_interface();
        match ctx
            .cast::<ITfSource>()
            .and_then(|source| unsafe { source.AdviseSink(&ITfTextLayoutSink::IID, &sink) })
        {
            Ok(cookie) => self.state.borrow_mut().layout_sink = Some((ctx.clone(), cookie)),
            Err(e) => self
                .state
                .borrow_mut()
                .notes
                .once(&format!("advise {:#x}", e.code().0), || {
                    Some(format!("無法註冊 OnLayoutChange：{}", e.code()))
                }),
        }
    }

    /// 追蹤焦點 context 的 edit session 結束：選取真的變了才作廢隱私快取。
    ///
    /// `ITfTextEditSink::OnEndEdit` 帶的 edit record 有「選取是否變更」的旗標，
    /// 不必自己比對範圍。訂閱失敗時這個 context 不快取（每鍵重查），
    /// 正確性不依賴時間。
    fn watch_focus_edits(&self, ctx: Option<&ITfContext>) {
        let current = self.state.borrow_mut().focus_sink.take();
        if let Some((watched, cookie)) = current {
            if Some(&watched) == ctx {
                self.state.borrow_mut().focus_sink = Some((watched, cookie));
                return;
            }
            if let Ok(source) = watched.cast::<ITfSource>() {
                let _ = unsafe { source.UnadviseSink(cookie) };
            }
        }
        let Some(ctx) = ctx else { return };
        let sink: ITfTextEditSink = self.to_interface();
        match ctx
            .cast::<ITfSource>()
            .and_then(|source| unsafe { source.AdviseSink(&ITfTextEditSink::IID, &sink) })
        {
            Ok(cookie) => {
                privacy::set_cacheable(ctx, true);
                self.state.borrow_mut().focus_sink = Some((ctx.clone(), cookie));
            }
            Err(error) => {
                privacy::set_cacheable(ctx, false);
                zlog_always!(
                    "隱私快取：無法訂閱選取變更（{:#010x} {error}），這個 context 不快取、每鍵重查",
                    error.code().0 as u32
                );
            }
        }
    }

    /// 收起候選窗並停止收版面通知。
    fn forget_candidates(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.shown = None;
            st.anchor = None;
            // 失焦、Escape、提交都走這裡：候選窗要跟著收，不能留在畫面上。
            st.ui.hide();
        }
        self.watch_layout(None);
    }

    /// 接 T5 的 `edit::request_locate`：版面變了，另開唯讀 edit session 重查游標。
    fn requery(&self, ctx: Option<&ITfContext>) {
        let request = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            if st.ui_less {
                return;
            }
            if !st
                .shown
                .as_ref()
                .is_some_and(|shown| ctx == Some(&shown.ctx) && shown.requeries < MAX_REQUERIES)
            {
                return;
            }
            let (client, composition, revision) =
                (st.client_id, st.composition.clone(), st.revision);
            let shown = st.shown.as_mut().expect("shown 已確認存在");
            shown.requeries += 1;
            (
                shown.ctx.clone(),
                client,
                composition,
                shown.cursor,
                revision,
            )
        };
        let (ctx, client, composition, cursor, revision) = request;
        let service = self.to_object();
        let requested = edit::request_locate(
            &ctx,
            client,
            composition,
            cursor,
            Box::new(move |located| service.relocated(revision, located)),
        );
        if let Err(e) = requested {
            self.state
                .borrow_mut()
                .notes
                .once(&format!("requery {:#x}", e.code().0), || {
                    Some(format!("OnLayoutChange 後無法重查位置：{}", e.code()))
                });
        }
    }

    fn relocated(&self, revision: u32, located: edit::Located) {
        if self.applying.get() > 0 {
            self.layout_missed.set(true);
            return;
        }
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        let Ok(rect) = located else { return };
        if st.revision != revision {
            return;
        }
        let Some(shown) = st.shown.as_mut() else {
            return;
        };
        let moved = (
            shown.message.x,
            shown.message.y,
            shown.message.w,
            shown.message.h,
        ) != (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
        if shown.exact && shown.message.show && !moved {
            return;
        }
        let first = !shown.exact;
        shown.exact = true;
        shown.message.show = true;
        shown.message.x = rect.left;
        shown.message.y = rect.top;
        shown.message.w = rect.right - rect.left;
        shown.message.h = rect.bottom - rect.top;
        let (message, owner, document) =
            (shown.message.clone(), shown.owner, shown.document.clone());
        if st.composing() {
            st.anchor = Some(rect);
        }
        if let Some(handle) = owner.filter(|handle| !handle.is_invalid()) {
            st.recent = Some((handle, rect));
        }
        st.ui.present(&message, document);
        if first {
            st.notes.once("relocated", || {
                Some("版面更新（OnLayoutChange）後取得游標位置".into())
            });
        }
    }

    /// 候選被滑鼠點到時將選擇送給引擎（選字走 engine，不是拿 candidate_keys 攔數字）。
    pub(crate) fn select_candidate(&self, revision: u32, id: i64) {
        let target = {
            let st = self.state.borrow();
            st.selection
                .as_ref()
                .filter(|(_, ids, _)| revision == st.revision && ids.contains(&id))
                .map(|(ctx, _, _)| (ctx.clone(), st.client_id))
        };
        if let Some((ctx, client)) = target {
            candidate::request(self, &ctx, client, revision, id);
        }
    }

    /// 候選窗的 edit session 回呼：在點選當下再核對一次焦點、隱私與畫面版本，才送核心。
    pub(crate) fn select_in_edit(&self, ec: u32, revision: u32, id: i64) {
        let (ctx, ui_less, engine_revision) = {
            let st = self.state.borrow();
            let Some((ctx, ids, engine_revision)) = st.selection.as_ref() else {
                return;
            };
            if st.secure || revision != st.revision || !ids.contains(&id) {
                return;
            }
            (ctx.clone(), st.ui_less, *engine_revision)
        };
        if self.focused_context().as_ref() != Some(&ctx)
            || !candidate::foreground_belongs_to(std::process::id())
            || privacy::blocked_in_edit(&ctx, ec, ui_less)
        {
            return;
        }
        // 選字走引擎：帶回畫面上看到的版本與候選 id，由 host frontend 決定。
        #[cfg(debug_assertions)]
        crate::recorder::set_event_context(serde_json::json!({
            "kind": "candidate_select",
            "revision": engine_revision,
            "id": id,
        }));
        let outcome = self.send_host(HostEvent::Select {
            revision: engine_revision,
            id,
        });
        log_engine_reply(format_args!("select#{id}"), &outcome.snapshot);
        if outcome.available() {
            self.present_in_edit(Some(&ctx), &outcome.snapshot, Some(ec));
        }
    }

    /// 建立熱鍵執行緒與轉送視窗（已存在就不做事）；失敗只留 key sink 路徑。
    fn create_hotkey_window(&self) -> bool {
        if self.state.borrow().hotkey.is_some() {
            return true;
        }
        match create_hotkey_control(self) {
            Ok(window) => {
                self.state.borrow_mut().hotkey = Some(window);
                true
            }
            Err(error) => {
                log::log(&format!(
                    "hotkey：建立熱鍵執行緒失敗（{error}），保留 key sink 路徑"
                ));
                false
            }
        }
    }

    /// 重新讀 settings 的 `[keybinds]`；key sink fallback 用同一份設定。
    fn refresh_keybinds(&self) {
        let keybinds = crate::hotkey::settings_path()
            .map(|path| crate::hotkey::read_keybinds(&path))
            .and_then(Result::ok)
            .unwrap_or_default();
        self.state.borrow_mut().keybinds = keybinds;
    }

    /// 這個服務取得前景：建立（必要時）並啟用全域快捷鍵視窗。
    fn enable_hotkeys(&self) {
        if !self.activated.get() {
            return;
        }
        // 熱鍵可能在設定改過後失敗或成功；每次取得前景都重讀一次本地表。
        self.refresh_keybinds();
        if !self.create_hotkey_window() {
            return;
        }
        if let Some(window) = self.state.borrow().hotkey.as_ref() {
            window.enable();
        }
    }

    /// 失去前景：先反註冊，避免背景行程霸占其他程式的全域快捷鍵。
    fn release_hotkeys(&self) {
        if let Some(window) = self.state.borrow().hotkey.as_ref() {
            window.disable();
        }
    }

    /// 補處理熱鍵執行緒排進佇列的 chord。
    ///
    /// 正常路徑是轉送視窗收到 `WM_FORWARD_HOTKEY` 就呼叫 [`Self::hotkey_pressed`]；
    /// 宿主沒有在 UI 執行緒跑訊息迴圈時，轉送訊息不會派送，這裡在每次按鍵與
    /// 焦點入口補上，讓熱鍵至少在下一個 TSF 事件生效。狀態被借用而沒處理的
    /// 熱鍵排回佇列，下一個入口再試。
    fn drain_hotkeys(&self) {
        let pending = match self.state.try_borrow() {
            Ok(st) => st
                .hotkey
                .as_ref()
                .map(|window| window.take_pending())
                .unwrap_or_default(),
            Err(_) => return,
        };
        for hotkey in pending {
            if !self.hotkey_pressed(&hotkey) {
                continue;
            }
            if let Ok(st) = self.state.try_borrow() {
                if let Some(window) = st.hotkey.as_ref() {
                    window.requeue(hotkey);
                }
            } else {
                log::log(&format!(
                    "hotkey：狀態忙碌且無法排回佇列，忽略 {}",
                    hotkey.chord
                ));
            }
        }
    }

    /// `WM_HOTKEY`：把已註冊的 chord 當成一次按鍵送給 engine。
    ///
    /// 熱鍵由系統直接送進訊息佇列，不會經過 key sink；隱私與安全模式的判斷
    /// 要在這裡補上。欄位被擋下時組合鍵已經被系統吃掉，只記日誌不送 engine。
    ///
    /// 回傳 `true` 表示狀態正被外層借用、這一鍵還沒處理，呼叫端要排回佇列
    /// 在下一個入口重試。
    pub(crate) fn hotkey_pressed(&self, hotkey: &crate::hotkey::Hotkey) -> bool {
        zlog!(
            "hotkey 觸發 {} {} vk={:#04x}",
            hotkey.action,
            hotkey.chord,
            hotkey.vk
        );
        // 熱鍵由系統送進背景行程的訊息佇列；前景不是自己時不能對舊文件開選單。
        let foreground = candidate::foreground_belongs_to(std::process::id());
        let (foreground_window, foreground_thread, owner) = unsafe {
            let window = GetForegroundWindow();
            let mut owner = 0;
            let thread = GetWindowThreadProcessId(window, Some(&mut owner));
            (window, thread, owner)
        };
        zlog!(
            "hotkey 前景：hwnd={:#x} tid={foreground_thread} owner={owner} 本行程={foreground}",
            foreground_window.0 as usize
        );
        if !foreground {
            log::log(&format!("hotkey：前景不屬於本行程，忽略 {}", hotkey.chord));
            return false;
        }
        // 宿主可能在按鍵處理中幫我們跑訊息迴圈；狀態正被借用時不要重入。
        if self.state.try_borrow_mut().is_err() {
            log::log(&format!("hotkey：狀態忙碌，排回佇列 {}", hotkey.chord));
            return hotkey_focus::decide(true, true, false, false, false).retry();
        }
        let (secure, client, ui_less, cached_doc, tm) = {
            let st = self.state.borrow();
            (
                st.secure,
                st.client_id,
                st.ui_less,
                st.focused_doc.clone(),
                st.thread_mgr.clone(),
            )
        };
        if secure {
            log::log(&format!("hotkey：安全模式不處理 {}", hotkey.chord));
            #[cfg(debug_assertions)]
            crate::recorder::note_system(serde_json::json!({
                "kind": "hotkey", "chord": hotkey.chord, "result": "blocked_secure"
            }));
            return false;
        }
        // 0.1.33 失焦時清掉 thread focus，回到前景後 GetFocus 可能是空的。
        // 先重取一次，拿到就順手更新事件快取；快取只當 GetFocus 回空時的後備。
        let get_focus_doc = tm.as_ref().and_then(|tm| unsafe { tm.GetFocus().ok() });
        zlog!(
            "hotkey 焦點：GetFocus {} doc",
            if get_focus_doc.is_some() {
                "有"
            } else {
                "沒有"
            }
        );
        if let Some(doc) = get_focus_doc.as_ref() {
            self.state.borrow_mut().focused_doc = Some(doc.clone());
        }
        let get_focus_ctx = get_focus_doc
            .as_ref()
            .and_then(|doc| unsafe { doc.GetTop().ok() });
        let cached_ctx = cached_doc
            .as_ref()
            .and_then(|doc| unsafe { doc.GetTop().ok() });
        if get_focus_doc.is_some() && get_focus_ctx.is_none() {
            zlog!("hotkey 焦點：GetFocus 有 doc 但 GetTop 失敗");
        }
        if cached_doc.is_some() && cached_ctx.is_none() {
            zlog!("hotkey 焦點：快取有 doc 但 GetTop 失敗");
        }
        let enumerated = if get_focus_ctx.is_none() && cached_ctx.is_none() {
            tm.as_ref()
                .and_then(|tm| self.context_by_foreground_window(tm))
        } else {
            None
        };
        // 列舉找到的文件也寫回快取：同一個焦點下一個熱鍵不必再列舉一次。
        if let Some((doc, _)) = enumerated.as_ref() {
            self.state.borrow_mut().focused_doc = Some(doc.clone());
        }
        let enumerated_ctx = enumerated.map(|(_, ctx)| ctx);
        let decision = hotkey_focus::decide(
            true,
            false,
            get_focus_ctx.is_some(),
            cached_ctx.is_some(),
            enumerated_ctx.is_some(),
        );
        let source = match decision {
            hotkey_focus::FocusDecision::Use(source) => source,
            hotkey_focus::FocusDecision::NoFocus => {
                let info = hotkey_focus::ForegroundInfo {
                    hwnd: foreground_window.0 as usize as u64,
                    thread_id: foreground_thread,
                    process_id: owner,
                    exe: foreground_exe(owner),
                    same_process: foreground,
                };
                log::log(&format!(
                    "hotkey：前景屬於本行程，但快取、GetFocus、GetGUIThreadInfo 列舉文件都沒有焦點 doc，忽略 {}；前景 {}；跨執行緒的 ITfThreadMgr 沒有取用",
                    hotkey.chord,
                    info.line()
                ));
                return false;
            }
            hotkey_focus::FocusDecision::NotForeground => {
                log::log(&format!("hotkey：前景不屬於本行程，忽略 {}", hotkey.chord));
                return false;
            }
            hotkey_focus::FocusDecision::Busy => return true,
        };
        let ctx = match source {
            hotkey_focus::FocusSource::GetFocus => get_focus_ctx,
            hotkey_focus::FocusSource::Cache => cached_ctx,
            hotkey_focus::FocusSource::Enumerate => enumerated_ctx,
        };
        let Some(ctx) = ctx else {
            log::log(&format!(
                "hotkey：焦點來源 {} 有 doc 但取不到 context，忽略 {}",
                source.label(),
                hotkey.chord
            ));
            return false;
        };
        zlog!("hotkey 焦點：使用 {} 的 doc", source.label());
        if !privacy::hotkey_allowed(Some(&ctx), client, ui_less) {
            log::log(&format!("hotkey：目前欄位阻擋 {}", hotkey.chord));
            #[cfg(debug_assertions)]
            crate::recorder::note_system(serde_json::json!({
                "kind": "hotkey", "chord": hotkey.chord, "result": "blocked_field"
            }));
            return false;
        }
        let key = hotkey.to_key();
        // 熱鍵與一般按鍵走同一個 host 入口：命中就吃掉，沒命中交還宿主。
        #[cfg(debug_assertions)]
        crate::recorder::set_event_context(serde_json::json!({
            "kind": "hotkey",
            "chord": hotkey.chord,
            "action": hotkey.action,
            "vk": hotkey.vk,
        }));
        let outcome = self.apply_host(Some(&ctx), HostEvent::Key(keys::host_key_for(&key)));
        let eaten = outcome.consumed();
        zlog!(
            "hotkey 完成 {} eaten={eaten} source={}",
            hotkey.chord,
            source.label()
        );
        false
    }

    /// 按鍵處理完後重排ライブ変換的停頓計時器。
    ///
    /// 只在回應仍是組字中時排；同一個 timer id 重設期限，所以連續輸入不會
    /// 每字都多一次 IPC。候選窗開著（`navigating`／`shown`）或組字結束就取消。
    /// 300ms 沿用 `ht_core::ja::live::Config::idle_delay` 的預設值。
    fn schedule_ja_live_idle(&self, snapshot: &Snapshot) {
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        // 按鍵已經處理完：之前送出的非同步 idle 結果一律作廢，停止輪詢。
        // 遲到的回應由按鍵路徑的 drain 讀掉，不會錯位。
        if let Some((ticket, _)) = st.idle_ticket.take() {
            st.session.idle_abandon(&ticket);
        }
        let Some(window) = st.callback.as_ref() else {
            return;
        };
        if snapshot.ok
            && snapshot.composing()
            && !snapshot.navigating
            && snapshot.menu.is_none()
            && st.shown.is_none()
        {
            window.ja_live_idle_later();
        } else {
            window.cancel_ja_live_idle();
        }
    }

    /// 取消排定的ライブ変換停頓；計時器在候選窗的訊息視窗上。
    ///
    /// 還在等回應的非同步 idle 一併作廢，否則下一次停頓會以為前一次還沒回來。
    fn cancel_ja_live_idle(&self) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            if let Some((ticket, _)) = st.idle_ticket.take() {
                st.session.idle_abandon(&ticket);
            }
            if let Some(window) = st.callback.as_ref() {
                window.cancel_ja_live_idle();
            }
        }
    }

    /// 停頓計時器到期：把 `idle` 非同步送出去，UI 執行緒立刻返回。
    ///
    /// 候選窗開著、已經離開組字或沒有焦點時不送。連不上時 `Session::idle_start`
    /// 直接回 `None`，不重試；下一次按鍵會重連。回應由訊息視窗的輪詢計時器
    /// 呼叫 [`Self::ja_live_idle_poll`] 收，結果在狀態變過時丟棄。
    pub(crate) fn ja_live_idle(&self) {
        let (composing, shown, english) = {
            let st = self.state.borrow();
            (st.composing(), st.shown.is_some(), st.session.english())
        };
        if !composing || shown || english {
            zdebug!(
                "ja idle 略過 composing={} shown={} english={}",
                composing,
                shown,
                english
            );
            return;
        }
        if self
            .composition_context()
            .or_else(|| self.focused_context())
            .is_none()
        {
            zdebug!("ja idle 略過：沒有組字 context");
            return;
        }
        let started = Instant::now();
        // debug 錄製器：停頓（Idle）是引擎的 host 事件，收到回應時記在事件行上。
        #[cfg(debug_assertions)]
        crate::recorder::set_event_context(serde_json::json!({ "kind": "live_idle" }));
        let ticket = match self.state.try_borrow_mut() {
            Ok(mut st) => {
                if st.idle_ticket.is_some() {
                    return; // 前一次還在等
                }
                st.session.idle_start()
            }
            Err(_) => return,
        };
        let Some(ticket) = ticket else {
            return;
        };
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.idle_ticket = Some((ticket, started));
            if let Some(window) = st.callback.as_ref() {
                window.ja_live_idle_poll_later();
            }
        }
    }

    /// 輪詢非同步 idle：只讀管道裡已經到的位元組，不阻塞 UI 執行緒。
    ///
    /// 回應到達且組字狀態沒變才套用；等超過 [`crate::ipc_budget::IDLE_TIMEOUT_MS`]
    /// 就停止輪詢，把遲到的回應留給下一個按鍵補讀。
    pub(crate) fn ja_live_idle_poll(&self) {
        let (ticket, started) = {
            let Ok(st) = self.state.try_borrow() else {
                return;
            };
            match st.idle_ticket.as_ref() {
                Some((ticket, started)) => (*ticket, *started),
                None => {
                    if let Some(window) = st.callback.as_ref() {
                        window.cancel_ja_live_idle();
                    }
                    return;
                }
            }
        };
        if started.elapsed() >= Duration::from_millis(crate::ipc_budget::IDLE_TIMEOUT_MS as u64) {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            st.idle_ticket = None;
            if let Some(window) = st.callback.as_ref() {
                window.cancel_ja_live_idle();
            }
            st.session.idle_abandon(&ticket);
            zlog_always!("ja idle 等太久：停止輪詢，保留組字");
            return;
        }
        let outcome = match self.state.try_borrow_mut() {
            Ok(mut st) => st.session.idle_poll(&ticket),
            Err(_) => return,
        };
        match outcome {
            IdleOutcome::Pending => {} // 下一個 tick 再收
            IdleOutcome::Complete(snapshot) => {
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.idle_ticket = None;
                    if let Some(window) = st.callback.as_ref() {
                        window.cancel_ja_live_idle();
                    }
                }
                zlog!(
                    "ja idle 引擎回 ok={} composing={} preedit={}",
                    snapshot.ok,
                    snapshot.composing(),
                    snapshot.text()
                );
                zlog!("{}", log::idle_reply_line(&snapshot.text()));
                let ctx = self
                    .composition_context()
                    .or_else(|| self.focused_context());
                self.present(ctx.as_ref(), &snapshot);
            }
            IdleOutcome::Stale | IdleOutcome::Lost => {
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.idle_ticket = None;
                    if let Some(window) = st.callback.as_ref() {
                        window.cancel_ja_live_idle();
                    }
                }
            }
        }
    }

    /// 結束目前組字：commit（失焦、停用）或 cancel（應用程式自行終止組字）。
    ///
    /// 回傳送出的文字；沒有組字或正在請相容層完成時回 `None`。
    /// 這一鍵的 chord 是否已經由系統的全域快捷鍵處理（`RegisterHotKey` → `WM_HOTKEY`）。
    ///
    /// 系統攔下的組合不會再送到 host；key sink 若也吃，快捷鍵會執行兩次。
    /// 這裡只查「已註冊」狀態，是否吃鍵仍由引擎決定。
    fn registered_globally(&self, key: &HostKey) -> bool {
        let Some(chord) = key.chord() else {
            return false;
        };
        let registered = crate::hotkey::shared_status()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_registered(&chord);
        if registered {
            zlog!("全域快捷鍵已註冊 chord={}：key sink 放行", chord);
        }
        registered
    }

    /// IMM32 例外：沒有插入點的相容層程式在英文模式由外殼直接打進文件。
    ///
    /// 判定（InputScope／插入點探測）留在 adapter；這條路不經引擎，也不把
    /// 按鍵內容送進引擎。中文模式或組字中一律不走。
    fn imm32_passthrough(
        &self,
        ctx: Option<&ITfContext>,
        vk: u32,
        lparam: isize,
    ) -> Option<String> {
        let (english, composing) = {
            let st = self.state.borrow();
            (st.session.english(), st.composing())
        };
        if !english || composing {
            return None;
        }
        if keys::modifier_down() || keys::is_modifier(vk) {
            return None;
        }
        let flags = self.state.borrow().activate_flags;
        if !ctx.is_some_and(|context| privacy::english_passthrough(context, flags)) {
            return None;
        }
        let text = keys::literal(vk, lparam, keys::caps_lock_on());
        if text.is_none() {
            log::once("英文模式：IMM32 程式的焦點沒有插入點，按鍵直接交給程式");
        }
        // debug 錄製器：IMM32 英文直通不經 engine，只剩這則系統側旁註。
        #[cfg(debug_assertions)]
        if text.is_some() {
            crate::recorder::note_system(serde_json::json!({
                "kind": "imm32_passthrough",
                "vk": vk,
                "scan": crate::recorder::scan_code(lparam),
                "text": text.clone(),
            }));
        }
        text
    }

    /// 交還宿主之前先送出組字（#106）。
    ///
    /// 引擎的 `Key` 事件本身就是「commit 再 pass」，回覆帶著要寫進文件的
    /// `committed`。IMM32 程式另外要經系統相容層把文字交給程式，並在符合條件
    /// 時把這一鍵重排回去（#66）。
    ///
    /// 回傳 true＝IMM32 程式裡已經把這一鍵攔下、重排給程式。
    fn commit_before_host(
        &self,
        ctx: Option<&ITfContext>,
        vk: u32,
        lparam: isize,
        may_repost: bool,
    ) -> bool {
        #[cfg(debug_assertions)]
        crate::recorder::set_event_context(serde_json::json!({
            "kind": "commit_before_host",
            "vk": vk,
            "scan": crate::recorder::scan_code(lparam),
        }));
        let outcome = self.send_host(HostEvent::Key(keys::host_key(vk, lparam)));
        if !outcome.available() {
            return false;
        }
        let flags = self.state.borrow().activate_flags;
        if ctx.is_some_and(|context| privacy::imm32_context(context, flags)) {
            zdebug!("IMM32 程式：經相容層送出組字");
            return self.complete_and_repost(ctx, vk, lparam, &outcome.snapshot, may_repost);
        }
        log_engine_reply("commit", &outcome.snapshot);
        self.present(ctx, &outcome.snapshot);
        self.schedule_ja_live_idle(&outcome.snapshot);
        false
    }

    /// 把引擎剛送出的文字經系統相容層交給程式（#66）。
    ///
    /// 組字區換成送出文字但不結束 → 進入 `Completing` 守衛 → `Cuas::complete`
    /// （可能同步回呼外殼，呼叫期間不得持有 state 借用）→ 離開守衛 → 還在組字
    /// （相容層沒終止）就自己照快照結束。
    fn complete_text_via_cuas(
        &self,
        ctx: Option<&ITfContext>,
        hwnd: HWND,
        snapshot: &Snapshot,
    ) -> Completed {
        if !snapshot.ok || snapshot.commit.is_empty() {
            // 沒有東西可送：照快照收尾組字區，不再重送。
            if self.state.borrow().composing() {
                self.present(ctx, snapshot);
            }
            return Completed::BySelf;
        }
        let mut shown = snapshot.clone();
        shown.preedit = vec![crate::session::Segment {
            text: snapshot.commit.clone(),
            style: String::new(),
        }];
        shown.commit.clear();
        shown.cursor_rune = snapshot.commit.chars().count();
        shown.cursor_utf16 = snapshot.commit.encode_utf16().count();
        shown.candidates.clear();
        shown.candidate_notes.clear();
        shown.candidate_keys.clear();
        shown.suggestion.clear();
        self.present(ctx, &shown);
        let (cuas, composition) = {
            let st = self.state.borrow();
            (st.cuas.clone(), st.composition.clone())
        };
        let (result, terminated) = {
            let completing = Completing::enter(&self.state, composition);
            let result = cuas.complete(hwnd);
            (result, completing.terminated())
        };
        zdebug!(
            "經相容層完成組字 view={:#x} focus={:#x} 結果={:?}",
            hwnd.0 as usize,
            cuas.focus().0 as usize,
            result
        );
        if !terminated {
            if self.state.borrow().composing() {
                self.present(ctx, snapshot);
            }
            return Completed::BySelf;
        }
        Completed::ByCuas
    }

    fn complete_and_repost(
        &self,
        ctx: Option<&ITfContext>,
        vk: u32,
        lparam: isize,
        snapshot: &Snapshot,
        may_repost: bool,
    ) -> bool {
        let cuas = self.state.borrow().cuas.clone();
        let (ctrl, alt, win) = keys::ctrl_alt_win();
        let allowed = may_repost && keys::reposts_after_commit(vk, ctrl, alt, win);
        let eligible = allowed && !cuas.ime_hotkey(vk);
        let view = Self::view_window(ctx);
        let target = cuas.focus();
        let queue_had_no_char = eligible && !target.0.is_null() && !cuas.has_char(target);
        let completed = self.complete_text_via_cuas(ctx, view, snapshot);
        let by_cuas = completed == Completed::ByCuas;
        let focus_same = (eligible && queue_had_no_char && target == view && by_cuas)
            .then(|| cuas.focus() == target);
        let has_char = (focus_same == Some(true)).then(|| cuas.has_char(target));
        let repost = has_char == Some(true) && cuas.repost(target, vk, lparam);
        if eligible && !repost {
            zdebug!(
                "不重排 vk={} queue_had_no_char={} target==view:{} ByCuas:{} 焦點未變:{:?} has_char:{:?}",
                vk,
                queue_had_no_char,
                target == view,
                by_cuas,
                focus_same,
                has_char
            );
        }
        if repost {
            zdebug!("重排快捷鍵 vk={} 到 {:#x}", vk, target.0 as usize);
            self.state.borrow_mut().pending_repost = Some(PendingRepost {
                vk,
                lparam,
                key_down_seen: false,
            });
        }
        // debug 錄製器：CUAS 完成組字與重排的結果摘要。
        #[cfg(debug_assertions)]
        crate::recorder::note_system(serde_json::json!({
            "kind": "cuas_complete",
            "by_cuas": by_cuas,
            "reposted": repost,
            "vk": vk,
        }));
        repost
    }

    fn finish(&self, ctx: Option<&ITfContext>, kind: &str) -> Option<String> {
        // 組字收尾後不再補送ライブ変換。
        self.cancel_ja_live_idle();
        let (composing, completing) = {
            let st = self.state.borrow();
            (st.composing(), st.completing.is_some())
        };
        if !composing {
            return None;
        }
        if completing {
            // 正在請相容層完成組字（#66）：焦點變化不能在這時送出或改文件，組字由
            // `complete_text_via_cuas` 收尾。
            zdebug!("相容層完成組字中，略過 {}", kind);
            return None;
        }
        let outcome = if kind == "cancel" {
            // 宿主終止組字：丟掉組字，不送出。
            #[cfg(debug_assertions)]
            crate::recorder::set_event_context(serde_json::json!({
                "kind": "composition_terminated", "by": kind
            }));
            self.apply_host(ctx, HostEvent::CompositionTerminated)
        } else {
            // 失焦／換欄位：`Focus{focused:false}` 讓引擎送出組字（學習留在引擎），
            // 回覆的 `committed` 就是送進文件的文字。
            let (field, secure) = {
                let st = self.state.borrow();
                (
                    st.focus_obs.map(|obs| obs.field).unwrap_or_default(),
                    st.secure,
                )
            };
            let outcome = self.apply_host(
                ctx,
                HostEvent::Focus(FocusObs {
                    field,
                    secure,
                    focused: false,
                }),
            );
            // 下一次按鍵要把焦點重新送給引擎（同一個欄位也要重送，因為引擎
            // 已經收到 focused=false）。
            self.refocus_next_key();
            outcome
        };
        let committed =
            (!outcome.snapshot.commit.is_empty()).then(|| outcome.snapshot.commit.clone());
        log_engine_reply(kind, &outcome.snapshot);
        committed
    }

    fn test_simplified_hotkey(&self, vk: u32) -> bool {
        if self.state.borrow().session.english() {
            return false;
        }
        let decision = self.state.borrow_mut().simplified_hotkey(vk);
        self.state.borrow_mut().hotkey_tested.record(vk, decision);
        decision
    }

    fn key_simplified_hotkey(&self, vk: u32, tested: Option<bool>) -> bool {
        tested.unwrap_or_else(|| self.state.borrow_mut().simplified_hotkey(vk))
    }

    /// 每次按鍵重新確認欄位；阻擋路徑不記錄鍵碼、不連線／重播引擎。
    /// `callback`／`vk` 只供 probe 失敗的診斷 log 使用。
    fn allowed(&self, ctx: Option<&ITfContext>, callback: &'static str, vk: u32) -> bool {
        let (secure, client, ui_less, flags) = {
            let st = self.state.borrow();
            (st.secure, st.client_id, st.ui_less, st.activate_flags)
        };
        let field = if secure {
            privacy::Field::Blocked
        } else {
            let field = privacy::field_at(
                ctx,
                client,
                ui_less,
                &privacy::ProbeContext {
                    callback,
                    vk: Some(vk),
                    activate_flags: flags,
                },
            );
            privacy::note_context(ctx, flags, field);
            field
        };
        zlog!(
            "allowed vk={}({}) callback={} secure={} field={:?} ctx={} -> {}",
            vk,
            vk_label(vk),
            callback,
            secure,
            field,
            ctx.is_some(),
            field != privacy::Field::Blocked
        );
        if field != privacy::Field::Blocked {
            // 欄位類別送給引擎（只帶類別，不帶按鍵內容）；類別沒變就不重送。
            self.sync_focus(
                ctx,
                FocusObs {
                    field: field_class(field),
                    secure,
                    focused: true,
                },
            );
            return true;
        }
        // 被擋下（密碼欄／安全模式）：只送「這個欄位被擋下」這個觀察，
        // 這一鍵的任何內容都不進引擎（隱私 fail-closed）。
        self.sync_focus(
            ctx,
            FocusObs {
                field: FieldClass::Blocked,
                secure,
                focused: true,
            },
        );
        // debug 錄製器：被擋下的按鍵只留「blocked key withheld」摘要，
        // 不含 vk／scan／文字（`key_context(Blocked, …)` 也守同一條線）。
        #[cfg(debug_assertions)]
        crate::recorder::note_system(crate::recorder::blocked_key_context(callback));
        let composition = self.state.borrow().composition.clone();
        if let Some(comp) = composition {
            let original = unsafe { comp.GetRange().and_then(|r| r.GetContext()).ok() };
            self.present(
                original.as_ref(),
                &Snapshot {
                    ok: true,
                    ..Default::default()
                },
            );
        }
        self.forget_candidates();
        self.state
            .borrow_mut()
            .clear_focus_scope(FocusClear::AllowedBlock);
        false
    }

    fn composition_document(&self) -> Option<ITfDocumentMgr> {
        unsafe { self.composition_context()?.GetDocumentMgr().ok() }
    }

    fn composition_context(&self) -> Option<ITfContext> {
        let st = self.state.borrow();
        // 文件端沒有組字或引擎已經不在組字，都不能再對舊組字範圍操作。
        if !st.composition_applied || !st.composing() {
            return None;
        }
        let composition = st.composition.as_ref()?;
        unsafe { composition.GetRange().and_then(|r| r.GetContext()).ok() }
    }

    pub(crate) fn settle_focus(&self) {
        let current = self
            .state
            .borrow()
            .thread_mgr
            .as_ref()
            .and_then(|t| unsafe { t.GetFocus() }.ok());
        let owner = self.composition_document();
        let step = settle_step(current.as_ref(), owner.as_ref());
        self.follow_focus(step, current.is_some());
    }

    fn follow_focus(&self, step: FocusStep<ITfContext>, focused: bool) {
        // 借用限制在區塊內：`if let` 的臨時值會撐到整個大括號，後面
        // `borrow_mut` 就會 panic。這裡只呼叫 SetTimer／KillTimer，不會回呼。
        {
            let st = self.state.borrow();
            if let Some(window) = st.callback.as_ref() {
                if matches!(step, FocusStep::Wait(_)) {
                    window.settle_focus_later();
                } else {
                    window.cancel_settle_focus();
                }
            }
        }
        match step {
            FocusStep::Keep => {
                self.state.borrow_mut().left_from = None;
                zdebug!("焦點落在組字所在的文件，繼續組字");
            }
            FocusStep::Wait(previous) => {
                let from = self.composition_context().or(previous);
                let mut st = self.state.borrow_mut();
                if st.left_from.is_none() {
                    st.left_from = from;
                }
                zdebug!("組字中焦點移到 NULL，稍後確認");
            }
            FocusStep::Leave(previous) => {
                let left_from = self.state.borrow_mut().left_from.take();
                let target = self.composition_context().or(previous).or(left_from);
                self.leave_document(target.as_ref(), focused);
            }
        }
    }

    /// 失焦／停用：先把組字送出，再把與這個焦點綁定的狀態清乾淨。
    ///
    /// 使用者定案：不管候選窗開著與否，一律送出組字區。`eaten`（用 vk 當 key）
    /// 若不清，回到同一個視窗時同一個鍵會被誤判成「這一鍵已被吃掉」。
    fn leave_focus(&self, reason: &str) -> Option<String> {
        // 先取得組字／焦點所在的 context：清掉 thread focus 之後就查不到。
        let ctx = self
            .composition_context()
            .or_else(|| self.focused_context());
        let committed = self.finish(ctx.as_ref(), "commit");
        if let Some(ctx) = ctx.as_ref() {
            privacy::forget_context(ctx);
        }
        // 引擎端的候選／選單狀態（含核心的 keepCandidates）用 Escape 清掉，
        // 與使用者按 Esc 同一條路。
        let (open, menu, navigating, completing) = {
            let st = self.state.borrow();
            (
                st.navigating() || st.menu_open() || st.session.candidates_open(),
                st.session.english_state.menu.is_some() || st.menu_open(),
                st.navigating(),
                st.completing.is_some(),
            )
        };
        if open && !completing {
            // 引擎的 CompositionTerminated 就是宿主終止組字（核心的
            // keepCandidates 一併清掉），與使用者按 Esc 同一條路。
            let outcome = self.send_host(HostEvent::CompositionTerminated);
            log_engine_reply("composition_terminated", &outcome.snapshot);
            zlog_always!(
                "失焦({reason})：清除引擎候選狀態 ok={} menu={} navigating={}",
                outcome.snapshot.ok,
                outcome.snapshot.menu.is_some(),
                outcome.snapshot.navigating
            );
        }
        self.forget_candidates();
        self.watch_focus_edits(None);
        let eaten = {
            let mut st = self.state.borrow_mut();
            let eaten = st.eaten.len();
            st.clear_focus_scope(FocusClear::LeaveFocus);
            eaten
        };
        // 清掉 thread focus：熱鍵與下一次按鍵都拿不到舊文件，
        // 不會對已離開的文件開選單。
        let thread_mgr = self.state.borrow().thread_mgr.clone();
        if let Some(thread_mgr) = thread_mgr {
            if let Err(error) = unsafe { thread_mgr.SetFocus(None::<&ITfDocumentMgr>) } {
                zlog_always!(
                    "失焦({reason})：清除 thread focus 失敗：{error}（HRESULT {:#010x}）",
                    error.code().0 as u32
                );
            }
        }
        zlog_always!(
            "失焦({reason})：送出組字 {} 字，清 eaten={} navigating={} menu={} 候選窗／focus 快取／thread focus",
            committed.as_deref().map(|text| text.chars().count()).unwrap_or(0),
            eaten,
            navigating,
            menu
        );
        // 一般 log 不含文字；要對照實際送出內容時開 tsf-debug。
        zdebug!("失焦({reason})：commit 內容={:?}", committed);
        committed
    }

    fn leave_document(&self, previous: Option<&ITfContext>, focused: bool) {
        let _ = self.finish(previous, "commit");
        self.forget_candidates();
        let changed = {
            let mut st = self.state.borrow_mut();
            // 引擎換 session 後是新的 host frontend：焦點觀察要重送。
            st.focus_obs = None;
            st.session.reset();
            st.selection = None;
            focused && st.session.refresh_simplified_after(SIMPLIFIED_FRESH)
        };
        if changed {
            self.sync_langbar();
        }
    }

    fn view_window(ctx: Option<&ITfContext>) -> HWND {
        ctx.and_then(|c| unsafe { c.GetActiveView() }.ok())
            .and_then(|v| unsafe { v.GetWnd() }.ok())
            .unwrap_or_default()
    }

    /// 不經引擎、直接把文字送進文件。
    ///
    /// IMM32 例外：只有 `english_key_policy` 判定「沒有插入點的相容層程式」
    /// 才走這裡。這條路徑不經 engine Literal，保留原行為，需實機確認。
    fn type_text(&self, ctx: Option<&ITfContext>, vk: u32, text: String) -> bool {
        let literal = Snapshot {
            ok: true,
            handled: true,
            commit: text,
            ..Default::default()
        };
        let eaten = self.present(ctx, &literal);
        if eaten {
            self.state.borrow_mut().eaten.insert(vk);
        }
        eaten
    }

    fn type_literal(&self, ctx: Option<&ITfContext>, vk: u32, lparam: isize) -> bool {
        if keys::modifier_down() {
            return false;
        }
        let Some(text) = keys::printable(vk, lparam, true) else {
            return false;
        };
        zlog!("TestKeyDown 已吃下的鍵引擎沒有處理，以原字元送進文件");
        self.type_text(ctx, vk, text)
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        log::object_destroyed();
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<ITfThreadMgr>, tid: u32) -> windows_core::Result<()> {
        crate::guarded("Activate", || {
            // ht 既有的 idempotent guard：0c 直接覆寫 state 會讓第二次 Activate 回 TF_E_NOLOCK。
            if self.state.borrow().thread_mgr.is_some() || self.activated.get() {
                log::log("重複 Activate，忽略");
                return Ok(());
            }
            // 參數不合法時要在日誌指出是哪一個，不要只留下一個 E_INVALIDARG。
            // 提前回錯也不可以把 activated 留在 true，否則下一次 Activate 會被
            // idempotent guard 當成「已啟用」而假成功。
            if ptim.is_null() {
                zlog_always!(
                    "Activate 參數不合法：ptim=null（ITfTextInputProcessor::Activate 的 pti 必須是有效的 ITfThreadMgr）"
                );
                return Err(E_INVALIDARG.into());
            }
            if tid == 0 {
                zlog_always!(
                    "Activate 參數不合法：client_id=0（ITfTextInputProcessor::Activate 的 tid 必須是 msctf 給的 TIP client id）"
                );
                return Err(E_INVALIDARG.into());
            }
            let tm = match ptim.ok() {
                Ok(tm) => tm.clone(),
                Err(error) => {
                    zlog_always!(
                        "Activate 參數不合法：ptim 無法使用 code={:#010x}",
                        error.code().0 as u32
                    );
                    return Err(error);
                }
            };
            self.activated.set(true);
            zlog_always!(
                "activate 開始 exe={} client_id={} thread={}",
                log::exe_name(),
                tid,
                unsafe { GetCurrentThreadId() }
            );
            // 候選窗的訊息視窗：收 WM_SELECT_CANDIDATE 與延後的焦點確認。
            let callback = candidate::CandidateWindow::new(self).ok();
            let mut opened = None;
            unsafe {
                let keystrokes: ITfKeystrokeMgr = match tm.cast() {
                    Ok(keystrokes) => keystrokes,
                    Err(error) => {
                        self.activated.set(false);
                        zlog_always!(
                            "Activate 失敗：ITfThreadMgr 沒有 ITfKeystrokeMgr code={:#010x}",
                            error.code().0 as u32
                        );
                        return Err(error);
                    }
                };
                let key_sink: ITfKeyEventSink = self.to_interface();
                if let Err(error) = keystrokes.AdviseKeyEventSink(tid, &key_sink, true) {
                    self.activated.set(false);
                    zlog_always!(
                        "AdviseKeyEventSink 失敗 client_id={} thread={} code={:#010x}：{}",
                        tid,
                        GetCurrentThreadId(),
                        error.code().0 as u32,
                        advise_failure_hint(error.code())
                    );
                    return Err(error);
                }
                zlog_always!("advise key sink 完成 client_id={}", tid);
                let source: ITfSource = match tm.cast() {
                    Ok(source) => source,
                    Err(error) => {
                        self.activated.set(false);
                        zlog_always!(
                            "Activate 失敗：ITfThreadMgr 沒有 ITfSource code={:#010x}",
                            error.code().0 as u32
                        );
                        return Err(error);
                    }
                };
                let tm_sink: ITfThreadMgrEventSink = self.to_interface();
                let cookie = source
                    .AdviseSink(&ITfThreadMgrEventSink::IID, &tm_sink)
                    .unwrap_or(TF_INVALID_COOKIE);
                // 鍵盤開關（Ctrl＋Space，#117）：拿不到就只是沒有這個熱鍵。
                let openclose = tm
                    .cast::<ITfCompartmentMgr>()
                    .and_then(|mgr| mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE))
                    .ok()
                    .and_then(|compartment| {
                        opened = Some(open_keyboard(&compartment, tid));
                        let sink: ITfCompartmentEventSink = self.to_interface();
                        let cookie = compartment
                            .cast::<ITfSource>()
                            .and_then(|s| s.AdviseSink(&ITfCompartmentEventSink::IID, &sink))
                            .ok()?;
                        Some((compartment, cookie))
                    });
                let openclose_value = openclose
                    .as_ref()
                    .and_then(|(c, _)| compartment_i32(c))
                    .unwrap_or(0);
                // COM-less 啟用（#157）：T0 的 API 對照要求 windows_core::link! 版本。
                let category = crate::msctf::create_category_mgr().ok();
                let atom = KINDS.map(|kind| {
                    category
                        .as_ref()
                        .and_then(|c| c.RegisterGUID(&kind.guid()).ok())
                        .unwrap_or(0)
                });
                // 只有以 TF_TMAE_UIELEMENTENABLEDONLY 啟用的執行緒（自行繪製候選的遊戲等）把候選清單
                // 交給宿主；一般程式即使宿主回 pbShow=FALSE 也照常顯示候選窗（0c #86）。
                // ST-17：用本次 Activate 的 tm，不要用 st 裡上一輪的
                // stale thread_mgr（此時還沒寫入新的）。
                let ui_less = self.state.borrow().ui_less;
                let manager = Some(tm.clone());
                let elements = if ui_less {
                    manager
                        .and_then(|tm| tm.cast::<ITfUIElementMgr>().ok())
                        .map(crate::uielement::Elements::new)
                } else {
                    None
                };
                let mut st = self.state.borrow_mut();
                st.thread_mgr = Some(tm);
                st.client_id = tid;
                st.thread_mgr_cookie = cookie;
                st.attr_atoms = atom;
                st.openclose = openclose;
                st.openclose_value = openclose_value;
                st.callback = callback;
                st.ui.set_elements(elements);
                // 引擎已在執行就先問起始模式（開機英文由引擎的 host
                // frontend 持有）；不為此啟動引擎。
                st.session.learn_mode(false);
                drop(st);
                // 全域快捷鍵：專用執行緒負責 RegisterHotKey 與訊息迴圈；轉送視窗
                // 留在這條 UI 執行緒，熱鍵執行緒只把 chord 排進共用佇列。
                self.create_hotkey_window();
                // 輸入指示器的中／英按鈕與選單；按鈕持有本服務的參考，Deactivate 時移除以解開循環。
                let tm = self.state.borrow().thread_mgr.clone();
                if let Some(Ok(mgr)) = tm.map(|tm| tm.cast::<ITfLangBarItemMgr>()) {
                    let query = self.to_object();
                    let service = self.to_object();
                    let simplify = self.to_object();
                    let recheck = self.to_object();
                    let button = langbar::LangBarButton::create(
                        Box::new(move || query.langbar_state()),
                        Box::new(move || service.toggle_mode()),
                        Box::new(move |on| simplify.set_output_simplified(on)),
                        Box::new(move || recheck.recheck_simplified()),
                    );
                    if let Ok(item) = button.cast::<ITfLangBarItem>() {
                        if mgr.AddItem(&item).is_ok() {
                            self.state.borrow_mut().langbar = Some((mgr, button));
                        }
                    }
                }
            }
            zlog_always!("activate 完成 exe={} client_id={}", log::exe_name(), tid);
            Ok(())
        })
    }

    fn Deactivate(&self) -> windows_core::Result<()> {
        crate::guarded("Deactivate", || {
            if !self.activated.get() {
                log::log("Deactivate：沒有已啟用的服務");
                // 保險：Activate 中途失敗留下快捷鍵執行緒時也要收掉（join），
                // 不讓 DLL 卸載時還有執行緒。
                self.state.borrow_mut().hotkey = None;
                return Ok(());
            }
            self.activated.set(false);
            // 讓還在飛的非同步 probe 結果作廢，避免 callback 回來更新已離開的欄位。
            privacy::invalidate();
            // 與失焦同一條路：送出組字、關候選窗、清 navigating／選單／eaten／快取／thread focus。
            let _ = self.leave_focus("Deactivate");
            // 只清 UI／composition／callback，**不清 session，也不拆它的 IPC client**。
            // 這樣第二次 Activate 不會從零重建 worker，也不會踩到 TF_E_NOLOCK 後把 worker 拆掉。
            let (tm, tid, cookie) = {
                let mut st = self.state.borrow_mut();
                // 先停熱鍵執行緒（送 WM_QUIT 並 join），再銷毀轉送視窗；
                // Drop 也會做一次，這裡讓卸載前的狀態明確。
                st.hotkey = None;
                st.ui.hide();
                st.ui.set_elements(None);
                // Deactivate 要真的銷毀候選窗與 D2D／D3D／DComp 資源，DllCanUnloadNow 才能回 0。
                st.ui.shutdown();
                st.clear_focus_scope(FocusClear::Deactivate);
                (st.thread_mgr.take(), st.client_id, st.thread_mgr_cookie)
            };
            let openclose = self.state.borrow_mut().openclose.take();
            if let Some((compartment, cookie)) = openclose {
                if let Ok(source) = compartment.cast::<ITfSource>() {
                    let _ = unsafe { source.UnadviseSink(cookie) };
                }
            }
            // RemoveItem 解開按鈕持有 service 參考造成的 COM 循環。
            let langbar = self.state.borrow_mut().langbar.take();
            if let Some((mgr, button)) = langbar {
                if let Ok(item) = button.cast::<ITfLangBarItem>() {
                    let _ = unsafe { mgr.RemoveItem(&item) };
                }
            }
            if let Some(tm) = tm {
                unsafe {
                    if let Ok(keystrokes) = tm.cast::<ITfKeystrokeMgr>() {
                        let _ = keystrokes.UnadviseKeyEventSink(tid);
                    }
                    if cookie != TF_INVALID_COOKIE {
                        if let Ok(source) = tm.cast::<ITfSource>() {
                            let _ = source.UnadviseSink(cookie);
                        }
                    }
                }
            }
            zlog_always!("deactivate");
            Ok(())
        })
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(
        &self,
        ptim: Ref<ITfThreadMgr>,
        tid: u32,
        flags: u32,
    ) -> windows_core::Result<()> {
        crate::guarded("ActivateEx", || {
            {
                let mut st = self.state.borrow_mut();
                st.secure = flags & TF_TMAE_SECUREMODE != 0;
                st.ui_less = flags & TF_TMAE_UIELEMENTENABLEDONLY != 0;
                st.activate_flags = flags;
            }
            zlog_always!(
                "activate flags={:#x} comless={} console={} immersive={}",
                flags,
                flags & TF_TMAE_COMLESS != 0,
                flags & TF_TMAE_CONSOLE != 0,
                flags & TF_TMF_IMMERSIVEMODE != 0
            );
            self.Activate(ptim, tid)
        })
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: BOOL) -> windows_core::Result<()> {
        crate::guarded("OnSetFocus", || {
            if foreground.as_bool() {
                // 只有前景行程保留全域組合；背景行程占住會讓前景的 TSF 收不到。
                self.drain_hotkeys();
                self.enable_hotkeys();
                let _ = self.state.borrow_mut().session.refresh_bindings();
            } else {
                self.release_hotkeys();
                // 失焦：送出組字，清掉候選窗、navigating、選單、eaten、focus 快取
                // 與 thread focus。回到視窗時同一個鍵才不會被當成已吃。
                let _ = self.leave_focus("OnSetFocus(false)");
            }
            Ok(())
        })
    }

    fn OnTestKeyDown(
        &self,
        pic: Ref<ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        self.guarded_key("OnTestKeyDown", pic.as_ref(), || {
            let vk = wparam.0 as u32;
            zlog!(
                "OnTestKeyDown 進入 vk={}({}) lparam={:#x}",
                vk,
                vk_label(vk),
                lparam.0
            );
            {
                let mut st = self.state.borrow_mut();
                st.hotkey_tested.forget();
                st.key_tested.forget();
            }
            // 重排回來的鍵（#66）：同一個 (vk, lParam) 再出現就是它回來了。清掉等待、不吃，交給程式。
            {
                let mut st = self.state.borrow_mut();
                if let Some(pending) = st.pending_repost.take() {
                    if pending.vk == vk && pending.lparam == lparam.0 {
                        zlog!("OnTestKeyDown vk={}({}) 重排回來 -> 不吃", vk, vk_label(vk));
                        zdebug!("OnTestKeyDown vk={} 重排回來 -> 不吃", wparam.0);
                        return Ok(false.into());
                    }
                    zlog!(
                        "OnTestKeyDown vk={}({}) 重排的鍵沒回來，清掉等待 pending_vk={}",
                        vk,
                        vk_label(vk),
                        pending.vk
                    );
                    zdebug!("OnTestKeyDown vk={} 重排的鍵沒回來，清掉等待", pending.vk);
                }
            }
            if !self.allowed(pic.as_ref(), "OnTestKeyDown", vk) {
                zlog!(
                    "OnTestKeyDown vk={}({}) 結束 allowed=false -> 不吃",
                    vk,
                    vk_label(vk)
                );
                return Ok(false.into());
            }
            if self.test_simplified_hotkey(vk) {
                zlog!(
                    "OnTestKeyDown vk={}({}) 結束：簡體熱鍵 -> 吃",
                    vk,
                    vk_label(vk)
                );
                return Ok(true.into());
            }
            // IMM32 英文直通（adapter 例外）：沒有插入點的相容層程式由外殼
            // 直接打進文件，不問引擎。
            if self.imm32_passthrough(pic.as_ref(), vk, lparam.0).is_some() {
                self.state.borrow_mut().key_tested.record(vk, true);
                zlog!(
                    "OnTestKeyDown vk={}({}) 結束：IMM32 英文直通 -> 吃",
                    vk,
                    vk_label(vk)
                );
                return Ok(true.into());
            }
            // 純修飾鍵（Ctrl／Alt／Win／Caps Lock）不是文字，引擎也沒有可做的
            // 決定：不送 IPC，直接交還宿主。Shift 例外，按下要讓引擎記時間。
            if keys::is_pure_modifier(vk) {
                self.state.borrow_mut().key_tested.record(vk, false);
                return Ok(false.into());
            }
            let key = keys::host_key(vk, lparam.0);
            // 系統的全域快捷鍵已經攔下這個組合（WM_HOTKEY），sink 不能再吃一次。
            if self.registered_globally(&key) {
                self.state.borrow_mut().key_tested.record(vk, false);
                zlog!(
                    "OnTestKeyDown vk={}({}) 結束：全域快捷鍵 -> 不吃",
                    vk,
                    vk_label(vk)
                );
                return Ok(false.into());
            }
            // 只問引擎：這一鍵會不會被吃掉。Probe 不改引擎狀態。
            #[cfg(debug_assertions)]
            self.trace_key_context("OnTestKeyDown", vk, lparam.0, &key);
            let probe = self.send_host(HostEvent::Probe(key));
            let wants = probe.consumed();
            if probe.available() && !wants && probe.commit_first() {
                // 交還宿主之前先送出組字（#106）：引擎的 Key 事件自己會
                // commit 再 pass；IMM32 程式另外經相容層把文字交給程式。
                zlog!(
                    "OnTestKeyDown vk={}({}) commit_first -> 先送出組字",
                    vk,
                    vk_label(vk)
                );
                self.commit_before_host(pic.as_ref(), vk, lparam.0, true);
                self.state.borrow_mut().pre_sent.insert(vk);
            }
            self.state.borrow_mut().key_tested.record(vk, wants);
            zlog!(
                "OnTestKeyDown 結束 vk={}({}) wants={} -> {}",
                vk,
                vk_label(vk),
                wants,
                if wants { "吃" } else { "不吃" }
            );
            // debug 錄製器：adapter 的探測決策摘要（不含按鍵文字）。
            #[cfg(debug_assertions)]
            crate::recorder::note_system(serde_json::json!({
                "kind": "adapter_action",
                "callback": "OnTestKeyDown",
                "vk": vk,
                "wants": wants,
                "commit_first": probe.commit_first(),
            }));
            Ok(wants.into())
        })
    }

    fn OnTestKeyUp(
        &self,
        pic: Ref<ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        self.guarded_key("OnTestKeyUp", pic.as_ref(), || {
            {
                let mut st = self.state.borrow_mut();
                st.hotkey_tested.forget();
                st.key_tested.forget();
                // 放開就是這一鍵結束了：重排的鍵沒回來也不再等。
                st.pending_repost = None;
            }
            if !self.allowed(pic.as_ref(), "OnTestKeyUp", wparam.0 as u32) {
                return Ok(false.into());
            }
            // Shift 的放開要送進引擎（單按切換中英由引擎判斷）；其他鍵沿用
            // 「keydown 吃掉、keyup 也吃掉」的 vk 配對，不送 IPC。
            let vk = wparam.0 as u32;
            if keys::shift_side(vk, lparam.0).is_some() {
                let key = keys::host_key(vk, lparam.0);
                #[cfg(debug_assertions)]
                self.trace_key_context("OnTestKeyUp", vk, lparam.0, &key);
                let outcome = self.send_host(HostEvent::KeyUp(key));
                return Ok(outcome.consumed().into());
            }
            Ok(self.state.borrow().eaten.contains(&vk).into())
        })
    }

    fn OnKeyDown(
        &self,
        pic: Ref<ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        self.guarded_key("OnKeyDown", pic.as_ref(), || {
            let vk = wparam.0 as u32;
            zlog!(
                "OnKeyDown 進入 vk={}({}) lparam={:#x}",
                vk,
                vk_label(vk),
                lparam.0
            );
            // TestKeyDown 已經送出組字並重排：這一次的 OnKeyDown 只吃下，不再判斷。
            {
                let mut st = self.state.borrow_mut();
                if let Some(pending) = st.pending_repost.as_mut() {
                    if pending.vk == vk && !pending.key_down_seen {
                        pending.key_down_seen = true;
                        zlog!(
                            "OnKeyDown vk={}({}) 結束：重排的 OnKeyDown 只吃下",
                            vk,
                            vk_label(vk)
                        );
                        return Ok(true.into());
                    }
                }
            }
            let (tested, key_tested) = {
                let mut st = self.state.borrow_mut();
                (st.hotkey_tested.take(vk), st.key_tested.take(vk))
            };
            zlog!(
                "OnKeyDown vk={}({}) tested={:?} key_tested={:?}",
                vk,
                vk_label(vk),
                tested,
                key_tested
            );
            if !self.allowed(pic.as_ref(), "OnKeyDown", vk) {
                zlog!(
                    "OnKeyDown vk={}({}) 結束 allowed=false -> 不吃",
                    vk,
                    vk_label(vk)
                );
                return Ok(false.into());
            }
            if self.key_simplified_hotkey(vk, tested) {
                let on = !self.state.borrow().session.simplified().unwrap_or(false);
                let switched = self.set_output_simplified(on);
                zlog!(
                    "OnKeyDown vk={}({}) 結束：切換簡體字 on={} ok={}",
                    vk,
                    vk_label(vk),
                    on,
                    switched
                );
                zdebug!("OnKeyDown vk={} 切換簡體字 on={} ok={}", vk, on, switched);
                self.state.borrow_mut().eaten.insert(vk);
                return Ok(true.into());
            }
            // IMM32 英文直通：文字由外殼直接打進文件，不進引擎。
            if let Some(text) = self.imm32_passthrough(pic.as_ref(), vk, lparam.0) {
                zlog!(
                    "OnKeyDown vk={}({}) 結束：IMM32 英文直通 {:?}",
                    vk,
                    vk_label(vk),
                    text
                );
                return Ok(self.type_text(pic.as_ref(), vk, text).into());
            }
            if keys::is_pure_modifier(vk) {
                return Ok(false.into());
            }
            if self.state.borrow_mut().pre_sent.remove(&vk) {
                // TestKeyDown 已經為了 commit_first 送出同一個 Key：這一鍵
                // 交還宿主，不再送第二次。
                return Ok(false.into());
            }
            // TestKeyDown 的 Probe 說引擎不吃這一鍵，也沒有先送出組字：按鍵
            // 直接交還宿主。英文沒組字時整段輸入都走這條，不會每鍵兩次 IPC。
            // Shift 例外：引擎要在按下時記時間，單按切換中英靠它。
            if key_tested == Some(false) && keys::shift_side(vk, lparam.0).is_none() {
                return Ok(false.into());
            }
            let key = keys::host_key(vk, lparam.0);
            if self.registered_globally(&key) {
                return Ok(false.into());
            }
            // 引擎是唯一的決策者：按鍵按下、字面、快捷鍵、先送出組字全部由
            // host frontend 回覆的 action 決定。
            #[cfg(debug_assertions)]
            self.trace_key_context("OnKeyDown", vk, lparam.0, &key);
            let outcome = self.apply_host(pic.as_ref(), HostEvent::Key(key));
            if !outcome.available() {
                // 引擎沒回應：fail-open。TestKeyDown 已經說要吃時把字面直接
                // 打進文件，按鍵才不會消失。
                if tested == Some(true) {
                    return Ok(self.type_literal(pic.as_ref(), vk, lparam.0).into());
                }
                return Ok(false.into());
            }
            let eaten = outcome.consumed();
            if eaten {
                self.state.borrow_mut().eaten.insert(vk);
            } else if tested == Some(true) && {
                let st = self.state.borrow();
                !st.composing() && !st.session.english()
            } {
                // 引擎回了 Pass 但 TestKeyDown 說吃：字面照舊送進文件。
                if self.type_literal(pic.as_ref(), vk, lparam.0) {
                    self.state.borrow_mut().eaten.insert(vk);
                }
            }
            zlog!("OnKeyDown 結束 vk={}({}) eaten={}", vk, vk_label(vk), eaten);
            // debug 錄製器：adapter 的動作摘要（吃掉／交還、先前探測結果）。
            #[cfg(debug_assertions)]
            crate::recorder::note_system(serde_json::json!({
                "kind": "adapter_action",
                "callback": "OnKeyDown",
                "vk": vk,
                "eaten": eaten,
                "tested": tested,
            }));
            Ok(eaten.into())
        })
    }

    fn OnKeyUp(
        &self,
        pic: Ref<ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        self.guarded_key("OnKeyUp", pic.as_ref(), || {
            {
                let mut st = self.state.borrow_mut();
                st.hotkey_tested.forget();
                st.key_tested.forget();
            }
            if !self.allowed(pic.as_ref(), "OnKeyUp", wparam.0 as u32) {
                return Ok(false.into());
            }
            let vk = wparam.0 as u32;
            if keys::shift_side(vk, lparam.0).is_some() {
                // 單按 Shift 切換中英由引擎決定；回覆的 action 一律 Pass
                // （宿主仍會收到這次 keyup）。
                let key = keys::host_key(vk, lparam.0);
                #[cfg(debug_assertions)]
                self.trace_key_context("OnKeyUp", vk, lparam.0, &key);
                let outcome = self.send_host(HostEvent::KeyUp(key));
                return Ok(outcome.consumed().into());
            }
            // keyup 會消費掉 keydown 記下的「吃掉」：同一個 vk 之後由宿主
            // 正常收到 keydown 時，keyup 不能沿用上一次的記錄。
            let eaten = self.state.borrow_mut().eaten.remove(&vk);
            self.state.borrow_mut().pre_sent.remove(&vk);
            Ok(eaten.into())
        })
    }

    fn OnPreservedKey(
        &self,
        _pic: Ref<ITfContext>,
        _guid: *const GUID,
    ) -> windows_core::Result<BOOL> {
        crate::guarded("OnPreservedKey", || Ok(false.into()))
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(
        &self,
        _ec: u32,
        composition: Ref<ITfComposition>,
    ) -> windows_core::Result<()> {
        crate::guarded("OnCompositionTerminated", || {
            {
                let st = self.state.borrow();
                if st.ending_composition.get()
                    || st.composition.is_none()
                    || st.composition.as_ref() != composition.as_ref()
                {
                    return Ok(());
                }
            }
            // 外殼自己請相容層完成組字（Completing 守衛，#66）而終止的正是那個組字：引擎已經 commit
            // 並學習，只清外殼狀態，不送取消。
            let by_cuas = {
                let st = self.state.borrow();
                matches!(&st.completing, Some(state)
                    if state.composition.as_ref() == composition.as_ref())
            };
            if !by_cuas {
                zlog!("組字被宿主終止 exe={}", log::exe_name());
            }
            {
                let mut st = self.state.borrow_mut();
                st.composition = None;
                st.composition_applied = false;
                st.presented = Snapshot::default();
                st.left_from = None;
                if by_cuas {
                    if let Some(state) = st.completing.as_mut() {
                        state.terminated = true;
                    }
                }
            }
            self.forget_candidates();
            if by_cuas {
                zdebug!("組字由相容層完成，不送取消");
                #[cfg(debug_assertions)]
                crate::recorder::note_system(serde_json::json!({
                    "kind": "composition_terminated", "by_cuas": true
                }));
                return Ok(());
            }
            // 宿主終止組字：丟掉引擎的組字，不送出（引擎的
            // `CompositionTerminated` 與按 Escape 同一條路）。
            #[cfg(debug_assertions)]
            crate::recorder::set_event_context(serde_json::json!({
                "kind": "composition_terminated", "by_cuas": false
            }));
            let outcome = self.apply_host(None, HostEvent::CompositionTerminated);
            log_engine_reply("composition_terminated", &outcome.snapshot);
            Ok(())
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> windows_core::Result<()> {
        crate::guarded("OnInitDocumentMgr", || Ok(()))
    }
    fn OnUninitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> windows_core::Result<()> {
        crate::guarded("OnUninitDocumentMgr", || Ok(()))
    }
    fn OnSetFocus(
        &self,
        focus: Ref<ITfDocumentMgr>,
        previous: Ref<ITfDocumentMgr>,
    ) -> windows_core::Result<()> {
        crate::guarded("OnSetFocus", || {
            // 熱鍵當下 GetFocus 可能回空；留一份文件給它當後備。
            self.state.borrow_mut().focused_doc = focus.as_ref().cloned();
            let previous = previous.as_ref().and_then(|d| unsafe { d.GetTop().ok() });
            // 焦點離開舊 context：清掉它的 cache，並讓它的非同步 probe 結果過期。
            if let Some(ctx) = previous.as_ref() {
                privacy::forget_context(ctx);
            }
            if focus.as_ref().is_some() {
                let _ = self.state.borrow_mut().session.refresh_bindings();
            }
            // 焦點 context 的選取變更通知：隱私快取靠它失效，不靠 TTL。
            let focused = focus.as_ref().and_then(|d| unsafe { d.GetTop().ok() });
            self.watch_focus_edits(focused.as_ref());
            let owner = self.composition_document();
            let can_wait = self.state.borrow().callback.is_some();
            let step = focus_step(focus.as_ref(), owner.as_ref(), previous, can_wait);
            self.follow_focus(step, focus.as_ref().is_some());
            Ok(())
        })
    }
    fn OnPushContext(&self, _pic: Ref<ITfContext>) -> windows_core::Result<()> {
        crate::guarded("OnPushContext", || Ok(()))
    }
    fn OnPopContext(&self, _pic: Ref<ITfContext>) -> windows_core::Result<()> {
        crate::guarded("OnPopContext", || Ok(()))
    }
}

impl ITfTextEditSink_Impl for TextService_Impl {
    /// 宿主（或我們自己）結束一次 edit session：選取真的變了才作廢隱私快取。
    ///
    /// 我們自己套用組字時（`applying > 0`）不動快取：那段期間的選取變化是
    /// 組字造成的，下一鍵在同一個欄位，不該每鍵重查。edit record 讀不到時
    /// 往保守方向走（當成有變更），寧可重查也不要沿用舊欄位的結果。
    fn OnEndEdit(
        &self,
        pic: Ref<ITfContext>,
        _ec: u32,
        record: Ref<ITfEditRecord>,
    ) -> windows_core::Result<()> {
        crate::guarded("OnEndEdit", || {
            if self.applying.get() > 0 {
                return Ok(());
            }
            let changed = record
                .as_ref()
                .and_then(|record| unsafe { record.GetSelectionStatus() }.ok())
                .is_none_or(|changed| changed.as_bool());
            if changed {
                if let Some(ctx) = pic.as_ref() {
                    privacy::selection_changed(ctx);
                }
            }
            Ok(())
        })
    }
}

impl ITfTextLayoutSink_Impl for TextService_Impl {
    fn OnLayoutChange(
        &self,
        pic: Ref<ITfContext>,
        lcode: TfLayoutCode,
        _view: Ref<ITfContextView>,
    ) -> windows_core::Result<()> {
        crate::guarded("OnLayoutChange", || {
            if lcode == TF_LC_DESTROY {
                return Ok(());
            }
            if self.applying.get() > 0 {
                self.layout_missed.set(true);
                return Ok(());
            }
            self.requery(pic.as_ref());
            Ok(())
        })
    }
}

impl ITfCompartmentEventSink_Impl for TextService_Impl {
    // TSF 契約保證 `guid` 指向有效的 GUID，簽章由 COM 介面決定，不能改成 unsafe fn。
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn OnChange(&self, guid: *const GUID) -> windows_core::Result<()> {
        crate::guarded("OnCompartmentChange", || {
            if !guid.is_null() && unsafe { *guid } == GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
                self.keyboard_openclose_changed();
            }
            Ok(())
        })
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(
        &self,
    ) -> windows_core::Result<windows::Win32::UI::TextServices::IEnumTfDisplayAttributeInfo> {
        crate::guarded("EnumDisplayAttributeInfo", || {
            Ok(ComObject::new(AttributeEnum::new()).into_interface())
        })
    }
    // TSF 契約保證 `guid` 指向有效的 GUID，簽章由 COM 介面決定，不能改成 unsafe fn。
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetDisplayAttributeInfo(
        &self,
        guid: *const GUID,
    ) -> windows_core::Result<windows::Win32::UI::TextServices::ITfDisplayAttributeInfo> {
        crate::guarded("GetDisplayAttributeInfo", || {
            if let Some(kind) = KINDS
                .into_iter()
                .find(|kind| !guid.is_null() && unsafe { *guid } == kind.guid())
            {
                Ok(ComObject::new(InputAttribute::new(kind)).into_interface())
            } else {
                Err(E_INVALIDARG.into())
            }
        })
    }
}

/// 啟用時把執行緒的鍵盤開關設成開（#257），回傳（設定前, 設定後）。
fn open_keyboard(compartment: &ITfCompartment, client: u32) -> (i32, i32) {
    let before = compartment_i32(compartment).unwrap_or(0);
    if before != 0 {
        return (before, before);
    }
    let set = unsafe { compartment.SetValue(client, &VARIANT::from(1i32)) };
    (
        before,
        compartment_i32(compartment).unwrap_or(if set.is_ok() { 1 } else { before }),
    )
}

/// compartment 的 VT_I4 值；沒有值或讀不到回 None。
fn compartment_i32(compartment: &ITfCompartment) -> Option<i32> {
    unsafe {
        let mut value = compartment.GetValue().ok()?;
        let out = (value.Anonymous.Anonymous.vt == VT_I4)
            .then(|| value.Anonymous.Anonymous.Anonymous.lVal);
        let _ = VariantClear(&mut value);
        out
    }
}

/// 前景視窗所屬行程（診斷用，保留 0c 的呼叫點）。
#[allow(dead_code)]
fn foreground_pid() -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid
}

/// 前景行程的執行檔名稱；取不到時回 `unknown`。
///
/// `PROCESS_QUERY_LIMITED_INFORMATION` 對一般使用者的前景程式可用；
/// 提權或受保護的行程會失敗，log 要明確寫 `unknown`，不能留空字串。
#[cfg(windows)]
fn foreground_exe(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return "unknown".to_owned();
        };
        let mut buffer = [0u16; 512];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        if result.is_err() || length == 0 {
            return "unknown".to_owned();
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned()
    }
}

/// 英文模式沒有組字時，文字輸入是純 raw：按鍵不進引擎、不建組字，測試替身必須
/// 看到 0 個一般請求；只有已註冊的全域 chord 例外。組字中的英文走 Literal，
/// 由 `english_route_tests` 覆蓋。
#[cfg(all(test, windows))]
mod english_key_policy_tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_CAPITAL, VK_CONTROL, VK_LMENU, VK_LWIN, VK_MENU,
        VK_RMENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::TextServices::ITfKeyEventSink;

    const VK_BACKSPACE: u32 = 0x08;
    const BACKSPACE_LPARAM: isize = 1 | (0x0e << 16);
    const VK_RETURN: u32 = 0x0d;
    const RETURN_LPARAM: isize = 1 | (0x1c << 16);

    /// 清掉 Ctrl／Alt／Win／Shift／Caps Lock，只留英文模式。
    fn plain_keyboard() {
        let mut state = [0u8; 256];
        unsafe {
            GetKeyboardState(&mut state).unwrap();
            for vk in [
                VK_CAPITAL, VK_CONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_SHIFT,
            ] {
                state[vk.0 as usize] = 0;
            }
            SetKeyboardState(&state).unwrap();
        }
    }

    /// 按著 Ctrl＋Alt（AltGr 也是這兩個），模擬選單 chord。
    fn hold_ctrl_alt(on: bool) {
        let mut state = [0u8; 256];
        unsafe {
            GetKeyboardState(&mut state).unwrap();
            let value = if on { 0x80 } else { 0 };
            state[VK_CONTROL.0 as usize] = value;
            state[VK_MENU.0 as usize] = value;
            SetKeyboardState(&state).unwrap();
        }
    }

    fn hold_shift(on: bool) {
        let mut state = [0u8; 256];
        unsafe {
            GetKeyboardState(&mut state).unwrap();
            state[VK_SHIFT.0 as usize] = if on { 0x80 } else { 0 };
            SetKeyboardState(&state).unwrap();
        }
    }

    /// 英文模式的 service：切換模式本身也是排定的回應（引擎回報 english=true）。
    fn english_service() -> (ComObject<TextService>, super::support::Mock) {
        let (session, mock) = super::support::session();
        super::support::script_toggle(&mock, super::support::toggle_english(true));
        let service = ComObject::new(TextService::new());
        {
            let mut st = service.state.borrow_mut();
            st.session = session;
            assert!(st.session.toggle().english(), "外殼自己切英文");
            st.session.sent.clear();
        }
        (service, mock)
    }

    /// 排好幾則 Probe 的交還回應（英文模式每一鍵只問引擎）。
    fn script_pass(mock: &super::support::Mock, count: usize) {
        for _ in 0..count {
            super::support::script_probe(mock, super::support::pass());
        }
    }

    /// 按鍵路徑送出的請求：略過焦點觀察這種與這一鍵無關的事件。
    fn key_path(service: &TextService) -> Vec<String> {
        service
            .state
            .borrow()
            .session
            .sent
            .iter()
            .filter(|op| *op != "focus")
            .cloned()
            .collect()
    }

    /// 英文模式的 printable、Tab、方向鍵、Backspace、Enter 都交還宿主。
    ///
    /// cutover 後 adapter 一定要問引擎（Probe），所以請求數不再是 0；驗的是
    /// 「只問、不吃、不送 Key」。
    #[test]
    fn english_mode_keys_send_no_key_events() {
        plain_keyboard();
        let (service, mock) = english_service();
        script_pass(&mock, 8);
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let sink: ITfKeyEventSink = service.to_interface();
        for (vk, lparam, label) in [
            (0x41u32, 0x1e, "A"),
            (VK_BACKSPACE, BACKSPACE_LPARAM, "Backspace"),
            (0x09, 0x0f, "Tab"),
            (0x25, 0x14b, "Left"),
            (0x28, 0x150, "Down"),
            (VK_RETURN, RETURN_LPARAM, "Enter"),
            (VK_SHIFT.0 as u32, 0x2a, "Shift"),
            (VK_CONTROL.0 as u32, 0x1d, "Ctrl"),
        ] {
            let (w, l) = (WPARAM(vk as usize), LPARAM(lparam));
            let tested = unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool();
            assert!(!tested, "{label} 要交還宿主");
            let eaten = unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool();
            assert!(!eaten, "{label} 不得被吃掉");
            if label != "Shift" {
                // Shift 的按下要讓引擎記時間；其他鍵不得產生 Key 事件。
                assert!(
                    service
                        .state
                        .borrow()
                        .session
                        .sent
                        .iter()
                        .all(|op| op != "key"),
                    "{label} 不得送 Key"
                );
            }
        }
        assert!(!service.state.borrow().composing(), "英文模式不建組字");

        // Windows 這一側也直接讀 mock 記下的請求欄位（不只讀 session.sent）。
        let probes = super::support::host_requests(&mock, "probe");
        assert_eq!(probes.len(), 7, "7 個非純修飾鍵各問引擎一次 Probe");
        assert_eq!(probes[0]["op"], "host");
        assert_eq!(probes[0]["event"]["kind"], "probe");
        assert_eq!(probes[0]["event"]["text"], "a");
        assert!(
            !probes[0]["event"]["modifiers"]["ctrl"]
                .as_bool()
                .unwrap_or(false),
            "plain_keyboard 下沒有 Ctrl"
        );
        assert!(
            !probes[0]["event"]["caps"].as_bool().unwrap_or(false),
            "Caps Lock 關閉（serde 省略 false）"
        );
        assert_eq!(
            probes[6]["event"]["named"]["shift"], "left",
            "Shift 的 Probe 帶具名身分"
        );

        let keys = super::support::host_requests(&mock, "key");
        assert_eq!(keys.len(), 1, "只有 Shift 的按下要送 Key 記時間");
        assert_eq!(keys[0]["event"]["kind"], "key");
        assert_eq!(keys[0]["event"]["named"]["shift"], "left");
        assert!(
            !keys[0]["event"]["modifiers"]["ctrl"]
                .as_bool()
                .unwrap_or(false),
            "Shift 本身沒有 Ctrl"
        );

        let focus = super::support::last_host_request(&mock, "focus");
        assert_eq!(focus["op"], "host");
        assert_eq!(focus["event"]["kind"], "focus");
        assert_eq!(focus["event"]["field"], "normal");
        assert!(
            !focus["event"]["secure"].as_bool().unwrap_or(false),
            "一般欄位不在安全模式"
        );
        assert!(
            focus["event"]["focused"].as_bool().unwrap_or(true),
            "focused=true 為 serde 預設"
        );
    }

    /// 組字中切到英文：leftover 組字留著，之後的 printable 走引擎 Literal。
    ///
    /// 這個行為與組字結束分開：切英文本身不 commit、不 cancel，宿主端組字不動。
    /// 回去接哪一段組字是引擎決定的，adapter 只送一個 Key 並套用回覆畫面。
    #[test]
    fn english_mode_composing_printable_uses_literal_without_commit() {
        plain_keyboard();
        let (service, mock) = english_service();
        super::support::script_probe(&mock, super::support::consume("ㄨ"));
        super::support::script_key(&mock, super::support::consume("ㄨa"));
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.session.english_state = Snapshot {
                ok: true,
                handled: true,
                english: true,
                preedit: vec![crate::session::Segment {
                    text: "ㄨ".into(),
                    style: "normal".into(),
                }],
                cursor_rune: 1,
                cursor_utf16: 1,
                ..Default::default()
            };
        }
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let sink: ITfKeyEventSink = service.to_interface();
        let (w, l) = (WPARAM(0x41), LPARAM(0x1e));
        assert!(unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool());
        assert!(unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool());
        assert_eq!(
            key_path(&service),
            vec!["probe".to_string(), "key".to_string()],
            "組字中的英文只送一個 Key 事件"
        );
        let probes = super::support::host_requests(&mock, "probe");
        let keys = super::support::host_requests(&mock, "key");
        assert_eq!(
            probes.len(),
            1,
            "一個 Probe：{:?}",
            super::support::requests(&mock)
        );
        assert_eq!(probes[0]["event"]["kind"], "probe");
        assert_eq!(probes[0]["event"]["text"], "a");
        assert_eq!(
            keys.len(),
            1,
            "一個 Key：{:?}",
            super::support::requests(&mock)
        );
        assert_eq!(keys[0]["event"]["kind"], "key");
        assert_eq!(keys[0]["event"]["text"], "a");
        assert!(
            !keys[0]["event"]["modifiers"]["ctrl"]
                .as_bool()
                .unwrap_or(false),
            "字面 a 不帶 Ctrl"
        );
        let st = service.state.borrow();
        assert!(st.composing(), "切英文不得終止組字");
        assert_eq!(st.session.english_state.text(), "ㄨa", "套用引擎回覆的組字");
        assert!(
            st.session.english_state.commit.is_empty(),
            "不能自己提交組字"
        );
    }

    /// Shift＋空白在英文模式也不由外殼插全形空白，直接交還宿主。
    #[test]
    fn english_mode_shift_space_is_raw() {
        plain_keyboard();
        hold_shift(true);
        let (service, mock) = english_service();
        script_pass(&mock, 1);
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let sink: ITfKeyEventSink = service.to_interface();
        let (w, l) = (WPARAM(0x20), LPARAM(0x39));
        assert!(
            !unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "Shift＋空白不得被外殼吃掉"
        );
        assert!(
            !unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "OnKeyDown 也要放行"
        );
        assert_eq!(
            key_path(&service),
            vec!["probe".to_string()],
            "只問引擎、不送 Key"
        );
        hold_shift(false);
    }

    /// 已註冊的全域 chord 例外：英文模式仍送一個 Key 給 engine 執行 command。
    #[test]
    fn english_mode_bound_chord_sends_exactly_one_key() {
        plain_keyboard();
        hold_ctrl_alt(true);
        let (service, mock) = english_service();
        service
            .state
            .borrow_mut()
            .session
            .set_bindings_for_test([("symbol_menu".to_string(), "ctrl+alt+,".to_string())]);
        super::support::script_probe(&mock, super::support::consume(""));
        super::support::script_key(&mock, super::support::consume(""));
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let sink: ITfKeyEventSink = service.to_interface();
        let (w, l) = (WPARAM(0xBC), LPARAM(0x33));
        assert!(
            unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "chord 要在 TestKeyDown 被認出來"
        );
        let _ = unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap();
        assert_eq!(
            key_path(&service),
            vec!["probe".to_string(), "key".to_string()],
            "英文模式只允許 chord 這一個 Key"
        );
        hold_ctrl_alt(false);
    }

    /// Ctrl／Alt／Win 修飾鍵直接放行：TestKeyDown 不吃、OnKeyDown 不送 Key。
    ///
    /// 舊版由外殼的 `english_key_policy` 判斷；cutover 後改問引擎，這一條
    /// 驗的是 adapter 不會把修飾鍵當成文字送出去。
    #[test]
    fn english_mode_modifiers_pass_through() {
        plain_keyboard();
        let (service, _mock) = english_service();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let sink: ITfKeyEventSink = service.to_interface();
        let (w, l) = (WPARAM(VK_CONTROL.0 as usize), LPARAM(0x1d));
        assert!(
            !unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "修飾鍵要交還宿主"
        );
        assert!(
            !unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "修飾鍵不得被吃掉"
        );
        assert!(key_path(&service).is_empty(), "修飾鍵不送按鍵 IPC");
    }

    /// 組字中的変換鍵（F6–F10／Convert）以 Key 送進引擎。
    ///
    /// 哪些変換鍵生效由引擎依 capability 決定（`ht-engine::host::route` 的
    /// `convert_keys_only_apply_while_composing`）；adapter 只負責送達。
    #[test]
    fn composing_convert_key_reaches_the_engine() {
        plain_keyboard();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (session, mock) = super::support::session();
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reply("key", super::support::key_state("ㄋ"));
        super::support::script_probe(&mock, super::support::consume("ㄋ"));
        super::support::script_key(&mock, super::support::consume("ㄋ"));
        let service = ComObject::new(TextService::new());
        {
            let mut st = service.state.borrow_mut();
            st.session = session;
            assert_eq!(st.session.key("s").text(), "ㄋ");
            st.set_composing_for_test(true);
        }
        let sink: ITfKeyEventSink = service.to_interface();
        let (w, l) = (WPARAM(0x75), LPARAM(0x40));
        assert!(
            unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool(),
            "組字中的変換鍵要進引擎"
        );
        assert!(unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool());
        assert_eq!(
            service
                .state
                .borrow()
                .session
                .sent
                .last()
                .map(String::as_str),
            Some("key"),
            "変換鍵以 Key 送引擎"
        );
    }
}

/// 英文路由（printable／Key／Literal）與 Caps Lock 路由的 host 測試。
///
/// 只驗外殼的決策與送出的請求；引擎用 mock 後端（`t8a_support`），每一鍵的
/// 決策與畫面都是測試排定的回應，不需要真的 pipe，也不在假引擎裡重做路由。
/// Caps Lock 的實體鍵盤狀態只改本執行緒。
#[cfg(all(test, windows))]
mod english_route_tests {
    use super::*;
    use ht_proto::host::HostAction;
    use serde_json::Value;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, MapVirtualKeyW, SetKeyboardState, MAPVK_VK_TO_VSC, VK_CAPITAL,
        VK_CONTROL, VK_LMENU, VK_LWIN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::TextServices::ITfKeyEventSink;

    const VK_BACKSPACE: u32 = 0x08;
    const VK_RETURN: u32 = 0x0d;

    fn keyboard_state() -> [u8; 256] {
        let mut state = [0u8; 256];
        unsafe { GetKeyboardState(&mut state).unwrap() };
        state
    }

    fn set_keyboard_state(state: &[u8; 256]) {
        unsafe { SetKeyboardState(state).unwrap() };
    }

    /// 清掉 Caps Lock 與所有修飾鍵。
    fn plain_keyboard() {
        let mut state = keyboard_state();
        state[VK_CAPITAL.0 as usize] = 0;
        for vk in [VK_CONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_SHIFT] {
            state[vk.0 as usize] = 0;
        }
        set_keyboard_state(&state);
    }

    fn hold_shift(on: bool) {
        let mut state = keyboard_state();
        let value = if on { 0x80 } else { 0 };
        state[VK_SHIFT.0 as usize] = value;
        set_keyboard_state(&state);
    }

    fn hold_caps(on: bool) {
        let mut state = keyboard_state();
        state[VK_CAPITAL.0 as usize] = if on { 1 } else { 0 };
        set_keyboard_state(&state);
    }

    struct Rig {
        service: ComObject<TextService>,
        sink: ITfKeyEventSink,
        ctx: ITfContext,
        doc: Rc<support::Doc>,
        engine: support::Mock,
        host: String,
    }

    impl Rig {
        fn new(english: bool) -> Rig {
            Rig::with_session(support::session(), english)
        }

        fn with_session(
            (session, engine): (crate::session::Session, support::Mock),
            english: bool,
        ) -> Rig {
            let (doc, ctx) = support::host(support::Sync::Run);
            let service = ComObject::new(TextService::new());
            {
                let mut st = service.state.borrow_mut();
                st.session = session;
            }
            if english {
                support::script_toggle(&engine, support::toggle_english(true));
                assert!(
                    service.state.borrow_mut().session.toggle().english(),
                    "切到英文模式"
                );
            }
            service.state.borrow_mut().session.sent.clear();
            let sink: ITfKeyEventSink = service.to_interface();
            Rig {
                service,
                sink,
                ctx,
                doc,
                engine,
                host: String::new(),
            }
        }

        /// 排一則 Probe 回應（引擎說這一鍵吃不吃、畫面是什麼）。
        fn probe(&self, reply: Value) {
            support::script_probe(&self.engine, reply);
        }

        /// 排一則按下的回應。
        fn key(&self, reply: Value) {
            support::script_key(&self.engine, reply);
        }

        /// 排一則放開的回應（單按 Shift 切換中英）。
        fn key_up(&self, reply: Value) {
            support::script_key_up(&self.engine, reply);
        }

        /// 排好連續幾鍵：每一鍵都先 Probe（吃掉），再由 Key 回報新的組字。
        fn script_typing(&self, steps: &[&str]) {
            support::script_typing(&self.engine, steps);
        }

        /// 模擬引擎回報選單／候選窗開著；下一次 present 會再依快照覆寫。
        fn set_navigation(&self, menu_open: bool, navigating: bool) {
            self.service
                .state
                .borrow_mut()
                .set_navigation_for_test(menu_open, navigating);
        }

        fn sent(&self) -> Vec<String> {
            self.service.state.borrow().session.sent.clone()
        }

        /// 按鍵路徑的請求：略過焦點觀察這種與這一鍵無關的事件。
        fn key_path(&self) -> Vec<String> {
            self.sent().into_iter().filter(|op| op != "focus").collect()
        }

        fn english(&self) -> bool {
            self.service.state.borrow().session.english()
        }

        fn composing(&self) -> bool {
            self.service.state.borrow().composing()
        }

        /// 一鍵：TestKeyDown 說吃才送 OnKeyDown；不吃就當成宿主收到 `host_char`。
        /// 回傳 TestKeyDown 的答案。
        fn press_vk(&mut self, vk: u32, scan: isize, host_char: Option<char>) -> bool {
            let (w, l) = (WPARAM(vk as usize), LPARAM(1 | scan << 16));
            let tested = unsafe { self.sink.OnTestKeyDown(&self.ctx, w, l) }
                .unwrap()
                .as_bool();
            if tested {
                let eaten = unsafe { self.sink.OnKeyDown(&self.ctx, w, l) }
                    .unwrap()
                    .as_bool();
                assert!(eaten, "TestKeyDown 說吃，OnKeyDown 也要吃 vk={vk:#x}");
            } else if let Some(ch) = host_char {
                self.host.push(ch);
            }
            tested
        }

        fn press_char(&mut self, ch: char) -> bool {
            let vk = ch.to_ascii_uppercase() as u32;
            let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) } as isize;
            self.press_vk(vk, scan, Some(ch))
        }

        fn type_chars(&mut self, text: &str) {
            for ch in text.chars() {
                assert!(self.press_char(ch), "{ch:?} 要進引擎");
            }
        }

        /// 單按 Caps Lock：外殼只讓系統處理，不得碰目前的組字。
        fn tap_caps_lock(&mut self) {
            let (w, l) = (WPARAM(VK_CAPITAL.0 as usize), LPARAM(1 | (0x3a << 16)));
            let tested = unsafe { self.sink.OnTestKeyDown(&self.ctx, w, l) }
                .unwrap()
                .as_bool();
            if tested {
                let _ = unsafe { self.sink.OnKeyDown(&self.ctx, w, l) }.unwrap();
            }
            let up = LPARAM(1 | (0x3a << 16) | 1 << 30 | 1 << 31);
            let _ = unsafe { self.sink.OnKeyUp(&self.ctx, w, up) }.unwrap();
        }

        /// 單按右 Shift：排好 keydown 的 Probe 與 keyup 的回應（引擎說切換後的中英
        /// 模式、畫面不動），再按一次。
        fn tap_right_shift_with(&mut self, preedit: &str, english: bool) {
            self.probe(support::shift_reply(preedit, english));
            self.key_up(support::shift_reply(preedit, english));
            self.tap_right_shift();
        }

        /// 單按右 Shift：keydown 只讓外殼觀察（先 Probe），keyup 觸發模式切換。
        fn tap_right_shift(&mut self) {
            let (w, l) = (WPARAM(VK_RSHIFT.0 as usize), LPARAM(1 | (0x36 << 16)));
            let _ = unsafe { self.sink.OnTestKeyDown(&self.ctx, w, l) }.unwrap();
            let (w, l) = (
                WPARAM(VK_RSHIFT.0 as usize),
                LPARAM(1 | (0x36 << 16) | 1 << 30 | 1 << 31),
            );
            let _ = unsafe { self.sink.OnTestKeyUp(&self.ctx, w, l) }.unwrap();
        }

        fn preedit(&self) -> String {
            self.doc.composing_text()
        }
    }

    /// 1. 無組字、中文、`a` → 先問引擎（Probe），再由 Key 開始組字。
    ///
    /// 組字內容是引擎回覆的，adapter 只把它寫進文件。
    #[test]
    fn chinese_idle_a_sends_key() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["a"]);
        assert!(rig.press_char('a'));
        assert_eq!(rig.key_path(), vec!["probe".to_string(), "key".to_string()]);
        assert_eq!(rig.preedit(), "a");
    }

    /// 2. 無組字、英文、`a` → 只問引擎，宿主收到 "a"。
    #[test]
    fn english_idle_a_passes_to_host() {
        plain_keyboard();
        let mut rig = Rig::new(true);
        rig.probe(support::pass());
        assert!(!rig.press_char('a'), "英文沒有組字要交還宿主");
        assert_eq!(rig.host, "a");
        assert_eq!(
            rig.key_path(),
            vec!["probe".to_string()],
            "只問引擎、不送 Key"
        );
        assert!(!rig.composing(), "不建組字");
    }

    /// 3. 無組字、英文、`@` → 只問引擎，宿主收到 "@"。
    #[test]
    fn english_idle_at_passes_to_host() {
        plain_keyboard();
        let mut rig = Rig::new(true);
        rig.probe(support::pass());
        hold_shift(true);
        assert!(
            !rig.press_vk(0x32, 0x03, Some('@')),
            "英文沒有組字要交還宿主"
        );
        hold_shift(false);
        assert_eq!(rig.host, "@");
        assert!(
            rig.sent().iter().all(|op| op == "probe" || op == "focus"),
            "英文模式只問引擎、不送 Key：{:?}",
            rig.sent()
        );
    }

    /// 4. 組字 `hellp`、中文、`@` → 一個 Key，組字換成引擎回覆的 `hellp@`。
    #[test]
    fn chinese_composing_at_is_appended_as_literal() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.probe(support::consume("hellp"));
        rig.key(support::consume("hellp@"));
        hold_shift(true);
        assert!(
            rig.press_vk(0x32, 0x03, Some('@')),
            "中文組字中的 @ 要進引擎"
        );
        hold_shift(false);
        assert_eq!(rig.preedit(), "hellp@");
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
    }

    /// 5. 組字 `hellp`、英文、`a` → 一個 Key 事件，引擎把畫面換成 `hellpa`。
    ///
    /// Literal 還是 Key 由引擎的 `host::route` 決定；adapter 只送一個 Key，
    /// 並照回覆的畫面更新組字區。
    #[test]
    fn english_composing_a_sends_one_key() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        assert!(rig.english(), "Shift 切到英文");
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellpa", true));
        let before = rig.sent().len();
        assert!(rig.press_char('a'));
        assert_eq!(
            rig.sent()[before..],
            ["probe".to_string(), "key".to_string()],
            "只送一個 Key：{:?}",
            &rig.sent()[before..]
        );
        assert_eq!(rig.preedit(), "hellpa");
        assert!(rig.composing(), "切英文不得終止組字");
    }

    /// 6. 組字 `hellp`、英文、Shift+A → 引擎回 `hellpA`。
    #[test]
    fn english_composing_shift_a_keeps_uppercase_literal() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellpA", true));
        hold_shift(true);
        assert!(rig.press_char('A'));
        hold_shift(false);
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
        assert_eq!(rig.preedit(), "hellpA");
    }

    /// 7. 組字 `ㄨㄛ`、英文、`a` → 引擎回 `ㄨㄛa`。
    #[test]
    fn english_composing_after_zhuyin_appends_literal() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["ㄨ", "ㄨㄛ"]);
        rig.type_chars("ji");
        assert_eq!(rig.preedit(), "ㄨㄛ");
        rig.tap_right_shift_with("ㄨㄛ", true);
        rig.probe(support::consume("ㄨㄛ"));
        rig.key(support::host_event(HostAction::Consume, "ㄨㄛa", true));
        assert!(rig.press_char('a'));
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
        assert_eq!(rig.preedit(), "ㄨㄛa");
    }

    /// 組字 `hellp`、英文、Space → 一個 Key，引擎回 `hellp `。
    #[test]
    fn english_composing_space_sends_literal_space() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        assert!(rig.english());
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellp ", true));
        let before = rig.sent().len();
        assert!(rig.press_vk(0x20, 0x39, Some(' ')), "空白要進引擎");
        assert_eq!(
            rig.sent()[before..],
            ["probe".to_string(), "key".to_string()],
            "只送一個 Key"
        );
        assert_eq!(rig.preedit(), "hellp ", "preedit 要追加空白");
    }

    /// 組字 `hellp`、英文、Shift+Space → 同一個 Key，畫面一樣是 `hellp `。
    #[test]
    fn english_composing_shift_space_sends_literal_space() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellp ", true));
        hold_shift(true);
        assert!(rig.press_vk(0x20, 0x39, Some(' ')), "Shift+Space 要進引擎");
        hold_shift(false);
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
        assert_eq!(rig.preedit(), "hellp ", "Shift+Space 也是字面空白");
    }

    /// 英文沒有組字：Space 也要交還宿主，只問引擎。
    #[test]
    fn english_idle_space_passes_to_host() {
        plain_keyboard();
        let mut rig = Rig::new(true);
        rig.probe(support::pass());
        assert!(!rig.press_vk(0x20, 0x39, Some(' ')), "沒有組字要交還宿主");
        assert_eq!(rig.host, " ");
        assert_eq!(
            rig.key_path(),
            vec!["probe".to_string()],
            "只問引擎、不送 Key"
        );
    }

    /// 引擎說沒處理（handled=false）：只送一筆 Key、不再重送，且吃掉這一鍵。
    #[test]
    fn english_composing_literal_failure_has_no_second_key() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.probe(support::consume("hellp"));
        rig.key(support::consume_not_handled("hellp"));
        let before = rig.sent().len();
        assert!(rig.press_char('a'), "引擎沒處理也要吃掉這一鍵");
        assert_eq!(
            rig.sent()[before..]
                .iter()
                .filter(|op| *op == "key")
                .count(),
            1,
            "不能再送第二筆 Key：{:?}",
            &rig.sent()[before..]
        );
        assert_eq!(rig.preedit(), "hellp", "畫面維持引擎最後一次回報的組字");
    }

    /// 選單／候選窗開著按 `1`：吃掉這一鍵並送進引擎一次。
    ///
    /// 是選字還是字面由引擎決定（`ht-engine::host::route` 的
    /// `menu_open_keeps_number_selection_in_the_engine`）；adapter 只送一個 Key。
    #[test]
    fn english_menu_open_digit_selects_via_key() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.set_navigation(true, true);
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellp1", true));
        let before = rig.sent().len();
        assert!(rig.press_char('1'), "選單選字要進引擎");
        assert_eq!(
            rig.sent()[before..]
                .iter()
                .filter(|op| *op == "key")
                .count(),
            1,
            "只送一個 Key：{:?}",
            &rig.sent()[before..]
        );
    }

    /// 候選窗開著（navigating）按 `1`：同樣吃掉並送進引擎一次。
    #[test]
    fn english_candidate_window_digit_selects_via_key() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.set_navigation(false, true);
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hellp1", true));
        let before = rig.sent().len();
        assert!(rig.press_char('1'), "候選窗選字要進引擎");
        assert_eq!(
            rig.sent()[before..]
                .iter()
                .filter(|op| *op == "key")
                .count(),
            1,
            "只送一個 Key：{:?}",
            &rig.sent()[before..]
        );
    }

    /// 8. 組字中 Shift → english=true，preedit／游標不動，只送一個 KeyUp。
    #[test]
    fn shift_while_composing_only_flips_english() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        let before = rig.sent().len();
        let (text, cursor) = {
            let st = rig.service.state.borrow();
            (
                st.session.english_state.text(),
                st.session.english_state.cursor_utf16,
            )
        };
        // Shift 的 keyup：引擎回報切到英文、畫面不動。
        rig.tap_right_shift_with("hellp", true);
        assert!(rig.english(), "Shift 只切 english");
        assert_eq!(
            rig.sent()[before..],
            ["probe".to_string(), "keyup".to_string()],
            "Shift 只送一個 KeyUp：{:?}",
            &rig.sent()[before..]
        );
        assert_eq!(rig.preedit(), "hellp", "preedit 不動");
        let st = rig.service.state.borrow();
        assert_eq!(st.session.english_state.text(), text, "組字內容不動");
        assert_eq!(st.session.english_state.cursor_utf16, cursor, "游標不動");
        assert!(st.composing(), "組字仍在");
    }

    /// 9. 承 8，Enter → 走原本 Key 路徑 commit。
    #[test]
    fn enter_after_switch_uses_key_commit() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.probe(support::consume("hellp"));
        rig.key(super::support::consume_committed("hellp"));
        assert!(rig.press_vk(VK_RETURN, 0x1c, None), "Enter 要進引擎");
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
        assert!(!rig.composing(), "Enter 要結束組字");
        assert_eq!(rig.doc.committed(), "前hellp");
    }

    /// 10. 承 8，Backspace → 原本刪除路徑。
    #[test]
    fn backspace_after_switch_uses_key_delete() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        rig.probe(support::consume("hellp"));
        rig.key(support::host_event(HostAction::Consume, "hell", true));
        assert!(rig.press_vk(VK_BACKSPACE, 0x0e, None), "Backspace 要進引擎");
        assert_eq!(rig.sent().last().map(String::as_str), Some("key"));
        assert!(rig.composing(), "Backspace 不結束組字");
        assert_eq!(rig.preedit(), "hell");
    }

    /// 11. 承 8，切回中文 → english=false，preedit 不動。
    #[test]
    fn switch_back_to_chinese_keeps_composition() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        rig.tap_right_shift_with("hellp", true);
        assert!(rig.english());
        let before = rig.sent().len();
        rig.tap_right_shift_with("hellp", false);
        assert!(!rig.english(), "再按一次 Shift 切回中文");
        assert_eq!(
            rig.sent()[before..],
            ["probe".to_string(), "keyup".to_string()],
            "切換只送一個 KeyUp：{:?}",
            &rig.sent()[before..]
        );
        assert_eq!(rig.preedit(), "hellp", "preedit 不動");
        assert!(rig.composing(), "組字仍在");
    }

    /// 12. 無組字、Shift 後打 `hello` → 每鍵只問引擎，不送 Key。
    #[test]
    fn english_after_shift_types_hello_without_requests() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.tap_right_shift_with("", true);
        assert!(rig.english());
        rig.probe(support::pass());
        rig.probe(support::pass());
        rig.probe(support::pass());
        rig.probe(support::pass());
        rig.probe(support::pass());
        for ch in "hello".chars() {
            assert!(!rig.press_char(ch), "{ch:?} 要交還宿主");
        }
        assert_eq!(rig.host, "hello");
        assert!(
            rig.sent()
                .iter()
                .all(|op| op == "probe" || op == "keyup" || op == "focus"),
            "英文模式不送 Key：{:?}",
            rig.sent()
        );
        assert!(!rig.composing(), "英文不建組字");
    }

    /// 組字中按 Caps Lock 只由系統翻轉鎖定狀態，不能送出 present／commit／
    /// notice，也不能改動 preedit 或結束組字。
    #[test]
    fn caps_lock_key_does_not_touch_composition_or_send_requests() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["h", "he", "hel", "hell", "hellp"]);
        rig.type_chars("hellp");
        let sent = rig.sent();
        let preedit = rig.preedit();
        let host = rig.host.clone();

        hold_caps(true);
        rig.tap_caps_lock();
        hold_caps(false);
        plain_keyboard();

        assert_eq!(rig.sent(), sent, "Caps Lock 不得送 present／commit／notice");
        assert_eq!(rig.preedit(), preedit, "Caps Lock 不得改動 preedit");
        assert_eq!(rig.host, host, "Caps Lock 不是字面輸入");
        assert!(rig.composing(), "Caps Lock 不得結束組字");
    }

    /// Caps Lock 開著時，字母路由用正規化後的小寫鍵，引擎才會開始組字。
    #[test]
    fn caps_lock_chinese_letters_route_as_lowercase() {
        plain_keyboard();
        hold_caps(true);
        let mut rig = Rig::new(false);
        rig.script_typing(&["ㄙ", "ㄙㄨ", "ㄙㄨ3", "你", "你好", "你好"]);
        rig.type_chars("su3cl3");
        hold_caps(false);
        plain_keyboard();
        assert_eq!(rig.preedit(), "你好");
        let expected: Vec<String> = (0..6)
            .flat_map(|_| ["probe".to_string(), "key".to_string()])
            .collect();
        assert_eq!(rig.key_path(), expected);
    }

    #[test]
    fn caps_lock_chinese_w96j0_routes_as_taiwan() {
        plain_keyboard();
        hold_caps(true);
        let mut rig = Rig::new(false);
        rig.script_typing(&["ㄨ", "ㄨㄛ", "台灣", "台", "台", "台灣"]);
        rig.type_chars("w96j0");
        hold_caps(false);
        plain_keyboard();
        assert_eq!(rig.preedit(), "台灣");
    }

    /// 組字中按 PgDn：按鍵交還宿主，但先送出組字。
    ///
    /// 引擎的 Probe 回 Pass＋commit_first，adapter 補送同一個 Key 讓引擎
    /// commit（`commit_before_host`），所以這一鍵在引擎收到一次 Key。
    #[test]
    fn page_down_commits_then_passes_to_host() {
        plain_keyboard();
        let mut rig = Rig::new(false);
        rig.script_typing(&["ㄙ", "ㄙㄨ", "ㄙㄨ3", "你", "你好", "你好"]);
        rig.type_chars("su3cl3");
        assert!(rig.composing(), "先建立注音組字");
        let scan = unsafe { MapVirtualKeyW(0x22, MAPVK_VK_TO_VSC) } as isize;
        // Probe：交還宿主但要求先 commit；adapter 補送的 Key 才真的送出文字。
        rig.probe(support::pass_commit_first());
        rig.key(super::support::consume_committed("你好"));
        let before = rig.sent().len();
        let tested = rig.press_vk(0x22, scan, None);
        assert!(!tested, "PageDown 不得被輸入法吃掉");
        let sent = rig.sent();
        assert_eq!(
            sent[before..].iter().filter(|op| *op == "key").count(),
            1,
            "只補送一次 Key 讓引擎 commit：{:?}",
            &sent[before..]
        );
        assert!(!rig.composing(), "送出後結束組字");
        assert_eq!(rig.doc.committed(), "前你好", "組字要真的寫進文件");
    }

    /// Caps 只改字母字面；Caps＋Shift 是小寫，數字與標點不受影響。
    ///
    /// 舊版另外比對外殼自己算的 `styled_key`（已刪）；字母大小寫的權威値
    /// 是 [`keys::printable`]，引擎只看到這一組字面。
    #[test]
    fn caps_lock_changes_only_letter_literal_case() {
        plain_keyboard();
        hold_caps(true);
        let a_scan = unsafe { MapVirtualKeyW(0x41, MAPVK_VK_TO_VSC) } as isize;
        assert_eq!(keys::printable(0x41, a_scan, false).as_deref(), Some("A"));
        hold_shift(true);
        assert_eq!(
            keys::printable(0x41, a_scan, false).as_deref(),
            Some("a"),
            "Caps＋Shift 是小寫"
        );
        hold_shift(false);
        let one_scan = unsafe { MapVirtualKeyW(0x31, MAPVK_VK_TO_VSC) } as isize;
        assert_eq!(keys::printable(0x31, one_scan, false).as_deref(), Some("1"));
        let comma_scan = unsafe { MapVirtualKeyW(0xBC, MAPVK_VK_TO_VSC) } as isize;
        assert_eq!(
            keys::printable(0xBC, comma_scan, false).as_deref(),
            Some(",")
        );
        hold_caps(false);
        plain_keyboard();
    }
}

#[cfg(all(test, windows))]
mod panic_guard_tests {
    use super::*;

    /// 按鍵 panic 要回 `Ok(FALSE)`，而且組字狀態要歸零。
    #[test]
    fn key_panic_returns_false_and_resets() {
        let service = ComObject::new(TextService::new());
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.eaten.insert(0x41);
            st.pending_repost = Some(PendingRepost {
                vk: 0x41,
                lparam: 0,
                key_down_seen: false,
            });
        }
        let r = service.guarded_key("OnKeyDown", None, || panic!("裝的"));
        assert!(!r.unwrap().as_bool(), "panic 要回 Ok(FALSE)");
        let st = service.state.borrow();
        assert!(!st.composing(), "重設後不能再組字");
        assert!(st.composition.is_none(), "組字物件要清掉");
        assert!(!st.composition_applied, "文件端組字旗標要清掉");
        assert!(st.pending_repost.is_none(), "重排等待要清掉");
        assert!(st.eaten.is_empty(), "吃掉記錄要清掉");
    }

    /// panic 重設後同一個鍵不能再被當成「這一輪已吃」。
    #[test]
    fn panic_reset_does_not_leave_the_same_key_eaten() {
        let service = ComObject::new(TextService::new());
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.eaten.insert(0x41);
        }
        let _ = service.guarded_key("OnKeyDown", None, || panic!("裝的"));
        assert!(
            !service.state.borrow().eaten.contains(&0x41),
            "panic 重設後同一鍵不能再被誤判已吃"
        );
    }

    /// 沒 panic 時按鍵邊界原樣回傳，不會誤觸重設。
    #[test]
    fn key_without_panic_passes_value_through() {
        let service = ComObject::new(TextService::new());
        service.state.borrow_mut().set_composing_for_test(true);
        let r = service.guarded_key("OnKeyDown", None, || Ok(true.into()));
        assert!(r.unwrap().as_bool());
        assert!(service.state.borrow().composing(), "沒 panic 不能清掉組字");
    }

    /// `state` 被借用時重設只能留下旗標，由下一次按鍵消費。
    #[test]
    fn needs_reset_consumed_by_next_key() {
        let service = ComObject::new(TextService::new());
        let held = service.state.borrow_mut();
        service.reset_after_panic(None);
        assert!(service.needs_reset.get(), "借不到 state 要留下旗標");
        drop(held);
        service.consume_needs_reset(None);
        assert!(!service.needs_reset.get(), "下一次按鍵要消費掉旗標");
    }
}

/// T-01：組字狀態收斂後的行為測試。每個 reason 的清單、文件端組字旗標與
/// 按鍵路由都在這裡固定，避免重構把四個重設點又拆散。
#[cfg(all(test, windows))]
mod composition_state_tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_LMENU, VK_LWIN, VK_RMENU, VK_RSHIFT,
        VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::TextServices::ITfKeyEventSink;

    const A_SCAN: isize = 0x1e;
    const J_SCAN: isize = 0x24;
    const RETURN_SCAN: isize = 0x1c;
    const BRACKET_SCAN: isize = 0x1a;
    const VK_A: u32 = 0x41;
    const VK_J: u32 = 0x4a;
    const VK_RETURN: u32 = 0x0d;
    const VK_OEM_4: u32 = 0xdb;

    fn plain_keyboard() {
        let mut state = [0u8; 256];
        unsafe { GetKeyboardState(&mut state).unwrap() };
        for vk in [
            VK_CONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_SHIFT, VK_RSHIFT,
        ] {
            state[vk.0 as usize] = 0;
        }
        unsafe { SetKeyboardState(&state).unwrap() };
    }

    fn hold_shift(on: bool) {
        let mut state = [0u8; 256];
        unsafe { GetKeyboardState(&mut state).unwrap() };
        state[VK_SHIFT.0 as usize] = if on { 0x80 } else { 0 };
        unsafe { SetKeyboardState(&state).unwrap() };
    }

    /// 按鍵路徑送出的請求：略過焦點觀察這種與這一鍵無關的事件。
    fn key_path(service: &TextService) -> Vec<String> {
        service
            .state
            .borrow()
            .session
            .sent
            .iter()
            .filter(|op| *op != "focus")
            .cloned()
            .collect()
    }

    /// 接上 mock 引擎後端的服務：按鍵決策由測試排定的回應決定。
    fn service_with_session() -> (ComObject<TextService>, support::Mock) {
        let (session, mock) = support::session();
        let service = ComObject::new(TextService::new());
        service.state.borrow_mut().session = session;
        (service, mock)
    }

    fn key(vk: u32, scan: isize) -> (WPARAM, LPARAM) {
        (WPARAM(vk as usize), LPARAM(1 | scan << 16))
    }

    fn press(sink: &ITfKeyEventSink, ctx: &ITfContext, vk: u32, scan: isize) -> bool {
        let (w, l) = key(vk, scan);
        let tested = unsafe { sink.OnTestKeyDown(ctx, w, l) }.unwrap().as_bool();
        if tested {
            assert!(
                unsafe { sink.OnKeyDown(ctx, w, l) }.unwrap().as_bool(),
                "TestKeyDown 說吃，OnKeyDown 也要吃 vk={vk:#x}"
            );
        }
        tested
    }

    /// `allowed` 阻擋只丟文件端組字，不清 `focused_doc`／`revision`；解除後
    /// 下一次按鍵要正常進引擎。
    #[test]
    fn allowed_block_clears_document_composition_then_next_key_enters_engine() {
        plain_keyboard();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        {
            let mut st = service.state.borrow_mut();
            st.secure = true;
            st.set_composing_for_test(true);
            st.composition_applied = true;
            st.eaten.insert(VK_A);
            st.revision = 7;
        }
        let sink: ITfKeyEventSink = service.to_interface();
        assert!(!press(&sink, &ctx, VK_A, A_SCAN), "阻擋時交還宿主");
        {
            let st = service.state.borrow();
            assert!(!st.composing(), "阻擋後不再組字");
            assert!(!st.composition_applied, "文件端組字要清掉");
            assert!(st.composition.is_none());
            assert!(st.eaten.is_empty(), "eaten 要清掉");
            assert_eq!(st.revision, 7, "AllowedBlock 不清 revision");
        }
        service.state.borrow_mut().secure = false;
        // 解除阻擋後：Probe 說吃、Key 回報新的組字。
        super::support::script_typing(&mock, &["ㄋ"]);
        assert!(press(&sink, &ctx, VK_A, A_SCAN), "解除後要進引擎");
        assert_eq!(
            service
                .state
                .borrow()
                .session
                .sent
                .last()
                .map(String::as_str),
            Some("key")
        );
    }

    /// 宿主不給唯讀 edit session（按鍵 callback 內讀不到欄位政策）時 fail-closed：
    /// 第一鍵不送引擎，同一 epoch 的下一鍵以 Private 組字（SEC-11）。
    #[test]
    fn refused_field_probe_blocks_first_key_then_composes_private() {
        let _serial = crate::host_test_lock::serial();
        plain_keyboard();
        // 欄位快取是行程全域；新 context 前先清空，避免指標重用命中上一支測試的結果。
        crate::privacy::invalidate();
        let (_doc, ctx) = super::support::host(super::support::Sync::Refuse);
        let (service, mock) = service_with_session();
        let sink: ITfKeyEventSink = service.to_interface();
        assert!(
            !press(&sink, &ctx, VK_J, J_SCAN),
            "讀不到欄位政策：第一鍵不送引擎"
        );
        assert!(
            key_path(&service).is_empty(),
            "第一鍵不得送引擎按鍵：{:?}",
            key_path(&service)
        );
        assert!(!service.state.borrow().composing(), "第一鍵不建組字");
        super::support::script_typing(&mock, &["ㄨ"]);
        assert!(press(&sink, &ctx, VK_J, J_SCAN), "第二鍵以 Private 組字");
        assert_eq!(
            key_path(&service),
            vec!["probe".to_string(), "key".to_string()],
            "第二鍵才送引擎"
        );
        assert!(service.state.borrow().composing(), "第二鍵開始組字");
    }

    /// 失焦送出組字、清掉文件端旗標；重新聚焦後打鍵要建立新的組字。
    #[test]
    fn leave_focus_then_refocus_starts_a_new_composition() {
        plain_keyboard();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.composition_applied = true;
            st.eaten.insert(VK_A);
        }
        let _ = service.leave_focus("test");
        {
            let st = service.state.borrow();
            assert!(!st.composing(), "失焦後不再組字");
            assert!(!st.composition_applied, "文件端組字要清掉");
            assert!(st.composition.is_none());
            assert!(st.eaten.is_empty(), "eaten 要清掉");
        }
        let sink: ITfKeyEventSink = service.to_interface();
        super::support::script_typing(&mock, &["ㄨ"]);
        assert!(press(&sink, &ctx, VK_J, J_SCAN), "重新聚焦後要進引擎");
        let st = service.state.borrow();
        assert!(st.composing(), "重新聚焦後要建立新組字");
        assert!(st.composition_applied, "文件端組字要重新建立");
        assert!(st.composition.is_some());
    }

    /// Deactivate 要多清 `shown` 與文件端組字；重新啟用從空快照開始，不帶回舊組字。
    #[test]
    fn deactivate_clears_shown_and_reactivate_starts_empty() {
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, _mock) = service_with_session();
        service.activated.set(true);
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.composition_applied = true;
            st.eaten.insert(VK_A);
            st.shown = Some(Shown {
                ctx: ctx.clone(),
                cursor: 0,
                owner: None,
                document: None,
                exact: false,
                requeries: 0,
                message: UiMessage::default(),
            });
        }
        service.Deactivate().unwrap();
        {
            let st = service.state.borrow();
            assert!(!st.composing(), "Deactivate 後不再組字");
            assert!(!st.composition_applied, "文件端組字要清掉");
            assert!(st.composition.is_none());
            assert!(st.shown.is_none(), "Deactivate 要多清 shown");
            assert!(st.eaten.is_empty(), "eaten 要清掉");
        }
        // 重新 Activate 後由空快照開始：空 present 不會帶回舊組字。
        service.activated.set(true);
        service.present(
            Some(&ctx),
            &Snapshot {
                ok: true,
                ..Default::default()
            },
        );
        let st = service.state.borrow();
        assert!(!st.composing(), "重新啟用不殘留舊組字");
        assert!(!st.composition_applied);
    }

    /// 同步 edit session 被拒時，引擎快照仍在組字，但文件端沒有組字。
    #[test]
    fn edit_apply_failure_keeps_composing_but_not_composition_applied() {
        let (_doc, ctx) = super::support::host(super::support::Sync::Refuse);
        let (service, _mock) = service_with_session();
        let snapshot = Snapshot {
            ok: true,
            handled: true,
            preedit: vec![crate::session::Segment {
                text: "ㄋ".into(),
                style: "normal".into(),
            }],
            cursor_rune: 1,
            cursor_utf16: 1,
            ..Default::default()
        };
        service.present(Some(&ctx), &snapshot);
        let st = service.state.borrow();
        assert!(st.composing(), "引擎快照仍在組字");
        assert!(
            !st.composition_applied,
            "同步 edit session 被拒，文件端沒有組字"
        );
        assert!(st.composition.is_none());
    }

    /// 候選窗開著時 Enter 要由輸入法吃掉並送 Key，不能讓宿主換行。
    #[test]
    fn enter_with_candidate_window_commits_without_newline() {
        plain_keyboard();
        let (doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        {
            let mut st = service.state.borrow_mut();
            st.set_composing_for_test(true);
            st.set_navigation_for_test(false, true);
            st.presented.candidates = vec![(1, "你".into())];
        }
        // Probe 說吃；Enter 的 Key 回覆送出候選的「你」。
        support::script_probe(&mock, support::consume(""));
        support::script_key(&mock, support::consume_committed("你"));
        let sink: ITfKeyEventSink = service.to_interface();
        assert!(press(&sink, &ctx, VK_RETURN, RETURN_SCAN), "Enter 要進引擎");
        assert_eq!(doc.committed(), "前你", "候選窗開著時不能多換行");
        assert_eq!(
            service
                .state
                .borrow()
                .session
                .sent
                .last()
                .map(String::as_str),
            Some("key")
        );
        assert!(!service.state.borrow().composing(), "Enter 要結束組字");
    }

    /// Shift+`[` 的既有 panic 不回歸：組字中按 Shift+`[` 由輸入法吃掉，不重入借用。
    ///
    /// 這條只驗「組字中 Shift+`[` 不 panic、按鍵由輸入法吃掉」，不驗插入的字面。
    /// `Shift+[` 產生符號 `{`，不是字母數字：`keys::shift_literal` 對符號回
    /// `None`，所以走 `Key` 讓引擎的前導／標點表看到這一鍵（`` ` `` 後按
    /// `Shift+[` 是 `｛`）。走 `Literal` 會直接插入字面，前導表看不到。
    #[test]
    fn shift_bracket_while_composing_does_not_panic() {
        plain_keyboard();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        let sink: ITfKeyEventSink = service.to_interface();
        super::support::script_typing(&mock, &["ㄨ"]);
        assert!(press(&sink, &ctx, VK_J, J_SCAN), "先建立注音組字");
        // 組字中的 Shift+[ 一樣是 Probe 說吃、Key 回報新的畫面。
        super::support::script_typing(&mock, &["ㄨ", "ㄨ｛"]);
        hold_shift(true);
        assert!(
            press(&sink, &ctx, VK_OEM_4, BRACKET_SCAN),
            "Shift+[ 要由輸入法吃掉，不能 panic"
        );
        hold_shift(false);
        // 符號走 Key，讓前導表看到這一鍵；Literal 會直接插入字面。
        assert_eq!(
            service
                .state
                .borrow()
                .session
                .sent
                .last()
                .map(String::as_str),
            Some("key")
        );
    }

    /// 引擎對按下的回應是「交還宿主」，但 TestKeyDown 已經說要吃：字面照舊送進
    /// 文件，這一鍵不能消失（adapter 的 fail-safe）。
    ///
    /// 決策衝突（Probe 說吃、Key 說不吃）只有引擎會產生；adapter 的契約是
    /// 「吃下的鍵一定要有結果」，所以補送字面並回報吃掉。
    #[test]
    fn testkeydown_eat_then_key_pass_still_types_the_literal() {
        plain_keyboard();
        let (doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        support::script_probe(&mock, support::consume(""));
        support::script_key(&mock, support::pass());
        // 補送的字面就是 adapter 由鍵盤狀態算出來的那一個（Caps Lock 可能開著）。
        let literal = keys::printable(VK_J, J_SCAN, true).expect("J 是可列印字元");
        let sink: ITfKeyEventSink = service.to_interface();
        assert!(press(&sink, &ctx, VK_J, J_SCAN), "這一鍵仍由輸入法吃下");
        assert_eq!(
            doc.committed(),
            format!("前{literal}"),
            "字面要送進文件，按鍵不能消失"
        );
        assert!(!service.state.borrow().composing(), "沒有組字");
    }

    /// 按下時引擎完全沒有回應（斷線）：TestKeyDown 已經說要吃，字面照舊送進
    /// 文件（fail-open），不讓使用者打的字消失。
    #[test]
    fn key_without_engine_response_still_types_the_literal() {
        plain_keyboard();
        let (doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        support::script_probe(&mock, support::consume(""));
        // 按下那一次沒有回應（關線）：mock 記下請求但不回覆。
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_left = 1;
        let literal = keys::printable(VK_J, J_SCAN, true).expect("J 是可列印字元");
        let sink: ITfKeyEventSink = service.to_interface();
        assert!(press(&sink, &ctx, VK_J, J_SCAN), "這一鍵仍由輸入法吃下");
        assert_eq!(
            doc.committed(),
            format!("前{literal}"),
            "字面要送進文件，按鍵不能消失"
        );
        assert!(!service.state.borrow().composing(), "沒有組字");
    }

    /// 英文 printable 在候選窗／選單開著時走 Key；只有一般組字時才走 Literal。
    #[test]
    fn english_printable_while_navigating_or_menu_uses_key() {
        plain_keyboard();
        let (_doc, ctx) = super::support::host(super::support::Sync::Run);
        let (service, mock) = service_with_session();
        // 中英模式是引擎的決定：排一則 Toggle 的回應。
        support::script_toggle(&mock, support::toggle_english(true));
        assert!(service.state.borrow_mut().session.toggle().english());
        let sink: ITfKeyEventSink = service.to_interface();
        for (menu, navigating, label) in [(false, true, "候選窗"), (true, false, "選單")] {
            {
                let mut st = service.state.borrow_mut();
                st.set_composing_for_test(true);
                st.set_navigation_for_test(menu, navigating);
            }
            support::script_typing(&mock, &["a"]);
            let before = service.state.borrow().session.sent.len();
            assert!(press(&sink, &ctx, VK_A, A_SCAN), "{label} 開著時要吃鍵");
            let tail = service.state.borrow().session.sent[before..].to_vec();
            assert_eq!(
                tail.iter().filter(|op| *op == "key").count(),
                1,
                "{label} 開著時英文 printable 要送一個 Key：{tail:?}"
            );
        }
    }
}

// T8a host 測試：要注入 TextService 的私有 State 與假文件，必須是 service 的子模組。
#[cfg(all(test, windows))]
#[path = "t8a_support.rs"]
mod support;

#[cfg(all(test, windows))]
#[path = "focus_host_tests.rs"]
mod focus_host_tests;

#[cfg(all(test, windows))]
#[path = "imm32_order_tests.rs"]
mod imm32_order_tests;

#[cfg(all(test, windows))]
#[path = "adapter_path_tests.rs"]
mod adapter_path_tests;
