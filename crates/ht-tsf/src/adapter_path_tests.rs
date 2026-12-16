//! TSF adapter 其餘路徑的宿主測試：compartment OnChange、候選點選、
//! 語言列、全域快捷鍵、版面／edit 回呼與 UI 訊息分派。
//!
//! 這些都是 `TextService` 的 COM 回呼或它們直接呼叫的 adapter 分支；引擎
//! 決策一律由 mock 後端排定的回應決定，這裡只驗 adapter 送出的請求與宿主
//! 動作。Windows-only：Linux 只做 `--all-targets` 的型別與 clippy 檢查。

use super::*;
use serde_json::Value;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_core::ComObject;

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOINTERFACE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, SetKeyboardState, VK_CAPITAL, VK_CONTROL, VK_F12, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::TextServices::{
    ITfCompartmentEventSink, ITfComposition, ITfCompositionSink, ITfComposition_Impl,
    ITfDisplayAttributeInfo, ITfEditRecord, ITfKeyEventSink, ITfLangBarItemButton,
    ITfLangBarItemSink, ITfLangBarItemSink_Impl, ITfMenu, ITfMenu_Impl, ITfRange, ITfTextEditSink,
    ITfTextInputProcessor, ITfTextInputProcessorEx, ITfTextLayoutSink, ITfThreadMgrEventSink,
    TF_INVALID_COOKIE, TF_LBI_CLK_LEFT, TF_LC_CHANGE, TF_TMAE_COMLESS, TF_TMAE_SECUREMODE,
    TF_TMAE_UIELEMENTENABLEDONLY,
};

const J_SCAN: isize = 0x24;
const F12_SCAN: isize = 0x58;
const VK_J: u32 = 0x4a;

fn keyboard_state() -> [u8; 256] {
    let mut state = [0u8; 256];
    unsafe { GetKeyboardState(&mut state).unwrap() };
    state
}

fn set_keyboard_state(state: &[u8; 256]) {
    unsafe { SetKeyboardState(state).unwrap() };
}

/// 清掉修飾鍵與 Caps Lock 的執行緒鍵盤狀態。
fn plain_keyboard() {
    let mut state = keyboard_state();
    for vk in [
        VK_CAPITAL, VK_CONTROL, VK_LMENU, VK_MENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_SHIFT, VK_LSHIFT,
        VK_RSHIFT, VK_SPACE,
    ] {
        state[vk.0 as usize] = 0;
    }
    set_keyboard_state(&state);
}

fn hold_key(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, down: bool) {
    let mut state = keyboard_state();
    state[vk.0 as usize] = if down { 0x80 } else { 0 };
    set_keyboard_state(&state);
}

fn hold_ctrl_alt(down: bool) {
    hold_key(VK_CONTROL, down);
    hold_key(VK_MENU, down);
}

fn hold_shift(down: bool) {
    hold_key(VK_SHIFT, down);
}

/// Ctrl+Space（鍵盤開關的觸發熱鍵）。
fn hold_ctrl_space(down: bool) {
    hold_key(VK_CONTROL, down);
    hold_key(VK_SPACE, down);
}

fn key(vk: u32, scan: isize) -> (WPARAM, LPARAM) {
    (WPARAM(vk as usize), LPARAM(1 | (scan << 16)))
}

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

/// JSON 欄位缺席時視為 serde 預設值 `false`（`skip_serializing_if` 會省略 false）。
fn json_flag(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn service_with_mock() -> (ComObject<TextService>, support::Mock) {
    let (session, mock) = support::session();
    let service = ComObject::new(TextService::new());
    service.state.borrow_mut().session = session;
    (service, mock)
}

fn service_with_mock_info(info: Value) -> (ComObject<TextService>, support::Mock) {
    let (session, mock) = support::session_with_info(info);
    let service = ComObject::new(TextService::new());
    service.state.borrow_mut().session = session;
    (service, mock)
}

fn install_focus(service: &TextService, ctx: Option<&ITfContext>) {
    service.state.borrow_mut().thread_mgr = Some(support::thread_mgr_focusing(ctx));
}

/// 假 `ITfLangBarItemSink`：記下每次 OnUpdate 的旗標。
#[implement(ITfLangBarItemSink)]
struct UpdateSink {
    updates: RefCell<Vec<u32>>,
}

impl ITfLangBarItemSink_Impl for UpdateSink_Impl {
    fn OnUpdate(&self, dwflags: u32) -> windows_core::Result<()> {
        self.updates.borrow_mut().push(dwflags);
        Ok(())
    }
}

impl UpdateSink {
    fn new() -> ComObject<UpdateSink> {
        ComObject::new(UpdateSink {
            updates: RefCell::new(Vec::new()),
        })
    }
    fn count(&self) -> usize {
        self.updates.borrow().len()
    }
    fn last(&self) -> Option<u32> {
        self.updates.borrow().last().copied()
    }
}

/// 語言列按鈕的測試 rig：狀態由 closure 讀，所有 callback 都記進 count。
struct LangBarRig {
    button: ITfLangBarItemButton,
    sink: ComObject<UpdateSink>,
    cookie: u32,
    query: Rc<Cell<(bool, Option<bool>)>>,
    queries: Rc<Cell<u32>>,
    toggles: Rc<Cell<u32>>,
    simplified_calls: Rc<RefCell<Vec<bool>>>,
    rechecks: Rc<Cell<u32>>,
}

impl LangBarRig {
    fn new(state: (bool, Option<bool>)) -> LangBarRig {
        let query = Rc::new(Cell::new(state));
        let queries = Rc::new(Cell::new(0));
        let toggles = Rc::new(Cell::new(0));
        let simplified_calls = Rc::new(RefCell::new(Vec::new()));
        let rechecks = Rc::new(Cell::new(0));
        let (q, qc, t, s, r) = (
            query.clone(),
            queries.clone(),
            toggles.clone(),
            simplified_calls.clone(),
            rechecks.clone(),
        );
        let button = crate::langbar::LangBarButton::create(
            Box::new(move || {
                qc.set(qc.get() + 1);
                q.get()
            }),
            Box::new(move || t.set(t.get() + 1)),
            Box::new(move |on| {
                s.borrow_mut().push(on);
                true
            }),
            Box::new(move || r.set(r.get() + 1)),
        );
        let sink = UpdateSink::new();
        let sink_iface: ITfLangBarItemSink = sink.to_interface();
        let source: ITfSource = button.cast().unwrap();
        let cookie = unsafe {
            source
                .AdviseSink(&ITfLangBarItemSink::IID, &sink_iface)
                .expect("AdviseSink 要成功")
        };
        LangBarRig {
            button,
            sink,
            cookie,
            query,
            queries,
            toggles,
            simplified_calls,
            rechecks,
        }
    }
}

/// 假的全域快捷鍵視窗：紀錄 enable／disable 與佇列。
#[derive(Default)]
struct HotkeyLog {
    enabled: Cell<u32>,
    disabled: Cell<u32>,
    pending: RefCell<VecDeque<crate::hotkey::Hotkey>>,
    requeued: RefCell<Vec<crate::hotkey::Hotkey>>,
}

struct FakeHotkey {
    log: Rc<HotkeyLog>,
}

impl HotkeyControl for FakeHotkey {
    fn enable(&self) {
        self.log.enabled.set(self.log.enabled.get() + 1);
    }
    fn disable(&self) {
        self.log.disabled.set(self.log.disabled.get() + 1);
    }
    fn take_pending(&self) -> Vec<crate::hotkey::Hotkey> {
        self.log.pending.borrow_mut().drain(..).collect()
    }
    fn requeue(&self, hotkey: crate::hotkey::Hotkey) {
        self.log.requeued.borrow_mut().push(hotkey);
    }
}

fn fake_hotkey(log: &Rc<HotkeyLog>) -> Box<dyn HotkeyControl> {
    Box::new(FakeHotkey { log: log.clone() })
}

fn install_fake_hotkey(service: &TextService, log: &Rc<HotkeyLog>) {
    service.state.borrow_mut().hotkey = Some(fake_hotkey(log));
}

/// 設定共享註冊狀態裡的 chord；回傳的 guard 在離開 scope 時清掉（含 panic）。
struct SharedChord(&'static str);

impl SharedChord {
    fn register(chord: &'static str) -> SharedChord {
        let shared = crate::hotkey::shared_status();
        let mut status = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        status.clear_for_test(chord);
        status.register_for_test(chord);
        SharedChord(chord)
    }
    fn clear(chord: &'static str) -> SharedChord {
        let shared = crate::hotkey::shared_status();
        let mut status = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        status.clear_for_test(chord);
        SharedChord(chord)
    }
}

impl Drop for SharedChord {
    fn drop(&mut self) {
        let shared = crate::hotkey::shared_status();
        let mut status = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        status.clear_for_test(self.0);
    }
}

// ---------------------------------------------------------------------------
// 1. ITfCompartmentEventSink::OnChange → keyboard_openclose_changed
// ---------------------------------------------------------------------------

fn set_openclose(service: &TextService, compartment: &support::Compartment, previous: i32) {
    let mut st = service.state.borrow_mut();
    st.openclose = Some((compartment.interface(), 0x1234));
    st.openclose_value = previous;
}

#[test]
fn compartment_change_requires_compartment_and_keyboard_openclose_guid() {
    let _serial = crate::host_test_lock::serial();
    plain_keyboard();
    let (service, mock) = service_with_mock();
    let sink: ITfCompartmentEventSink = service.to_interface();
    let guid = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;

    // 沒有 compartment：直接返回，不送任何請求。
    hold_ctrl_space(true);
    unsafe { sink.OnChange(&guid) }.unwrap();
    assert!(
        support::host_requests(&mock, "toggle").is_empty(),
        "沒有 compartment 不能切換"
    );

    // 有 compartment 但 GUID 不是鍵盤開關（或 null）：同樣不處理。
    let comp = support::compartment(Some(1));
    set_openclose(&service, &comp, 0);
    let other = GUID::from_u128(0x1234);
    unsafe { sink.OnChange(&other) }.unwrap();
    unsafe { sink.OnChange(std::ptr::null()) }.unwrap();
    assert!(
        support::host_requests(&mock, "toggle").is_empty(),
        "其他 GUID／null 不能觸發鍵盤開關"
    );
    assert_eq!(
        service.state.borrow().openclose_value,
        0,
        "不相關的 OnChange 不改快取的值"
    );
    plain_keyboard();
}

#[test]
fn compartment_change_ignores_unchanged_value_and_non_ctrl_space() {
    let _serial = crate::host_test_lock::serial();
    plain_keyboard();
    let (service, mock) = service_with_mock();
    install_focus(&service, None);
    let sink: ITfCompartmentEventSink = service.to_interface();
    let guid = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    let comp = support::compartment(Some(1));
    set_openclose(&service, &comp, 1);

    // 值沒變：沒有切換。
    hold_ctrl_space(true);
    unsafe { sink.OnChange(&guid) }.unwrap();
    assert!(support::host_requests(&mock, "toggle").is_empty());

    // 值變了，但不是 Ctrl+Space（使用者從別的地方改的）：不切換。
    plain_keyboard();
    comp.set(Some(0));
    unsafe { sink.OnChange(&guid) }.unwrap();
    assert!(
        support::host_requests(&mock, "toggle").is_empty(),
        "不是 Ctrl+Space 的 (0/1) 變動不能切換"
    );
    assert_eq!(
        service.state.borrow().openclose_value,
        0,
        "值變了才更新快取"
    );
    plain_keyboard();
}

#[test]
fn compartment_change_toggles_only_when_allowed() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    plain_keyboard();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    install_focus(&service, Some(&ctx));
    let sink: ITfCompartmentEventSink = service.to_interface();
    let guid = GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;
    let comp = support::compartment(Some(1));
    set_openclose(&service, &comp, 0);

    hold_ctrl_space(true);
    unsafe { sink.OnChange(&guid) }.unwrap();
    let toggles = support::host_requests(&mock, "toggle");
    assert_eq!(toggles.len(), 1, "一般欄位的 Ctrl+Space 要切換一次");
    assert_eq!(toggles[0]["op"], "host");
    assert_eq!(toggles[0]["event"]["kind"], "toggle");
    assert!(service
        .state
        .borrow()
        .session
        .sent
        .contains(&"toggle".to_string()));

    // 安全模式：不切換。
    service.state.borrow_mut().secure = true;
    comp.set(Some(0));
    unsafe { sink.OnChange(&guid) }.unwrap();
    assert_eq!(
        support::host_requests(&mock, "toggle").len(),
        1,
        "安全模式不能切換"
    );

    // 非安全模式，但欄位政策擋下（沒有焦點 context）：不切換。
    service.state.borrow_mut().secure = false;
    service.state.borrow_mut().thread_mgr = None;
    comp.set(Some(1));
    unsafe { sink.OnChange(&guid) }.unwrap();
    assert_eq!(
        support::host_requests(&mock, "toggle").len(),
        1,
        "hotkey_allowed=false 不能切換"
    );
    plain_keyboard();
}

#[test]
fn open_keyboard_sets_only_when_off_and_reports_set_failures() {
    let on = support::compartment(Some(1));
    assert_eq!(open_keyboard(&on.interface(), 7), (1, 1));
    assert_eq!(on.set_calls(), 0, "已經開啟時不重設");

    let off = support::compartment(Some(0));
    assert_eq!(open_keyboard(&off.interface(), 7), (0, 1));
    assert_eq!(off.set_calls(), 1, "關閉時要設成開");

    let missing = support::compartment(None);
    assert_eq!(open_keyboard(&missing.interface(), 7), (0, 1));
    assert_eq!(missing.set_calls(), 1, "沒有值時也要嘗試設成開");

    let failing = support::compartment(Some(0));
    failing.fail_set(true);
    assert_eq!(open_keyboard(&failing.interface(), 7), (0, 0));
    assert_eq!(failing.set_calls(), 0, "SetValue 失敗不能再算一次成功");
}

// ---------------------------------------------------------------------------
// 2. 候選點選：select_candidate → candidate::request → select_in_edit
// ---------------------------------------------------------------------------

fn select_state(service: &TextService, ctx: &ITfContext, ids: Vec<i64>, engine_revision: u32) {
    let mut st = service.state.borrow_mut();
    st.revision = 7;
    st.client_id = 11;
    st.selection = Some((ctx.clone(), ids, engine_revision));
}

#[test]
fn select_candidate_requires_matching_revision_and_id() {
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, _mock) = service_with_mock();

    service.select_candidate(7, 1);
    assert_eq!(doc.pending_edits(), 0, "沒有 selection 不排 edit session");

    select_state(&service, &ctx, vec![1, 2], 42);
    service.select_candidate(8, 1);
    assert_eq!(doc.pending_edits(), 0, "revision 不符不排 edit session");
    service.select_candidate(7, 9);
    assert_eq!(doc.pending_edits(), 0, "id 不在清單不排 edit session");

    service.select_candidate(7, 2);
    assert_eq!(
        doc.pending_edits(),
        1,
        "符合的點選要經 candidate::request 排一個 edit session"
    );
    support::drain(&doc);
    assert_eq!(doc.pending_edits(), 0, "edit session 已被宿主執行掉");
}

#[test]
fn select_in_edit_early_returns_never_send_select() {
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let _fg = crate::candidate::override_foreground_belongs_to(true);

    // 沒有 selection。
    service.select_in_edit(1, 7, 1);
    assert!(key_path(&service).is_empty());

    // secure。
    select_state(&service, &ctx, vec![1], 42);
    service.state.borrow_mut().secure = true;
    service.select_in_edit(1, 7, 1);
    assert!(key_path(&service).is_empty(), "安全模式不送 Select");
    service.state.borrow_mut().secure = false;

    // revision 不符。
    service.state.borrow_mut().revision = 8;
    service.select_in_edit(1, 7, 1);
    assert!(key_path(&service).is_empty(), "revision 不符不送 Select");
    service.state.borrow_mut().revision = 7;

    // id 不在清單。
    service.select_in_edit(1, 7, 99);
    assert!(key_path(&service).is_empty(), "不在清單的 id 不送 Select");

    // 焦點 context 不符（沒有 thread focus）。
    service.state.borrow_mut().thread_mgr = None;
    service.select_in_edit(1, 7, 1);
    assert!(key_path(&service).is_empty(), "焦點不符不送 Select");

    // 焦點在其他 context。
    let (_other_doc, other_ctx) = support::host(support::Sync::Run);
    install_focus(&service, Some(&other_ctx));
    service.select_in_edit(1, 7, 1);
    assert!(
        key_path(&service).is_empty(),
        "另一個 context 不能收 Select"
    );

    // 前景不是本行程。
    install_focus(&service, Some(&ctx));
    drop(_fg);
    let _fg_false = crate::candidate::override_foreground_belongs_to(false);
    service.select_in_edit(1, 7, 1);
    assert!(key_path(&service).is_empty(), "前景不是本行程不送 Select");

    assert!(
        support::host_requests(&mock, "select").is_empty(),
        "以上早退都不能送出 Select：{:?}",
        support::requests(&mock)
    );
}

#[test]
fn select_in_edit_stops_when_field_is_blocked() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    install_focus(&service, Some(&ctx));
    select_state(&service, &ctx, vec![1], 42);
    let _fg = crate::candidate::override_foreground_belongs_to(true);

    // 唯讀 context：欄位政策明確 Blocked → blocked_in_edit 為真。
    doc.set_read_only(true);
    service.select_in_edit(1, 7, 1);
    assert!(
        support::host_requests(&mock, "select").is_empty(),
        "blocked_in_edit 為真時不送 Select"
    );
    assert!(key_path(&service).is_empty());
}

#[test]
fn select_in_edit_sends_select_with_engine_revision_and_id() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    install_focus(&service, Some(&ctx));
    select_state(&service, &ctx, vec![1, 2], 42);
    let _fg = crate::candidate::override_foreground_belongs_to(true);
    support::script_select(&mock, support::consume_committed("你"));

    service.select_in_edit(5, 7, 2);
    let requests = support::host_requests(&mock, "select");
    assert_eq!(requests.len(), 1, "成功的點選要送出一個 Select");
    let request = &requests[0];
    assert_eq!(request["op"], "host");
    assert_eq!(request["event"]["kind"], "select");
    assert_eq!(
        request["event"]["revision"], 42,
        "Select 帶回引擎回覆的畫面版本（不是 UI revision）"
    );
    assert_eq!(request["event"]["id"], 2);
    assert_eq!(
        service
            .state
            .borrow()
            .session
            .sent
            .last()
            .map(String::as_str),
        Some("select"),
        "adapter 記錄了 Select 事件"
    );
    assert_eq!(doc.pending_edits(), 0, "沒有額外排隊的 edit session");
}

#[test]
fn candidate_window_click_dispatches_to_select_candidate_edit_session() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let window = crate::candidate::CandidateWindow::new(&service).expect("候選回呼視窗");
    install_focus(&service, Some(&ctx));
    select_state(&service, &ctx, vec![5], 44);
    let _fg = crate::candidate::override_foreground_belongs_to(true);
    support::script_select(&mock, support::consume_committed("你"));

    window.click_for_test(7, 5);
    assert_eq!(
        doc.pending_edits(),
        1,
        "WM_SELECT_CANDIDATE 要經 candidate::request 排 SelectEdit"
    );
    support::drain(&doc);
    let requests = support::host_requests(&mock, "select");
    assert_eq!(requests.len(), 1, "SelectEdit::DoEditSession 要送出 Select");
    assert_eq!(requests[0]["event"]["revision"], 44);
    assert_eq!(requests[0]["event"]["id"], 5);
    assert_eq!(doc.pending_edits(), 0);
}

// ---------------------------------------------------------------------------
// 3. 語言列：toggle_mode／langbar_state／sync_langbar／recheck_simplified
// ---------------------------------------------------------------------------

#[test]
fn toggle_mode_sends_a_host_toggle_event() {
    let (service, mock) = service_with_mock();
    support::script_toggle(&mock, support::toggle_english(true));
    service.toggle_mode();
    let toggles = support::host_requests(&mock, "toggle");
    assert_eq!(toggles.len(), 1, "指示器左鍵送出一次 Toggle");
    assert_eq!(toggles[0]["event"]["kind"], "toggle");
    assert!(
        service.state.borrow().session.english(),
        "模式以引擎回覆為準"
    );
}

#[test]
fn langbar_state_reads_session_and_survives_reentrant_borrow() {
    let info = serde_json::json!({
        "output_simplified_live": "true",
        "output_simplified": "true",
    });
    let (service, mock) = service_with_mock_info(info);
    assert_eq!(service.langbar_state(), (false, None));
    assert!(
        service.state.borrow_mut().session.refresh_simplified(),
        "health 帶回輸出簡體字的能力與值"
    );
    assert_eq!(service.langbar_state(), (false, Some(true)));
    {
        let _held = service.state.borrow_mut();
        assert_eq!(
            service.langbar_state(),
            (false, None),
            "重入時回安全預設值，不 panic"
        );
    }
    support::script_toggle(&mock, support::toggle_english(true));
    assert!(service.state.borrow_mut().session.toggle().english());
    assert_eq!(service.langbar_state(), (true, Some(true)));
}

#[test]
fn sync_langbar_refreshes_only_when_visible_state_changes() {
    let (service, _mock) = service_with_mock();
    let rig = LangBarRig::new((false, None));
    let button = rig.button.clone();
    service.state.borrow_mut().langbar = Some((support::lang_bar_mgr(), button));

    service.sync_langbar();
    assert_eq!(rig.sink.count(), 1, "第一次刷新通知宿主");
    assert_eq!(
        rig.sink.last(),
        Some(
            windows::Win32::UI::TextServices::TF_LBI_ICON
                | windows::Win32::UI::TextServices::TF_LBI_TEXT
                | windows::Win32::UI::TextServices::TF_LBI_TOOLTIP
        ),
        "刷新要重查圖示、文字與提示"
    );
    service.sync_langbar();
    assert_eq!(rig.sink.count(), 1, "狀態沒變不重複通知");
    assert_eq!(rig.queries.get(), 2, "每次 refresh 仍會查一次目前的狀態");

    rig.query.set((true, Some(true)));
    service.sync_langbar();
    assert_eq!(rig.sink.count(), 2, "狀態變了要通知宿主");

    // 沒有按鈕時 sync_langbar 是 no-op。
    service.state.borrow_mut().langbar = None;
    service.sync_langbar();
    assert_eq!(rig.sink.count(), 2);
}

#[test]
fn langbar_button_callbacks_drive_the_closures() {
    let rig = LangBarRig::new((false, Some(false)));

    // 左鍵：toggle closure 被呼叫一次。
    let pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { rig.button.OnClick(TF_LBI_CLK_LEFT, pt, std::ptr::null()) }.unwrap();
    assert_eq!(rig.toggles.get(), 1, "左鍵切換中英");
    assert_eq!(rig.simplified_calls.borrow().len(), 0, "左鍵不碰輸出簡體字");

    // 選單：開選單前重新確認，項目與狀態一致。
    let menu = FakeMenu::new();
    let menu_iface: ITfMenu = menu.to_interface();
    unsafe { rig.button.InitMenu(Some(&menu_iface)) }.unwrap();
    assert_eq!(rig.rechecks.get(), 1, "InitMenu 先 recheck 一次");
    let added = menu.items.borrow();
    assert!(
        added
            .iter()
            .any(|item| item.id == crate::indicator::ID_SIMPLIFIED),
        "選單要有輸出簡體字項目：{added:?}"
    );
    let simplified = added
        .iter()
        .find(|item| item.id == crate::indicator::ID_SIMPLIFIED)
        .unwrap();
    assert!(!simplified.checked, "目前關閉時不勾選");
    assert_eq!(
        simplified.flags & windows::Win32::UI::TextServices::TF_LBMENUF_CHECKED,
        0,
        "關閉時傳給宿主的旗標不帶 CHECKED"
    );
    assert!(added.iter().any(|item| !item.checked));
    drop(added);

    // 選單選「輸出簡體字」：目前 false → 要求切成 true。
    unsafe { rig.button.OnMenuSelect(crate::indicator::ID_SIMPLIFIED) }.unwrap();
    assert_eq!(rig.simplified_calls.borrow().as_slice(), &[true]);
    assert_eq!(rig.rechecks.get(), 1, "選項目不重新 recheck");

    // 選單選「重新檢查」：呼叫 recheck closure。
    unsafe { rig.button.OnMenuSelect(crate::indicator::ID_RECHECK) }.unwrap();
    assert_eq!(rig.rechecks.get(), 2);

    // 未知 id：不觸發任何 closure。
    unsafe { rig.button.OnMenuSelect(0xffff) }.unwrap();
    assert_eq!(rig.rechecks.get(), 2);
    assert_eq!(rig.simplified_calls.borrow().len(), 1);

    // 查詢文字與工具提示都問同一個 query closure。
    let queries = rig.queries.get();
    assert_eq!(
        unsafe { rig.button.GetText() }.unwrap().to_string(),
        crate::indicator::indicator_text(false, false)
    );
    assert_eq!(
        unsafe { rig.button.GetTooltipString() }
            .unwrap()
            .to_string(),
        crate::indicator::tooltip_text(false, false)
    );
    assert!(rig.queries.get() > queries);
}

/// 假的 `ITfMenu`：記錄 `AddMenuItem` 的 id／旗標。
#[implement(ITfMenu)]
struct FakeMenu {
    items: RefCell<Vec<MenuRecord>>,
}

#[derive(Debug, Clone)]
struct MenuRecord {
    id: u32,
    flags: u32,
    checked: bool,
}

impl ITfMenu_Impl for FakeMenu_Impl {
    fn AddMenuItem(
        &self,
        uid: u32,
        dwflags: u32,
        _: windows::Win32::Graphics::Gdi::HBITMAP,
        _: windows::Win32::Graphics::Gdi::HBITMAP,
        _: &windows_core::PCWSTR,
        _: u32,
        _: windows_core::OutRef<ITfMenu>,
    ) -> windows_core::Result<()> {
        self.items.borrow_mut().push(MenuRecord {
            id: uid,
            flags: dwflags,
            checked: dwflags & windows::Win32::UI::TextServices::TF_LBMENUF_CHECKED != 0,
        });
        Ok(())
    }
}

impl FakeMenu {
    fn new() -> ComObject<FakeMenu> {
        ComObject::new(FakeMenu {
            items: RefCell::new(Vec::new()),
        })
    }
}

#[test]
fn langbar_button_info_and_source_error_paths() {
    let rig = LangBarRig::new((false, None));
    let item: windows::Win32::UI::TextServices::ITfLangBarItem = rig.button.cast().unwrap();
    let mut info = windows::Win32::UI::TextServices::TF_LANGBARITEMINFO::default();
    unsafe { item.GetInfo(&mut info) }.unwrap();
    assert_eq!(info.clsidService, crate::guids::CLSID_HT_TSF);
    assert_eq!(
        info.guidItem,
        windows::Win32::UI::TextServices::GUID_LBI_INPUTMODE
    );
    assert_ne!(
        info.dwStyle & windows::Win32::UI::TextServices::TF_LBI_STYLE_BTN_BUTTON,
        0
    );
    assert_ne!(
        info.dwStyle & windows::Win32::UI::TextServices::TF_LBI_STYLE_SHOWNINTRAY,
        0
    );
    assert_eq!(
        String::from_utf16_lossy(&info.szDescription[..crate::guids::DESCRIPTION.len()]),
        crate::guids::DESCRIPTION
    );
    assert!(unsafe { item.GetInfo(std::ptr::null_mut()) }.is_err());
    assert_eq!(unsafe { item.GetStatus() }.unwrap(), 0);
    unsafe { item.Show(false) }.unwrap();

    // AdviseSink 的錯誤分支：null riid 與錯的 IID 都要拒絕，不能覆寫已訂閱的 sink。
    let sink_iface: ITfLangBarItemSink = rig.sink.to_interface();
    let source: ITfSource = rig.button.cast().unwrap();
    assert!(unsafe { source.AdviseSink(std::ptr::null(), &sink_iface) }.is_err());
    let wrong = GUID::from_u128(0x1234);
    assert!(unsafe { source.AdviseSink(&wrong, &sink_iface) }.is_err());

    crate::langbar::refresh(&rig.button);
    assert_eq!(rig.sink.count(), 1, "原本的 sink 訂閱還在");

    // UnadviseSink 的非 cookie 值不動作；真正的 cookie 才解除訂閱。
    unsafe { source.UnadviseSink(rig.cookie.wrapping_add(1)) }.unwrap();
    rig.query.set((true, None));
    crate::langbar::refresh(&rig.button);
    assert_eq!(rig.sink.count(), 2, "錯的 cookie 不解除訂閱");

    unsafe { source.UnadviseSink(rig.cookie) }.unwrap();
    rig.query.set((true, Some(true)));
    crate::langbar::refresh(&rig.button);
    assert_eq!(rig.sink.count(), 2, "解除訂閱後不再呼叫 OnUpdate");
}

#[test]
fn recheck_simplified_refreshes_langbar_only_when_the_value_changes() {
    let info = support::simplified_info();
    let (service, mock) = service_with_mock_info(info);
    let rig = LangBarRig::new((false, Some(false)));
    let button = rig.button.clone();
    let queries = rig.queries.clone();
    service.state.borrow_mut().langbar = Some((support::lang_bar_mgr(), button));

    service.recheck_simplified();
    assert_eq!(
        queries.get(),
        1,
        "health 讓 simplified 從 None 變成 Some 時要刷新指示器"
    );
    assert!(
        support::requests(&mock)
            .iter()
            .any(|request| request["op"] == "health"),
        "recheck_simplified 會向引擎重新確認健康狀態"
    );

    // 值沒變：refresh_simplified 回 false，不再 refresh 指示器。
    service.recheck_simplified();
    assert_eq!(queries.get(), 1, "值沒變不刷新指示器");

    // state 被借用時直接返回，不送請求也不 panic。
    let before = support::requests(&mock).len();
    {
        let _held = service.state.borrow_mut();
        service.recheck_simplified();
    }
    assert_eq!(support::requests(&mock).len(), before);
}

#[test]
fn set_output_simplified_reports_success_and_failure() {
    let info = support::simplified_info();
    let (service, mock) = service_with_mock_info(info);
    assert!(
        service.state.borrow_mut().session.refresh_simplified(),
        "先從 health 學到有這個能力"
    );
    {
        let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        engine.reply("output_simplified", support::output_simplified_reply(true));
    }
    // 沒有 focused context 也能切換（只是 commit 沒有文件可套用）；這裡驗請求與回傳值。
    assert!(service.set_output_simplified(true), "引擎說成功就回 true");
    let requests = support::requests(&mock);
    let output = requests
        .iter()
        .find(|request| request["op"] == "output_simplified")
        .expect("要送出 output_simplified 請求");
    assert_eq!(output["op"], "output_simplified");
    assert_eq!(output["on"], true);

    // 引擎說沒處理（handled=false）：回 false，不 present。
    let (service, mock) = service_with_mock_info(support::simplified_info());
    assert!(service.state.borrow_mut().session.refresh_simplified());
    mock.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .reply(
            "output_simplified",
            crate::mock_backend::state_value("", Vec::new(), false, Some(false)),
        );
    assert!(
        !service.set_output_simplified(true),
        "引擎回 handled=false 要回 false"
    );

    // 引擎沒有宣告這個能力：不送請求，直接回 false。
    let (service, mock) = service_with_mock();
    let before = support::requests(&mock).len();
    assert!(!service.set_output_simplified(true), "沒有能力不能切換");
    assert_eq!(
        support::requests(&mock).len(),
        before,
        "沒有能力時不送 output_simplified 請求"
    );
}

// ---------------------------------------------------------------------------
// 4. 全域快捷鍵：OnSetFocus 的 enable／drain／release 與 registered_globally
// ---------------------------------------------------------------------------

#[test]
fn enable_hotkeys_returns_early_without_activation_and_uses_factory_when_activated() {
    let (service, _mock) = service_with_mock();
    service.enable_hotkeys();
    assert!(
        service.state.borrow().hotkey.is_none(),
        "尚未 Activate 不建立熱鍵視窗"
    );

    service.activated.set(true);
    let log = Rc::new(HotkeyLog::default());
    let factory_log = log.clone();
    set_hotkey_factory(Some(Box::new(move |_| Ok(fake_hotkey(&factory_log)))));
    service.enable_hotkeys();
    assert!(service.state.borrow().hotkey.is_some());
    assert_eq!(log.enabled.get(), 1, "建立後要啟用");

    // 已存在時不重建，只再 enable 一次。
    service.enable_hotkeys();
    assert_eq!(log.enabled.get(), 2);

    // 建立失敗：保留 key sink 路徑，不留下半套狀態。
    service.state.borrow_mut().hotkey = None;
    set_hotkey_factory(Some(Box::new(|_| Err("fake 建立失敗".into()))));
    service.enable_hotkeys();
    assert!(service.state.borrow().hotkey.is_none(), "建立失敗不存視窗");
}

#[test]
fn on_set_focus_foreground_drains_and_enables_hotkeys() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    plain_keyboard();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    let hotkey = crate::hotkey::Hotkey::parse("symbol_menu", "ctrl+alt+s").unwrap();
    log.pending.borrow_mut().push_back(hotkey);
    install_fake_hotkey(&service, &log);
    install_focus(&service, Some(&ctx));
    service.activated.set(true);
    support::script_key(&mock, support::consume(""));
    let _fg = crate::candidate::override_foreground_belongs_to(true);

    let sink: ITfKeyEventSink = service.to_interface();
    unsafe { sink.OnSetFocus(true) }.unwrap();
    assert_eq!(log.enabled.get(), 1, "取得前景要啟用熱鍵");
    assert!(log.pending.borrow().is_empty(), "待處理 chord 要被 drain");
    let keys = support::host_requests(&mock, "key");
    assert_eq!(keys.len(), 1, "熱鍵 chord 送進引擎一次");
    assert_eq!(keys[0]["op"], "host");
    assert_eq!(keys[0]["event"]["kind"], "key");
    assert_eq!(keys[0]["event"]["text"], "s");
    assert_eq!(keys[0]["event"]["modifiers"]["ctrl"], true);
    assert_eq!(keys[0]["event"]["modifiers"]["alt"], true);
    assert!(
        service
            .state
            .borrow()
            .session
            .sent
            .contains(&"key".to_string()),
        "adapter 記錄了熱鍵送出的 Key"
    );
}

#[test]
fn on_set_focus_background_releases_hotkeys() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (service, _mock) = service_with_mock();
    let sink: ITfKeyEventSink = service.to_interface();
    // 沒有熱鍵視窗時 release 是 no-op。
    unsafe { sink.OnSetFocus(false) }.unwrap();

    let log = Rc::new(HotkeyLog::default());
    install_fake_hotkey(&service, &log);
    unsafe { sink.OnSetFocus(false) }.unwrap();
    assert_eq!(log.disabled.get(), 1, "失去前景要反註冊");
}

#[test]
fn hotkey_pressed_rejects_non_foreground_and_secure_and_handles_foreground() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    plain_keyboard();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let hotkey = crate::hotkey::Hotkey::parse("symbol_menu", "ctrl+alt+s").unwrap();

    // 前景不是本行程：不動作、不排回佇列。
    {
        let _fg = crate::candidate::override_foreground_belongs_to(false);
        assert!(!service.hotkey_pressed(&hotkey));
    }
    assert!(support::requests(&mock).is_empty());

    // 前景是本行程，但安全模式：不送。
    install_focus(&service, Some(&ctx));
    service.state.borrow_mut().secure = true;
    {
        let _fg = crate::candidate::override_foreground_belongs_to(true);
        assert!(!service.hotkey_pressed(&hotkey));
    }
    assert!(support::host_requests(&mock, "key").is_empty());
    service.state.borrow_mut().secure = false;

    // 狀態被外層借用：排回佇列（回 true），不送請求。
    {
        let _held = service.state.borrow_mut();
        let _fg = crate::candidate::override_foreground_belongs_to(true);
        assert!(service.hotkey_pressed(&hotkey), "忙碌時要重試");
    }
    assert!(support::host_requests(&mock, "key").is_empty());

    // 正常路徑：前景、焦點 context、欄位允許 → 送 HostEvent::Key。
    support::script_key(&mock, support::consume(""));
    {
        let _fg = crate::candidate::override_foreground_belongs_to(true);
        assert!(!service.hotkey_pressed(&hotkey));
    }
    let keys = support::host_requests(&mock, "key");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["event"]["kind"], "key");
    assert_eq!(keys[0]["event"]["text"], "s");
    assert_eq!(keys[0]["event"]["modifiers"]["ctrl"], true);
    assert_eq!(keys[0]["event"]["modifiers"]["alt"], true);
}

#[test]
fn hotkey_pressed_ignores_blocked_field_and_no_focus() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let hotkey = crate::hotkey::Hotkey::parse("symbol_menu", "ctrl+alt+s").unwrap();
    let _fg = crate::candidate::override_foreground_belongs_to(true);

    // 沒有焦點文件（GetFocus 拿不到）：FocusDecision::NoFocus。
    service.state.borrow_mut().thread_mgr = Some(support::thread_mgr_focusing(None));
    assert!(!service.hotkey_pressed(&hotkey));
    assert!(support::host_requests(&mock, "key").is_empty());

    // 有焦點文件但欄位被擋（唯讀）：privacy::hotkey_allowed=false。
    install_focus(&service, Some(&ctx));
    doc.set_read_only(true);
    assert!(!service.hotkey_pressed(&hotkey));
    assert!(
        support::host_requests(&mock, "key").is_empty(),
        "欄位被擋下時熱鍵不能送進引擎"
    );
}

#[test]
fn registered_global_chord_is_left_to_the_system_hotkey() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    plain_keyboard();
    let _chord = SharedChord::register("ctrl+alt+f12");
    hold_ctrl_alt(true);
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let sink: ITfKeyEventSink = service.to_interface();
    let (w, l) = key(VK_F12.0 as u32, F12_SCAN);

    assert!(
        !unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool(),
        "已由 RegisterHotKey 攔下的 chord 不能在 key sink 再吃一次"
    );
    assert!(
        support::host_requests(&mock, "probe").is_empty(),
        "已註冊的 chord 不送 Probe"
    );

    // OnKeyDown 單獨進來（沒有 TestKeyDown 的 key_tested）也要在 registered_globally 放行。
    let _ = unsafe { sink.OnTestKeyUp(&ctx, w, l) }.unwrap();
    assert!(
        !unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool(),
        "已註冊的 chord 不由 OnKeyDown 吃掉"
    );
    assert!(
        support::host_requests(&mock, "key").is_empty(),
        "已註冊的 chord 不送 Key"
    );
    assert!(key_path(&service).is_empty(), "按鍵路徑沒有任何 IPC");
    plain_keyboard();
}

#[test]
fn shift_modifier_reaches_the_probe_request() {
    let _serial = crate::host_test_lock::serial();
    plain_keyboard();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let sink: ITfKeyEventSink = service.to_interface();
    hold_shift(true);
    let (w, l) = key(VK_J, J_SCAN);
    assert!(!unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool());
    let probes = support::host_requests(&mock, "probe");
    assert_eq!(probes.len(), 1, "要送一次 Probe");
    assert_eq!(probes[0]["event"]["kind"], "probe");
    assert_eq!(probes[0]["event"]["modifiers"]["shift"], true);
    assert!(!json_flag(&probes[0]["event"]["modifiers"]["ctrl"]));
    assert!(!json_flag(&probes[0]["event"]["caps"]));
    hold_shift(false);
    plain_keyboard();
}

#[test]
fn unregistered_chord_is_probed_with_its_modifiers() {
    let _serial = crate::host_test_lock::serial();
    plain_keyboard();
    let _chord = SharedChord::clear("ctrl+alt+f12");
    hold_ctrl_alt(true);
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let sink: ITfKeyEventSink = service.to_interface();
    let (w, l) = key(VK_F12.0 as u32, F12_SCAN);

    assert!(!unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool());
    let probes = support::host_requests(&mock, "probe");
    assert_eq!(probes.len(), 1, "未註冊的 chord 仍要問引擎");
    assert_eq!(probes[0]["op"], "host");
    assert_eq!(probes[0]["event"]["kind"], "probe");
    assert_eq!(probes[0]["event"]["modifiers"]["ctrl"], true);
    assert_eq!(probes[0]["event"]["modifiers"]["alt"], true);
    let _ = service;
    plain_keyboard();
}

#[test]
fn focus_event_fields_cover_field_secure_and_focused() {
    let (service, mock) = service_with_mock();
    service.send_host(HostEvent::Focus(FocusObs {
        field: FieldClass::Blocked,
        secure: true,
        focused: true,
    }));
    let focus = support::last_host_request(&mock, "focus");
    assert_eq!(focus["op"], "host");
    assert_eq!(focus["event"]["kind"], "focus");
    assert_eq!(focus["event"]["field"], "blocked");
    assert_eq!(focus["event"]["secure"], true);
    assert!(
        focus["event"]["focused"].as_bool().unwrap_or(true),
        "focused=true 是 serde 預設值（省略時等於 true）"
    );

    service.send_host(HostEvent::Focus(FocusObs {
        field: FieldClass::Private,
        secure: false,
        focused: false,
    }));
    let focus = support::last_host_request(&mock, "focus");
    assert_eq!(focus["event"]["field"], "private");
    assert!(!json_flag(&focus["event"]["secure"]));
    assert_eq!(focus["event"]["focused"], false);
}

#[test]
fn key_up_shift_sends_a_key_up_event_with_shift_modifier() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    plain_keyboard();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let sink: ITfKeyEventSink = service.to_interface();
    let (w, l) = key(VK_RSHIFT.0 as u32, 0x36);
    hold_shift(true);
    assert!(
        !unsafe { sink.OnTestKeyUp(&ctx, w, l) }.unwrap().as_bool(),
        "單按 Shift 的 keyup 仍交還宿主"
    );
    hold_shift(false);
    let ups = support::host_requests(&mock, "key_up");
    assert_eq!(ups.len(), 1, "Shift 放開要送一次 KeyUp");
    assert_eq!(ups[0]["op"], "host");
    assert_eq!(ups[0]["event"]["kind"], "key_up");
    assert_eq!(ups[0]["event"]["named"]["shift"], "right");
    assert_eq!(ups[0]["event"]["modifiers"]["shift"], true);
    assert!(!json_flag(&ups[0]["event"]["modifiers"]["ctrl"]));
    assert!(!json_flag(&ups[0]["event"]["caps"]));
    plain_keyboard();
}

// ---------------------------------------------------------------------------
// 5. ITfTextLayoutSink::OnLayoutChange／ITfTextEditSink::OnEndEdit
// ---------------------------------------------------------------------------

fn shown_for(ctx: &ITfContext, requeries: u32) -> Shown {
    Shown {
        ctx: ctx.clone(),
        cursor: 1,
        owner: None,
        document: None,
        exact: false,
        requeries,
        message: UiMessage::default(),
    }
}

#[test]
fn layout_change_ignores_destroy_and_marks_missed_while_applying() {
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, _mock) = service_with_mock();
    doc.layout_ready();
    service.state.borrow_mut().shown = Some(shown_for(&ctx, 0));
    let layout: ITfTextLayoutSink = service.to_interface();

    unsafe { layout.OnLayoutChange(&ctx, TF_LC_DESTROY, None::<&ITfContextView>) }.unwrap();
    assert_eq!(
        service.state.borrow().shown.as_ref().unwrap().requeries,
        0,
        "TF_LC_DESTROY 不重查"
    );

    service.applying.set(1);
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    assert!(
        service.layout_missed.get(),
        "applying 中收到的版面通知要留旗標"
    );
    assert_eq!(
        service.state.borrow().shown.as_ref().unwrap().requeries,
        0,
        "applying 中不重查"
    );
    service.applying.set(0);
}

#[test]
fn layout_change_requeries_and_relocates_within_the_limit() {
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, _mock) = service_with_mock();
    doc.layout_ready();
    service.state.borrow_mut().revision = 3;
    service.state.borrow_mut().shown = Some(shown_for(&ctx, 0));
    let layout: ITfTextLayoutSink = service.to_interface();

    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    {
        let st = service.state.borrow();
        let shown = st.shown.as_ref().expect("shown 還在");
        assert_eq!(shown.requeries, 1, "版面變了要重查一次");
        assert!(shown.exact, "重查成功後位置是精確的");
        assert!(shown.message.show, "重查成功要顯示候選窗");
        assert_eq!(
            (
                shown.message.x,
                shown.message.y,
                shown.message.w,
                shown.message.h
            ),
            (110, 200, 1, 20),
            "重查後的座標來自 GetTextExt（caret 在位置 1）"
        );
    }

    // 座標沒變、已經 exact：仍計一次 requery，但不覆寫訊息。
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    assert_eq!(service.state.borrow().shown.as_ref().unwrap().requeries, 2);

    // 次數到上限：不再重查。
    service.state.borrow_mut().shown.as_mut().unwrap().requeries = MAX_REQUERIES;
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    assert_eq!(
        service.state.borrow().shown.as_ref().unwrap().requeries,
        MAX_REQUERIES,
        "同一個畫面版本不超過上限"
    );
}

#[test]
fn layout_change_requery_skips_ui_less_missing_or_other_context() {
    let (doc, ctx) = support::host(support::Sync::Run);
    let (_other_doc, other_ctx) = support::host(support::Sync::Run);
    doc.layout_ready();
    let (service, _mock) = service_with_mock();
    let layout: ITfTextLayoutSink = service.to_interface();

    // 沒有 shown：不重查。
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();

    // shown 指向別的 context：不重查。
    service.state.borrow_mut().shown = Some(shown_for(&other_ctx, 0));
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    assert_eq!(
        service.state.borrow().shown.as_ref().unwrap().requeries,
        0,
        "ctx 不同不重查"
    );

    // UI-less 宿主：不重查（候選由宿主畫）。
    service.state.borrow_mut().shown = Some(shown_for(&ctx, 0));
    service.state.borrow_mut().ui_less = true;
    unsafe { layout.OnLayoutChange(&ctx, TF_LC_CHANGE, None::<&ITfContextView>) }.unwrap();
    assert_eq!(
        service.state.borrow().shown.as_ref().unwrap().requeries,
        0,
        "ui_less 不重查"
    );
}

#[test]
fn end_edit_invalidates_privacy_cache_only_on_selection_change_outside_apply() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, _mock) = service_with_mock();
    let sink: ITfTextEditSink = service.to_interface();

    // applying > 0：我們自己套用組字造成的 edit session，不動快取。
    service.applying.set(1);
    let before = crate::privacy::epoch_for_test();
    let changed = support::edit_record(Some(true));
    unsafe { sink.OnEndEdit(&ctx, 1, &changed) }.unwrap();
    assert_eq!(
        crate::privacy::epoch_for_test(),
        before,
        "applying 中不動隱私快取"
    );
    service.applying.set(0);

    // 選取沒變：不作廢。
    let before = crate::privacy::epoch_for_test();
    let unchanged = support::edit_record(Some(false));
    unsafe { sink.OnEndEdit(&ctx, 1, &unchanged) }.unwrap();
    assert_eq!(crate::privacy::epoch_for_test(), before);

    // 選取變了：作廢。
    let changed = support::edit_record(Some(true));
    unsafe { sink.OnEndEdit(&ctx, 1, &changed) }.unwrap();
    assert!(
        crate::privacy::epoch_for_test() > before,
        "選取變更要作廢隱私快取"
    );

    // edit record 讀不到：往保守方向當成有變更。
    let before = crate::privacy::epoch_for_test();
    let failed = support::edit_record(None);
    unsafe { sink.OnEndEdit(&ctx, 1, &failed) }.unwrap();
    assert!(crate::privacy::epoch_for_test() > before);

    // record 是 null：同樣保守處理。
    let before = crate::privacy::epoch_for_test();
    unsafe { sink.OnEndEdit(&ctx, 1, None::<&ITfEditRecord>) }.unwrap();
    assert!(crate::privacy::epoch_for_test() > before);

    // 沒有 context：無從作廢，不 panic。
    let before = crate::privacy::epoch_for_test();
    let changed = support::edit_record(Some(true));
    unsafe { sink.OnEndEdit(None::<&ITfContext>, 1, &changed) }.unwrap();
    assert_eq!(crate::privacy::epoch_for_test(), before);
}

// ---------------------------------------------------------------------------
// 6. 其他 callback：空實作、保留鍵、顯示屬性
// ---------------------------------------------------------------------------

#[test]
fn noop_thread_and_preserved_key_callbacks_return_ok() {
    let (service, _mock) = service_with_mock();
    let thread_sink: ITfThreadMgrEventSink = service.to_interface();
    unsafe { thread_sink.OnInitDocumentMgr(None::<&ITfDocumentMgr>) }.unwrap();
    unsafe { thread_sink.OnUninitDocumentMgr(None::<&ITfDocumentMgr>) }.unwrap();
    unsafe { thread_sink.OnPushContext(None::<&ITfContext>) }.unwrap();
    unsafe { thread_sink.OnPopContext(None::<&ITfContext>) }.unwrap();

    let key_sink: ITfKeyEventSink = service.to_interface();
    assert!(
        !unsafe { key_sink.OnPreservedKey(None::<&ITfContext>, std::ptr::null()) }
            .unwrap()
            .as_bool(),
        "OnPreservedKey 一律回 false"
    );
}

#[test]
fn display_attribute_provider_enumerates_and_rejects_unknown_guid() {
    let (service, _mock) = service_with_mock();
    let provider: ITfDisplayAttributeProvider = service.to_interface();
    let _enum = unsafe { provider.EnumDisplayAttributeInfo() }.unwrap();
    assert!(unsafe { provider.GetDisplayAttributeInfo(std::ptr::null()) }.is_err());
    let other = GUID::from_u128(0x1234);
    assert!(unsafe { provider.GetDisplayAttributeInfo(&other) }.is_err());

    let kind = crate::displayattr::KINDS[0];
    let guid = kind.guid();
    let attribute: ITfDisplayAttributeInfo =
        unsafe { provider.GetDisplayAttributeInfo(&guid) }.unwrap();
    assert_eq!(unsafe { attribute.GetGUID() }.unwrap(), guid);
}

#[test]
fn candidate_window_timer_and_other_messages_are_dispatched_safely() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (service, _mock) = service_with_mock();
    let window = crate::candidate::CandidateWindow::new(&service).expect("候選回呼視窗");
    assert_ne!(window.handle(), 0, "回呼視窗要有一個可用的 HWND");

    // settle_focus timer：沒有組字與焦點時只是走一次 follow_focus。
    window.timer_for_test(crate::candidate::CandidateWindow::SETTLE_FOCUS_TIMER_FOR_TEST);
    // ライブ変換 idle timer：沒有組字時直接略過。
    window.timer_for_test(crate::candidate::CandidateWindow::JA_LIVE_IDLE_TIMER_FOR_TEST);
    // idle 輪詢 timer：沒有 ticket 時取消計時器。
    window.timer_for_test(crate::candidate::CandidateWindow::JA_IDLE_POLL_TIMER_FOR_TEST);
    // 其他訊息交給 DefWindowProc。
    window.default_message_for_test(0x0400);
}

#[test]
fn candidate_window_select_for_missing_selection_is_a_noop() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (service, mock) = service_with_mock();
    let window = crate::candidate::CandidateWindow::new(&service).expect("候選回呼視窗");
    window.click_for_test(7, 5);
    assert!(
        support::host_requests(&mock, "select").is_empty(),
        "沒有 selection 的點選不送 Select"
    );
}

#[test]
fn ui_client_present_without_candidates_never_creates_a_window() {
    let mut ui = ui::UiClient::new();
    let target = UiMessage {
        show: true,
        candidates: Vec::new(),
        ..Default::default()
    };
    ui.present(&target, None);
    let hidden = UiMessage {
        show: false,
        candidates: vec![UiCandidate {
            id: 1,
            text: "你".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    ui.present(&hidden, None);
    ui.hide();
    ui.shutdown();
    // 再次呈現空訊息也不 panic（GPU 路徑留在真桌面 runtime）。
    ui.present(&UiMessage::default(), None);
}

#[test]
fn ui_message_defaults_are_hidden_and_empty() {
    let message = UiMessage::default();
    assert!(!message.show, "預設不顯示");
    assert!(message.candidates.is_empty());
    assert_eq!(message.revision, 0);
    let candidate = UiCandidate {
        id: 3,
        text: "你".into(),
        ..Default::default()
    };
    assert_eq!(candidate.key, None);
    assert_eq!(crate::ui::WM_SELECT_CANDIDATE, 0x8000 + 55);
}

#[test]
fn adapter_test_helpers_cover_the_plain_j_key_shape() {
    let _serial = crate::host_test_lock::serial();
    plain_keyboard();
    let (doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    doc.layout_ready();
    support::script_typing(&mock, &["ㄨ"]);
    let sink: ITfKeyEventSink = service.to_interface();
    let (w, l) = key(VK_J, J_SCAN);
    assert!(unsafe { sink.OnTestKeyDown(&ctx, w, l) }.unwrap().as_bool());
    assert!(unsafe { sink.OnKeyDown(&ctx, w, l) }.unwrap().as_bool());
    let probes = support::host_requests(&mock, "probe");
    let keys = support::host_requests(&mock, "key");
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0]["event"]["text"], "j");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["event"]["kind"], "key");
    assert_eq!(keys[0]["event"]["text"], "j");
    assert!(!json_flag(&keys[0]["event"]["caps"]));
    assert!(!json_flag(&keys[0]["event"]["modifiers"]["ctrl"]));
    assert_eq!(key_path(&service), ["probe".to_string(), "key".to_string()]);
    let focus = support::last_host_request(&mock, "focus");
    assert_eq!(focus["event"]["kind"], "focus");
    assert_eq!(focus["event"]["field"], "normal");
}

// ---------------------------------------------------------------------------
// 6. ITfTextInputProcessor::Activate／ITfTextInputProcessorEx::ActivateEx
// ---------------------------------------------------------------------------

#[implement(ITfComposition)]
struct StubComposition;

impl ITfComposition_Impl for StubComposition_Impl {
    fn GetRange(&self) -> windows_core::Result<ITfRange> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn ShiftStart(&self, _: u32, _: windows_core::Ref<ITfRange>) -> windows_core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn ShiftEnd(&self, _: u32, _: windows_core::Ref<ITfRange>) -> windows_core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn EndComposition(&self, _: u32) -> windows_core::Result<()> {
        Ok(())
    }
}

fn stub_composition() -> ITfComposition {
    ComObject::new(StubComposition).into_interface()
}

fn composing_snapshot() -> Snapshot {
    Snapshot {
        ok: true,
        handled: true,
        preedit: vec![crate::session::Segment {
            text: "你".into(),
            style: "normal".into(),
        }],
        ..Default::default()
    }
}

fn shown_for_test(ctx: &ITfContext) -> Shown {
    Shown {
        ctx: ctx.clone(),
        cursor: 0,
        owner: None,
        document: None,
        exact: false,
        requeries: 0,
        message: crate::ui::UiMessage::default(),
    }
}

fn fake_activate_factory(log: &Rc<HotkeyLog>) {
    let factory_log = log.clone();
    set_hotkey_factory(Some(Box::new(move |_| Ok(fake_hotkey(&factory_log)))));
}

#[test]
fn activate_rejects_null_thread_mgr_and_zero_client_id() {
    let (service, mock) = service_with_mock();
    let processor: ITfTextInputProcessor = service.to_interface();
    let err = unsafe { processor.Activate(None::<&ITfThreadMgr>, 7) }.unwrap_err();
    assert_eq!(err.code(), E_INVALIDARG, "ptim=null 要回 E_INVALIDARG");
    assert!(!service.activated.get(), "失敗不能留下 activated=true");
    assert!(service.state.borrow().thread_mgr.is_none());

    let tm = support::thread_mgr_focusing(None);
    let err = unsafe { processor.Activate(Some(&tm), 0) }.unwrap_err();
    assert_eq!(err.code(), E_INVALIDARG, "client_id=0 要回 E_INVALIDARG");
    assert!(!service.activated.get());
    assert!(service.state.borrow().thread_mgr.is_none());

    // activated=true 但 thread_mgr 還是 None：idempotent guard 的 activated 分支。
    service.activated.set(true);
    unsafe { processor.Activate(Some(&tm), 6) }.unwrap();
    assert!(
        service.state.borrow().thread_mgr.is_none(),
        "activated=true 的 idempotent guard 不能寫 thread_mgr"
    );
    service.activated.set(false);
    assert!(
        support::requests(&mock).is_empty(),
        "參數不合法時不能送任何請求：{:?}",
        support::requests(&mock)
    );

    // ActivateEx 的前置守衛也回 E_INVALIDARG，但 flags 已先寫進 state。
    let (service, mock) = service_with_mock();
    let ex: ITfTextInputProcessorEx = service.to_interface();
    let err = unsafe {
        ex.ActivateEx(
            None::<&ITfThreadMgr>,
            1,
            TF_TMAE_SECUREMODE | TF_TMAE_COMLESS,
        )
    }
    .unwrap_err();
    assert_eq!(err.code(), E_INVALIDARG);
    assert!(!service.activated.get());
    assert!(service.state.borrow().secure);
    assert_eq!(
        service.state.borrow().activate_flags,
        TF_TMAE_SECUREMODE | TF_TMAE_COMLESS
    );
    assert!(support::requests(&mock).is_empty());
}

#[test]
fn activate_fails_when_thread_mgr_lacks_interfaces_or_advise_fails() {
    let (service, mock) = service_with_mock();
    let processor: ITfTextInputProcessor = service.to_interface();

    // ITfThreadMgr 沒有 ITfKeystrokeMgr（FakeThreadMgr）。
    let tm = support::thread_mgr_focusing(None);
    let err = unsafe { processor.Activate(Some(&tm), 5) }.unwrap_err();
    assert_eq!(err.code(), E_NOINTERFACE);
    assert!(!service.activated.get());
    assert!(service.state.borrow().thread_mgr.is_none());

    // 有 ITfKeystrokeMgr，但沒有 ITfSource。
    let tm = support::keystroke_only_thread_mgr();
    let err = unsafe { processor.Activate(Some(&tm), 5) }.unwrap_err();
    assert_eq!(err.code(), E_NOINTERFACE);
    assert!(!service.activated.get());
    assert!(service.state.borrow().thread_mgr.is_none());

    // AdviseKeyEventSink 失敗：不訂閱 source、不建立 langbar、不留下啟用狀態。
    let (tm, host) = support::activate_thread_mgr(None);
    host.fail_advise_key.set(true);
    let err = unsafe { processor.Activate(Some(&tm), 5) }.unwrap_err();
    assert_eq!(err.code(), E_FAIL, "假宿主回傳的 AdviseKeyEventSink 錯誤");
    assert!(!service.activated.get());
    assert!(service.state.borrow().thread_mgr.is_none());
    assert!(host.key_advised.borrow().is_empty());
    assert!(
        host.advised.borrow().is_empty(),
        "AdviseKeyEventSink 失敗不能訂閱 sink"
    );
    assert_eq!(host.items_added.get(), 0);
    assert!(support::requests(&mock).is_empty());
}

#[test]
fn activate_advises_sinks_registers_langbar_and_deactivate_cleans_up() {
    let (service, mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let comp = support::compartment(Some(0));
    let (tm, host) = support::activate_thread_mgr(Some(&comp));
    let processor: ITfTextInputProcessor = service.to_interface();

    unsafe { processor.Activate(Some(&tm), 9) }.unwrap();
    set_hotkey_factory(None);
    assert!(service.activated.get());
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert_eq!(st.client_id, 9);
        assert_eq!(st.thread_mgr_cookie, 1, "假 source 的第一個 cookie");
        assert_eq!(st.openclose_value, 1, "Activate 把關閉的鍵盤開關設成開");
        assert!(st.langbar.is_some(), "AddItem 成功才存語言列按鈕");
        assert!(st.hotkey.is_some(), "test factory 建立熱鍵視窗");
    }
    assert_eq!(
        host.key_advised.borrow().as_slice(),
        &[(9, true)],
        "AdviseKeyEventSink 帶 client id 與 fForeground=true"
    );
    assert_eq!(host.advised.borrow().len(), 1);
    assert!(
        host.advised
            .borrow()
            .iter()
            .any(|(riid, cookie)| *riid == ITfThreadMgrEventSink::IID && *cookie == 1),
        "thread mgr sink 的 IID 與 cookie"
    );
    assert_eq!(host.items_added.get(), 1);
    assert_eq!(comp.set_calls(), 1, "open_keyboard 把 0 設成 1");
    assert_eq!(comp.advised(), vec![ITfCompartmentEventSink::IID]);
    assert!(
        support::requests(&mock)
            .iter()
            .any(|request| request["op"] == "health"),
        "Activate 的 learn_mode 會問一次 health（不為此啟動引擎）"
    );

    // 第二次 Activate：idempotent guard，不再 advise／AddItem。
    unsafe { processor.Activate(Some(&tm), 9) }.unwrap();
    assert_eq!(host.key_advised.borrow().len(), 1);
    assert_eq!(host.advised.borrow().len(), 1);
    assert_eq!(host.items_added.get(), 1);
    assert!(service.activated.get());

    // Deactivate 正常路徑：解除訂閱並清 UI 狀態。
    let requests_before = support::requests(&mock).len();
    unsafe { processor.Deactivate() }.unwrap();
    {
        let st = service.state.borrow();
        assert!(!service.activated.get());
        assert!(st.thread_mgr.is_none());
        assert!(st.langbar.is_none());
        assert!(st.openclose.is_none());
        assert!(st.callback.is_none(), "Deactivate 要清掉候選回呼視窗");
        assert!(st.hotkey.is_none(), "Deactivate 要清掉熱鍵視窗");
        assert!(st.completing.is_none());
        assert!(!st.composing());
    }
    assert_eq!(host.key_unadvised.borrow().as_slice(), &[9]);
    assert_eq!(host.unadvised.borrow().as_slice(), &[1]);
    assert_eq!(comp.unadvised(), vec![100], "解除 compartment sink 訂閱");
    assert_eq!(host.items_removed.get(), 1);
    assert_eq!(support::requests(&mock).len(), requests_before);

    // 再 Deactivate：!activated 早退，不重複解除。
    unsafe { processor.Deactivate() }.unwrap();
    assert_eq!(host.key_unadvised.borrow().len(), 1);
    assert_eq!(host.unadvised.borrow().len(), 1);
    assert_eq!(host.items_removed.get(), 1);
}

#[test]
fn activate_tolerates_missing_optional_interfaces_and_langbar_add_failure() {
    // 只有 ThreadMgr + KeystrokeMgr + Source：沒有 CompartmentMgr 與 LangBarItemMgr。
    let (service, _mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let tm = support::source_thread_mgr();
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Activate(Some(&tm), 3) }.unwrap();
    set_hotkey_factory(None);
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert_eq!(st.client_id, 3);
        assert!(
            st.openclose.is_none(),
            "拿不到 compartment 只是沒有 Ctrl+Space 熱鍵"
        );
        assert!(
            st.langbar.is_none(),
            "拿不到 LangBarItemMgr 只是沒有語言列按鈕"
        );
    }
    unsafe { processor.Deactivate() }.unwrap();
    assert!(!service.activated.get());

    // LangBarItemMgr::AddItem 失敗：Activate 仍成功，但不存半套語言列狀態。
    let (service, _mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let comp = support::compartment(Some(1));
    let (tm, host) = support::activate_thread_mgr(Some(&comp));
    host.fail_add_item.set(true);
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Activate(Some(&tm), 4) }.unwrap();
    set_hotkey_factory(None);
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert!(st.langbar.is_none(), "AddItem 失敗不能存語言列按鈕");
        assert!(st.openclose.is_some());
    }
    assert_eq!(host.items_added.get(), 0);
    assert_eq!(host.key_advised.borrow().len(), 1);
    unsafe { processor.Deactivate() }.unwrap();
    assert_eq!(host.items_removed.get(), 0);
    assert_eq!(comp.unadvised(), vec![100]);

    // CompartmentMgr 存在但 GetCompartment 失敗（None）：openclose 留空，其他照常。
    let (service, _mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let (tm, host) = support::activate_thread_mgr(None);
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Activate(Some(&tm), 6) }.unwrap();
    set_hotkey_factory(None);
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert!(
            st.openclose.is_none(),
            "GetCompartment 失敗不能留 openclose"
        );
        assert_eq!(st.openclose_value, 0);
        assert!(st.langbar.is_some());
    }
    assert_eq!(host.key_advised.borrow().as_slice(), &[(6, true)]);
    unsafe { processor.Deactivate() }.unwrap();
    assert_eq!(host.unadvised.borrow().as_slice(), &[1]);
    assert_eq!(host.items_removed.get(), 1);

    // compartment 沒有 ITfSource：open_keyboard 仍執行，但不留 openclose。
    let (service, _mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let (tm, host) =
        support::activate_thread_mgr_with_compartment(Some(support::compartment_without_source(1)));
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Activate(Some(&tm), 8) }.unwrap();
    set_hotkey_factory(None);
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert!(
            st.openclose.is_none(),
            "compartment 沒有 ITfSource 不能存 openclose"
        );
        assert_eq!(st.openclose_value, 0);
    }
    assert_eq!(host.key_advised.borrow().as_slice(), &[(8, true)]);
    unsafe { processor.Deactivate() }.unwrap();
    assert_eq!(
        host.unadvised.borrow().as_slice(),
        &[1],
        "thread mgr sink 照常解除；compartment 沒有 sink 可解除"
    );

    // thread mgr 的 AdviseSink 失敗：cookie 是 TF_INVALID_COOKIE，Deactivate 不 UnadviseSink。
    let (service, _mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    fake_activate_factory(&log);
    let (tm, host) = support::activate_thread_mgr(None);
    host.fail_advise_sink.set(true);
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Activate(Some(&tm), 7) }.unwrap();
    set_hotkey_factory(None);
    {
        let st = service.state.borrow();
        assert!(st.thread_mgr.is_some());
        assert_eq!(st.thread_mgr_cookie, TF_INVALID_COOKIE);
    }
    assert!(host.advised.borrow().is_empty());
    unsafe { processor.Deactivate() }.unwrap();
    assert!(
        host.unadvised.borrow().is_empty(),
        "無效 cookie 不呼叫 UnadviseSink"
    );
    assert_eq!(host.items_removed.get(), 1);
}

#[test]
fn deactivate_without_activated_clears_hotkey_safely() {
    let (service, mock) = service_with_mock();
    let log = Rc::new(HotkeyLog::default());
    install_fake_hotkey(&service, &log);
    assert!(!service.activated.get());
    let processor: ITfTextInputProcessor = service.to_interface();
    unsafe { processor.Deactivate() }.unwrap();
    assert!(
        service.state.borrow().hotkey.is_none(),
        "Activate 中途失敗留下的熱鍵執行緒也要收掉"
    );
    assert_eq!(log.disabled.get(), 0, "早退不呼叫 disable");
    assert!(support::requests(&mock).is_empty());
}

#[test]
fn activate_ex_maps_secure_and_ui_element_flags() {
    let cases = [
        (0u32, false, false),
        (TF_TMAE_SECUREMODE, true, false),
        (TF_TMAE_UIELEMENTENABLEDONLY, false, true),
        (
            TF_TMAE_SECUREMODE | TF_TMAE_UIELEMENTENABLEDONLY,
            true,
            true,
        ),
        // Windows Terminal：自己呼叫 ActivateEx，旗標 0x40000040（CONSOLE|IMMERSIVE），
        // 既不是 secure 也不是 UI-less。
        (0x4000_0040, false, false),
    ];
    for (flags, secure, ui_less) in cases {
        let (service, _mock) = service_with_mock();
        let log = Rc::new(HotkeyLog::default());
        fake_activate_factory(&log);
        let comp = support::compartment(Some(1));
        let (tm, host) = support::activate_thread_mgr(Some(&comp));
        let ex: ITfTextInputProcessorEx = service.to_interface();
        unsafe { ex.ActivateEx(Some(&tm), 11, flags) }.unwrap();
        set_hotkey_factory(None);
        {
            let st = service.state.borrow();
            assert_eq!(st.secure, secure, "flags={flags:#x} secure");
            assert_eq!(st.ui_less, ui_less, "flags={flags:#x} ui_less");
            assert_eq!(st.activate_flags, flags, "flags={flags:#x} 原樣保留");
        }
        assert!(service.activated.get());
        assert_eq!(host.key_advised.borrow().as_slice(), &[(11, true)]);
        unsafe { ex.Deactivate() }.unwrap();
        assert!(!service.activated.get());
    }
}

// ---------------------------------------------------------------------------
// 7. ITfCompositionSink::OnCompositionTerminated
// ---------------------------------------------------------------------------

#[test]
fn composition_terminated_early_returns_do_nothing() {
    let (service, mock) = service_with_mock();
    let sink: ITfCompositionSink = service.to_interface();
    let comp = stub_composition();
    let other = stub_composition();

    // ending_composition 期間：連通知都不處理。
    {
        let mut st = service.state.borrow_mut();
        st.composition = Some(comp.clone());
        st.composition_applied = true;
        st.presented = composing_snapshot();
        st.ending_composition.set(true);
        st.completing = Some(CompletingState {
            composition: Some(comp.clone()),
            terminated: false,
        });
    }
    unsafe { sink.OnCompositionTerminated(0, &comp) }.unwrap();
    {
        let st = service.state.borrow();
        assert!(st.composition.is_some());
        assert!(st.composing());
        assert!(!st.completing.as_ref().is_some_and(|state| state.terminated));
    }
    {
        let mut st = service.state.borrow_mut();
        st.ending_composition.set(false);
        st.completing = None;
    }

    // state 沒有組字。
    {
        let mut st = service.state.borrow_mut();
        st.composition = None;
        st.composition_applied = false;
        st.presented = Snapshot::default();
    }
    unsafe { sink.OnCompositionTerminated(0, &comp) }.unwrap();
    assert!(service.state.borrow().composition.is_none());

    // 通知的組字與 state 記的不同：不動 state。
    {
        let mut st = service.state.borrow_mut();
        st.composition = Some(other.clone());
        st.composition_applied = true;
        st.presented = composing_snapshot();
    }
    unsafe { sink.OnCompositionTerminated(0, &comp) }.unwrap();
    {
        let st = service.state.borrow();
        assert!(st.composition.is_some(), "不同組字不處理");
        assert!(st.composing());
    }
    assert!(
        support::requests(&mock).is_empty(),
        "早退不送任何請求：{:?}",
        support::requests(&mock)
    );
}

#[test]
fn composition_terminated_by_host_forgets_candidates_and_sends_cancel() {
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let comp = stub_composition();
    {
        let mut st = service.state.borrow_mut();
        st.composition = Some(comp.clone());
        st.composition_applied = true;
        st.presented = composing_snapshot();
        st.shown = Some(shown_for_test(&ctx));
        st.anchor = Some(windows::Win32::Foundation::RECT {
            left: 1,
            top: 2,
            right: 3,
            bottom: 4,
        });
        st.left_from = Some(ctx.clone());
    }
    {
        let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        engine.reply_host_event("cancel", support::consume(""));
    }
    let sink: ITfCompositionSink = service.to_interface();
    unsafe { sink.OnCompositionTerminated(0, &comp) }.unwrap();
    {
        let st = service.state.borrow();
        assert!(st.composition.is_none());
        assert!(!st.composition_applied);
        assert!(!st.composing(), "presented 要清成預設畫面");
        assert!(st.shown.is_none(), "forget_candidates 要收候選窗");
        assert!(st.anchor.is_none());
        assert!(st.left_from.is_none());
    }
    let cancels = support::host_requests(&mock, "cancel");
    assert_eq!(cancels.len(), 1, "宿主終止組字要送 CompositionTerminated");
    assert_eq!(cancels[0]["op"], "host");
    assert_eq!(cancels[0]["event"]["kind"], "cancel");
}

#[test]
fn composition_terminated_by_cuas_keeps_guard_terminated_and_skips_cancel() {
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    let comp = stub_composition();
    {
        let mut st = service.state.borrow_mut();
        st.composition = Some(comp.clone());
        st.composition_applied = true;
        st.completing = Some(CompletingState {
            composition: Some(comp.clone()),
            terminated: false,
        });
        st.presented = composing_snapshot();
        st.shown = Some(shown_for_test(&ctx));
        st.anchor = Some(windows::Win32::Foundation::RECT {
            left: 1,
            top: 2,
            right: 3,
            bottom: 4,
        });
        st.left_from = Some(ctx.clone());
    }
    let sink: ITfCompositionSink = service.to_interface();
    unsafe { sink.OnCompositionTerminated(0, &comp) }.unwrap();
    {
        let st = service.state.borrow();
        assert!(st.composition.is_none());
        assert!(!st.composition_applied);
        assert!(
            st.completing.as_ref().is_some_and(|state| state.terminated),
            "by_cuas 要記下 terminated"
        );
        assert!(st.shown.is_none());
        assert!(st.anchor.is_none());
        assert!(st.left_from.is_none());
        assert!(!st.composing());
    }
    assert!(
        support::requests(&mock).is_empty(),
        "by_cuas 不送取消：{:?}",
        support::requests(&mock)
    );
}

// ---------------------------------------------------------------------------
// 8. ja_live_idle／ja_live_idle_poll／schedule_ja_live_idle 正向路徑
// ---------------------------------------------------------------------------

#[test]
fn ja_live_idle_skips_without_composition_english_shown_or_context() {
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    install_focus(&service, Some(&ctx));

    // 沒有組字。
    service.ja_live_idle();
    assert!(service.state.borrow().idle_ticket.is_none());

    // 有組字，但沒有焦點 context。
    service.state.borrow_mut().set_composing_for_test(true);
    service.state.borrow_mut().thread_mgr = None;
    service.ja_live_idle();
    assert!(service.state.borrow().idle_ticket.is_none());

    // 有組字與 context，但候選窗開著（shown）。
    install_focus(&service, Some(&ctx));
    service.state.borrow_mut().shown = Some(shown_for_test(&ctx));
    service.ja_live_idle();
    assert!(service.state.borrow().idle_ticket.is_none());
    service.state.borrow_mut().shown = None;

    // 引擎不在（connect 失敗）：idle_start 直接放棄，不送請求。
    {
        let (service, mock) = service_with_mock();
        install_focus(&service, Some(&ctx));
        service.state.borrow_mut().set_composing_for_test(true);
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .down = true;
        service.ja_live_idle();
        assert!(service.state.borrow().idle_ticket.is_none());
        assert!(support::host_requests(&mock, "idle").is_empty());
    }

    // 英文模式。
    support::script_toggle(&mock, support::toggle_english(true));
    service.toggle_mode();
    assert!(service.state.borrow().session.english());
    service.state.borrow_mut().set_composing_for_test(true);
    service.ja_live_idle();
    assert!(service.state.borrow().idle_ticket.is_none());
    assert!(
        support::host_requests(&mock, "idle").is_empty(),
        "以上情況都不能送 idle"
    );
}

#[test]
fn ja_live_idle_starts_and_polls_until_complete() {
    let (_doc, ctx) = support::host(support::Sync::Run);
    let (service, mock) = service_with_mock();
    install_focus(&service, Some(&ctx));
    service.state.borrow_mut().set_composing_for_test(true);

    // state 被別的呼叫借用時 try_borrow_mut 失敗：直接返回，不送請求。
    {
        let _held = service.state.borrow();
        service.ja_live_idle();
    }
    assert!(service.state.borrow().idle_ticket.is_none());
    assert!(support::host_requests(&mock, "idle").is_empty());

    support::script_idle(&mock, support::consume("你"));

    service.ja_live_idle();
    let idles = support::host_requests(&mock, "idle");
    assert_eq!(
        idles.len(),
        1,
        "有組字、非候選、中文、有 context 要送一次 idle：{:?}",
        support::requests(&mock)
    );
    assert_eq!(idles[0]["op"], "host");
    assert_eq!(idles[0]["event"]["kind"], "idle");
    assert!(service.state.borrow().idle_ticket.is_some());

    // 前一次還在等時不重送。
    service.ja_live_idle();
    assert_eq!(support::host_requests(&mock, "idle").len(), 1);

    service.ja_live_idle_poll();
    assert!(service.state.borrow().idle_ticket.is_none());
    assert_eq!(
        service.state.borrow().presented.text(),
        "你",
        "idle 的回應要套用到畫面"
    );
    assert!(service.state.borrow().composing());
}

#[test]
fn ja_live_idle_poll_handles_pending_lost_stale_and_timeout() {
    // Pending → Lost。
    {
        let (_doc, ctx) = support::host(support::Sync::Run);
        let (service, mock) = service_with_mock();
        install_focus(&service, Some(&ctx));
        service.state.borrow_mut().set_composing_for_test(true);
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .idle_pending = true;
        service.ja_live_idle();
        assert!(service.state.borrow().idle_ticket.is_some());
        service.ja_live_idle_poll();
        assert!(
            service.state.borrow().idle_ticket.is_some(),
            "Pending 時保留 ticket 等下一次輪詢"
        );
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .idle_pending = false;
        service.ja_live_idle_poll();
        assert!(
            service.state.borrow().idle_ticket.is_none(),
            "Lost 要清掉 ticket"
        );
        assert_eq!(support::host_requests(&mock, "idle").len(), 1);
    }

    // Stale：送出 idle 後狀態變過（toggle 讓 Session epoch +1）。
    {
        let (_doc, ctx) = support::host(support::Sync::Run);
        let (service, mock) = service_with_mock();
        install_focus(&service, Some(&ctx));
        service.state.borrow_mut().set_composing_for_test(true);
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .idle_pending = true;
        service.ja_live_idle();
        assert!(service.state.borrow().idle_ticket.is_some());
        support::script_toggle(&mock, support::toggle_english(false));
        service.toggle_mode();
        service.ja_live_idle_poll();
        assert!(
            service.state.borrow().idle_ticket.is_none(),
            "狀態變過要丟棄 stale 回應"
        );
    }

    // 逾時：超過 IDLE_TIMEOUT_MS 就放棄，保留組字。
    {
        let (_doc, ctx) = support::host(support::Sync::Run);
        let (service, mock) = service_with_mock();
        install_focus(&service, Some(&ctx));
        service.state.borrow_mut().set_composing_for_test(true);
        mock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .idle_pending = true;
        service.ja_live_idle();
        {
            let mut st = service.state.borrow_mut();
            let ticket = st.idle_ticket.take().expect("要先有 ticket");
            st.idle_ticket = Some((
                ticket.0,
                Instant::now()
                    - Duration::from_millis(crate::ipc_budget::IDLE_TIMEOUT_MS as u64 + 1),
            ));
        }
        service.ja_live_idle_poll();
        assert!(
            service.state.borrow().idle_ticket.is_none(),
            "逾時要停止輪詢"
        );
        assert!(service.state.borrow().composing(), "逾時不能清掉組字");
        assert_eq!(support::host_requests(&mock, "idle").len(), 1);
    }

    // 沒有 ticket：取消候選窗上的輪詢計時器。
    {
        let (service, _mock) = service_with_mock();
        let window = crate::candidate::CandidateWindow::new(&service).expect("候選回呼視窗");
        service.state.borrow_mut().callback = Some(window);
        let _ = crate::candidate::take_timer_log_for_test();
        service.ja_live_idle_poll();
        assert!(service.state.borrow().idle_ticket.is_none());
        assert!(
            crate::candidate::take_timer_log_for_test().contains(&"cancel_ja_live_idle"),
            "沒有 ticket 要取消輪詢計時器"
        );

        // state 被獨占借用時 try_borrow 失敗：直接返回，不碰計時器。
        {
            let _held = service.state.borrow_mut();
            service.ja_live_idle_poll();
        }
        assert!(crate::candidate::take_timer_log_for_test().is_empty());
    }
}

#[test]
fn schedule_ja_live_idle_chooses_idle_timer_and_abandons_old_ticket() {
    let composing = composing_snapshot();

    // 沒有候選回呼視窗：不排 timer、不 panic。
    let (service, _mock) = service_with_mock();
    let _ = crate::candidate::take_timer_log_for_test();
    service.schedule_ja_live_idle(&composing);
    assert!(crate::candidate::take_timer_log_for_test().is_empty());

    // state 被獨占借用時 try_borrow_mut 失敗：直接返回。
    {
        let _held = service.state.borrow_mut();
        service.schedule_ja_live_idle(&composing);
    }
    assert!(crate::candidate::take_timer_log_for_test().is_empty());

    let (service, mock) = service_with_mock();
    let window = crate::candidate::CandidateWindow::new(&service).expect("候選回呼視窗");
    service.state.borrow_mut().callback = Some(window);

    let _ = crate::candidate::take_timer_log_for_test();
    service.schedule_ja_live_idle(&composing);
    assert_eq!(
        crate::candidate::take_timer_log_for_test(),
        vec!["ja_live_idle_later"],
        "組字中、非候選、非英文、shown=None 要排 idle 計時器"
    );

    // 任一條件不成立就取消計時器。
    let not_eligible = [
        Snapshot {
            ok: false,
            ..composing.clone()
        },
        Snapshot::default(),
        Snapshot {
            navigating: true,
            ..composing.clone()
        },
        Snapshot {
            menu: Some(crate::session::MenuState::default()),
            ..composing.clone()
        },
    ];
    for snapshot in not_eligible {
        let _ = crate::candidate::take_timer_log_for_test();
        service.schedule_ja_live_idle(&snapshot);
        assert_eq!(
            crate::candidate::take_timer_log_for_test(),
            vec!["cancel_ja_live_idle"],
            "條件不符要取消 idle 計時器"
        );
    }

    let (_doc, ctx) = support::host(support::Sync::Run);
    service.state.borrow_mut().shown = Some(shown_for_test(&ctx));
    let _ = crate::candidate::take_timer_log_for_test();
    service.schedule_ja_live_idle(&composing);
    assert_eq!(
        crate::candidate::take_timer_log_for_test(),
        vec!["cancel_ja_live_idle"],
        "shown 開著要取消 idle 計時器"
    );
    service.state.borrow_mut().shown = None;

    // 已有非同步 idle 在等：schedule 先 abandon，再依條件排 timer。
    install_focus(&service, Some(&ctx));
    service.state.borrow_mut().set_composing_for_test(true);
    mock.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .idle_pending = true;
    service.ja_live_idle();
    assert!(service.state.borrow().idle_ticket.is_some());
    let _ = crate::candidate::take_timer_log_for_test();
    service.schedule_ja_live_idle(&composing);
    assert!(
        service.state.borrow().idle_ticket.is_none(),
        "schedule 要作廢前一次還在等的 idle ticket"
    );
    assert_eq!(
        crate::candidate::take_timer_log_for_test(),
        vec!["ja_live_idle_later"]
    );
    assert_eq!(
        support::host_requests(&mock, "idle").len(),
        1,
        "schedule 自己不送 idle"
    );
}
