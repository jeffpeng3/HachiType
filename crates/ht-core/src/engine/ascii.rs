//! 英數／混打引擎 adapter。
//!
//! Phase 3d：`interest()` 對純 ASCII 字面（字母、數字、符號）回 `Claim`；
//! 注音開頭、日文羅馬字前綴與既有 lane 一律讓出。`feed()` 累積字面 run，
//! 回 `Hypothesis`（surface = 字面、reading 空；只有測試路徑呼叫）；
//! `candidates()` 產生字面、大寫變體與常見詞補完；`snapshot()`／`boundary()`
//! 表達字面 units 與 run 邊界。
//!
//! `Session` 的按鍵路徑走 `AsciiInput` 與 `press_char_ascii()`；這個引擎在
//! registry 裡只服務 `interest()` 的快速路徑判斷，不改任何行為。

use std::sync::Arc;

use crate::candidate::{Candidate, CandidateSource};
use crate::key::{Key, KeyCode};
use crate::mixed::default_english;
use crate::zh::han::is_han;

use super::{
    starts_key, CandidateContext, CandidateOffer, CommitUnit, Cursor, Dir, Hypothesis,
    InputContext, Interest, LaneView, LangScript, LanguageEngine, LanguageId, LanguageSnapshot,
    Provenance, Span, StateToken, StyleHint, SyllableKey, Unit, UnitRange,
};

/// owned ASCII adapter。
#[derive(Debug)]
#[allow(dead_code)] // `lanes` 是 observe() 留下的快照；`interest()` 讀 `ctx.lanes`，這個欄位目前不讀。
pub struct AsciiEngine {
    id: LanguageId,
    lanes: LaneView,
    revision: u64,
    /// `feed()` 累積的字面 run；英文沒有 reading，`Unit` 的 keys 與 surface
    /// 是同一串直接輸入的字面。
    run: String,
    /// 字面 units：一鍵一個 unit。
    units: Vec<Unit>,
}

impl Default for AsciiEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AsciiEngine {
    /// 建立 ASCII 引擎。
    pub fn new() -> Self {
        Self {
            id: LanguageId::ASCII,
            lanes: LaneView::default(),
            revision: 0,
            run: String::new(),
            units: Vec::new(),
        }
    }

    /// §5：epoch 由 `Session` 在 `press()` 入口遞增；引擎只從 ctx 蓋章。
    fn token(&self, ctx: &InputContext<'_>) -> StateToken {
        StateToken {
            engine: self.id,
            epoch: ctx.epoch,
            revision: self.revision,
        }
    }
}

/// 可顯示的英數字元。
fn printable(ch: char) -> bool {
    ch == ' ' || ch.is_ascii_graphic()
}

/// 這個按鍵最後產生的字面字元；大小寫沿用 Session 的 `caps XOR shift` 規則。
///
/// - Shift＋字母轉大寫；Caps Lock＋Shift 反轉成小寫。
/// - Caps Lock 單獨按轉大寫；外殼直接送來的大寫字元照字面保留。
/// - 非字母與 Ctrl／Alt 組合原樣。
fn literal_char(key: &Key) -> Option<char> {
    let KeyCode::Char(code) = key.code else {
        return None;
    };
    let ch = key.text.unwrap_or(code);
    if key.ctrl || key.alt || !ch.is_ascii_alphabetic() {
        return Some(ch);
    }
    match (key.shift, key.caps) {
        (true, false) | (false, true) => Some(ch.to_ascii_uppercase()),
        (true, true) => Some(ch.to_ascii_lowercase()),
        (false, false) => Some(ch),
    }
}

/// `candidates()` 的常見詞補完數量上限。
const WORD_LIMIT: usize = 8;

fn push_literal_candidate(out: &mut Vec<Candidate>, text: String, cost: i32) {
    if !out.iter().any(|candidate| candidate.surface == text) {
        out.push(Candidate::new(text, "", cost, CandidateSource::Literal));
    }
}

impl LanguageEngine for AsciiEngine {
    fn id(&self) -> LanguageId {
        self.id
    }

    fn observe(&mut self, ctx: &InputContext<'_>) {
        self.lanes = ctx.lanes;
    }

    /// O(1)：只讀 `Key` 與 lane 旗標，不讀 `ctx` 的字串欄位。
    ///
    /// 純 ASCII 字面（字母、數字、符號）回 [`Interest::Claim`]；下列情況讓出：
    /// - 前導進行中、候選窗的數字鍵、具名鍵：`No`。
    /// - 漢字：`Maybe`（字面路徑處理，不歸英數）。
    /// - 注音／日文 lane 擁有這段輸入、注音按鍵未齊、日文羅馬字前綴、
    ///   空白狀態的注音開頭鍵：`Maybe` 或 `No`，路由與既有決策相同。
    fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Interest {
        if ctx.lanes.prefix_active {
            return Interest::No;
        }
        let KeyCode::Char(ch) = key.code else {
            return Interest::No;
        };
        // Ctrl／Alt 組合是快捷鍵，不是字面。
        if key.ctrl || key.alt {
            return Interest::No;
        }
        // 候選窗開著時數字鍵屬於候選介面，不歸語言引擎。
        if ctx.candidate_window && ch.is_ascii_digit() {
            return Interest::No;
        }
        if is_han(ch) {
            return Interest::Maybe;
        }
        if !printable(ch) {
            return Interest::No;
        }
        // 其他語言的 lane 擁有這段輸入時不干擾；sticky 的注音／日文引擎
        // 本來就 Claim，這裡讓出後路由結果與 base 相同。
        if ctx.active == Some(LanguageId::ZH)
            || ctx.lanes.zh_lane
            || ctx.active == Some(LanguageId::JA)
            || ctx.lanes.ja_lane
            || ctx.lanes.ja_only
        {
            return Interest::No;
        }
        // 注音按鍵未齊：交給注音路徑判斷。
        if ctx.lanes.zh_pending {
            return Interest::Maybe;
        }
        // 日文羅馬字前綴：與 `JaEngine` 的 `Maybe` 條件相同，不搶它。
        if ctx.lanes.ja_available
            && ch.is_ascii_lowercase()
            && ctx.lanes.ascii_len >= 1
            && ctx.lanes.ascii_pieces_empty
        {
            return Interest::Maybe;
        }
        // 空白狀態的注音開頭鍵：`ZhEngine` 在那裡 Claim；這裡回 `Maybe`
        // 讓路由維持 Fast(ZH)，避免雙 Claim 退回 Fallback。
        if ctx.lanes.ascii_empty && ctx.lanes.syllables_empty && starts_key(ctx.lanes.keyboard, ch)
        {
            return Interest::Maybe;
        }
        // 純 ASCII 字面：字母、數字、符號都屬於這個引擎。
        Interest::Claim
    }

    /// 吃一鍵，累積字面 run，回目前整段的假設。
    ///
    /// surface = 直接輸入的字面（含 Shift／Caps 大小寫）；英文沒有 reading，
    /// reading 固定空。非字面按鍵（具名鍵、漢字、不可印字元）回 `None` 放手。
    fn feed(&mut self, key: &Key, ctx: &InputContext<'_>) -> Option<Hypothesis> {
        if ctx.expired() {
            return None;
        }
        if key.ctrl || key.alt {
            return None;
        }
        let ch = literal_char(key)?;
        if !printable(ch) {
            return None;
        }
        let lang_script = if ch.is_ascii_alphanumeric() {
            LangScript::EnLatin
        } else {
            LangScript::Literal
        };
        self.run.push(ch);
        self.units.push(Unit {
            keys: Arc::from(ch.to_string()),
            surface: Arc::from(ch.to_string()),
            lang_script,
            provenance: Provenance::Auto,
        });
        self.revision = self.revision.wrapping_add(1);
        Some(Hypothesis {
            span: Span::new(0, self.run.len()),
            surface: self.run.clone(),
            reading: String::new(),
            score: 0,
            state_token: self.token(ctx),
        })
    }

    /// 字面候選：照原樣的字面、大寫變體、英文詞表的常見詞補完。
    ///
    /// 候選只來自 `range` 內 units 的字面，不放大範圍；不改 [`Unit`]。
    /// 選字尚未接引擎，`Session` 的候選仍由 `CandidateSet` 產生。
    fn candidates(
        &mut self,
        range: UnitRange,
        _ctx: &InputContext<'_>,
        _hint: &crate::candidate::LearningHint,
    ) -> Vec<Candidate> {
        let start = range.start.min(self.units.len());
        let end = range.end.clamp(start, self.units.len());
        let surface: String = self.units[start..end]
            .iter()
            .map(|unit| unit.surface.as_ref())
            .collect();
        if surface.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<Candidate> = Vec::new();
        // 1. 照原樣的字面；2. 大寫變體。
        push_literal_candidate(&mut out, surface.clone(), 0);
        let upper = surface.to_uppercase();
        if upper != surface {
            push_literal_candidate(&mut out, upper, 1);
        }
        // 3. 常見詞：沿用既有英文詞表的補完（學習詞優先）。
        for candidate in default_english().completion_candidates(&surface, WORD_LIMIT) {
            if !out.iter().any(|kept| kept.surface == candidate.surface) {
                out.push(candidate);
            }
        }
        // 每個候選都覆蓋整個 `range`；英數的學習 namespace 是 `En`。
        let span = end - start;
        for candidate in &mut out {
            candidate.span = span;
            candidate.start = start;
            candidate.language = crate::candidate::LanguageId::En;
        }
        out
    }

    /// 不綁 lane：給一段英數字按鍵，回字面、大小寫變體與常見詞補完。
    ///
    /// 與 [`LanguageEngine::candidates`] 同一組規則，只是範圍由 `keys` 直接
    /// 給，不必先有引擎自己的 run；混打的英文片段因此不用另寫一份。
    fn candidates_for(
        &mut self,
        keys: &[SyllableKey<'_>],
        _ctx: &CandidateContext<'_>,
        _hint: &crate::candidate::LearningHint,
    ) -> CandidateOffer {
        let surface: String = keys.iter().map(|part| part.keys).collect();
        if surface.is_empty() {
            return CandidateOffer::default();
        }
        let mut candidates: Vec<Candidate> = Vec::new();
        push_literal_candidate(&mut candidates, surface.clone(), 0);
        let upper = surface.to_uppercase();
        if upper != surface {
            push_literal_candidate(&mut candidates, upper, 1);
        }
        for candidate in default_english().completion_candidates(&surface, WORD_LIMIT) {
            if !candidates
                .iter()
                .any(|kept| kept.surface == candidate.surface)
            {
                candidates.push(candidate);
            }
        }
        let span = surface.chars().count();
        for candidate in &mut candidates {
            candidate.span = span;
            candidate.start = 0;
            candidate.language = crate::candidate::LanguageId::En;
        }
        let choices = vec![None; candidates.len()];
        CandidateOffer {
            candidates,
            choices,
        }
    }

    /// owned 快照：字面 units、游標在 run 尾端。
    fn snapshot(&self) -> LanguageSnapshot {
        LanguageSnapshot {
            keys: Arc::from(self.run.as_str()),
            preedit: Arc::from(self.run.as_str()),
            cursor: Cursor::new(self.units.len(), 0),
            units: self.units.to_vec().into(),
            left_context: Arc::from(""),
            deadline: None,
        }
    }

    /// 目前的字面 units（一鍵一個）。
    fn units(&self) -> &[Unit] {
        &self.units
    }

    /// `at` 落在哪個字面 unit；游標在 run 尾端（不在任何 unit）回 `None`。
    fn cursor_unit(&self, at: Cursor) -> Option<usize> {
        if at.unit < self.units.len() {
            Some(at.unit)
        } else {
            None
        }
    }

    /// 字面 run 的邊界：逐 unit 移動，停在 run 的兩端。
    ///
    /// 純函式，不移動游標；core 會 clamp 到合法 char boundary（I-1）。
    fn boundary(&self, at: Cursor, dir: Dir) -> Cursor {
        match dir {
            Dir::Left => {
                if at.offset > 0 {
                    Cursor::new(at.unit, 0)
                } else if at.unit > 0 {
                    Cursor::new(at.unit - 1, 0)
                } else {
                    Cursor::new(0, 0)
                }
            }
            Dir::Right => {
                if at.unit < self.units.len() {
                    Cursor::new(at.unit + 1, 0)
                } else {
                    at
                }
            }
        }
    }

    // 選字／刪除／idle 走 Session 既有路徑（trait 骨架已刪，PERF-2）：
    // 選字與刪除尚未接引擎，Phase 4 才實作。

    fn commit_unit(&self) -> CommitUnit {
        CommitUnit::Run
    }

    fn style(&self) -> StyleHint {
        StyleHint::Literal
    }

    fn reset(&mut self) {
        self.run.clear();
        self.units.clear();
        self.revision = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Mode;

    fn ctx(candidate_window: bool) -> InputContext<'static> {
        let mut context = InputContext::routing(Mode::Mixed, None, LaneView::default());
        context.candidate_window = candidate_window;
        context
    }

    /// 英文字面上下文：`AsciiInput` 已有按鍵，沒有注音或日文 lane。
    fn mid_run_ctx() -> InputContext<'static> {
        InputContext::routing(
            Mode::Mixed,
            None,
            LaneView {
                ascii_empty: false,
                ascii_len: 5,
                ascii_pieces_empty: true,
                syllables_empty: true,
                ..LaneView::default()
            },
        )
    }

    fn feed_all(engine: &mut AsciiEngine, keys: &str, context: &InputContext<'_>) {
        for ch in keys.chars() {
            engine.feed(&Key::char(ch, false), context);
        }
    }

    // ------------------------------------------------------------------
    // interest：純 ASCII 字面 Claim；注音開頭、日文羅馬字、既有 lane 不接管。
    // ------------------------------------------------------------------

    #[test]
    fn printable_ascii_symbol_is_claim() {
        // `!` 沒有注音／日文語意：空白狀態也是 Claim。
        let engine = AsciiEngine::new();
        assert_eq!(
            engine.interest(&Key::char('!', false), &ctx(false)),
            Interest::Claim
        );
        // `;` 也是注音鍵盤上的符號鍵（ㄤ），但不會單獨開音節
        // （`starts_key` 只認字母與數字）；路由收斂到 `press_char_ascii`，
        // 與 base 相同，照字面 Claim。
        assert_eq!(
            engine.interest(&Key::char(';', false), &ctx(false)),
            Interest::Claim
        );
    }

    #[test]
    fn candidate_digit_is_not_mine() {
        let engine = AsciiEngine::new();
        // 候選窗開著時數字鍵屬於候選介面。
        assert_eq!(
            engine.interest(&Key::char('1', false), &ctx(true)),
            Interest::No
        );
        // 空白狀態的 `1` 是注音聲母 ㄅ，會開音節：讓給注音路徑。
        assert_eq!(
            engine.interest(&Key::char('1', false), &ctx(false)),
            Interest::Maybe
        );
        // 字面上下文（混打中）的數字鍵是字面。
        assert_eq!(
            engine.interest(&Key::char('1', false), &mid_run_ctx()),
            Interest::Claim
        );
    }

    #[test]
    fn named_keys_and_han_are_classified() {
        let engine = AsciiEngine::new();
        assert_eq!(
            engine.interest(&Key::new(KeyCode::Enter, None, false), &ctx(false)),
            Interest::No
        );
        assert_eq!(
            engine.interest(&Key::char('我', false), &ctx(false)),
            Interest::Maybe
        );
    }

    #[test]
    fn hello_is_claim_in_a_literal_run() {
        let engine = AsciiEngine::new();
        for ch in "hello".chars() {
            assert_eq!(
                engine.interest(&Key::char(ch, false), &mid_run_ctx()),
                Interest::Claim,
                "{ch:?} 在英文字面上下文要 Claim"
            );
        }
    }

    #[test]
    fn zhuyin_start_on_an_empty_run_is_maybe() {
        let engine = AsciiEngine::new();
        // 空白狀態的 `h` 會開注音音節（ZhEngine Claim）；ASCII 讓出，
        // 路由維持 Fast(ZH)，不會變成雙 Claim 的 Fallback。
        assert_eq!(
            engine.interest(&Key::char('h', false), &ctx(false)),
            Interest::Maybe
        );
        // 同一個鍵在字面上下文（混打中）就是 Claim。
        assert_eq!(
            engine.interest(&Key::char('h', false), &mid_run_ctx()),
            Interest::Claim
        );
    }

    #[test]
    fn owned_lanes_are_not_mine() {
        let engine = AsciiEngine::new();
        let zh_lanes = LaneView {
            zh_lane: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(
                &Key::char('j', false),
                &InputContext::routing(Mode::Mixed, None, zh_lanes)
            ),
            Interest::No
        );
        assert_eq!(
            engine.interest(
                &Key::char('j', false),
                &InputContext::routing(Mode::Mixed, Some(LanguageId::ZH), LaneView::default())
            ),
            Interest::No
        );
        let ja_only = LaneView {
            ja_only: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(
                &Key::char('j', false),
                &InputContext::routing(Mode::Mixed, None, ja_only)
            ),
            Interest::No
        );
        assert_eq!(
            engine.interest(
                &Key::char('j', false),
                &InputContext::routing(Mode::Mixed, Some(LanguageId::JA), LaneView::default())
            ),
            Interest::No
        );
        let prefix = LaneView {
            prefix_active: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(
                &Key::char('j', false),
                &InputContext::routing(Mode::Mixed, None, prefix)
            ),
            Interest::No
        );
    }

    #[test]
    fn ja_romaji_prefix_is_maybe() {
        let engine = AsciiEngine::new();
        let lanes = LaneView {
            ja_available: true,
            ascii_empty: false,
            ascii_len: 1,
            ascii_pieces_empty: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(
                &Key::char('a', false),
                &InputContext::routing(Mode::Mixed, None, lanes)
            ),
            Interest::Maybe
        );
    }

    #[test]
    fn zh_pending_is_maybe() {
        let engine = AsciiEngine::new();
        let lanes = LaneView {
            zh_pending: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(
                &Key::char('!', false),
                &InputContext::routing(Mode::Mixed, None, lanes)
            ),
            Interest::Maybe
        );
    }

    // ------------------------------------------------------------------
    // feed：字面 run 的假設。
    // ------------------------------------------------------------------

    #[test]
    fn feed_hello_builds_a_literal_hypothesis() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        let mut hypothesis = None;
        for ch in "hello".chars() {
            hypothesis = engine.feed(&Key::char(ch, false), &context);
        }
        let hypothesis = hypothesis.expect("hello 逐鍵都要產生假設");
        assert_eq!(hypothesis.surface, "hello");
        assert_eq!(hypothesis.reading, "", "英文沒有 reading");
        assert_eq!(hypothesis.score, 0);
        assert_eq!(hypothesis.span, Span::new(0, 5));
        assert_eq!(hypothesis.state_token.engine, LanguageId::ASCII);
    }

    #[test]
    fn feed_keeps_shift_capital() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        engine.feed(&Key::char('h', true), &context);
        for ch in "ello".chars() {
            engine.feed(&Key::char(ch, false), &context);
        }
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.preedit.as_ref(), "Hello", "Shift 後字面保留大寫");
        assert_eq!(snapshot.keys.as_ref(), "Hello");
    }

    #[test]
    fn feed_caps_and_shell_capitals() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        // Caps Lock：基礎小寫轉大寫。
        engine.feed(&Key::char('h', false).with_caps(), &context);
        // 外殼直接送大寫（沒有 Shift／caps 旗標）：照字面。
        engine.feed(&Key::char('E', false), &context);
        // Caps Lock＋Shift：反轉成小寫。
        engine.feed(&Key::char('L', true).with_caps(), &context);
        let snapshot = engine.snapshot();
        // `H`（Caps）＋`E`（外殼大寫）＋`l`（Caps＋Shift 反轉成小寫）。
        assert_eq!(snapshot.preedit.as_ref(), "HEl");
    }

    #[test]
    fn feed_digits_are_literal() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "12345", &context);
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.preedit.as_ref(), "12345");
        assert_eq!(snapshot.units.len(), 5);
        for unit in snapshot.units.iter() {
            assert_eq!(unit.keys, unit.surface, "字面 unit 的 keys 與 surface 相同");
            assert_eq!(unit.lang_script, LangScript::EnLatin);
        }
    }

    #[test]
    fn feed_after_hello_mixed_with_zhuyin() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "hello", &context);
        // 混注音的 `j`：字面上下文由 ASCII engine 接手；注音切分是
        // Session 混打管線（Phase 4 合併）的責任，這個引擎只留字面。
        assert_eq!(
            engine.interest(&Key::char('j', false), &context),
            Interest::Claim
        );
        feed_all(&mut engine, "ji3", &context);
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.keys.as_ref(), "helloji3");
        assert_eq!(snapshot.units.len(), 8);
    }

    #[test]
    fn feed_expired_does_not_advance() {
        let mut engine = AsciiEngine::new();
        let mut context = mid_run_ctx();
        context.deadline = Some(std::time::Instant::now());
        assert_eq!(engine.feed(&Key::char('h', false), &context), None);
        assert!(engine.units().is_empty());
    }

    #[test]
    fn ctrl_combinations_are_not_literals() {
        let engine = AsciiEngine::new();
        assert_eq!(
            engine.interest(&Key::char('c', false).with_ctrl(), &mid_run_ctx()),
            Interest::No
        );
        let mut engine = AsciiEngine::new();
        assert_eq!(
            engine.feed(&Key::char('c', false).with_ctrl(), &mid_run_ctx()),
            None
        );
        assert!(engine.units().is_empty());
    }

    #[test]
    fn feed_rejects_non_literal_keys() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        assert_eq!(
            engine.feed(&Key::new(KeyCode::Enter, None, false), &context),
            None
        );
        // 漢字不是 ASCII 字面：放手（None），由既有字面路徑處理。
        assert_eq!(engine.feed(&Key::char('我', false), &context), None);
        assert!(engine.units().is_empty());
    }

    // ------------------------------------------------------------------
    // candidates：字面、大寫與常見詞。
    // ------------------------------------------------------------------

    #[test]
    fn candidates_are_literal_uppercase_and_words() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "hel", &context);
        let candidates = engine.candidates(
            UnitRange::new(0, 3),
            &context,
            &crate::candidate::LearningHint::none(),
        );
        assert!(!candidates.is_empty());
        assert_eq!(candidates[0].surface, "hel", "字面本身排第一");
        assert_eq!(candidates[0].reading, "");
        assert_eq!(candidates[0].source, CandidateSource::Literal);
        assert!(
            candidates.iter().any(|c| c.surface == "HEL"),
            "要有大寫變體：{candidates:?}"
        );
        assert!(
            candidates.iter().any(|c| c.surface == "hello"),
            "要有常見詞補完：{candidates:?}"
        );
    }

    #[test]
    fn candidates_do_not_expand_the_range() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "hello", &context);
        let candidates = engine.candidates(
            UnitRange::new(0, 2),
            &context,
            &crate::candidate::LearningHint::none(),
        );
        assert_eq!(candidates[0].surface, "he", "候選只能來自 range 內的字面");
        assert!(engine.units().len() == 5, "candidates 不得改 units");
    }

    #[test]
    fn candidates_outside_the_run_are_empty() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "ab", &context);
        assert!(engine
            .candidates(
                UnitRange::new(2, 2),
                &context,
                &crate::candidate::LearningHint::none()
            )
            .is_empty());
        assert!(engine
            .candidates(
                UnitRange::new(5, 9),
                &context,
                &crate::candidate::LearningHint::none()
            )
            .is_empty());
    }

    // ------------------------------------------------------------------
    // snapshot／units／boundary：字面 units 與 run 邊界。
    // ------------------------------------------------------------------

    #[test]
    fn snapshot_lists_literal_units() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "ab", &context);
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.keys.as_ref(), "ab");
        assert_eq!(snapshot.preedit.as_ref(), "ab");
        assert_eq!(snapshot.cursor, Cursor::new(2, 0), "游標在 run 尾端");
        assert_eq!(snapshot.units.len(), 2);
        for unit in snapshot.units.iter() {
            assert_eq!(unit.keys, unit.surface);
            assert_eq!(unit.provenance, Provenance::Auto);
        }
        assert_eq!(snapshot.left_context.as_ref(), "");
    }

    #[test]
    fn units_match_the_snapshot() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "a!1", &context);
        assert_eq!(engine.units().len(), 3);
        assert_eq!(engine.units()[0].lang_script, LangScript::EnLatin);
        assert_eq!(engine.units()[1].lang_script, LangScript::Literal);
        assert_eq!(engine.cursor_unit(Cursor::new(1, 0)), Some(1));
        assert_eq!(engine.cursor_unit(Cursor::new(3, 0)), None);
    }

    #[test]
    fn boundary_moves_between_literal_units() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "abc", &context);
        // 字面 run 內逐字移動，邊界停在 run 的兩端。
        assert_eq!(
            engine.boundary(Cursor::new(1, 0), Dir::Left),
            Cursor::new(0, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(1, 0), Dir::Right),
            Cursor::new(2, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(0, 0), Dir::Left),
            Cursor::new(0, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(3, 0), Dir::Right),
            Cursor::new(3, 0)
        );
    }

    #[test]
    fn reset_clears_the_run() {
        let mut engine = AsciiEngine::new();
        let context = mid_run_ctx();
        feed_all(&mut engine, "ab", &context);
        engine.reset();
        assert!(engine.units().is_empty());
        let hypothesis = engine.feed(&Key::char('c', false), &context).unwrap();
        assert_eq!(hypothesis.surface, "c");
    }

    /// 通用候選入口（不綁 lane）：字面、大寫變體與常見詞補完。
    #[test]
    fn candidates_for_returns_literal_and_words() {
        use crate::session::{DisplayUnit, SessionConfig};
        use crate::zh::keyboard::Keyboard;

        let mut engine = AsciiEngine::new();
        let config = SessionConfig::new(Mode::Mixed);
        let units: Vec<DisplayUnit> = Vec::new();
        let cache = std::cell::RefCell::new(None);
        let ctx = CandidateContext {
            current: "",
            raw: "",
            units: &units,
            fuzzy_cache: &cache,
            config: &config,
            keyboard: Keyboard::standard(),
            syllable_edit: None,
            left_context: "",
        };
        let offer = engine.candidates_for(
            &[SyllableKey {
                keys: "hel",
                reading: None,
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        assert_eq!(offer.candidates[0].surface, "hel", "字面本身排第一");
        assert!(
            offer.candidates.iter().any(|c| c.surface == "HEL"),
            "要有大寫變體：{:?}",
            offer.candidates
        );
        assert!(
            offer.candidates.iter().any(|c| c.surface == "hello"),
            "要有常見詞補完：{:?}",
            offer.candidates
        );
        // 空片段不出候選。
        let empty = engine.candidates_for(
            &[SyllableKey {
                keys: "",
                reading: None,
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        assert!(empty.candidates.is_empty());
    }
}
