//! T8a host 測試共用的兩個假物件，刻意分開：
//!
//! 1. **假系統宿主**（本檔上半）：0c `edit.rs` 假文件／context 的 `Ref<T>` 版。
//!    它模擬 TSF 宿主那一側——文件文字與插入點、edit session 的同步／拒絕／
//!    假成功、InputScope（一般文字欄位）、view／caret 版面、組字範圍與終止、
//!    SetText 寫入失敗。測試用它驅動 `TextService` 的回呼，再看外殼寫進文件
//!    的組字與提交文字。
//! 2. **mock 引擎後端**（本檔下半，實作在 [`crate::mock_backend`]）：只記錄
//!    TSF 送出的協定請求，回傳測試排定的回應。它不做任何引擎決策。
//!
//! 引擎決策（按鍵路由、組字、候選、隱私政策、學習）的正確性由 `ht-engine` 的
//! host 測試負責；這裡只驗 adapter。Windows-only 的回呼（真的 COM 邊界、
//! 語言列、UIElement 的實際畫面）Linux 驗不到，報告會列出來。
#![allow(dead_code)]

use super::*;
use serde_json::Value;
use std::collections::VecDeque;

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, LPARAM, S_OK, WPARAM};
use windows::Win32::System::Com::{CoTaskMemAlloc, IDataObject, IEnumGUID};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{
    IEnumITfCompositionView, IEnumTfContextViews, IEnumTfContexts, IEnumTfDocumentMgrs,
    IEnumTfFunctionProviders, IEnumTfLangBarItems, IEnumTfProperties, IEnumTfRanges,
    ITfCompartment, ITfCompartmentMgr, ITfCompartmentMgr_Impl, ITfCompartment_Impl,
    ITfCompositionSink_Impl, ITfCompositionView, ITfComposition_Impl, ITfContextComposition,
    ITfContextComposition_Impl, ITfContextView, ITfContextView_Impl, ITfContext_Impl,
    ITfDocumentMgr, ITfDocumentMgr_Impl, ITfEditRecord, ITfEditRecord_Impl, ITfEditSession,
    ITfFunctionProvider, ITfInputScope, ITfInputScope_Impl, ITfInsertAtSelection,
    ITfInsertAtSelection_Impl, ITfKeyEventSink, ITfKeystrokeMgr, ITfKeystrokeMgr_Impl,
    ITfLangBarItem, ITfLangBarItemMgr, ITfLangBarItemMgr_Impl, ITfProperty, ITfRange,
    ITfRangeBackup, ITfRange_Impl, ITfReadOnlyProperty, ITfReadOnlyProperty_Impl, ITfSource,
    ITfSource_Impl, ITfThreadMgr, ITfThreadMgr_Impl, InputScope, TfAnchor, TfGravity, TfShiftDir,
    GET_TEXT_AND_PROPERTY_UPDATES_FLAGS, GUID_PROP_INPUTSCOPE, INSERT_TEXT_AT_SELECTION_FLAGS,
    IS_DEFAULT, TF_ANCHOR_START, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_E_SYNCHRONOUS, TF_HALTCOND, TF_LANGBARITEMINFO, TF_PRESERVEDKEY, TF_SELECTION,
    TF_SELECTIONSTYLE, TF_S_ASYNC, TS_E_NOLAYOUT, TS_STATUS,
};
use windows_core::{AsImpl, IUnknown, OutRef, Ref, BOOL, BSTR, GUID, HRESULT, PCWSTR, PWSTR};

/// 宿主怎麼處理 edit session。
///
/// 唯讀的 edit session（欄位政策 probe、版面重查）一律照這個模式處理：假宿主沒有事件
/// 迴圈，按鍵 callback 需要當下的欄位判定，不能把 probe 排進佇列。只有讀寫的
/// （提交 fallback、候選點選）才在 TF_ES_SYNC 以外排隊。
#[derive(Clone, Copy)]
pub(crate) enum Sync {
    /// 照常執行，回傳 DoEditSession 的結果。
    Run,
    /// 不在按鍵回呼內：不執行，回 TF_E_SYNCHRONOUS。
    Refuse,
    /// 執行了，卻回報失敗（RequestEditSession 本身回錯誤）。
    RunButReport,
}

/// 宿主的版面（GetActiveView／GetTextExt）。
#[derive(Clone, Copy)]
enum Layout {
    /// 沒有 view。
    NoView,
    /// Chromium 剛打的字還沒排版：GetTextExt 回 TS_E_NOLAYOUT。
    NotReady,
    /// GetTextExt 成功但矩形是空的。
    Empty,
    /// 排好了：第 n 個 UTF-16 位置的游標在 x = 100 + 10n。
    Ready,
}

/// 下一次 SetText 怎麼失敗（只作用一次）。
#[derive(Clone, Copy)]
enum SetTextFailure {
    /// 文字寫進去了，卻回報失敗。
    Written,
    /// 沒寫入就回報失敗。
    Dropped,
}

/// 假文件：UTF-16 文字與插入點，以及可注入的失敗。非同步 edit session 先排隊，由測試決定何時執行。
pub(crate) struct Doc {
    text: RefCell<Vec<u16>>,
    caret: Cell<usize>,
    sync: Cell<Sync>,
    fail_end: Cell<bool>,
    fail_select: Cell<bool>,
    fail_set_text: Cell<Option<SetTextFailure>>,
    ended: Cell<u32>,
    /// GetText 被呼叫的次數（讀回確認）。
    reads: Cell<u32>,
    queued: RefCell<VecDeque<ITfEditSession>>,
    layout: Cell<Layout>,
    /// GetTextExt 與 GetSelection 被呼叫的次數（每鍵不做多餘的查詢）。
    extents: Cell<u32>,
    selections: Cell<u32>,
    /// GetStatus 的 dwDynamicFlags（欄位政策看 TF_SD_READONLY）。
    dynamic: Cell<u32>,
    /// 外殼交給宿主的文字指標（InsertTextAtSelection、SetText）；宿主可能真的去讀（#210）。
    text_args: RefCell<Vec<(usize, i32)>>,
    /// GetStatus 的 dwStaticFlags（#260：IMM32 程式經系統相容層的暫時 context 是 TS_SS_TRANSITORY）。
    pub(crate) static_flags: Cell<u32>,
    /// 進行中的組字範圍（StartComposition 到 EndComposition）。
    live: RefCell<Option<Rc<Span>>>,
    /// 指定 view 的視窗（#66）：None 時 GetActiveView 照 `layout`；Some(h) 時一律回一個 view，GetWnd 回 h（可以是 0）。
    pub(crate) view: Cell<Option<windows::Win32::Foundation::HWND>>,
}

impl Doc {
    /// 進行中的組字區文字（沒有組字就是空字串）。
    pub(crate) fn composing_text(&self) -> String {
        let text = self.text.borrow();
        match self.live.borrow().as_ref() {
            Some(span) => String::from_utf16(&text[span.start.get()..span.end.get()]).unwrap(),
            None => String::new(),
        }
    }
    /// 有沒有進行中的組字範圍。
    pub(crate) fn composing(&self) -> bool {
        self.live.borrow().is_some()
    }
    /// 把進行中的組字區文字換成別的內容（測試：組字區與引擎要送出的文字不同時，外殼得先換成送出文字，#66）。
    pub(crate) fn overwrite_composing(&self, new: &str) {
        let span = self.live.borrow().clone().expect("要在組字中");
        let new: Vec<u16> = new.encode_utf16().collect();
        let mut text = self.text.borrow_mut();
        let (s, e) = (span.start.get(), span.end.get());
        text.splice(s..e, new.iter().copied());
        span.end.set(s + new.len());
    }
    /// 結束組字、文字留在文件裡成為已提交（系統相容層替程式完成組字，#66）。
    pub(crate) fn end_composition(&self) {
        *self.live.borrow_mut() = None;
    }
    /// 測試：目前排隊中的非同步 edit session 數量。
    pub(crate) fn pending_edits(&self) -> usize {
        self.queued.borrow().len()
    }
    /// 測試：把文件設成唯讀（欄位政策會明確 Blocked）。
    pub(crate) fn set_read_only(&self, on: bool) {
        self.dynamic.set(if on {
            windows::Win32::UI::TextServices::TF_SD_READONLY
        } else {
            0
        });
    }
    /// 測試：GetTextExt 有實際版面（`OnLayoutChange` 重查位置用）。
    pub(crate) fn layout_ready(&self) {
        self.layout.set(Layout::Ready);
    }
    /// 已提交的文字：整份文件扣掉進行中的組字。IMM32 程式只看得到這部分（系統相容層的結果字串）。
    pub(crate) fn committed(&self) -> String {
        let text = self.text.borrow();
        let (s, e) = match self.live.borrow().as_ref() {
            Some(span) => (span.start.get(), span.end.get()),
            None => (text.len(), text.len()),
        };
        String::from_utf16(&text[..s]).unwrap() + &String::from_utf16(&text[e..]).unwrap()
    }
}

struct Span {
    start: Cell<usize>,
    end: Cell<usize>,
}

fn span(start: usize, end: usize) -> Rc<Span> {
    Rc::new(Span {
        start: Cell::new(start),
        end: Cell::new(end),
    })
}

#[implement(ITfRange)]
struct FakeRange {
    doc: Rc<Doc>,
    span: Rc<Span>,
}

fn range(doc: &Rc<Doc>, span: Rc<Span>) -> ITfRange {
    ComObject::new(FakeRange {
        doc: doc.clone(),
        span,
    })
    .into_interface()
}

impl ITfRange_Impl for FakeRange_Impl {
    fn GetText(
        &self,
        _: u32,
        _: u32,
        out: PWSTR,
        cch: u32,
        fetched: *mut u32,
    ) -> windows_core::Result<()> {
        self.doc.reads.set(self.doc.reads.get() + 1);
        let text = self.doc.text.borrow();
        let part = &text[self.span.start.get()..self.span.end.get()];
        let n = part.len().min(cch as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(part.as_ptr(), out.0, n);
            *fetched = n as u32;
        }
        Ok(())
    }
    fn SetText(&self, _: u32, _: u32, text: &PCWSTR, cch: i32) -> windows_core::Result<()> {
        self.doc.text_args.borrow_mut().push((text.0 as usize, cch));
        let failure = self.doc.fail_set_text.take();
        if let Some(SetTextFailure::Dropped) = failure {
            return Err(E_FAIL.into());
        }
        let new: Vec<u16> = if cch > 0 {
            unsafe { std::slice::from_raw_parts(text.0, cch as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let (s, e) = (self.span.start.get(), self.span.end.get());
        self.doc.text.borrow_mut().splice(s..e, new.iter().copied());
        self.span.end.set(s + new.len());
        match failure {
            Some(SetTextFailure::Written) => Err(E_FAIL.into()),
            _ => Ok(()),
        }
    }
    fn GetFormattedText(&self, _: u32) -> windows_core::Result<IDataObject> {
        Err(E_NOTIMPL.into())
    }
    fn GetEmbedded(
        &self,
        _: u32,
        _: *const GUID,
        _: *const GUID,
    ) -> windows_core::Result<IUnknown> {
        Err(E_NOTIMPL.into())
    }
    fn InsertEmbedded(&self, _: u32, _: u32, _: Ref<IDataObject>) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ShiftStart(
        &self,
        _: u32,
        cch: i32,
        moved: *mut i32,
        _: *const TF_HALTCOND,
    ) -> windows_core::Result<()> {
        let from = self.span.start.get() as i32;
        let to = (from + cch).clamp(0, self.span.end.get() as i32);
        self.span.start.set(to as usize);
        unsafe { moved.write(to - from) };
        Ok(())
    }
    fn ShiftEnd(
        &self,
        _: u32,
        cch: i32,
        moved: *mut i32,
        _: *const TF_HALTCOND,
    ) -> windows_core::Result<()> {
        let from = self.span.end.get() as i32;
        let to = (from + cch).clamp(
            self.span.start.get() as i32,
            self.doc.text.borrow().len() as i32,
        );
        self.span.end.set(to as usize);
        unsafe { moved.write(to - from) };
        Ok(())
    }
    fn ShiftStartToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ShiftEndToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ShiftStartRegion(&self, _: u32, _: TfShiftDir) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn ShiftEndRegion(&self, _: u32, _: TfShiftDir) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn IsEmpty(&self, _: u32) -> windows_core::Result<BOOL> {
        Ok((self.span.start.get() == self.span.end.get()).into())
    }
    fn Collapse(&self, _: u32, anchor: TfAnchor) -> windows_core::Result<()> {
        if anchor == TF_ANCHOR_START {
            self.span.end.set(self.span.start.get());
        } else {
            self.span.start.set(self.span.end.get());
        }
        Ok(())
    }
    fn IsEqualStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn IsEqualEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn CompareStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn CompareEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> windows_core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn AdjustForInsert(&self, _: u32, _: u32) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn GetGravity(&self, _: *mut TfGravity, _: *mut TfGravity) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetGravity(&self, _: u32, _: TfGravity, _: TfGravity) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Clone(&self) -> windows_core::Result<ITfRange> {
        Ok(range(
            &self.doc,
            span(self.span.start.get(), self.span.end.get()),
        ))
    }
    fn GetContext(&self) -> windows_core::Result<ITfContext> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(ITfComposition)]
struct FakeComposition {
    doc: Rc<Doc>,
    span: Rc<Span>,
}

impl ITfComposition_Impl for FakeComposition_Impl {
    fn GetRange(&self) -> windows_core::Result<ITfRange> {
        Ok(range(&self.doc, self.span.clone()))
    }
    fn ShiftStart(&self, _: u32, _: Ref<ITfRange>) -> windows_core::Result<()> {
        Ok(())
    }
    fn ShiftEnd(&self, _: u32, _: Ref<ITfRange>) -> windows_core::Result<()> {
        Ok(())
    }
    fn EndComposition(&self, _: u32) -> windows_core::Result<()> {
        if self.doc.fail_end.get() {
            return Err(E_FAIL.into());
        }
        self.doc.ended.set(self.doc.ended.get() + 1);
        let mut live = self.doc.live.borrow_mut();
        if live.as_ref().is_some_and(|l| Rc::ptr_eq(l, &self.span)) {
            *live = None;
        }
        Ok(())
    }
}

#[implement(ITfContext, ITfInsertAtSelection, ITfContextComposition)]
struct FakeContext {
    doc: Rc<Doc>,
}

impl ITfContext_Impl for FakeContext_Impl {
    fn RequestEditSession(
        &self,
        _: u32,
        session: Ref<ITfEditSession>,
        flags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    ) -> windows_core::Result<HRESULT> {
        let session = session.ok()?.clone();
        // 唯讀的 edit session（欄位政策 probe、版面重查）即使宿主允許非同步，也直接依
        // `sync` 模式執行：假宿主沒有事件迴圈可以稍後跑，而欄位政策要在按鍵 callback
        // 內拿到當下的判定。讀寫的（提交 fallback、候選點選）照舊排隊。
        let read_only = flags.0 & TF_ES_READWRITE.0 == TF_ES_READ.0;
        if flags.0 & TF_ES_SYNC.0 == 0 && !read_only {
            self.doc.queued.borrow_mut().push_back(session);
            return Ok(TF_S_ASYNC);
        }
        match self.doc.sync.get() {
            Sync::Refuse => Ok(TF_E_SYNCHRONOUS),
            Sync::Run => Ok(match unsafe { session.DoEditSession(1) } {
                Ok(()) => S_OK,
                Err(e) => e.code(),
            }),
            Sync::RunButReport => {
                let _ = unsafe { session.DoEditSession(1) };
                Err(E_FAIL.into())
            }
        }
    }
    fn InWriteSession(&self, _: u32) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn GetSelection(
        &self,
        _: u32,
        _: u32,
        count: u32,
        selection: *mut TF_SELECTION,
        fetched: *mut u32,
    ) -> windows_core::Result<()> {
        self.doc.selections.set(self.doc.selections.get() + 1);
        if count == 0 {
            return Err(E_NOTIMPL.into());
        }
        // 插入點是空範圍；欄位政策的 probe 只需要一個範圍去查 InputScope，
        // 版面重查也只看這個範圍的位置。
        let at = self.doc.caret.get();
        let range = range(&self.doc, span(at, at));
        unsafe {
            selection.write(TF_SELECTION {
                range: std::mem::ManuallyDrop::new(Some(range)),
                style: TF_SELECTIONSTYLE::default(),
            });
            fetched.write(1);
        }
        Ok(())
    }
    fn SetSelection(
        &self,
        _: u32,
        count: u32,
        selection: *const TF_SELECTION,
    ) -> windows_core::Result<()> {
        if self.doc.fail_select.get() || count != 1 {
            return Err(E_FAIL.into());
        }
        let r = unsafe { (*selection).range.as_ref() }.ok_or(windows_core::Error::from(E_FAIL))?;
        let r: &FakeRange = unsafe { r.as_impl() };
        self.doc.caret.set(r.span.end.get());
        Ok(())
    }
    fn GetStart(&self, _: u32) -> windows_core::Result<ITfRange> {
        Err(E_NOTIMPL.into())
    }
    fn GetEnd(&self, _: u32) -> windows_core::Result<ITfRange> {
        Err(E_NOTIMPL.into())
    }
    fn GetActiveView(&self) -> windows_core::Result<ITfContextView> {
        match self.doc.layout.get() {
            Layout::NoView if self.doc.view.get().is_none() => Err(E_NOTIMPL.into()),
            _ => Ok(ComObject::new(FakeView {
                doc: self.doc.clone(),
            })
            .into_interface()),
        }
    }
    fn EnumViews(&self) -> windows_core::Result<IEnumTfContextViews> {
        Err(E_NOTIMPL.into())
    }
    fn GetStatus(&self) -> windows_core::Result<TS_STATUS> {
        Ok(TS_STATUS {
            dwDynamicFlags: self.doc.dynamic.get(),
            dwStaticFlags: self.doc.static_flags.get(),
        })
    }
    fn GetProperty(&self, _: *const GUID) -> windows_core::Result<ITfProperty> {
        Err(E_NOTIMPL.into())
    }
    fn GetAppProperty(&self, guid: *const GUID) -> windows_core::Result<ITfReadOnlyProperty> {
        // 欄位政策會問 GUID_PROP_INPUTSCOPE。假宿主明確回「一般文字欄位」（IS_DEFAULT），
        // 不能讓它失敗：讀不到是不確定，fail-closed 會把第一鍵擋下。
        if unsafe { *guid } != GUID_PROP_INPUTSCOPE {
            return Err(E_NOTIMPL.into());
        }
        Ok(ComObject::new(FakeInputScopeProperty).into_interface())
    }
    fn TrackProperties(
        &self,
        _: *const *const GUID,
        _: u32,
        _: *const *const GUID,
        _: u32,
    ) -> windows_core::Result<ITfReadOnlyProperty> {
        Err(E_NOTIMPL.into())
    }
    fn EnumProperties(&self) -> windows_core::Result<IEnumTfProperties> {
        Err(E_NOTIMPL.into())
    }
    fn GetDocumentMgr(&self) -> windows_core::Result<ITfDocumentMgr> {
        Err(E_NOTIMPL.into())
    }
    fn CreateRangeBackup(&self, _: u32, _: Ref<ITfRange>) -> windows_core::Result<ITfRangeBackup> {
        Err(E_NOTIMPL.into())
    }
}

impl ITfInsertAtSelection_Impl for FakeContext_Impl {
    fn InsertTextAtSelection(
        &self,
        _: u32,
        _: INSERT_TEXT_AT_SELECTION_FLAGS,
        text: &PCWSTR,
        cch: i32,
    ) -> windows_core::Result<ITfRange> {
        self.doc.text_args.borrow_mut().push((text.0 as usize, cch));
        let at = self.doc.caret.get();
        Ok(range(&self.doc, span(at, at)))
    }
    fn InsertEmbeddedAtSelection(
        &self,
        _: u32,
        _: u32,
        _: Ref<IDataObject>,
    ) -> windows_core::Result<ITfRange> {
        Err(E_NOTIMPL.into())
    }
}

impl ITfContextComposition_Impl for FakeContext_Impl {
    fn StartComposition(
        &self,
        _: u32,
        at: Ref<ITfRange>,
        _: Ref<ITfCompositionSink>,
    ) -> windows_core::Result<ITfComposition> {
        let at: &FakeRange = unsafe { at.ok()?.as_impl() };
        let live = span(at.span.start.get(), at.span.end.get());
        *self.doc.live.borrow_mut() = Some(live.clone());
        Ok(ComObject::new(FakeComposition {
            doc: self.doc.clone(),
            span: live,
        })
        .into_interface())
    }
    fn EnumCompositions(&self) -> windows_core::Result<IEnumITfCompositionView> {
        Err(E_NOTIMPL.into())
    }
    fn FindComposition(
        &self,
        _: u32,
        _: Ref<ITfRange>,
    ) -> windows_core::Result<IEnumITfCompositionView> {
        Err(E_NOTIMPL.into())
    }
    fn TakeOwnership(
        &self,
        _: u32,
        _: Ref<ITfCompositionView>,
        _: Ref<ITfCompositionSink>,
    ) -> windows_core::Result<ITfComposition> {
        Err(E_NOTIMPL.into())
    }
}

/// 假宿主的 InputScope 屬性：明確回報「一般可編輯欄位」（[`IS_DEFAULT`]），
/// 讓欄位政策 probe 得到 [`crate::privacy::Field::Open`]，而不是讀不到就 fail-closed。
#[implement(ITfReadOnlyProperty)]
struct FakeInputScopeProperty;

impl ITfReadOnlyProperty_Impl for FakeInputScopeProperty_Impl {
    fn GetType(&self) -> windows_core::Result<GUID> {
        Ok(GUID_PROP_INPUTSCOPE)
    }
    fn EnumRanges(
        &self,
        _: u32,
        _: OutRef<IEnumTfRanges>,
        _: Ref<ITfRange>,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetValue(&self, _: u32, _: Ref<ITfRange>) -> windows_core::Result<VARIANT> {
        let scope: IUnknown = ComObject::new(FakeInputScope).into_interface();
        Ok(VARIANT::from(scope))
    }
    fn GetContext(&self) -> windows_core::Result<ITfContext> {
        Err(E_NOTIMPL.into())
    }
}

/// 假宿主的 InputScope 清單：只有 [`IS_DEFAULT`]，不是密碼／PIN，也不是 IS_PRIVATE。
#[implement(ITfInputScope)]
struct FakeInputScope;

impl ITfInputScope_Impl for FakeInputScope_Impl {
    fn GetInputScopes(
        &self,
        out: *mut *mut InputScope,
        count: *mut u32,
    ) -> windows_core::Result<()> {
        let scopes = [IS_DEFAULT];
        unsafe {
            // 與真正的 TSF 一樣用 CoTaskMem；欄位政策查完會 CoTaskMemFree。
            let buf = CoTaskMemAlloc(std::mem::size_of_val(&scopes)).cast::<InputScope>();
            std::ptr::copy_nonoverlapping(scopes.as_ptr(), buf, scopes.len());
            out.write(buf);
            count.write(scopes.len() as u32);
        }
        Ok(())
    }
    fn GetPhrase(&self, _: *mut *mut BSTR, _: *mut u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetRegularExpression(&self) -> windows_core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetSRGS(&self) -> windows_core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetXML(&self) -> windows_core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(ITfContextView)]
struct FakeView {
    doc: Rc<Doc>,
}

fn caret_at(pos: usize) -> RECT {
    let left = 100 + 10 * pos as i32;
    RECT {
        left,
        top: 200,
        right: left + 1,
        bottom: 220,
    }
}

impl ITfContextView_Impl for FakeView_Impl {
    fn GetRangeFromPoint(
        &self,
        _: u32,
        _: *const windows::Win32::Foundation::POINT,
        _: u32,
    ) -> windows_core::Result<ITfRange> {
        Err(E_NOTIMPL.into())
    }
    fn GetTextExt(
        &self,
        _: u32,
        range: Ref<ITfRange>,
        rc: *mut RECT,
        clipped: *mut BOOL,
    ) -> windows_core::Result<()> {
        let range: &FakeRange = unsafe { range.ok()?.as_impl() };
        self.doc.extents.set(self.doc.extents.get() + 1);
        let rect = match self.doc.layout.get() {
            Layout::NotReady => return Err(TS_E_NOLAYOUT.into()),
            Layout::Empty | Layout::NoView => RECT::default(),
            Layout::Ready => caret_at(range.span.end.get()),
        };
        unsafe {
            rc.write(rect);
            clipped.write(BOOL(0));
        }
        Ok(())
    }
    fn GetScreenExt(&self) -> windows_core::Result<RECT> {
        Ok(RECT {
            left: 50,
            top: 180,
            right: 600,
            bottom: 240,
        })
    }
    fn GetWnd(&self) -> windows_core::Result<windows::Win32::Foundation::HWND> {
        Ok(self.doc.view.get().unwrap_or_default())
    }
}

#[implement(ITfCompositionSink)]
struct NullSink;
impl ITfCompositionSink_Impl for NullSink_Impl {
    fn OnCompositionTerminated(&self, _: u32, _: Ref<ITfComposition>) -> windows_core::Result<()> {
        Ok(())
    }
}

/// 文件原本是「前」、插入點在它後面。
pub(crate) fn host(sync: Sync) -> (Rc<Doc>, ITfContext) {
    let doc = Rc::new(Doc {
        text: RefCell::new("前".encode_utf16().collect()),
        caret: Cell::new(1),
        sync: Cell::new(sync),
        fail_end: Cell::new(false),
        fail_select: Cell::new(false),
        fail_set_text: Cell::new(None),
        ended: Cell::new(0),
        reads: Cell::new(0),
        queued: RefCell::new(VecDeque::new()),
        layout: Cell::new(Layout::NoView),
        extents: Cell::new(0),
        selections: Cell::new(0),
        dynamic: Cell::new(0),
        text_args: RefCell::new(Vec::new()),
        static_flags: Cell::new(0),
        live: RefCell::new(None),
        view: Cell::new(None),
    });
    let ctx = ComObject::new(FakeContext { doc: doc.clone() }).into_interface();
    (doc, ctx)
}

/// 執行排隊的非同步 edit session（宿主稍後才給寫入權限）。
pub(crate) fn drain(doc: &Doc) {
    loop {
        let next = doc.queued.borrow_mut().pop_front();
        let Some(session) = next else { break };
        let _ = unsafe { session.DoEditSession(2) };
    }
}

fn text(doc: &Doc) -> String {
    String::from_utf16(&doc.text.borrow()).unwrap()
}

// ---------------------------------------------------------------------------
// 假宿主的延伸：compartment（Ctrl+Space 鍵盤開關）、焦點文件管理員、
// edit record（OnEndEdit 的選取變更旗標）與語言列管理器。
// ---------------------------------------------------------------------------

struct CompartmentState {
    value: Cell<Option<i32>>,
    fail_set: Cell<bool>,
    sets: Cell<u32>,
    advised: RefCell<Vec<GUID>>,
    unadvised: RefCell<Vec<u32>>,
    next_cookie: Cell<u32>,
}

#[implement(ITfCompartment, ITfSource)]
struct FakeCompartment {
    state: Rc<CompartmentState>,
}

impl ITfSource_Impl for FakeCompartment_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<IUnknown>) -> windows_core::Result<u32> {
        if riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let _ = punk.ok()?;
        let cookie = self.state.next_cookie.get();
        self.state.next_cookie.set(cookie + 1);
        self.state.advised.borrow_mut().push(unsafe { *riid });
        Ok(cookie)
    }
    fn UnadviseSink(&self, cookie: u32) -> windows_core::Result<()> {
        self.state.unadvised.borrow_mut().push(cookie);
        Ok(())
    }
}

impl ITfCompartment_Impl for FakeCompartment_Impl {
    fn SetValue(&self, _: u32, pvarvalue: *const VARIANT) -> windows_core::Result<()> {
        if self.state.fail_set.get() {
            return Err(E_FAIL.into());
        }
        // service 寫入的永遠是 VT_I4（`VARIANT::from(1i32)`）。
        let value = unsafe {
            let variant = std::ptr::read(pvarvalue);
            variant.Anonymous.Anonymous.Anonymous.lVal
        };
        self.state.value.set(Some(value));
        self.state.sets.set(self.state.sets.get() + 1);
        Ok(())
    }
    fn GetValue(&self) -> windows_core::Result<VARIANT> {
        self.state
            .value
            .get()
            .map(VARIANT::from)
            .ok_or_else(|| E_FAIL.into())
    }
}

/// 假 compartment 的測試把手：接口給 `State.openclose`，把手改值／查 `SetValue` 次數。
pub(crate) struct Compartment {
    interface: ITfCompartment,
    state: Rc<CompartmentState>,
}

impl Compartment {
    pub(crate) fn interface(&self) -> ITfCompartment {
        self.interface.clone()
    }
    pub(crate) fn set(&self, value: Option<i32>) {
        self.state.value.set(value);
    }
    pub(crate) fn fail_set(&self, on: bool) {
        self.state.fail_set.set(on);
    }
    pub(crate) fn set_calls(&self) -> u32 {
        self.state.sets.get()
    }
    pub(crate) fn advised(&self) -> Vec<GUID> {
        self.state.advised.borrow().clone()
    }
    pub(crate) fn unadvised(&self) -> Vec<u32> {
        self.state.unadvised.borrow().clone()
    }
}

pub(crate) fn compartment(value: Option<i32>) -> Compartment {
    let state = Rc::new(CompartmentState {
        value: Cell::new(value),
        fail_set: Cell::new(false),
        sets: Cell::new(0),
        advised: RefCell::new(Vec::new()),
        unadvised: RefCell::new(Vec::new()),
        next_cookie: Cell::new(100),
    });
    let interface: ITfCompartment = ComObject::new(FakeCompartment {
        state: state.clone(),
    })
    .into_interface();
    Compartment { interface, state }
}

#[implement(ITfDocumentMgr)]
struct FakeDocumentMgr {
    top: RefCell<Option<ITfContext>>,
}

impl ITfDocumentMgr_Impl for FakeDocumentMgr_Impl {
    fn CreateContext(
        &self,
        _: u32,
        _: u32,
        _: Ref<IUnknown>,
        _: OutRef<ITfContext>,
        _: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Push(&self, _: Ref<ITfContext>) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Pop(&self, _: u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetTop(&self) -> windows_core::Result<ITfContext> {
        self.top.borrow().clone().ok_or_else(|| E_NOTIMPL.into())
    }
    fn GetBase(&self) -> windows_core::Result<ITfContext> {
        self.GetTop()
    }
    fn EnumContexts(&self) -> windows_core::Result<IEnumTfContexts> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(ITfThreadMgr)]
struct FakeThreadMgr {
    focus: RefCell<Option<ITfDocumentMgr>>,
}

impl ITfThreadMgr_Impl for FakeThreadMgr_Impl {
    fn Activate(&self) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn Deactivate(&self) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CreateDocumentMgr(&self) -> windows_core::Result<ITfDocumentMgr> {
        Err(E_NOTIMPL.into())
    }
    fn EnumDocumentMgrs(&self) -> windows_core::Result<IEnumTfDocumentMgrs> {
        Err(E_NOTIMPL.into())
    }
    fn GetFocus(&self) -> windows_core::Result<ITfDocumentMgr> {
        self.focus.borrow().clone().ok_or_else(|| E_NOTIMPL.into())
    }
    fn SetFocus(&self, pdimfocus: Ref<ITfDocumentMgr>) -> windows_core::Result<()> {
        *self.focus.borrow_mut() = pdimfocus.ok().ok().cloned();
        Ok(())
    }
    fn AssociateFocus(
        &self,
        _: windows::Win32::Foundation::HWND,
        _: Ref<ITfDocumentMgr>,
    ) -> windows_core::Result<ITfDocumentMgr> {
        Err(E_NOTIMPL.into())
    }
    fn IsThreadFocus(&self) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn GetFunctionProvider(
        &self,
        _: *const GUID,
    ) -> windows_core::Result<windows::Win32::UI::TextServices::ITfFunctionProvider> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFunctionProviders(&self) -> windows_core::Result<IEnumTfFunctionProviders> {
        Err(E_NOTIMPL.into())
    }
    fn GetGlobalCompartment(
        &self,
    ) -> windows_core::Result<windows::Win32::UI::TextServices::ITfCompartmentMgr> {
        Err(E_NOTIMPL.into())
    }
}

/// 假的 thread focus：`GetFocus()` 回一個 `GetTop()` 是 `ctx` 的文件管理員。
pub(crate) fn thread_mgr_focusing(ctx: Option<&ITfContext>) -> ITfThreadMgr {
    let doc: Option<ITfDocumentMgr> = ctx.map(|ctx| {
        ComObject::new(FakeDocumentMgr {
            top: RefCell::new(Some(ctx.clone())),
        })
        .into_interface()
    });
    ComObject::new(FakeThreadMgr {
        focus: RefCell::new(doc),
    })
    .into_interface()
}

#[implement(ITfEditRecord)]
struct FakeEditRecord {
    selection_changed: Option<bool>,
}

impl ITfEditRecord_Impl for FakeEditRecord_Impl {
    fn GetSelectionStatus(&self) -> windows_core::Result<BOOL> {
        self.selection_changed
            .map(|changed| BOOL(i32::from(changed)))
            .ok_or_else(|| E_FAIL.into())
    }
    fn GetTextAndPropertyUpdates(
        &self,
        _: GET_TEXT_AND_PROPERTY_UPDATES_FLAGS,
        _: *const *const GUID,
        _: u32,
    ) -> windows_core::Result<IEnumTfRanges> {
        Err(E_NOTIMPL.into())
    }
}

/// `None` 代表 `GetSelectionStatus` 失敗（service 要往保守方向當成有變更）。
pub(crate) fn edit_record(selection_changed: Option<bool>) -> ITfEditRecord {
    ComObject::new(FakeEditRecord { selection_changed }).into_interface()
}

#[implement(ITfLangBarItemMgr)]
struct FakeLangBarMgr;

impl ITfLangBarItemMgr_Impl for FakeLangBarMgr_Impl {
    fn EnumItems(&self) -> windows_core::Result<IEnumTfLangBarItems> {
        Err(E_NOTIMPL.into())
    }
    fn GetItem(
        &self,
        _: *const GUID,
    ) -> windows_core::Result<windows::Win32::UI::TextServices::ITfLangBarItem> {
        Err(E_NOTIMPL.into())
    }
    fn AddItem(
        &self,
        _: Ref<windows::Win32::UI::TextServices::ITfLangBarItem>,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn RemoveItem(
        &self,
        _: Ref<windows::Win32::UI::TextServices::ITfLangBarItem>,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn AdviseItemSink(
        &self,
        _: Ref<windows::Win32::UI::TextServices::ITfLangBarItemSink>,
        _: *mut u32,
        _: *const GUID,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnadviseItemSink(&self, _: u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemFloatingRect(
        &self,
        _: u32,
        _: *const GUID,
    ) -> windows_core::Result<windows::Win32::Foundation::RECT> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemsStatus(&self, _: u32, _: *const GUID, _: *mut u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemNum(&self) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn GetItems(
        &self,
        _: u32,
        _: OutRef<windows::Win32::UI::TextServices::ITfLangBarItem>,
        _: *mut TF_LANGBARITEMINFO,
        _: *mut u32,
        _: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn AdviseItemsSink(
        &self,
        _: u32,
        _: *const Option<windows::Win32::UI::TextServices::ITfLangBarItemSink>,
        _: *const GUID,
        _: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnadviseItemsSink(&self, _: u32, _: *const u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

pub(crate) fn lang_bar_mgr() -> windows::Win32::UI::TextServices::ITfLangBarItemMgr {
    ComObject::new(FakeLangBarMgr).into_interface()
}

// ---------------------------------------------------------------------------
// Activate／Deactivate 的假 thread manager：除了 ITfThreadMgr，再依需要揭露
// ITfKeystrokeMgr／ITfSource／ITfCompartmentMgr／ITfLangBarItemMgr。
// 每個介面組合是不同型別（`cast` 只看有沒有實作），對應 Activate 的錯誤分支。
// ---------------------------------------------------------------------------

/// Activate 成功路徑的呼叫紀錄與故障注入。
pub(crate) struct ActivateHost {
    pub(crate) key_advised: RefCell<Vec<(u32, bool)>>,
    pub(crate) key_unadvised: RefCell<Vec<u32>>,
    pub(crate) advised: RefCell<Vec<(GUID, u32)>>,
    pub(crate) unadvised: RefCell<Vec<u32>>,
    pub(crate) items_added: Cell<u32>,
    pub(crate) items_removed: Cell<u32>,
    pub(crate) fail_advise_key: Cell<bool>,
    pub(crate) fail_advise_sink: Cell<bool>,
    pub(crate) fail_add_item: Cell<bool>,
    compartment: Option<ITfCompartment>,
    next_cookie: Cell<u32>,
}

impl ActivateHost {
    fn new(compartment: Option<ITfCompartment>) -> Rc<ActivateHost> {
        Rc::new(ActivateHost {
            key_advised: RefCell::new(Vec::new()),
            key_unadvised: RefCell::new(Vec::new()),
            advised: RefCell::new(Vec::new()),
            unadvised: RefCell::new(Vec::new()),
            items_added: Cell::new(0),
            items_removed: Cell::new(0),
            fail_advise_key: Cell::new(false),
            fail_advise_sink: Cell::new(false),
            fail_add_item: Cell::new(false),
            compartment,
            next_cookie: Cell::new(1),
        })
    }
}

macro_rules! impl_minimal_thread_mgr {
    ($target:ty) => {
        impl ITfThreadMgr_Impl for $target {
            fn Activate(&self) -> windows_core::Result<u32> {
                Err(E_NOTIMPL.into())
            }
            fn Deactivate(&self) -> windows_core::Result<()> {
                Err(E_NOTIMPL.into())
            }
            fn CreateDocumentMgr(&self) -> windows_core::Result<ITfDocumentMgr> {
                Err(E_NOTIMPL.into())
            }
            fn EnumDocumentMgrs(&self) -> windows_core::Result<IEnumTfDocumentMgrs> {
                Err(E_NOTIMPL.into())
            }
            fn GetFocus(&self) -> windows_core::Result<ITfDocumentMgr> {
                Err(E_NOTIMPL.into())
            }
            fn SetFocus(&self, _: Ref<ITfDocumentMgr>) -> windows_core::Result<()> {
                Ok(())
            }
            fn AssociateFocus(
                &self,
                _: windows::Win32::Foundation::HWND,
                _: Ref<ITfDocumentMgr>,
            ) -> windows_core::Result<ITfDocumentMgr> {
                Err(E_NOTIMPL.into())
            }
            fn IsThreadFocus(&self) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn GetFunctionProvider(
                &self,
                _: *const GUID,
            ) -> windows_core::Result<ITfFunctionProvider> {
                Err(E_NOTIMPL.into())
            }
            fn EnumFunctionProviders(&self) -> windows_core::Result<IEnumTfFunctionProviders> {
                Err(E_NOTIMPL.into())
            }
            fn GetGlobalCompartment(&self) -> windows_core::Result<ITfCompartmentMgr> {
                Err(E_NOTIMPL.into())
            }
        }
    };
}

macro_rules! impl_minimal_keystroke_mgr {
    ($target:ty) => {
        impl ITfKeystrokeMgr_Impl for $target {
            fn AdviseKeyEventSink(
                &self,
                _tid: u32,
                psink: Ref<ITfKeyEventSink>,
                _fforeground: BOOL,
            ) -> windows_core::Result<()> {
                let _ = psink.ok()?;
                Ok(())
            }
            fn UnadviseKeyEventSink(&self, _tid: u32) -> windows_core::Result<()> {
                Ok(())
            }
            fn GetForeground(&self) -> windows_core::Result<GUID> {
                Err(E_NOTIMPL.into())
            }
            fn TestKeyDown(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn TestKeyUp(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn KeyDown(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn KeyUp(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn GetPreservedKey(
                &self,
                _: Ref<ITfContext>,
                _: *const TF_PRESERVEDKEY,
            ) -> windows_core::Result<GUID> {
                Err(E_NOTIMPL.into())
            }
            fn IsPreservedKey(
                &self,
                _: *const GUID,
                _: *const TF_PRESERVEDKEY,
            ) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
            fn PreserveKey(
                &self,
                _: u32,
                _: *const GUID,
                _: *const TF_PRESERVEDKEY,
                _: &PCWSTR,
                _: u32,
            ) -> windows_core::Result<()> {
                Err(E_NOTIMPL.into())
            }
            fn UnpreserveKey(
                &self,
                _: *const GUID,
                _: *const TF_PRESERVEDKEY,
            ) -> windows_core::Result<()> {
                Err(E_NOTIMPL.into())
            }
            fn SetPreservedKeyDescription(
                &self,
                _: *const GUID,
                _: &PCWSTR,
                _: u32,
            ) -> windows_core::Result<()> {
                Err(E_NOTIMPL.into())
            }
            fn GetPreservedKeyDescription(&self, _: *const GUID) -> windows_core::Result<BSTR> {
                Err(E_NOTIMPL.into())
            }
            fn SimulatePreservedKey(
                &self,
                _: Ref<ITfContext>,
                _: *const GUID,
            ) -> windows_core::Result<BOOL> {
                Err(E_NOTIMPL.into())
            }
        }
    };
}

macro_rules! impl_accepting_source {
    ($target:ty) => {
        impl ITfSource_Impl for $target {
            fn AdviseSink(
                &self,
                riid: *const GUID,
                punk: Ref<IUnknown>,
            ) -> windows_core::Result<u32> {
                if riid.is_null() {
                    return Err(E_INVALIDARG.into());
                }
                let _ = punk.ok()?;
                Ok(1)
            }
            fn UnadviseSink(&self, _cookie: u32) -> windows_core::Result<()> {
                Ok(())
            }
        }
    };
}

#[implement(
    ITfThreadMgr,
    ITfKeystrokeMgr,
    ITfSource,
    ITfCompartmentMgr,
    ITfLangBarItemMgr
)]
struct FakeActivateThreadMgr {
    host: Rc<ActivateHost>,
}

impl_minimal_thread_mgr!(FakeActivateThreadMgr_Impl);

impl ITfKeystrokeMgr_Impl for FakeActivateThreadMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        tid: u32,
        psink: Ref<ITfKeyEventSink>,
        fforeground: BOOL,
    ) -> windows_core::Result<()> {
        let _ = psink.ok()?;
        if self.host.fail_advise_key.get() {
            return Err(E_FAIL.into());
        }
        self.host
            .key_advised
            .borrow_mut()
            .push((tid, fforeground.as_bool()));
        Ok(())
    }
    fn UnadviseKeyEventSink(&self, tid: u32) -> windows_core::Result<()> {
        self.host.key_unadvised.borrow_mut().push(tid);
        Ok(())
    }
    fn GetForeground(&self) -> windows_core::Result<GUID> {
        Err(E_NOTIMPL.into())
    }
    fn TestKeyDown(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn TestKeyUp(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn KeyDown(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn KeyUp(&self, _: WPARAM, _: LPARAM) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn GetPreservedKey(
        &self,
        _: Ref<ITfContext>,
        _: *const TF_PRESERVEDKEY,
    ) -> windows_core::Result<GUID> {
        Err(E_NOTIMPL.into())
    }
    fn IsPreservedKey(
        &self,
        _: *const GUID,
        _: *const TF_PRESERVEDKEY,
    ) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
    fn PreserveKey(
        &self,
        _: u32,
        _: *const GUID,
        _: *const TF_PRESERVEDKEY,
        _: &PCWSTR,
        _: u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnpreserveKey(&self, _: *const GUID, _: *const TF_PRESERVEDKEY) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetPreservedKeyDescription(
        &self,
        _: *const GUID,
        _: &PCWSTR,
        _: u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetPreservedKeyDescription(&self, _: *const GUID) -> windows_core::Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn SimulatePreservedKey(
        &self,
        _: Ref<ITfContext>,
        _: *const GUID,
    ) -> windows_core::Result<BOOL> {
        Err(E_NOTIMPL.into())
    }
}

impl ITfSource_Impl for FakeActivateThreadMgr_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<IUnknown>) -> windows_core::Result<u32> {
        if riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let _ = punk.ok()?;
        if self.host.fail_advise_sink.get() {
            return Err(E_FAIL.into());
        }
        let cookie = self.host.next_cookie.get();
        self.host.next_cookie.set(cookie + 1);
        self.host
            .advised
            .borrow_mut()
            .push((unsafe { *riid }, cookie));
        Ok(cookie)
    }
    fn UnadviseSink(&self, cookie: u32) -> windows_core::Result<()> {
        self.host.unadvised.borrow_mut().push(cookie);
        Ok(())
    }
}

impl ITfCompartmentMgr_Impl for FakeActivateThreadMgr_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> windows_core::Result<ITfCompartment> {
        if rguid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let _ = unsafe { *rguid };
        self.host
            .compartment
            .clone()
            .ok_or_else(|| E_NOTIMPL.into())
    }
    fn ClearCompartment(&self, _: u32, _: *const GUID) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumCompartments(&self) -> windows_core::Result<IEnumGUID> {
        Err(E_NOTIMPL.into())
    }
}

impl ITfLangBarItemMgr_Impl for FakeActivateThreadMgr_Impl {
    fn EnumItems(&self) -> windows_core::Result<IEnumTfLangBarItems> {
        Err(E_NOTIMPL.into())
    }
    fn GetItem(&self, _: *const GUID) -> windows_core::Result<ITfLangBarItem> {
        Err(E_NOTIMPL.into())
    }
    fn AddItem(&self, _: Ref<ITfLangBarItem>) -> windows_core::Result<()> {
        if self.host.fail_add_item.get() {
            return Err(E_FAIL.into());
        }
        self.host.items_added.set(self.host.items_added.get() + 1);
        Ok(())
    }
    fn RemoveItem(&self, _: Ref<ITfLangBarItem>) -> windows_core::Result<()> {
        self.host
            .items_removed
            .set(self.host.items_removed.get() + 1);
        Ok(())
    }
    fn AdviseItemSink(
        &self,
        _: Ref<windows::Win32::UI::TextServices::ITfLangBarItemSink>,
        _: *mut u32,
        _: *const GUID,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnadviseItemSink(&self, _: u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemFloatingRect(
        &self,
        _: u32,
        _: *const GUID,
    ) -> windows_core::Result<windows::Win32::Foundation::RECT> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemsStatus(&self, _: u32, _: *const GUID, _: *mut u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemNum(&self) -> windows_core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn GetItems(
        &self,
        _: u32,
        _: OutRef<ITfLangBarItem>,
        _: *mut TF_LANGBARITEMINFO,
        _: *mut u32,
        _: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn AdviseItemsSink(
        &self,
        _: u32,
        _: *const Option<windows::Win32::UI::TextServices::ITfLangBarItemSink>,
        _: *const GUID,
        _: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnadviseItemsSink(&self, _: u32, _: *const u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(ITfThreadMgr, ITfKeystrokeMgr)]
struct FakeKeystrokeThreadMgr;

impl_minimal_thread_mgr!(FakeKeystrokeThreadMgr_Impl);
impl_minimal_keystroke_mgr!(FakeKeystrokeThreadMgr_Impl);

#[implement(ITfThreadMgr, ITfKeystrokeMgr, ITfSource)]
struct FakeSourceThreadMgr;

impl_minimal_thread_mgr!(FakeSourceThreadMgr_Impl);
impl_minimal_keystroke_mgr!(FakeSourceThreadMgr_Impl);
impl_accepting_source!(FakeSourceThreadMgr_Impl);

/// 只有 `ITfCompartment`（沒有 `ITfSource`）：測 Activate 的 compartment sink
/// 訂閱失敗時仍保留開關值但不留 openclose。
#[implement(ITfCompartment)]
struct FakePlainCompartment {
    value: Cell<i32>,
}

impl ITfCompartment_Impl for FakePlainCompartment_Impl {
    fn SetValue(&self, _: u32, _: *const VARIANT) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetValue(&self) -> windows_core::Result<VARIANT> {
        Ok(VARIANT::from(self.value.get()))
    }
}

/// 沒有 ITfSource 的 compartment 介面（`cast::<ITfSource>` 會失敗）。
pub(crate) fn compartment_without_source(value: i32) -> ITfCompartment {
    ComObject::new(FakePlainCompartment {
        value: Cell::new(value),
    })
    .into_interface()
}

/// Activate 成功路徑用：有 KeystrokeMgr／Source，帶入指定的 compartment
/// 介面（或 None 讓 `GetCompartment` 失敗）。
pub(crate) fn activate_thread_mgr_with_compartment(
    compartment: Option<ITfCompartment>,
) -> (ITfThreadMgr, Rc<ActivateHost>) {
    let host = ActivateHost::new(compartment);
    let mgr: ITfThreadMgr =
        ComObject::new(FakeActivateThreadMgr { host: host.clone() }).into_interface();
    (mgr, host)
}

/// Activate 成功路徑用：有 KeystrokeMgr／Source，可帶一個 openclose compartment
/// 與 LangBarItemMgr（依 `compartment` 決定）。
pub(crate) fn activate_thread_mgr(
    compartment: Option<&Compartment>,
) -> (ITfThreadMgr, Rc<ActivateHost>) {
    activate_thread_mgr_with_compartment(compartment.map(|handle| handle.interface()))
}

/// 只有 ITfThreadMgr + ITfKeystrokeMgr（缺 ITfSource）：測 Activate 的 source cast 失敗。
pub(crate) fn keystroke_only_thread_mgr() -> ITfThreadMgr {
    ComObject::new(FakeKeystrokeThreadMgr).into_interface()
}

/// ITfThreadMgr + ITfKeystrokeMgr + ITfSource（缺 ITfCompartmentMgr／ITfLangBarItemMgr）：
/// 測 Activate 的 openclose 與語言列都拿不到時仍成功。
pub(crate) fn source_thread_mgr() -> ITfThreadMgr {
    ComObject::new(FakeSourceThreadMgr).into_interface()
}

// ---------------------------------------------------------------------------
// mock 引擎後端：只記錄請求、回傳測試排定的回應。
// ---------------------------------------------------------------------------
//
// 這裡**不**模擬引擎決策（按鍵路由、組字、候選、隱私政策、學習）。真正的
// 決策在 `ht-engine` 的 `host`／`host_trace`／`host_adapter_e2e` 測試；TSF 的
// host 測試只驗 adapter：送了哪些請求（內容、順序、欄位）、以及依回應執行了
// 哪些宿主動作（吃掉／交還、commit 文字、組字與候選畫面、CUAS 結果字串）。

use std::sync::{Arc, Mutex};

use crate::mock_backend::{
    frame, host as host_reply, host_with, state, state_with, MockBackend, MockEngine,
};
use crate::session::{Client, Session};

/// mock 引擎的共用把手：測試用它排回應、看送出的請求。
pub(crate) type Mock = Arc<Mutex<MockEngine>>;

/// 接上 mock 引擎的 session（中英模式由 mock 的回應決定）。
pub(crate) fn session() -> (Session, Mock) {
    MockBackend::session()
}

/// 接上 mock 引擎的 session，`hello`／`health` 回這份 info（能力由測試宣告）。
pub(crate) fn session_with_info(info: Value) -> (Session, Mock) {
    MockBackend::session_with_info(info)
}

/// 送出的每個請求完整 JSON（依序）。
pub(crate) fn requests(mock: &Mock) -> Vec<Value> {
    mock.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .requests
        .clone()
}

/// 送出的 `host` 事件（`event.kind == kind`）完整 JSON（依序）。
pub(crate) fn host_requests(mock: &Mock, kind: &str) -> Vec<Value> {
    requests(mock)
        .into_iter()
        .filter(|request| {
            request["op"] == "host" && request["event"]["kind"].as_str() == Some(kind)
        })
        .collect()
}

/// 最後一則指定種類的 `host` 事件；沒有時 panic（測試要確認真的送出了）。
pub(crate) fn last_host_request(mock: &Mock, kind: &str) -> Value {
    host_requests(mock, kind)
        .pop()
        .unwrap_or_else(|| panic!("沒有送出 kind={kind} 的 host 事件"))
}

/// 宣告「輸出簡體字」與 Ctrl+Shift+F11 快捷鍵的 health info（#192）。
pub(crate) fn simplified_info() -> Value {
    serde_json::json!({
        "simplified_hotkey": "true",
        "output_simplified_live": "true",
        "output_simplified": "false",
    })
}

/// 一則「輸出簡體字」的回應：引擎說切換後的値。
pub(crate) fn output_simplified_reply(on: bool) -> Value {
    crate::mock_backend::state_value("", Vec::new(), true, Some(on))
}

/// 沒有引擎的 client：模擬「引擎沒有回應」（#66 的 dead engine 案例）。
pub(crate) fn dead_client() -> Client {
    Client::new()
}

/// 排好幾則 `Focus` 的回應：引擎在失焦／換欄位時送出的文字。
///
/// 只比對 `focus` 事件：同一段流程後面的 `CompositionTerminated`（`cancel`）
/// 不會吃掉這裡排的文字。
pub(crate) fn script_focus(mock: &Mock, commits: &[&str]) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for text in commits {
        engine.reply_host_event(
            "focus",
            crate::mock_backend::host_committed(ht_proto::host::HostAction::Consume, text, ""),
        );
    }
}

/// 排一則 `Probe` 的回應：引擎說這一鍵吃不吃（`action`）與目前的畫面。
///
/// 只比對 `probe` 事件：同一段流程的焦點觀察（`focus`）不會吃掉這裡排的回應。
pub(crate) fn script_probe(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("probe", reply);
}

/// 排一則按下（`key`）的回應。
pub(crate) fn script_key(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("key", reply);
}

/// 排一則放開（`key_up`）的回應：只有單按 Shift 切換中英會用到。
pub(crate) fn script_key_up(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("key_up", reply);
}

/// 排一則中英切換（`toggle`）的回應。
pub(crate) fn script_toggle(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("toggle", reply);
}

/// 排一則候選點選（`select`）的回應。
pub(crate) fn script_select(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("select", reply);
}

/// 排一則非同步 stop / idle（`idle`）的回應。
pub(crate) fn script_idle(mock: &Mock, reply: Value) {
    let mut engine = mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    engine.reply_host_event("idle", reply);
}

/// 排好連續幾鍵：每一鍵先 `Probe`（吃掉），再由 `Key` 回報新的組字。
pub(crate) fn script_typing(mock: &Mock, steps: &[&str]) {
    let mut before = String::new();
    for step in steps {
        script_probe(mock, consume(&before));
        script_key(mock, consume(step));
        before = (*step).to_string();
    }
}

/// 一則「吃掉這一鍵、組字是 `preedit`」的 host 回應。
pub(crate) fn consume(preedit: &str) -> Value {
    host_with(ht_proto::host::HostAction::Consume, preedit, false)
}

/// 一則「交還宿主」的 host 回應。
pub(crate) fn pass() -> Value {
    host_reply(ht_proto::host::HostAction::Pass, false)
}

/// 一則「交還宿主，但先 commit 目前組字」的 Probe 回應。
pub(crate) fn pass_commit_first() -> Value {
    host_reply(ht_proto::host::HostAction::Pass, true)
}

/// 一則「交還宿主，但先送出組字」的 Probe 回應；`preedit` 是目前的組字。
pub(crate) fn pass_commit_first_composing(preedit: &str) -> Value {
    crate::mock_backend::host_commit_first(preedit)
}

/// 一則單按 Shift 的回應（`Probe` 與 `KeyUp` 同一個形狀）：引擎不吃這一鍵，
/// 但回報切換後的中英模式與目前的畫面。
pub(crate) fn shift_reply(preedit: &str, english: bool) -> Value {
    host_with(ht_proto::host::HostAction::Pass, preedit, english)
}

/// 一則「交還宿主，但送出 `text`」的 Key 回應（引擎先 commit 再交還）。
pub(crate) fn pass_committed(text: &str) -> Value {
    crate::mock_backend::host_committed(ht_proto::host::HostAction::Pass, text, "")
}

/// 一則 host 回應：指定決策、畫面組字與中英模式（測試直接組用）。
pub(crate) fn host_event(
    action: ht_proto::host::HostAction,
    preedit: &str,
    english: bool,
) -> Value {
    host_with(action, preedit, english)
}

/// 一則「吃掉並送出 `text`」的 host 回應。
pub(crate) fn consume_committed(text: &str) -> Value {
    crate::mock_backend::host_committed(ht_proto::host::HostAction::Consume, text, "")
}

/// 讓 mock 的 `key`（舊 op）回目前組字是 `preedit`。
pub(crate) fn key_state(preedit: &str) -> Value {
    state(preedit)
}

/// 一則「吃掉這一鍵，但引擎說沒處理（`handled=false`）」的 Key 回應。
pub(crate) fn consume_not_handled(preedit: &str) -> Value {
    crate::mock_backend::host_consume_not_handled(preedit)
}

/// 讓 mock 的 `key`（舊 op）回「沒處理」的空畫面。
pub(crate) fn key_not_handled() -> Value {
    state_with("", Vec::new(), false)
}

/// 預設的 [`ht_proto::host::HostFrame`]：由 [`frame`] 產生，測試可再改欄位。
pub(crate) fn frame_of(action: ht_proto::host::HostAction) -> ht_proto::host::HostFrame {
    frame(action)
}

/// 一則 Toggle 的 host 回應：外殼切換中英模式後引擎回報的新模式。
pub(crate) fn toggle_english(english: bool) -> Value {
    crate::mock_backend::host_with(ht_proto::host::HostAction::Consume, "", english)
}

/// 假宿主必須明確表達「這是普通可編輯欄位」：欄位政策讀得到 InputScope（IS_DEFAULT），
/// 回 [`crate::privacy::Field::Open`]，不能因為讀不到而 fail-closed 擋下第一鍵。
/// 讀寫的 async edit session 仍照舊排隊，這條只驗欄位政策走的唯讀 probe。
#[test]
fn host_context_reports_an_explicit_open_field() {
    let _serial = crate::host_test_lock::serial();
    // 欄位快取是行程全域；新 context 前先清空，避免指標重用命中上一支測試的結果。
    crate::privacy::invalidate();
    let (doc, ctx) = host(Sync::Run);
    let before = doc.selections.get();
    assert_eq!(
        crate::privacy::field(Some(&ctx), 1, false),
        crate::privacy::Field::Open,
        "假宿主是一般文字欄位"
    );
    assert_eq!(
        crate::privacy::field(Some(&ctx), 1, false),
        crate::privacy::Field::Open,
        "第二鍵也一樣，不會降級成 Private"
    );
    // 每次 probe 都會拿一次選取範圍去查 InputScope（Open 不快取）。
    assert_eq!(doc.selections.get() - before, 2, "每次按鍵各查一次選取");
}

/// 讀不到的欄位政策一律 fail-closed：第一鍵 `Blocked`，同一 context 的下一鍵才降成
/// `Private`（以 private 組字，仍不讀前文）。
fn assert_fails_closed(ctx: &ITfContext, why: &str) {
    assert_eq!(
        crate::privacy::field(Some(ctx), 1, false),
        crate::privacy::Field::Blocked,
        "{why}：第一鍵要擋下"
    );
    assert_eq!(
        crate::privacy::field(Some(ctx), 1, false),
        crate::privacy::Field::Private,
        "{why}：下一鍵以 private 組字"
    );
}

/// 假宿主拒絕同步 edit session 時，欄位政策要 fail-closed（候選窗畫不出來）。
///
/// 這條驗的是**宿主那一側**的契約：`RequestEditSession` 回 `TF_E_SYNCHRONOUS`
/// 時 `privacy::field` 不會誤判成一般欄位。
#[test]
fn refused_edit_session_fails_closed() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (_doc, ctx) = host(Sync::Refuse);
    assert_fails_closed(&ctx, "宿主拒絕 edit session");
}

/// `RequestEditSession` 執行成功卻回報失敗時也要 fail-closed。
#[test]
fn edit_session_reporting_failure_fails_closed() {
    let _serial = crate::host_test_lock::serial();
    crate::privacy::invalidate();
    let (_doc, ctx) = host(Sync::RunButReport);
    assert_fails_closed(&ctx, "edit session 回報失敗");
}
