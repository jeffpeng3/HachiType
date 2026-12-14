//! 語言引擎介面。
//!
//! 引擎只回資料：`interest()` 判斷這一鍵屬不屬於自己，`feed()` 產生
//! [`Hypothesis`]，`candidates()` 提供候選。畫面、組字與提交仍由
//! [`crate::session::Session`] 執行。
//!
//! `units()`／`cursor_unit()`／`boundary()`／`snapshot()`／`candidates()`
//! 在各 adapter 都有真實實作與測試，但 production 仍走 `Session` 既有路徑
//! 與 `candidates_for()`；它們是契約／測試面，不是逐鍵 production 入口
//! （PERF-2 文件標明）。`apply()`／`delete()`／`on_idle()`／`release()`
//! 從未有覆寫或呼叫者，已刪除，不要復活骨架。

use crate::candidate::{Candidate, LearningHint};
use crate::key::Key;
use crate::session::{CandidateAction, DisplayUnit, EditWindow, SessionConfig};
use crate::zh::keyboard::Keyboard;
use std::cell::RefCell;

use super::{
    CommitUnit, Cursor, Dir, Hypothesis, InputContext, Interest, LanguageId, LanguageSnapshot,
    StyleHint, Unit, UnitRange,
};

/// 模糊音候選快取：鍵是（讀音清單、模糊配對），值是候選。
pub type FuzzyCache = Option<((Vec<String>, Vec<(char, char)>), Vec<Candidate>)>;

/// 引擎種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// 參與語言假設與合併。
    Language,
    /// 前導之類的控制引擎；獨佔按鍵，不進語言合併。
    Control,
}

/// 一段要解的按鍵，不綁 lane。
///
/// 混打管線從自己的狀態算出「這次只要解這幾個按鍵」（例如 `;528 ` 尾巴的
/// `28 `），連同已知讀音一起交給引擎；`reading` 是切分器／顯示狀態早就
/// 算好的讀音，`None` 時引擎自己從 `keys` 還原。這讓一段按鍵可以只涵蓋
/// 組字裡的一個音節，不必是整條 lane 的 run。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyllableKey<'a> {
    /// 原始按鍵。
    pub keys: &'a str,
    /// 已知讀音；`None` 表示由引擎自己從 `keys` 還原。
    pub reading: Option<&'a str>,
}

/// [`LanguageEngine::candidates_for`] 的唯讀輸入。
///
/// 混打的目標片段由 `Session` 的顯示狀態決定；這裡借用那些欄位，引擎只讀、
/// 不改。各引擎只用自己需要的欄位（英數忽略注音欄位，日文只讀左文）。
pub(crate) struct CandidateContext<'a> {
    /// 這段按鍵目前的顯示字面：候選的第一項。空字串時由引擎自己解碼。
    pub current: &'a str,
    /// 原始輸入候選（第二項）要用的按鍵字面；空字串時用 `keys` 串接。
    pub raw: &'a str,
    /// 整段組字的顯示 unit；注音用它把讀音換回 `start`／`span`。
    pub units: &'a [DisplayUnit],
    /// 模糊音候選快取（與注音 lane 共用同一份）。
    pub fuzzy_cache: &'a RefCell<FuzzyCache>,
    /// Session 設定（學習、模糊音、候選上限）。
    pub config: &'a SessionConfig,
    /// 注音鍵盤；由 `keys` 還原讀音時使用。
    pub keyboard: Keyboard,
    /// 選字編輯窗（一般單字元音節才有）；混打尾巴的候選沒有。
    pub syllable_edit: Option<EditWindow>,
    /// 已送出的左文；日文解碼的 `JaContext::left`。
    pub left_context: &'a str,
}

/// [`LanguageEngine::candidates_for`] 的結果。
///
/// `choices` 與 `candidates` 等長；注音候選需要各自的套用動作（原始輸入、
/// 模糊音要換按鍵），英數與日文目前都回 `None`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CandidateOffer {
    /// 候選，順序即建議順序。
    pub candidates: Vec<Candidate>,
    /// 對應的套用動作。
    pub choices: Vec<Option<CandidateAction>>,
}

/// 一個語言引擎。
///
/// P1 註冊的三個 adapter 都是 owned：不借用 `&mut Session`，因此可以放進
/// `Box<dyn LanguageEngine + 'static>`。§4 的新方法（`units()` 到 `on_idle()`）
/// 在 Phase 3a 只補介面與預設實作；production 仍走 `Session` 的既有路徑。
pub trait LanguageEngine: Send {
    /// 穩定 id；同一 registry 不可重複。
    fn id(&self) -> LanguageId;

    /// 引擎種類；預設是語言引擎。
    fn kind(&self) -> EngineKind {
        EngineKind::Language
    }

    /// 複製這次按鍵的 O(1) lane 快照。
    ///
    /// P1 的 adapter 用它更新自己的路由狀態；`interest()` 只讀這裡。
    fn observe(&mut self, _ctx: &InputContext<'_>) {}

    /// O(1) 的興趣判斷；不得轉換、不得查字典。
    fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Interest;

    /// 吃一鍵，回傳目前這段的假設。
    ///
    /// production 路由只呼叫 `interest()`；`feed()` 只有 `Router::hypothesize`
    /// （測試路徑）會呼叫，adapter 只維護自己的組字狀態。
    #[allow(dead_code)] // production 路由只選 lane；feed() 只有測試路徑呼叫。
    fn feed(&mut self, key: &Key, ctx: &InputContext<'_>) -> Option<Hypothesis>;

    /// 目前的 unit 串（§3）。
    ///
    /// 預設空：Phase 3a 的 adapter 還沒有 [`Unit`] 狀態，Phase 4 才產生。
    #[allow(dead_code)] // 契約／測試面；production 走 candidates_for。
    fn units(&self) -> &[Unit] {
        &[]
    }

    /// `at` 這個游標落在哪個 unit（§3）；不在任何 unit 就回 `None`。
    #[allow(dead_code)] // 契約／測試面；production 游標走 Session。
    fn cursor_unit(&self, _at: Cursor) -> Option<usize> {
        None
    }

    /// 純函式：給 `at` 與方向，回下一個插入點提議（§4）。
    ///
    /// 不得真的移動游標；core 會 clamp 到合法 char boundary（I-1）。
    /// 預設原樣回傳：不可拆的 unit 只能停在邊界。
    #[allow(dead_code)] // 契約／測試面；production 方向鍵走 Session。
    fn boundary(&self, at: Cursor, _dir: Dir) -> Cursor {
        at
    }

    /// owned、便宜的狀態快照（§4）。
    ///
    /// 平行 job 只能用這份快照，不得借用 `&mut Session`。預設空快照。
    #[allow(dead_code)] // 契約／測試面；平行 feed 未接。
    fn snapshot(&self) -> LanguageSnapshot {
        LanguageSnapshot::default()
    }

    /// 對 core 給的 `range` 產生候選，順序即建議順序（§4、I-7）。
    ///
    /// 可快取但不可改 [`Unit`]；不得放大 `range`。`hint` 是學習引擎的事前
    /// 給分（P8 才接）；預設空。注音 production 由
    /// [`crate::engine::ZhEngine::assemble_candidates`] 產生。
    #[allow(dead_code)] // 契約／測試面；production 開窗走 candidates_for。
    fn candidates(
        &mut self,
        _range: UnitRange,
        _ctx: &InputContext<'_>,
        _hint: &LearningHint,
    ) -> Vec<Candidate> {
        Vec::new()
    }

    /// 不綁 lane 的候選入口：給一串按鍵片段，解這段。
    ///
    /// 與 [`Self::candidates`] 的差別是範圍：`candidates()` 的 `range` 是
    /// 引擎自己 run 的 unit 索引，隱含「這條 lane 的 run 就是整段」；
    /// 這裡直接收一段 `keys`（混打裡可能只是一個音節），由引擎自己還原
    /// 讀音、解碼並回 `start`／`span`，呼叫端不再維護另一套修剪。
    ///
    /// 預設回空：尚未接上的引擎（或控制引擎）不提供這個入口。
    fn candidates_for(
        &mut self,
        _keys: &[SyllableKey<'_>],
        _ctx: &CandidateContext<'_>,
        _hint: &LearningHint,
    ) -> CandidateOffer {
        CandidateOffer::default()
    }

    /// Enter／空白一次送出的單位。
    #[allow(dead_code)] // P1 只保留介面；P2 的 commit 流程會用。
    fn commit_unit(&self) -> CommitUnit;

    /// 顯示風格。
    #[allow(dead_code)] // P1 只保留介面；P2 的顯示流程會用。
    fn style(&self) -> StyleHint;

    /// 清空這次組字；取消、提交、換 session 時呼叫。
    #[allow(dead_code)] // P1 的 Session 清除仍走舊路徑。
    fn reset(&mut self) {}
}
