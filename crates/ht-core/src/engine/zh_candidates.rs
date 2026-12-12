//! 注音候選組裝（Phase 4 P4：組裝在引擎、引擎擁有組裝資源）。
//!
//! 這裡集中注音候選產生：詞格解碼、`zh_lm` 計分、個人學習排序、模糊音／近音、
//! 原始輸入候選、逐音節候選與修剪到游標音節。P3 把程式碼從 `session/` 集中到
//! 這裡；P4 讓 [`ZhEngine`](super::ZhEngine) 真的擁有組裝：詞庫／ctx／`zh_lm`
//! 由引擎持有，`assemble_candidates` 不再借用 `&mut Session`。
//!
//! `Session` 的注音顯示狀態（`base`／`segments`／`composition`／`units`／
//! `candidates`／`pending`／`locks`／`zh_window`…）仍由 `Session` 持有——
//! 它們同時被混打、日文與游標／提交路徑讀寫——引擎透過 [`ZhAssembly`]
//! （可寫欄位）與 [`ZhDisplay`]（唯讀顯示欄位）借用。`Session::rebuild_zh()`
//! 從互相獨位的欄位建出 [`ZhAssembly`] 交進引擎；借用檢查保證引擎與 `Session`
//! 欄位不重疊，`mem::take` 因此消失。
//!
//! 顯示游標鏈（`zh_cell`／`cursor_runes`／…）在引擎裡有一份
//! 注音 lane 的精確版本（[`ZhDisplay`] 的自由函式），與 `Session` 的同名方法
//! 成對；候選窗預覽分支只在 `candidate_window && in_ja_lane` 出現，注音組裝
//! 走不到，所以這裡不重現它。`composed_text`／`cursor_byte` 不在引擎重建：
//! 那條鏈只餵 `Composition.cursor`，而它在 production 從不讀（顯示游標是
//! `Session::cursor()` 的責任），已移除，只留 `Session` 一份。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::candidate::{Candidate, CandidateSource, LearningHint};
use crate::composition::{CompSegment, Composition, Owner};
use crate::decode::{Decoder, Hypothesis, Lock, Locks, Seg};
use crate::lang::Lang;
use crate::lattice::{InMemoryLexicon, Lattice, Lexicon};
use crate::score::ScoreContext;
use crate::segment::{Script, Segment};
use crate::session::candidate_set::{AssemblyOptions, CandidateSet, SurfaceMatch};
use crate::session::units::{DisplayUnit, UnitOverride, UnitSnapshot};
use crate::session::{
    CandidateAction, ChoiceCursor, EditWindow, RerankOptions, Session, SessionConfig, ZhWindowKey,
    ZhWindowState, DEFAULT_MAX_CANDIDATES, NEAR_COMBINATIONS, NEUTRAL_DELTA_LOG10,
    TONE3_DELTA_LOG10, TONELESS_COMBINATIONS, ZH_WINDOW_CONTEXT, ZH_WINDOW_SYLLABLES,
};
use crate::zh::han::is_han;
use crate::zh::input::ZhInput;
use crate::zh::keyboard::Keyboard;
use crate::zh::select::SelectOptions;
use crate::zh::syllable::{class_of, parse_reading, Class, Syllable};

use super::zh::zh_syllable_groups;
use super::ZhEngine;

/// 注音組裝需要的 `Session` 狀態借用。
///
/// 可寫欄位是組裝的輸出（`base`／`segments`／`candidates`…）與注音後端狀態
/// （`locks`／`zh_window`／`fuzzy_cache`）；唯讀欄位是組裝的輸入。全部由
/// `Session::rebuild_zh()` 從互相獨位的欄位建出，引擎不接觸 `Session` 整體。
pub(crate) struct ZhAssembly<'a> {
    // ── 唯讀：設定與學習 ──
    /// 設定（`toneless`、`learning`、`rerank`、`fuzzy_pairs`、`max_candidates`）。
    pub config: &'a SessionConfig,
    /// 學習提示（候選排序）；`prepare` 已折進 rank 鍵，引擎不再讀 personal。
    pub hint: &'a LearningHint,
    // ── 唯讀：注音輸入狀態 ──
    /// 已完成音節。
    pub syllables: &'a [Syllable],
    /// 每個已完成音節的實際按鍵。
    pub zh_syllable_keys: &'a [String],
    /// 注音按鍵機（未完成注音）。
    pub zh: &'a ZhInput,
    /// 連續注音段的邊界（音節索引）。
    pub zh_run_breaks: &'a [usize],
    /// 排序資料的世代。
    pub zh_rank_epoch: &'a u64,
    /// 已 commit 的左文（不含目前組字）；注音選字前文只取這一段的尾端。
    pub committed: &'a str,
    // ── 唯讀：顯示狀態 ──
    /// 語言無關組字模型（所有權來源）；`sync_zh_locks` 讀 `User` 標記，
    /// `sync_composition_zh` 寫回片段。
    pub composition: &'a mut Composition,
    /// 目前顯示 unit（候選讀音反推）。
    pub units: &'a [DisplayUnit],
    /// 字面（組字插入點的文字）。
    pub literal: &'a str,
    /// 字面插在幾個已完成音節之後。
    pub literal_anchor: usize,
    /// 未完成注音的游標。
    pub pending_cursor: &'a mut Option<usize>,
    /// 字面尾巴。
    pub literal_tail: &'a str,
    /// Tab 接受的補全（`displayed_base` 優先）。
    pub accepted_completion: &'a Option<String>,
    /// 正規化前的游標 rune（`MIXED_CURSOR_END` 是結尾哨兵）。
    pub cursor_rune: usize,
    /// 片段編輯視窗。
    pub edit: Option<EditWindow>,
    /// 候選視窗是否開著。
    pub candidate_window: bool,
    /// 這次組字是否走注音路徑。
    pub zh_lane: bool,
    // ── 可寫：注音後端狀態 ──
    /// 注音解碼器的片段鎖定。
    pub locks: &'a mut Locks,
    /// 注音視窗快取。
    pub zh_window: &'a mut Option<ZhWindowState>,
    /// 模糊音候選快取。
    pub fuzzy_cache: &'a RefCell<Option<(Vec<String>, Vec<Candidate>)>>,
    /// 待套用／已套用的顯示快照。
    pub unit_override: &'a mut Option<UnitOverride>,
    // ── 可寫：組裝輸出 ──
    /// 已轉換的顯示字串。
    pub base: &'a mut String,
    /// 輸出片段。
    pub segments: &'a mut Vec<Segment>,
    /// 候選清單。
    pub candidates: &'a mut Vec<Candidate>,
    /// 候選逐項範圍（音節索引；`None` 表示整段）。
    pub candidate_spans: &'a mut Option<Vec<Option<(usize, usize)>>>,
    /// 尚未轉換的尾巴。
    pub pending: &'a mut String,
    /// 補全建議。
    pub suggestion: &'a mut Option<String>,
    /// 待選路徑快照。
    pub last_hypotheses: &'a mut Vec<Hypothesis>,
    /// 字面在目前轉換結果中的位元組位置。
    pub literal_offset: &'a mut usize,
}

/// 注音顯示游標鏈的唯讀視圖。
///
/// 引擎的注音 lane 顯示函式（[`zh_cell`]／[`cursor_runes`]／…）只讀這些；
/// 與 `Session` 的同名方法成對，取值相同。呼叫端從 [`ZhAssembly`] 的獨位
/// 欄位建出它，不整體借用 `Session`。
pub(crate) struct ZhDisplay<'a> {
    /// 這次組字是否走注音路徑。
    pub zh_lane: bool,
    /// 正規化前的游標 rune。
    pub cursor_rune: usize,
    /// 未完成注音的游標。
    pub pending_cursor: Option<usize>,
    /// 音節數。
    pub syllables_len: usize,
    /// 已轉換的顯示字串。
    pub base: &'a str,
    /// 字面。
    pub literal: &'a str,
    /// 字面位元組位置。
    pub literal_offset: usize,
    /// 字面尾巴。
    pub literal_tail: &'a str,
    /// 尚未轉換的尾巴。
    pub pending: &'a str,
    /// 待選路徑快照（`cell_byte` 的片段路徑）。
    pub last_hypotheses: &'a [Hypothesis],
    /// 顯示快照（釘住字面）。
    pub unit_override: &'a Option<UnitOverride>,
    /// 每個音節的實際按鍵。
    pub zh_syllable_keys: &'a [String],
    /// Tab 接受的補全。
    pub accepted_completion: &'a Option<String>,
}

/// [`zh_choice_candidates`] 的輸入；全部唯讀，`&Session` 就能借。
pub(crate) struct ZhChoiceView<'a> {
    /// 目前顯示 unit（讀音反推範圍）。
    pub units: &'a [DisplayUnit],
    /// 模糊音候選快取。
    pub fuzzy_cache: &'a RefCell<Option<(Vec<String>, Vec<Candidate>)>>,
    /// 設定。
    pub config: &'a SessionConfig,
    /// 學習提示（候選排序）；`prepare` 已折進 rank 鍵，引擎不再讀 personal。
    pub hint: &'a LearningHint,
}

// ── 注音 lane 的顯示游標鏈 ───────────────────────────────────────────
//
// 與 `Session` 的同名方法成對（insert_literal／displayed_base／pinned_display／
// base_rune_count／rune_count／cursor_runes／zh_pending_start_rune／
// zh_cell_rune／cell_byte／zh_cell），取值相同。`composed_text`／`cursor_byte`
// 不在這裡重建：那條鏈只餵 production 從不讀的 `Composition.cursor`，已移除。
// 候選窗預覽分支只在 `candidate_window && in_ja_lane` 出現，注音組裝走不到。

/// 把字面按鍵插回轉換結果的對應位置（成對：`Session::insert_literal`）。
pub(crate) fn insert_literal_at(base: &str, literal: &str, offset: usize) -> String {
    if literal.is_empty() {
        return base.to_string();
    }
    let mut offset = offset.min(base.len());
    while offset > 0 && !base.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut out = String::with_capacity(base.len() + literal.len());
    out.push_str(&base[..offset]);
    out.push_str(literal);
    out.push_str(&base[offset..]);
    out
}

/// 注音 lane 的顯示底字（成對：`Session::displayed_base` 的注音分支）。
pub(crate) fn displayed_base_zh<'a>(d: &ZhDisplay<'a>) -> Cow<'a, str> {
    if let Some(text) = d.accepted_completion {
        return Cow::Borrowed(text);
    }
    if let Some(text) = pinned_display_zh(d) {
        return Cow::Owned(text);
    }
    Cow::Borrowed(d.base)
}

/// 使用者選過的釘住字面（成對：`Session::pinned_display`，注音 lane）。
pub(crate) fn pinned_display_zh(d: &ZhDisplay<'_>) -> Option<String> {
    let (units, _) = d.unit_override.as_ref().and_then(UnitOverride::applied)?;
    if !units.iter().any(|unit| unit.owner == Owner::User) {
        return None;
    }
    // 沒有原始 keys 的 unit 不能串成「已釘住」的按鍵流。
    if units.iter().any(|unit| unit.keys.is_empty()) {
        return None;
    }
    let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
    if keys.is_empty() {
        return None;
    }
    let current = zh_keys_for_range_in(d.zh_syllable_keys, d.syllables_len, 0, d.syllables_len);
    if current.is_empty() {
        return None;
    }
    if !current.contains(&keys) {
        return None;
    }
    Some(units.iter().map(|unit| unit.surface.as_str()).collect())
}

/// 不含未完成注音與字面尾巴的顯示字串 rune 數（成對：`Session::base_rune_count`）。
pub(crate) fn base_rune_count_zh(d: &ZhDisplay<'_>) -> usize {
    insert_literal_at(&displayed_base_zh(d), d.literal, d.literal_offset)
        .chars()
        .count()
}

/// 目前顯示字串的 rune 數（成對：`Session::rune_count`）。
pub(crate) fn rune_count_zh(d: &ZhDisplay<'_>) -> usize {
    base_rune_count_zh(d) + d.pending.chars().count() + d.literal_tail.chars().count()
}

/// 正規化後的游標 rune（成對：`Session::cursor_runes`）。
pub(crate) fn cursor_runes_zh(d: &ZhDisplay<'_>) -> usize {
    if d.cursor_rune == Session::MIXED_CURSOR_END && d.pending_cursor.is_none() {
        return rune_count_zh(d);
    }
    if d.zh_lane {
        if let Some(offset) = d.pending_cursor {
            let start = zh_pending_start_rune_zh(d);
            return (start + offset).min(rune_count_zh(d));
        }
        let base = base_rune_count_zh(d);
        let raw = d.cursor_rune.min(base);
        if raw >= base {
            // 舊路徑在音節結尾把字面也算進游標，維持同一個落點。
            return rune_count_zh(d);
        }
        (raw + d.pending.chars().count()).min(rune_count_zh(d))
    } else {
        d.cursor_rune.min(rune_count_zh(d))
    }
}

/// 未完成注音在顯示字串中的 rune 起點（成對：`Session::zh_pending_start_rune`）。
pub(crate) fn zh_pending_start_rune_zh(d: &ZhDisplay<'_>) -> usize {
    let base = base_rune_count_zh(d);
    if zh_cell_zh(d) >= d.syllables_len {
        return base;
    }
    let display = insert_literal_at(&displayed_base_zh(d), d.literal, d.literal_offset);
    cell_byte_zh(d, &display, zh_cell_zh(d))
        .map(|byte| crate::output::rune_offset(&display, byte))
        .unwrap_or(base)
}

/// 音節格在顯示字串中的 rune（成對：`Session::zh_cell_rune`）。
pub(crate) fn zh_cell_rune_zh(d: &ZhDisplay<'_>, cell: usize) -> usize {
    let display = displayed_base_zh(d);
    let byte = cell_byte_zh(d, &display, cell)
        .unwrap_or(display.len())
        .min(display.len());
    let mut rune = crate::output::rune_offset(&display, byte);
    if !d.literal.is_empty() {
        let mut at_literal = d.literal_offset.min(display.len());
        while at_literal > 0 && !display.is_char_boundary(at_literal) {
            at_literal -= 1;
        }
        if at_literal <= byte {
            rune += d.literal.chars().count();
        }
    }
    rune
}

/// 音節格換成 `base` 內的位元組位置（成對：`Session::cell_byte`）。
pub(crate) fn cell_byte_zh(d: &ZhDisplay<'_>, base: &str, cell: usize) -> Option<usize> {
    let path = d
        .last_hypotheses
        .iter()
        .find(|hypothesis| hypothesis.text == base)
        .or_else(|| {
            (base == d.base)
                .then(|| d.last_hypotheses.first())
                .flatten()
        })?
        .segments
        .as_slice();
    let mut byte = 0;
    for segment in path {
        if cell <= segment.start {
            return Some(byte);
        }
        if cell < segment.end {
            let offset = cell - segment.start;
            return Some(byte + crate::session::segments::byte_at_rune(&segment.word, offset));
        }
        byte += segment.word.len();
    }
    Some(byte.min(base.len()))
}

/// 注音 lane 的游標音節格（成對：`Session::zh_cell`）。
pub(crate) fn zh_cell_zh(d: &ZhDisplay<'_>) -> usize {
    if d.zh_lane {
        let cells = d.syllables_len;
        if d.cursor_rune == Session::MIXED_CURSOR_END
            || (d.pending_cursor.is_none() && cursor_runes_zh(d) >= rune_count_zh(d))
        {
            return cells;
        }
        // 音節格由注音依附的穩定字串位置決定；不能直接用含注音的
        // `cursor_runes()`，否則會落到下一個音節格。
        let target = d.cursor_rune.min(base_rune_count_zh(d));
        let mut best = 0;
        for cell in 0..=cells {
            if zh_cell_rune_zh(d, cell) <= target {
                best = cell;
            } else {
                break;
            }
        }
        best.min(cells)
    } else {
        cursor_runes_zh(d)
    }
}

/// 一段連續音節的實際按鍵（成對：`Session::zh_keys_for_range`）。
pub(crate) fn zh_keys_for_range_in(
    keys: &[String],
    total: usize,
    start: usize,
    len: usize,
) -> String {
    let end = start.saturating_add(len).min(total);
    (start..end)
        .map(|index| keys.get(index).cloned().unwrap_or_default())
        .collect()
}

/// 某個已完成音節的實際按鍵（成對：`Session::zh_syllable_key`）。
pub(crate) fn zh_syllable_key_in(keys: &[String], index: usize) -> String {
    keys.get(index).cloned().unwrap_or_default()
}

/// 候選數上限（成對：`Session::max_candidates`）。
pub(crate) fn max_candidates_in(config: &SessionConfig) -> usize {
    config.max_candidates.clamp(1, DEFAULT_MAX_CANDIDATES)
}

/// 注音選字模型的前文與 gating 選項；預設全關（`0`／`0`）。
pub(crate) fn select_options_in(config: &SessionConfig) -> SelectOptions {
    SelectOptions {
        context_chars: config.select_context_chars,
        gate_top: config.select_gate_top,
    }
}

/// 游標所在音節的索引（成對：`Session::zh_cursor_syllable`）。
pub(crate) fn zh_cursor_syllable_in(d: &ZhDisplay<'_>) -> Option<usize> {
    let syllables = d.syllables_len;
    if syllables == 0 {
        return None;
    }
    Some(zh_cell_zh(d).min(syllables - 1))
}

/// 依讀音對回組字尾端的 unit 範圍（成對：`Session::reading_unit_match`）。
pub(crate) fn reading_unit_match_in(
    units: &[DisplayUnit],
    reading: &str,
) -> Option<(usize, usize)> {
    let whole = units.len();
    let want: String = reading.chars().filter(|ch| !ch.is_whitespace()).collect();
    if want.is_empty() {
        return None;
    }
    let mut acc = String::new();
    for start in (0..whole).rev() {
        let Some(piece) = units[start].reading.as_deref() else {
            break;
        };
        let piece: String = piece.chars().filter(|ch| !ch.is_whitespace()).collect();
        acc.insert_str(0, &piece);
        if acc == want {
            return Some((start, whole));
        }
        if !want.ends_with(acc.as_str()) {
            break;
        }
    }
    None
}

/// [`reading_unit_match_in`]，對不上時當成整段 `0..units.len()`。
pub(crate) fn reading_unit_range_in(units: &[DisplayUnit], reading: &str) -> (usize, usize) {
    reading_unit_match_in(units, reading).unwrap_or((0, units.len()))
}

/// 從 `Composition` 產生注音解碼器的鎖定（成對：`Session::sync_zh_locks`）。
pub(crate) fn zh_locks_from(composition: &Composition, syllable_count: usize) -> Locks {
    let count = syllable_count;
    let mut locks = Locks::new();
    for mark in composition.user_marks() {
        if mark.lang != Lang::Zh || mark.units == 0 {
            continue;
        }
        let end = mark.start.saturating_add(mark.units);
        if mark.start >= count || end > count {
            continue;
        }
        locks.insert(
            mark.start,
            Lock {
                word: mark.surface.clone(),
                len: mark.units,
                ..Lock::default()
            },
        );
    }
    locks
}

/// 取走待套用快照（成對：`Session::take_pending_unit_override`）。
pub(crate) fn take_pending_unit_override(slot: &mut Option<UnitOverride>) -> Option<UnitSnapshot> {
    match slot.take() {
        Some(UnitOverride::Pending { pin, applied }) => {
            *slot = applied.map(UnitOverride::Applied);
            Some(pin)
        }
        Some(state @ UnitOverride::Applied(_)) => {
            *slot = Some(state);
            None
        }
        None => None,
    }
}

/// 只丟掉待套用快照（成對：`Session::clear_pending_unit_override`）。
pub(crate) fn clear_pending_unit_override(slot: &mut Option<UnitOverride>) {
    match slot.take() {
        Some(UnitOverride::Pending { applied, .. }) => {
            *slot = applied.map(UnitOverride::Applied);
        }
        Some(state @ UnitOverride::Applied(_)) => *slot = Some(state),
        None => {}
    }
}

impl ZhEngine {
    /// 執行一次 production 注音候選重建（P4：不借用 `Session`）。
    ///
    /// 引擎執行 [`rebuild_zh_inner`](Self::rebuild_zh_inner) 的組裝；`Session`
    /// 的顯示狀態透過 [`ZhAssembly`] 借入，引擎的詞庫／ctx／`zh_lm` 由
    /// `Session::new` 注入。重建同時記下涵蓋的 unit 數與音節群組，供
    /// [`LanguageEngine::candidates`](super::LanguageEngine::candidates) 的
    /// 整段守衛與局部選字使用。學習提示與 [`retrim_zh_candidates`] 一致，
    /// 隨 [`ZhAssembly`] 帶入（P8a：排序讀 `hint.rank`，引擎不再讀 personal）。
    pub(crate) fn assemble_candidates(
        &mut self,
        anchor: usize,
        assembly: &mut ZhAssembly<'_>,
    ) -> Vec<Candidate> {
        self.rebuild_zh_inner(anchor, assembly);
        self.last_candidates = assembly.candidates.clone();
        self.last_units = assembly.units.len();
        self.groups = zh_syllable_groups(assembly.units, assembly.syllables).unwrap_or_default();
        self.last_candidates.clone()
    }

    /// 注音顯示與候選共用的排序：nbest → 個人學習 → rerank。
    ///
    /// 兩邊各自排序會分叉（`ji3` 顯示「我」、候選第一項「捰」），所以只在
    /// 這裡排一次，呼叫端都拿同一份結果。
    pub(crate) fn rank_zh_hypotheses(
        &self,
        mut hypotheses: Vec<Hypothesis>,
        reading: &str,
        config: &SessionConfig,
        hint: &LearningHint,
    ) -> Vec<Hypothesis> {
        if config.learning {
            // 與 `personal::rank_hypotheses` 相同的排序鍵 `(group, cost - lift)`；
            // group／lift 改從 hint 的 rank 來（`prepare` 已折進、與 rank_key
            // 逐位元相同），引擎不再讀 personal store。P8c 再折抵 hint 的
            // boost（surface＋reading＋context／clause 的總和，上限
            // `learn::hint::BOOST_TOTAL_CAP`）：boost 是 rank 之外的額外一層，
            // group 仍是主排序鍵，被跳過的詞不會因 boost 回到較高群組。
            hypotheses.sort_by_key(|item| {
                let rank = hint.rank(&item.text, reading);
                let boost = hint.boost_lift(&item.text, reading);
                (
                    rank.group,
                    item.cost.saturating_sub(rank.lift).saturating_sub(boost),
                )
            });
        }
        if let Some(options) = &config.rerank {
            Self::apply_rerank(&mut hypotheses, options);
        }
        hypotheses
    }

    /// 有詞典字時不讓字面讀音排第一，並讓顯示與候選第一項指向同一條路徑。
    ///
    /// 優先取整條路徑都是詞典字的一條；`nbest` 會對非詞疊字加成本，
    /// `decoder.best` 不會，所以第一條可能是「字面讀音＋詞」而不是整串詞。
    pub(crate) fn prefer_dictionary_hypothesis(hypotheses: &mut Vec<Hypothesis>, literal: &str) {
        let dictionary_path = |hypothesis: &Hypothesis| {
            !hypothesis.segments.is_empty()
                && hypothesis
                    .segments
                    .iter()
                    .all(|segment| segment.word.chars().any(is_han))
        };
        let index = hypotheses
            .iter()
            .position(|hypothesis| hypothesis.text != literal && dictionary_path(hypothesis))
            .or_else(|| {
                hypotheses.iter().position(|hypothesis| {
                    hypothesis.text != literal && hypothesis.text.chars().any(is_han)
                })
            });
        let Some(index) = index else {
            return;
        };
        if index > 0 {
            let display = hypotheses.remove(index);
            hypotheses.insert(0, display);
        }
    }

    /// 注音候選範圍：游標 .. 組字結尾（Model A、I-7）。
    ///
    /// 範圍從游標涵蓋到組字結尾，不切在片段邊界；每個候選自帶的 span 由修剪
    /// 區塊決定。游標在組字結尾時右邊沒有東西，取最後一個已完成片段（剛打完
    /// 的詞）。回傳音節索引 `start..end`。
    pub(crate) fn zh_candidate_range(
        &self,
        display_segments: &[Seg],
        d: &ZhDisplay<'_>,
    ) -> Option<(usize, usize)> {
        let syllables = d.syllables_len;
        if syllables == 0 {
            return None;
        }
        let cell = zh_cell_zh(d);
        if cell < syllables {
            // Model A：游標 .. 組字結尾，不切在片段邊界。
            return Some((cell.min(syllables), syllables));
        }
        // 游標在組字結尾：右邊沒東西，取最後一個已完成片段。
        let mut last: Option<(usize, usize)> = None;
        for segment in display_segments {
            if segment.end > segment.start {
                last = Some((segment.start, segment.end.min(syllables)));
            }
        }
        last
    }

    /// 游標附近要重解的音節範圍；尾巴打字時取尾巴 N 個。
    pub(crate) fn zh_window_bounds(
        total: usize,
        anchor: usize,
        edit: Option<EditWindow>,
    ) -> (usize, usize) {
        let window = ZH_WINDOW_SYLLABLES.max(1);
        let left = window / 2;
        let right = window - left;
        // 明確選字時只重解 target 本身；左右鄰居用上下文鎖釘住。
        if let Some(edit) = edit {
            let start = edit.start.min(total.saturating_sub(1));
            let end = edit
                .start
                .saturating_add(edit.len.max(1))
                .max(start + 1)
                .min(total);
            return (start, end);
        }
        let cell = anchor.min(total);
        if cell >= total {
            (total.saturating_sub(window), total)
        } else {
            (cell.saturating_sub(left), (cell + right).min(total))
        }
    }

    /// 把整段鎖定平移到視窗內的索引；視窗外的鎖定由釘住的片段負責。
    pub(crate) fn window_locks(locks: &Locks, start: usize, end: usize) -> Locks {
        locks
            .iter()
            .filter_map(|(lock_start, lock)| {
                let lock_end = lock_start.saturating_add(lock.len);
                (*lock_start >= start && lock_end <= end).then(|| {
                    let shifted = lock.clone();
                    (*lock_start - start, shifted)
                })
            })
            .collect()
    }

    /// 把視窗解碼出來的片段接回前後已釘住的部分。
    pub(crate) fn stitch_segments(
        prefix: &[Seg],
        window: &[Seg],
        start: usize,
        suffix: &[Seg],
    ) -> Vec<Seg> {
        let mut joined = prefix.to_vec();
        joined.extend(window.iter().map(|seg| Seg {
            start: seg.start + start,
            end: seg.end + start,
            ..seg.clone()
        }));
        joined.extend_from_slice(suffix);
        joined
    }

    /// 注音候選重建主體（原 `Session::rebuild_zh_inner`）。
    ///
    /// 讀 [`ZhAssembly`] 的注音狀態，寫回顯示輸出；詞庫／ctx／`zh_lm` 用引擎
    /// 自己的（`Session::new` 注入）。沒有詞庫時不組裝，呼叫端維持現狀。
    pub(crate) fn rebuild_zh_inner(&self, anchor: usize, a: &mut ZhAssembly<'_>) {
        let Some(lexicon) = self.lexicon.as_ref() else {
            // 沒有詞庫（單元測試引擎）：不組裝。production 引擎在
            // `Session::new` 就注入詞庫，不會走這裡。
            return;
        };
        *a.pending = a.zh.pending();
        if a.pending.is_empty() {
            *a.pending_cursor = None;
        } else if let Some(offset) = *a.pending_cursor {
            *a.pending_cursor = Some(offset.min(a.pending.chars().count()));
        }
        let syllables = a.syllables.to_vec();
        if syllables.is_empty() {
            clear_pending_unit_override(a.unit_override);
            *a.zh_window = None;
            let display = ZhDisplay {
                zh_lane: a.zh_lane,
                cursor_rune: a.cursor_rune,
                pending_cursor: *a.pending_cursor,
                syllables_len: a.syllables.len(),
                base: &*a.base,
                literal: a.literal,
                literal_offset: *a.literal_offset,
                literal_tail: a.literal_tail,
                pending: &*a.pending,
                last_hypotheses: &*a.last_hypotheses,
                unit_override: &*a.unit_override,
                zh_syllable_keys: a.zh_syllable_keys,
                accepted_completion: a.accepted_completion,
            };
            self.sync_composition_zh(&display, a.composition, &[], &[]);
            return;
        }
        let readings = self.zh_readings(&syllables, a.config);
        // 片段鎖定只涵蓋目前還在的音節；由 `Composition` 的 User 標記推導，
        // 過期的標記在推導時自然被丟掉。
        *a.locks = zh_locks_from(a.composition, a.syllables.len());
        let total = readings.len();
        let prev = a.zh_window.take();
        // 視窗外的片段直接沿用上一次結果；只有視窗內的音節重新解碼。
        let mut start = 0usize;
        let mut end = total;
        let mut pin_left = 0usize;
        let mut pin_right = total;
        if let Some(prev) = &prev {
            let (mut left, mut right) = Self::zh_window_bounds(total, anchor, a.edit);
            left = left.min(total.saturating_sub(1));
            right = right.max(left + 1).min(total);
            if a.edit.is_some() {
                pin_left = left;
                pin_right = right;
            }
            // 視窗邊界不得切開上一次的詞或使用者鎖定的詞；明確選字時
            // 只擴到 target 之外，target 本身仍留給解碼器換字。
            for seg in &prev.segments {
                if seg.start < left && left < seg.end {
                    if a.edit.is_none() || seg.end <= pin_left {
                        left = seg.start;
                    } else if seg.start < pin_left && pin_left < seg.end {
                        // target 落在這個詞中間：整個詞一起重解，詞外不動。
                        left = seg.start;
                        pin_left = seg.start;
                    }
                }
                if seg.start < right && right < seg.end {
                    if a.edit.is_none() || seg.start >= pin_right {
                        right = seg.end;
                    } else if seg.start < pin_right && pin_right < seg.end {
                        right = seg.end;
                        pin_right = seg.end;
                    }
                }
            }
            for (lock_start, lock) in a.locks.iter() {
                let lock_end = lock_start.saturating_add(lock.len);
                if *lock_start < left && left < lock_end {
                    left = *lock_start;
                }
                if *lock_start < right && right < lock_end {
                    right = lock_end;
                }
            }
            left = left.min(total.saturating_sub(1));
            right = right.max(left + 1).min(total);
            // 讀音必須在同一個位置對得上；中間插入／刪除會讓索引位移，退回整段。
            let prev_readings = &prev.key.readings;
            let prefix_ok =
                left <= prev_readings.len() && prev_readings[..left] == readings[..left];
            let suffix_ok = right == total
                || (right <= prev_readings.len()
                    && prev_readings.len() == total
                    && prev_readings[right..] == readings[right..]);
            if prefix_ok && suffix_ok {
                let prefix_end = prev
                    .segments
                    .iter()
                    .filter(|seg| seg.end <= left)
                    .map(|seg| seg.end)
                    .max();
                let suffix_start = prev
                    .segments
                    .iter()
                    .filter(|seg| seg.start >= right)
                    .map(|seg| seg.start)
                    .min();
                if (left == 0 || prefix_end == Some(left))
                    && (right == total || suffix_start == Some(right))
                {
                    pin_left = left;
                    pin_right = right;
                    // 視窗左右各多帶幾個已釘住的音節當 bigram 上下文；
                    // 這些音節用鎖定固定，只有視窗內容會改變。
                    let mut ctx_start = left.saturating_sub(ZH_WINDOW_CONTEXT);
                    for seg in &prev.segments {
                        if seg.start < ctx_start
                            && ctx_start < seg.end
                            && (a.edit.is_none() || seg.end <= pin_left)
                        {
                            ctx_start = seg.start;
                        }
                    }
                    let mut ctx_end = (right + ZH_WINDOW_CONTEXT).min(total);
                    for seg in &prev.segments {
                        if seg.start < ctx_end
                            && ctx_end < seg.end
                            && (a.edit.is_none() || seg.start >= pin_right)
                        {
                            ctx_end = seg.end;
                        }
                    }
                    ctx_end = ctx_end.min(total);
                    start = ctx_start.min(total.saturating_sub(1));
                    end = ctx_end.max(start + 1).min(total);
                }
            }
            if start == 0 && end == total {
                pin_left = 0;
                pin_right = total;
            }
        }
        let mut prefix_text = String::new();
        let mut prefix_segments: Vec<Seg> = Vec::new();
        let mut suffix_text = String::new();
        let mut suffix_segments: Vec<Seg> = Vec::new();
        if let Some(prev) = &prev {
            for seg in &prev.segments {
                if start > 0 && seg.end <= start {
                    prefix_text.push_str(&seg.word);
                    prefix_segments.push(seg.clone());
                } else if end < total && seg.start >= end {
                    suffix_text.push_str(&seg.word);
                    suffix_segments.push(seg.clone());
                }
            }
        }
        let window_readings = readings[start..end].to_vec();
        let units: Vec<&str> = window_readings.iter().map(String::as_str).collect();
        let mut window_locks = Self::window_locks(a.locks, start, end);
        // 已釘住、但落在解碼範圍內當上下文的片段：鎖成原本的詞。
        if let Some(prev) = &prev {
            for seg in &prev.segments {
                let left_context = seg.start >= start && seg.end <= pin_left;
                let right_context = seg.start >= pin_right && seg.end <= end;
                if left_context || right_context {
                    window_locks.insert(
                        seg.start - start,
                        Lock {
                            segmentation: true,
                            word: seg.word.clone(),
                            len: seg.end - seg.start,
                            ..Lock::default()
                        },
                    );
                }
            }
        }
        let window_reading = window_readings.join(" ");
        let window_literal = window_readings.join("");
        #[cfg(test)]
        crate::engine::probe::note_zh_decode();
        let lattice = Lattice::build(&units, lexicon, &self.ctx).ok();
        let reading = readings.join(" ");
        let literal = readings.join("");
        let (window_base, window_segments, hypotheses, suggestion) = if let Some(lattice) = lattice
        {
            let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
            let decoder = zh_decoder(lexicon, &self.ctx, scorer.as_ref())
                .with_select_context(a.committed)
                .with_select_options(select_options_in(a.config));
            // 顯示與候選共用同一份排序：nbest → 個人學習 → 選字模型 → 字典路徑優先。
            let (found, _) =
                decoder.nbest(&lattice, &window_locks, false, max_candidates_in(a.config));
            let mut found = self.rank_zh_hypotheses(found, &window_reading, a.config, a.hint);
            decoder.rerank_select(&mut found, &lattice);
            Self::prefer_dictionary_hypothesis(&mut found, &window_literal);
            let (surface, segments) = if let Some(best) = found.first() {
                (best.text.clone(), best.segments.clone())
            } else {
                // nbest 沒有結果時退回解碼器的最佳路徑，至少維持可顯示與可送出。
                let (segs, _) = decoder.best(&lattice, &window_locks, false);
                let conversion = decoder.conversion(&lattice, &segs, Lang::Zh);
                (conversion.surface, segs)
            };
            let (completion, _) = decoder.complete(&lattice, &segments);
            let suggestion = completion.found().then(|| completion.entry.surface.clone());
            let mapped = found
                .into_iter()
                .map(|mut hypothesis| {
                    hypothesis.text = format!("{prefix_text}{}{suffix_text}", hypothesis.text);
                    hypothesis.segments = Self::stitch_segments(
                        &prefix_segments,
                        &hypothesis.segments,
                        start,
                        &suffix_segments,
                    );
                    hypothesis
                })
                .collect();
            (surface, segments, mapped, suggestion)
        } else {
            (
                window_literal.clone(),
                vec![Seg::new(window_literal.clone(), 0, window_readings.len())],
                Vec::new(),
                None,
            )
        };
        let mut display_segments = prefix_segments;
        display_segments.extend(window_segments.iter().map(|seg| Seg {
            start: seg.start + start,
            end: seg.end + start,
            ..seg.clone()
        }));
        display_segments.extend(suffix_segments);
        *a.base = format!("{prefix_text}{window_base}{suffix_text}");
        *a.segments = Session::segments_of(&display_segments, Lang::Zh, Script::Bopomofo);
        // 刪除一個 unit 後，其餘 unit 的字面與 keys 不變；只有按鍵流仍
        // 完全相同時才套用，下一次真正改讀音就自然失效。
        if let Some((pin_units, pin_spans)) = take_pending_unit_override(a.unit_override) {
            let pin_keys: String = pin_units.iter().map(|unit| unit.keys.as_str()).collect();
            let keys =
                zh_keys_for_range_in(a.zh_syllable_keys, a.syllables.len(), 0, a.syllables.len());
            if !pin_keys.is_empty() && pin_keys == keys {
                *a.base = pin_units.iter().map(|unit| unit.surface.as_str()).collect();
                *a.segments = vec![Segment::new(0, a.base.len(), Lang::Zh, Script::Bopomofo)];
                display_segments = vec![Seg::new(a.base.clone(), 0, a.syllables.len())];
                *a.unit_override = Some(UnitOverride::Applied((pin_units, pin_spans)));
            }
        }
        // 字面插在音節格 `literal_anchor`。用片段路徑把音節格換成
        // 顯示字串的 byte 位置；不能拿 `segments[anchor-1].end`，因為新音節
        // 插在字面之後時，`anchor-1` 指的可能是新的那一段，字面就會被推到
        // 整段結尾（`你好aa你好` 變成 `你好你好aa`）。
        *a.literal_offset = if a.literal_anchor == 0 {
            0
        } else {
            let mut byte = 0usize;
            let mut at = None;
            for segment in &display_segments {
                if a.literal_anchor <= segment.start {
                    at = Some(byte);
                    break;
                }
                if a.literal_anchor < segment.end {
                    let offset = a.literal_anchor - segment.start;
                    at = Some(byte + crate::session::segments::byte_at_rune(&segment.word, offset));
                    break;
                }
                byte += segment.word.len();
            }
            at.unwrap_or(a.base.len()).min(a.base.len())
        };
        *a.zh_window = Some(ZhWindowState {
            key: ZhWindowKey {
                readings: readings.clone(),
                locks: a.locks.clone(),
                rank_epoch: *a.zh_rank_epoch,
            },
            segments: display_segments.clone(),
            unit_count: 0,
            segment_count: 0,
            span: (start, end),
            full: Vec::new(),
            syllable_cands: vec![Vec::new(); syllables.len()],
        });
        *a.last_hypotheses = hypotheses.clone();
        let mixed_lane = a.zh_lane;
        let run_units = readings.len();
        let hypotheses: Vec<Candidate> = hypotheses
            .into_iter()
            .map(|hypothesis| {
                let source = if hypothesis.text == literal {
                    CandidateSource::Literal
                } else {
                    CandidateSource::Lexicon
                };
                Candidate::new(hypothesis.text, reading.clone(), hypothesis.cost, source)
                    // 整段重解的候選覆蓋整個 run；注音 lane 的 unit 與音節
                    // 一一對應，所以 unit 數就是讀音數。
                    .with_span(run_units)
                    .with_start(0)
                    .with_language(crate::candidate::LanguageId::Zh)
            })
            .collect();
        let mut set = CandidateSet::from_hypotheses(
            a.base.clone(),
            max_candidates_in(a.config),
            SurfaceMatch::Exact,
            hypotheses,
        );
        // 模糊音插在字面讀音前；只跳過已存在的字面，不做整份去重。
        // 只對視窗尾端那一個詞算近音；前面已釘住的讀音不重跑。
        let mut fuzzy_start = if start == 0 && a.edit.is_none() {
            0
        } else {
            end.saturating_sub(1)
        };
        if start > 0 {
            for seg in &display_segments {
                if seg.start < fuzzy_start && fuzzy_start < seg.end {
                    fuzzy_start = seg.start;
                }
            }
        }
        let mut fuzzy_prefix = String::new();
        let mut fuzzy_suffix = String::new();
        if start > 0 {
            for seg in &display_segments {
                if seg.end <= fuzzy_start {
                    fuzzy_prefix.push_str(&seg.word);
                } else if seg.start >= end {
                    fuzzy_suffix.push_str(&seg.word);
                }
            }
        }
        let fuzzy_readings = readings[fuzzy_start..end].to_vec();
        // 單詞的近音／變調候選插在顯示字前；整句重解（沒有詞典讀音、
        // 讀音尾帶 `?`）不是讀音容錯，留在尾端，不要擠掉正常的同音候選。
        let (words, sentences): (Vec<_>, Vec<_>) = self
            .fuzzy_candidates(&fuzzy_readings, a.fuzzy_cache, a.config)
            .into_iter()
            .partition(|candidate| !candidate.reading.ends_with('?'));
        let decorate = |mut candidate: Candidate| {
            if start > 0 {
                candidate.surface = format!("{fuzzy_prefix}{}{fuzzy_suffix}", candidate.surface);
            }
            candidate.reading = reading.clone();
            // 模糊音候選接回整段 run 後，範圍就是整段：前面補了 prefix、
            // 讀音換成整段讀音，`span`/`start` 也一起換。
            candidate.span = run_units;
            candidate.start = 0;
            candidate.language = crate::candidate::LanguageId::Zh;
            candidate
        };
        let near: Vec<Candidate> = words.into_iter().map(decorate).collect();
        let far: Vec<Candidate> = sentences.into_iter().map(decorate).collect();
        set.insert_before_unique(&a.base.clone(), near);
        set.append_unique(far);
        // 尾端差一個符號的完整詞：一般候選只是顯示，選了才改字。
        let phonetic = self.phonetic_candidates(&display_segments, a.syllables);
        set.append_unique(phonetic);
        // Mixed 的純注音顯示沿用混打管線：整段沒有詞可解時，若模糊音候選
        // 有真字就顯示那個字，而不是留一串注音。截斷不影響第一項。
        if mixed_lane && *a.base == literal {
            if let Some(first) = set.first_surface().map(str::to_string) {
                if first.chars().next().is_some_and(is_han) {
                    *a.base = first;
                    *a.segments = vec![Segment::new(0, a.base.len(), Lang::Zh, Script::Bopomofo)];
                }
            }
        }
        // 顯示字必須就是第一候選；模糊音或字面候選插在前面時把顯示字移回
        // 第一項，兩條路徑才不會再各說各話。
        *a.candidates = set
            .assemble(AssemblyOptions {
                display_first: true,
            })
            .into_candidates();
        // 原始輸入候選只在清單不會被修剪時由這裡插入（開窗、有未完成注音
        // 或片段窗）；修剪路徑由 `trim_zh_candidate_range` 依游標插入。
        // 粒度是游標所在音節的按鍵，位置照分數，不固定第 2 項。
        let trimmed = a.edit.is_none() && !a.candidate_window && a.pending.is_empty();
        if !trimmed {
            self.insert_cursor_raw_candidate(a);
        }
        if a.candidates.len() > max_candidates_in(a.config) {
            a.candidates.truncate(max_candidates_in(a.config));
        }
        // 混打管線把一段連續注音當一個片段（`字字`），純注音模式則照詞切。
        // Mixed 的組字字串沿用前者：相鄰同字面、中間沒有空白打斷的片段合併。
        if mixed_lane && a.segments.len() == display_segments.len() {
            let mut merged: Vec<Segment> = Vec::with_capacity(a.segments.len());
            for (index, segment) in std::mem::take(&mut *a.segments).into_iter().enumerate() {
                let boundary = display_segments[index].start;
                let joinable = a.zh_run_breaks.binary_search(&boundary).is_err();
                if let Some(last) = merged.last_mut() {
                    if joinable
                        && last.mode == segment.mode
                        && last.script == segment.script
                        && a.base.get(last.start..last.end)
                            == a.base.get(segment.start..segment.end)
                    {
                        last.end = segment.end;
                        continue;
                    }
                }
                merged.push(segment);
            }
            *a.segments = merged;
        }
        *a.suggestion = suggestion;
        if let Some(edit) = a.edit {
            if edit.len > 0 && edit.start.saturating_add(edit.len) <= syllables.len() {
                *a.candidates = self.window_candidates(a, edit);
            }
        } else if !a.candidate_window && a.pending.is_empty() {
            // Model A 候選範圍（I-7）：整段顯示仍由上面的解碼決定，但未開窗的
            // 清單只涵蓋游標 .. 組字結尾。整段候選已在本鍵解碼好，這裡只把前後
            // 片段的字面剝掉，不重跑一次解碼（避免每鍵雙倍成本）。整段清單另存
            // 進視窗快取；游標移動後只重新修剪它，不重新解碼。
            if let Some(state) = a.zh_window.as_mut() {
                state.full = a.candidates.clone();
            }
            self.trim_zh_candidate_range(a, &display_segments, syllables.len());
        }
        // 尚未完成的注音也是組字的一部分；片段要覆蓋整個 preedit。
        if !a.pending.is_empty() {
            let start = a.base.len();
            a.segments.push(Segment::new(
                start,
                start + a.pending.len(),
                Lang::Zh,
                Script::Bopomofo,
            ));
        }
        // 所有權寫回點：語言無關模型只在這一步承接新的顯示片段。
        let display = ZhDisplay {
            zh_lane: a.zh_lane,
            cursor_rune: a.cursor_rune,
            pending_cursor: *a.pending_cursor,
            syllables_len: a.syllables.len(),
            base: &*a.base,
            literal: a.literal,
            literal_offset: *a.literal_offset,
            literal_tail: a.literal_tail,
            pending: &*a.pending,
            last_hypotheses: &*a.last_hypotheses,
            unit_override: &*a.unit_override,
            zh_syllable_keys: a.zh_syllable_keys,
            accepted_completion: a.accepted_completion,
        };
        self.sync_composition_zh(&display, a.composition, &readings, &display_segments);
    }

    /// 游標移動後按需重建：用快取的整段清單重新修剪範圍，不重新解碼。
    ///
    /// `ArrowLeft`／`ArrowRight` 只移游標並標記清單失效；真正需要清單時
    /// （同鍵快照、選字、開窗）才走這裡。讀音與鎖定沒變時沿用
    /// `Session::reuse_zh_window` 的快取，只把字面修剪與單音節候選接合重算。
    /// 視窗開著或還有未完成注音時清單由其他路徑管理，不動作。
    pub(crate) fn retrim_zh_candidates(&mut self, a: &mut ZhAssembly<'_>) {
        if a.candidate_window || !a.pending.is_empty() {
            return;
        }
        let Some(state) = a.zh_window.as_ref() else {
            return;
        };
        let syllables = a.syllables.len();
        if syllables == 0 {
            return;
        }
        // 整段清單沒存過（那次重建時視窗開著或還有未完成注音）時不要清空
        // 清單；等下一次完整重建再修剪。
        if state.full.is_empty() && !a.candidates.is_empty() {
            return;
        }
        let display_segments = state.segments.clone();
        *a.candidates = state.full.clone();
        self.trim_zh_candidate_range(a, &display_segments, syllables);
        // 引擎快取的是「使用者看到的那份清單」；游標移動只重新修剪時，
        // 快取也要跟著換，否則 `ZhEngine::candidates` 會回上一鍵的清單。
        self.last_candidates = a.candidates.clone();
        self.sync_production_units(a.units, a.syllables);
    }

    /// 把整段清單修剪成游標 .. 組字結尾範圍（Model A、I-7）。
    ///
    /// `a.candidates` 必須是尚未修剪的整段清單（本鍵解碼結果或
    /// [`ZhWindowState::full`]）。游標在中間且範圍涵蓋兩個以上音節時，整段
    /// nbest 只有覆蓋整段的假設，另接範圍內各音節的單音節候選（重用
    /// [`ZhEngine::zh_syllable_candidates`] 的解碼，逐音節快取）；依分數排序，
    /// 短候選不會被長候選擠掉。
    pub(crate) fn trim_zh_candidate_range(
        &self,
        a: &mut ZhAssembly<'_>,
        display_segments: &[Seg],
        syllables: usize,
    ) {
        let display = ZhDisplay {
            zh_lane: a.zh_lane,
            cursor_rune: a.cursor_rune,
            pending_cursor: *a.pending_cursor,
            syllables_len: a.syllables.len(),
            base: &*a.base,
            literal: a.literal,
            literal_offset: *a.literal_offset,
            literal_tail: a.literal_tail,
            pending: &*a.pending,
            last_hypotheses: &*a.last_hypotheses,
            unit_override: &*a.unit_override,
            zh_syllable_keys: a.zh_syllable_keys,
            accepted_completion: a.accepted_completion,
        };
        let Some((start, end)) = self.zh_candidate_range(display_segments, &display) else {
            return;
        };
        let count = syllables;
        // 游標在中間且範圍有兩個以上音節：整段假設之外的單音節候選要接進來。
        // 游標在結尾時範圍就是最後一個片段，清單本身已是單音節候選，不重接。
        let inject = zh_cell_zh(&display) < count && end >= start + 2;
        let mut list: Vec<Candidate> = Vec::new();
        let mut spans: Vec<Option<(usize, usize)>> = Vec::new();
        if start > 0 || end < count {
            let mut prefix = String::new();
            let mut suffix = String::new();
            let mut aligned = true;
            for segment in display_segments {
                if segment.end <= start {
                    prefix.push_str(&segment.word);
                } else if segment.start >= end {
                    suffix.push_str(&segment.word);
                } else if segment.start < start || segment.end > end {
                    // 游標落在詞中間：畫面前段是半個詞，剝不準；
                    // 保留整段清單，不猜。
                    aligned = false;
                }
            }
            if aligned {
                for candidate in a.candidates.iter() {
                    let Some(surface) = strip_range_surface(&candidate.surface, &prefix, &suffix)
                    else {
                        // 剝不準：字面／原始輸入候選跳過（範圍的原始輸入
                        // 另行插入）。其餘是涵蓋游標左側、需要整串讀音才成立
                        // 的整詞候選（讀音容錯的成詞、別種分段），保留原字面、
                        // 範圍記成 `None`（整段送出），不因游標範圍縮小而消失。
                        if candidate.source == CandidateSource::Literal {
                            continue;
                        }
                        if list.iter().any(|item| item.surface == candidate.surface) {
                            continue;
                        }
                        list.push(candidate.clone());
                        spans.push(None);
                        continue;
                    };
                    if surface.is_empty() || list.iter().any(|item| item.surface == surface) {
                        continue;
                    }
                    let mut item = candidate.clone();
                    item.surface = surface;
                    list.push(item);
                    spans.push(Some((start, end)));
                }
                // 原始輸入候選在整個修剪完成後依游標插入（見函式尾端），
                // 這裡不再固定排第二項。
                // 整段尾巴差一個符號的完整詞是既有行為（`phoneticWindow`）；
                // 它涵蓋整段組字，逐項範圍記成 `None`（整段送出），不因
                // 游標範圍縮小而消失。
                for candidate in self.phonetic_candidates(display_segments, a.syllables) {
                    if list.iter().any(|item| item.surface == candidate.surface) {
                        continue;
                    }
                    let len = candidate.reading.split_whitespace().count();
                    let from = count.saturating_sub(len);
                    spans.push((from > start).then_some((from, count)));
                    list.push(candidate);
                }
            }
        } else if inject {
            // 游標 .. 組字結尾就是整段：清單原樣保留，只接單音節候選；
            // 每一項的範圍都明記，選字才只送出候選自己的 span。
            list = std::mem::take(&mut *a.candidates);
            spans = vec![Some((start, end)); list.len()];
        } else {
            // 游標在結尾且範圍就是整段：清單原樣保留；範圍欄位不設，
            // 選字沿用讀音反推（原本行為）。
            list = std::mem::take(&mut *a.candidates);
        }
        if inject && !list.is_empty() {
            self.merge_syllable_inserts(a, &mut list, &mut spans, start, end);
        }
        if !list.is_empty() {
            list.truncate(max_candidates_in(a.config));
            *a.candidates = list;
            if !spans.is_empty() {
                spans.truncate(a.candidates.len());
                // 修剪後的範圍才是真正要送出的 unit 範圍：`None` 代表整段。
                // 候選自己的 `span`/`start` 一起補成這份範圍，兩者永遠一致。
                for (candidate, span) in a.candidates.iter_mut().zip(&spans) {
                    let (start, span) = span.unwrap_or((0, count));
                    candidate.start = start;
                    candidate.span = span.saturating_sub(start);
                    candidate.language = crate::candidate::LanguageId::Zh;
                }
                *a.candidate_spans = Some(spans);
            }
            // 原始輸入候選：游標所在音節的按鍵，位置照分數。
            self.insert_cursor_raw_candidate(a);
        } else if !a.candidates.is_empty() {
            // 剝不準（片段邊界對不上）：整段清單原樣保留，原始輸入候選
            // 照樣接在分數位置。
            self.insert_cursor_raw_candidate(a);
        }
    }

    /// 把游標所在音節的原始輸入候選插進清單；位置由分數決定。
    ///
    /// 按鍵只取游標所在音節（[`zh_syllable_key_in`]）；按鍵拿不到
    /// （沒有記錄、Rebuilt 等）時不出這個候選，也不退回整段按鍵。位置照
    /// 一般候選排序：跳過 [0] 目前值，插在第一項「分數不低於它」的候選之
    /// 前（`>=`，等分時排在既有候選前面，維持原本「原始輸入靠前」的穩定
    /// 順序）；分數比它低的候選（學習／rerank 給的負成本）會排在它前面。
    /// `candidate_spans` 存在時範圍記成該音節自己，選字只送出這一個音節。
    pub(crate) fn insert_cursor_raw_candidate(&self, a: &mut ZhAssembly<'_>) {
        let display = ZhDisplay {
            zh_lane: a.zh_lane,
            cursor_rune: a.cursor_rune,
            pending_cursor: *a.pending_cursor,
            syllables_len: a.syllables.len(),
            base: &*a.base,
            literal: a.literal,
            literal_offset: *a.literal_offset,
            literal_tail: a.literal_tail,
            pending: &*a.pending,
            last_hypotheses: &*a.last_hypotheses,
            unit_override: &*a.unit_override,
            zh_syllable_keys: a.zh_syllable_keys,
            accepted_completion: a.accepted_completion,
        };
        let Some(at) = zh_cursor_syllable_in(&display) else {
            return;
        };
        let raw = zh_syllable_key_in(a.zh_syllable_keys, at);
        if raw.is_empty() || raw == *a.base || a.candidates.iter().any(|item| item.surface == raw) {
            return;
        }
        let reading = self
            .zh_readings(&a.syllables[at..at + 1], a.config)
            .join(" ");
        let candidate = Candidate::new(raw, reading, 0, CandidateSource::Literal)
            // 原始輸入只送出游標所在的那一個音節。
            .with_span(1)
            .with_start(at)
            .with_language(crate::candidate::LanguageId::Zh);
        let position = a
            .candidates
            .iter()
            .skip(1)
            .position(|item| item.cost >= candidate.cost)
            .map_or(a.candidates.len(), |offset| offset + 1);
        a.candidates.insert(position, candidate);
        if let Some(spans) = a.candidate_spans.as_mut() {
            spans.insert(position, Some((at, at + 1)));
        }
        // 插入後仍守候選上限；原始輸入排在前段，被截掉的是尾端成本最高的。
        if a.candidates.len() > max_candidates_in(a.config) {
            a.candidates.truncate(max_candidates_in(a.config));
            if let Some(spans) = a.candidate_spans.as_mut() {
                spans.truncate(a.candidates.len());
            }
        }
    }

    /// 把範圍內各音節的單音節候選依分數接進清單。
    ///
    /// 解碼重用 [`ZhEngine::zh_syllable_candidates`]（與 `window_candidates`
    /// 同一條）；同一組讀音只解一次，快取在 [`ZhWindowState::syllable_cands`]，
    /// 方向鍵往返沿用。每一項的範圍是該音節自己；插入點在推薦段（跳過 [0]
    /// 顯示字；原始輸入候選其後才依分數插入）中分數較高的第一項之前，分數
    /// 相同保持既有順序。
    pub(crate) fn merge_syllable_inserts(
        &self,
        a: &mut ZhAssembly<'_>,
        list: &mut Vec<Candidate>,
        spans: &mut Vec<Option<(usize, usize)>>,
        start: usize,
        end: usize,
    ) {
        let readings: Vec<String> = a
            .zh_window
            .as_ref()
            .map(|state| state.key.readings.clone())
            .unwrap_or_default();
        let mut inserts: Vec<(Candidate, (usize, usize))> = Vec::new();
        for (index, reading) in readings
            .iter()
            .enumerate()
            .take(end.min(readings.len()))
            .skip(start)
        {
            let cached = a
                .zh_window
                .as_ref()
                .and_then(|state| state.syllable_cands.get(index).cloned());
            let candidates = match cached {
                Some(candidates) if !candidates.is_empty() => candidates,
                _ => {
                    let candidates = self.zh_syllable_candidates(reading, a.config, a.hint);
                    if let Some(state) = a.zh_window.as_mut() {
                        if let Some(slot) = state.syllable_cands.get_mut(index) {
                            *slot = candidates.clone();
                        }
                    }
                    candidates
                }
            };
            inserts.extend(
                candidates
                    .into_iter()
                    // `zh_syllable_candidates` 只知道自己解一個音節；起點由這裡
                    // 依音節索引補上，span 保持 1。
                    .map(|candidate| (candidate.with_start(index), (index, index + 1))),
            );
        }
        inserts.sort_by_key(|(candidate, _)| candidate.cost);
        for (candidate, span) in inserts {
            if list.iter().any(|item| item.surface == candidate.surface) {
                continue;
            }
            let at = list
                .iter()
                .skip(1)
                .position(|item| item.cost > candidate.cost)
                .map_or(list.len(), |offset| offset + 1);
            list.insert(at, candidate);
            spans.insert(at, Some(span));
        }
    }

    /// 游標所在片段的候選；整段解碼只負責顯示，選字由這份清單決定。
    ///
    /// 只解碼 `edit.start..edit.start + edit.len` 的讀音，因此換詞長會直接換掉
    /// 候選。這一段已有鎖定時把鎖定的詞排第一，讓 `keepCandidates` 看得到剛
    /// 換上的字。
    pub(crate) fn window_candidates(&self, a: &ZhAssembly<'_>, edit: EditWindow) -> Vec<Candidate> {
        let end = edit.start.saturating_add(edit.len).min(a.syllables.len());
        if edit.start >= end {
            return Vec::new();
        }
        let readings = self.zh_readings(&a.syllables[edit.start..end], a.config);
        let reading = readings.join(" ");
        // 鎖定的詞就是目前顯示值；沒鎖定時用這一段自己的最佳解。
        let current = match a.locks.get(&edit.start) {
            Some(lock) if lock.len == edit.len => lock.word.clone(),
            _ => self.decode_reading(&reading, a.config),
        };
        // 原始輸入用讀音傳進去，由共用排序還原成按鍵（多音節時就是整段
        // 按鍵）；第一項固定是目前值，第二項是原始輸入。這裡要傳實際按鍵
        // （`ij3`），不能先轉成正規順序，否則候選的原始輸入會錯。
        let raw = zh_keys_for_range_in(
            a.zh_syllable_keys,
            a.syllables.len(),
            edit.start,
            end - edit.start,
        );
        let raw = if raw.is_empty() {
            readings.join("")
        } else {
            raw
        };
        let view = ZhChoiceView {
            units: a.units,
            fuzzy_cache: a.fuzzy_cache,
            config: a.config,
            hint: a.hint,
        };
        let (mut candidates, _) =
            self.zh_choice_candidates(&reading, &raw, &current, Some(edit), &view);
        // 所有對外路徑共用同一個 200 硬上限；片段窗也一樣，截斷只砍尾端。
        candidates.truncate(DEFAULT_MAX_CANDIDATES);
        candidates
    }

    /// 目前音節要交給詞格的讀音。
    ///
    /// 聲調選填開啟時，沒有聲調的音節展開成五個聲調，從組合中挑成本最低的
    /// 一條；組合數超過上限（長句）時維持原樣，避免指數爆炸。
    pub(crate) fn zh_readings(
        &self,
        syllables: &[Syllable],
        config: &SessionConfig,
    ) -> Vec<String> {
        let exact: Vec<String> = syllables
            .iter()
            .map(|syllable| syllable.as_str().to_string())
            .collect();
        if !config.toneless {
            return exact;
        }
        let rows: Vec<Vec<String>> = syllables
            .iter()
            .map(|syllable| {
                if syllable.tone() != 1 {
                    return vec![syllable.as_str().to_string()];
                }
                (1..=5)
                    .map(|tone| syllable.with_tone(tone).as_str().to_string())
                    .collect()
            })
            .collect();
        let combinations: usize = rows.iter().map(Vec::len).product();
        if combinations == 0 || combinations > TONELESS_COMBINATIONS {
            return exact;
        }
        let Some(lexicon) = self.lexicon.as_ref() else {
            return exact;
        };
        let mut best: Option<(i32, Vec<String>)> = None;
        let mut index = vec![0usize; rows.len()];
        loop {
            let readings: Vec<String> = rows
                .iter()
                .zip(index.iter())
                .map(|(row, &i)| row[i].clone())
                .collect();
            let units: Vec<&str> = readings.iter().map(String::as_str).collect();
            if let Ok(lattice) = Lattice::build(&units, lexicon, &self.ctx) {
                let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
                let decoder = zh_decoder(lexicon, &self.ctx, scorer.as_ref());
                let (_, cost) = decoder.best(&lattice, &Locks::new(), false);
                if best.as_ref().is_none_or(|(best_cost, _)| cost < *best_cost) {
                    best = Some((cost, readings));
                }
            }
            let mut at = index.len();
            loop {
                if at == 0 {
                    return best.map(|(_, readings)| readings).unwrap_or(exact);
                }
                at -= 1;
                index[at] += 1;
                if index[at] < rows[at].len() {
                    break;
                }
                index[at] = 0;
            }
        }
    }

    /// 依固定替身設定重排：偏好字串命中時扣掉換算後的成本。
    pub(crate) fn apply_rerank(hypotheses: &mut [Hypothesis], options: &RerankOptions) {
        let score = if options.prefer_score > 0.0 {
            options.prefer_score
        } else {
            10.0
        };
        let bonus = (options.weight * score * 1000.0).round() as i32;
        hypotheses.sort_by_key(|hypothesis| {
            let preferred = options
                .prefer
                .iter()
                .any(|text| hypothesis.text.contains(text));
            if preferred {
                hypothesis.cost.saturating_sub(bonus)
            } else {
                hypothesis.cost
            }
        });
    }

    /// 讀音容錯候選：把已完成的音節換成近音／變調／輕聲讀音，取候選補進清單。
    pub(crate) fn fuzzy_candidates(
        &self,
        readings: &[String],
        fuzzy_cache: &RefCell<Option<(Vec<String>, Vec<Candidate>)>>,
        config: &SessionConfig,
    ) -> Vec<Candidate> {
        let cached = fuzzy_cache
            .borrow()
            .as_ref()
            .filter(|(key, _)| key.as_slice() == readings)
            .map(|(_, candidates)| candidates.clone());
        if let Some(candidates) = cached {
            return candidates;
        }
        let candidates = self.compute_fuzzy_candidates(readings, config);
        fuzzy_cache
            .borrow_mut()
            .replace((readings.to_vec(), candidates.clone()));
        candidates
    }

    pub(crate) fn compute_fuzzy_candidates(
        &self,
        readings: &[String],
        config: &SessionConfig,
    ) -> Vec<Candidate> {
        crate::session::cand_pool::note_fuzzy_call();
        let variants = self.near_variants(readings, config);
        if variants.len() < 2 {
            return Vec::new();
        }
        let original = readings.join(" ");
        let plain: Vec<Vec<String>> = variants
            .iter()
            .map(|(variant, _)| variant.clone())
            .collect();
        // 近音變體固定先試常駐 pool；任務太短、pool 忙或沒有多個變體時
        // `try_decode_variants` 回 `None`，改走序列路徑。兩條路徑共用同一個
        // 變體解碼，平行批次依索引回傳，下面再照序列版順序去重與排序，因此
        // 輸出逐項相同。
        let Some(lexicon) = self.lexicon.as_ref() else {
            return Vec::new();
        };
        let mut decoded = crate::session::cand_pool::try_decode_variants(
            &plain,
            &original,
            lexicon,
            self.zh_lm.as_ref(),
            &self.ctx,
        )
        .unwrap_or_else(|| self.decode_fuzzy_variants(&plain, &original));
        // 扣分加在解碼成本上，讓變調／輕聲候選排在原讀音與模糊音後面。
        Self::apply_near_penalties(&mut decoded, &variants);
        Self::finish_fuzzy(decoded)
    }

    /// 把每個變體的扣分加到解出來的成本上。
    pub(crate) fn apply_near_penalties(
        decoded: &mut [Option<Candidate>],
        variants: &[(Vec<String>, i32)],
    ) {
        for (slot, (_, penalty)) in decoded.iter_mut().zip(variants) {
            if let Some(candidate) = slot {
                candidate.cost = candidate.cost.saturating_add(*penalty);
            }
        }
    }

    /// 展開讀音容錯變體；第一項永遠是原讀音。
    ///
    /// 每個位置先放原音節，再放模糊音（扣分不變，維持既有行為），最後放
    /// 三聲變調與輕聲回推。後兩者只在多音節視窗生效，而且整個視窗讀音
    /// 必須真的在詞庫裡，避免替一般陽平詞製造假候選。
    pub(crate) fn near_variants(
        &self,
        readings: &[String],
        config: &SessionConfig,
    ) -> Vec<(Vec<String>, i32)> {
        let mut variants: Vec<(Vec<String>, i32)> = vec![(Vec::new(), 0)];
        for (index, reading) in readings.iter().enumerate() {
            let mut alternatives = vec![(reading.clone(), 0)];
            for &(left, right) in &config.fuzzy_pairs {
                for (from, to) in [(left, right), (right, left)] {
                    if reading.contains(from) {
                        let swapped: String = reading
                            .chars()
                            .map(|ch| if ch == from { to } else { ch })
                            .collect();
                        if !alternatives.iter().any(|(alt, _)| alt == &swapped) {
                            alternatives.push((swapped, 0));
                        }
                    }
                }
            }
            if readings.len() > 1 {
                if let Some(third) = self.tone3_alternative(readings, index) {
                    alternatives.push((third, log10_cost(TONE3_DELTA_LOG10)));
                }
                for neutral in self.neutral_alternatives(reading) {
                    alternatives.push((neutral, log10_cost(NEUTRAL_DELTA_LOG10)));
                }
            }
            let mut next = Vec::new();
            for (prefix, prefix_penalty) in &variants {
                for (alternative, penalty) in &alternatives {
                    let mut variant = prefix.clone();
                    variant.push(alternative.clone());
                    next.push((variant, prefix_penalty.saturating_add(*penalty)));
                }
            }
            variants = next;
            if variants.len() > NEAR_COMBINATIONS {
                variants.sort_by_key(|(_, penalty)| *penalty);
                variants.truncate(NEAR_COMBINATIONS);
            }
        }
        // 有扣分的變體要整段讀音真的存在才保留；原讀音與模糊音維持原行為。
        let Some(lexicon) = self.lexicon.as_ref() else {
            variants.retain(|(_, penalty)| *penalty == 0);
            return variants;
        };
        variants.retain(|(variant, penalty)| {
            *penalty == 0 || !lexicon.lookup(&variant.join(" ")).is_empty()
        });
        variants
    }

    /// 三聲變調回推：`ˊ` 後接三聲或輕聲尾時，詞庫原本的讀音是 `ˇ`。
    pub(crate) fn tone3_alternative(&self, readings: &[String], index: usize) -> Option<String> {
        let lexicon = self.lexicon.as_ref()?;
        let syllable = Syllable::parse(&readings[index]).ok()?;
        if syllable.tone() != 2 {
            return None;
        }
        let next_tone = readings[index + 1..]
            .iter()
            .filter_map(|reading| Syllable::parse(reading).ok())
            .find(|next| next.tone() != 2)?
            .tone();
        if next_tone != 3 && next_tone != 5 {
            return None;
        }
        let third = syllable.with_tone(3);
        (!lexicon.lookup(third.as_str()).is_empty()).then(|| third.as_str().to_string())
    }

    /// 輕聲回推：詞庫沒有輕聲讀音時，依序試 X／Xˊ／Xˇ／Xˋ。
    pub(crate) fn neutral_alternatives(&self, reading: &str) -> Vec<String> {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return Vec::new();
        };
        let Ok(syllable) = Syllable::parse(reading) else {
            return Vec::new();
        };
        if syllable.tone() != 5 {
            return Vec::new();
        }
        (1..=4)
            .map(|tone| syllable.with_tone(tone))
            .filter(|alternative| !lexicon.lookup(alternative.as_str()).is_empty())
            .map(|alternative| alternative.as_str().to_string())
            .collect()
    }

    /// 依序列版規則去重並穩定排序。
    pub(crate) fn finish_fuzzy(decoded: Vec<Option<Candidate>>) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for candidate in decoded.into_iter().flatten() {
            if seen.contains(&candidate.surface) {
                continue;
            }
            seen.push(candidate.surface.clone());
            out.push(candidate);
        }
        out.sort_by_key(|candidate| candidate.cost);
        out
    }

    /// 序列解一組模糊音變體；decoder 只建立一次，與平行化前的路徑相同。
    pub(crate) fn decode_fuzzy_variants(
        &self,
        variants: &[Vec<String>],
        original: &str,
    ) -> Vec<Option<Candidate>> {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return variants.iter().map(|_| None).collect();
        };
        let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
        let decoder = zh_decoder(lexicon, &self.ctx, scorer.as_ref());
        variants
            .iter()
            .enumerate()
            .map(|(index, variant)| {
                if index == 0 {
                    return None;
                }
                crate::session::cand_pool::decode_variant_with(&decoder, variant, original, lexicon)
            })
            .collect()
    }

    /// 一個注音讀音的詞典候選；不改動工作階段。
    pub(crate) fn zh_syllable_candidates(
        &self,
        reading: &str,
        config: &SessionConfig,
        hint: &LearningHint,
    ) -> Vec<Candidate> {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return Vec::new();
        };
        let units = [reading];
        let Ok(lattice) = Lattice::build(&units, lexicon, &self.ctx) else {
            return Vec::new();
        };
        let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
        let decoder = zh_decoder(lexicon, &self.ctx, scorer.as_ref());
        let (hypotheses, _) =
            decoder.nbest(&lattice, &Locks::new(), false, max_candidates_in(config));
        let mut hypotheses = self.rank_zh_hypotheses(hypotheses, reading, config, hint);
        decoder.rerank_select(&mut hypotheses, &lattice);
        let literal = reading.to_string();
        let mut out: Vec<Candidate> = Vec::new();
        for hypothesis in hypotheses {
            if hypothesis.text == literal {
                continue;
            }
            if out
                .iter()
                .any(|candidate| candidate.surface == hypothesis.text)
            {
                continue;
            }
            out.push(
                Candidate::new(
                    hypothesis.text,
                    reading.to_string(),
                    hypothesis.cost,
                    CandidateSource::Lexicon,
                )
                // 這個 helper 只解一組讀音；涵蓋的音節數就是讀音數，
                // 起點由呼叫端依音節索引補（`with_start`）。
                .with_span(reading.split_whitespace().count().max(1))
                .with_start(0)
                .with_language(crate::candidate::LanguageId::Zh),
            );
        }
        out.truncate(max_candidates_in(config).max(1));
        out
    }

    /// 注音候選的固定順序：目前值、原始輸入、其餘推薦排序。
    ///
    /// `current` 是組字區已經顯示的字，`raw` 是打出這個讀音的按鍵（選了
    /// `ㄨㄛˇ` 這種注音字面時，呼叫端從統一管線的 plan 帶來原始按鍵）。第一
    /// 項永遠是使用者現在看到的字，第二項是原始輸入；英文被誤判成注音、或注音
    /// 被誤判成其他語言時，直接按 `2` 就能選回原樣。第三項起才接詞典、學習與
    /// rerank 的推薦結果。
    pub(crate) fn zh_choice_candidates(
        &self,
        reading: &str,
        raw: &str,
        current: &str,
        syllable_edit: Option<EditWindow>,
        a: &ZhChoiceView<'_>,
    ) -> (Vec<Candidate>, Vec<Option<CandidateAction>>) {
        let raw = raw.to_string();
        // 這份清單只解一組讀音；用舊 `insert_unit_span` 的規則把讀音對回
        // 組字尾端的 unit 範圍（注音可能是逐符號，也可能是已轉換的單字）。
        let (start, end) = reading_unit_range_in(a.units, reading);
        let span = end.saturating_sub(start);
        let start = syllable_edit.map(|window| window.start).unwrap_or(start);
        let mut out: Vec<(Candidate, CandidateAction)> = Vec::new();
        if !current.is_empty() {
            let literal = current == reading || current == raw || current.is_ascii();
            out.push((
                Candidate::new(
                    current.to_string(),
                    reading.to_string(),
                    0,
                    if literal {
                        CandidateSource::Literal
                    } else {
                        CandidateSource::Lexicon
                    },
                )
                .with_span(span)
                .with_start(start)
                .with_language(crate::candidate::LanguageId::Zh),
                CandidateAction {
                    insert: current.to_string(),
                    leftover: String::new(),
                    force_literal: literal,
                    // 字面候選（含注音字面）整段凍結成同一個可拆回的單位，
                    // 游標留在字面尾端，Backspace 才能像舊版一樣刪聲調。
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: if literal { None } else { syllable_edit },
                    ..CandidateAction::default()
                },
            ));
        }
        if !raw.is_empty() && raw != current {
            out.push((
                Candidate::new(
                    raw.clone(),
                    reading.to_string(),
                    0,
                    CandidateSource::Literal,
                )
                .with_span(span)
                .with_start(start)
                .with_language(crate::candidate::LanguageId::Zh),
                CandidateAction {
                    insert: raw.clone(),
                    leftover: String::new(),
                    force_literal: true,
                    // 原始輸入整段凍結；游標留在尾端。
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
        }
        // 模糊音跟未開窗的清單一致：目前值、原始輸入之後接推薦。逐字元
        // 候選窗過去只跑主讀音解碼，↓ 改成逐字元 target 後近音候選消失；
        // 這裡補回來，位置與未開窗清單相同。
        let syllable_candidates = self.zh_syllable_candidates(reading, a.config, a.hint);
        let readings: Vec<String> = reading.split_whitespace().map(str::to_string).collect();
        for candidate in self.fuzzy_candidates(&readings, a.fuzzy_cache, a.config) {
            if candidate.surface == current
                || candidate.surface == raw
                || syllable_candidates
                    .iter()
                    .any(|item| item.surface == candidate.surface)
                || out
                    .iter()
                    .any(|(item, _)| item.surface == candidate.surface)
            {
                continue;
            }
            let insert_keys = fuzzy_candidate_keys(&raw, &candidate.reading);
            let surface = candidate.surface.clone();
            let mut candidate = candidate;
            candidate.keys = insert_keys.clone();
            // 模糊音也是這一個音節範圍內的候選。
            candidate.span = span;
            candidate.start = start;
            candidate.language = crate::candidate::LanguageId::Zh;
            out.push((
                candidate,
                CandidateAction {
                    insert: surface,
                    // 模糊音候選有詞典讀音時，套用要換成它自己的 ASCII
                    // 按鍵（`遭` → `yl4`），不能把字面塞進按鍵流讓 keys
                    // 變成非 ASCII。沒有讀音時才退回原本的字面凍結。
                    force_literal: insert_keys.is_none(),
                    insert_keys,
                    leftover: String::new(),
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
        }
        for candidate in syllable_candidates {
            // [0] 目前值與 [1] 原始輸入已經佔用前兩項；推薦段不再重複
            // 這兩個字面，但其餘重複（包含中間位置）保持原樣。
            if candidate.surface == current || candidate.surface == raw {
                continue;
            }
            let mut candidate = candidate;
            candidate.start = start;
            out.push((
                candidate.clone(),
                CandidateAction {
                    insert: candidate.surface.clone(),
                    leftover: String::new(),
                    force_literal: false,
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit,
                    ..CandidateAction::default()
                },
            ));
        }
        // 注音本身、無聲調按鍵與日文解讀接在推薦排序後面。
        let (toneless, tone_key) = split_tone_key(&raw);
        push_decomposition(&mut out, reading, &raw, &toneless, tone_key, span, start);
        let (mut candidates, mut choices) = split_choices(out);
        // 實機回報：尾端偶爾又出現一次與 [1] 相同的拆解候選。只移除最後
        // 那一項，不做全域去重；其他位置的重複仍由既有來源規則處理。
        trim_duplicate_tail(&mut candidates, &mut choices);
        // 目前值與原始輸入一定保留；硬上限是 200，只砍尾端推薦。
        // `max_candidates()` 決定解碼深度，較小的設定不改變「深度＋目前值＋
        // 原始輸入」的既有清單長度。
        candidates.truncate(DEFAULT_MAX_CANDIDATES);
        choices.truncate(candidates.len());
        (candidates, choices)
    }

    /// 已完成的注音讀音轉成字面；`reading` 以空白分隔音節。
    pub(crate) fn decode_reading(&self, reading: &str, config: &SessionConfig) -> String {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return reading.to_string();
        };
        let units: Vec<&str> = reading.split_whitespace().collect();
        if units.is_empty() {
            return reading.to_string();
        }
        match Lattice::build(&units, lexicon, &self.ctx) {
            Ok(lattice) => {
                let decoder = Decoder::new(lexicon, &self.ctx);
                let (segs, _) = decoder.best(&lattice, &Locks::new(), false);
                let surface = decoder.conversion(&lattice, &segs, Lang::Zh).surface;
                // 詞典詞的成本可能高於未知詞，最佳路徑會停在讀音字面。
                // 有真字時改顯示那條路徑，`ㄨㄢ` 才會是「彎」。
                let literal: String = units.concat();
                if surface != literal {
                    return surface;
                }
                let (mut hypotheses, _) = decoder.nbest(
                    &lattice,
                    &Locks::new(),
                    false,
                    max_candidates_in(config).max(1),
                );
                decoder.rerank_select(&mut hypotheses, &lattice);
                hypotheses
                    .into_iter()
                    .find(|hypothesis| {
                        hypothesis.text != literal && hypothesis.text.chars().any(is_han)
                    })
                    .map(|hypothesis| hypothesis.text)
                    .unwrap_or(surface)
            }
            Err(_) => reading.to_string(),
        }
    }

    pub(crate) fn phonetic_candidates(
        &self,
        path: &[Seg],
        syllables: &[Syllable],
    ) -> Vec<Candidate> {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return Vec::new();
        };
        if syllables.len() < 4 {
            return Vec::new();
        }
        let mut out: Vec<Candidate> = Vec::new();
        for segment in path {
            let start = segment.start;
            if start >= syllables.len() {
                continue;
            }
            let length = syllables.len() - start;
            if !(4..=crate::decode::MAX_WORD_LEN).contains(&length) {
                continue;
            }
            let typed = &syllables[start..];
            if typed.iter().any(|syllable| !syllable.legal()) {
                continue;
            }
            let replace: String = path
                .iter()
                .filter(|seg| seg.start >= start)
                .map(|seg| seg.word.as_str())
                .collect();
            let typed_key = typed
                .iter()
                .map(Syllable::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            if lexicon
                .lookup(&typed_key)
                .iter()
                .any(|entry| entry.surface == replace)
            {
                continue;
            }
            for (at, syllable) in typed.iter().enumerate() {
                for neighbour in phonetic_neighbours(syllable) {
                    let mut reading: Vec<String> =
                        typed.iter().map(|item| item.as_str().to_string()).collect();
                    reading[at] = neighbour.with_tone(syllable.tone()).as_str().to_string();
                    let key = reading.join(" ");
                    for entry in lexicon.lookup(&key) {
                        if entry.surface.chars().count() != length
                            || entry.surface == replace
                            || out
                                .iter()
                                .any(|candidate| candidate.surface == entry.surface)
                        {
                            continue;
                        }
                        // 近音候選取代整段尾端讀音：`length` 個音節、從 `start` 起。
                        out.push(
                            Candidate::new(
                                entry.surface.clone(),
                                key.clone(),
                                entry.cost,
                                CandidateSource::Lexicon,
                            )
                            .with_span(length)
                            .with_start(start)
                            .with_language(crate::candidate::LanguageId::Zh),
                        );
                    }
                }
            }
        }
        out
    }

    /// 依目前注音轉換結果重建 `Composition`（原 `Session::sync_composition_zh`）。
    ///
    /// `readings` 是每個音節的讀音，`segs` 是最佳路徑的片段。片段顯示文字
    /// 取自 `d.base`，所以 `segs` 的順序必須與 `base` 一致。
    ///
    /// 位移一律以 rune 累加。`base` 是轉換後的顯示字串，`seg.word` 是解碼
    /// 片段；早退路徑可能讓兩者寬度不同（例如 `base` 退回原始注音），用位元組
    /// 累加會切在多 byte 字元中間。
    pub(crate) fn sync_composition_zh(
        &self,
        d: &ZhDisplay<'_>,
        composition: &mut Composition,
        readings: &[String],
        segs: &[Seg],
    ) {
        let base = d.base.to_string();
        let base_runes = crate::output::rune_len(&base);
        let mut literal_offset = d.literal_offset.min(base.len());
        while literal_offset > 0 && !base.is_char_boundary(literal_offset) {
            literal_offset -= 1;
        }
        let literal_at = crate::output::rune_len(&base[..literal_offset]);
        let literal_width = crate::output::rune_len(d.literal);
        let mut segments = Vec::with_capacity(segs.len() + 2);
        let mut at = 0usize;
        for seg in segs {
            let mut start = at.min(base_runes);
            at = at
                .saturating_add(crate::output::rune_len(&seg.word))
                .min(base_runes);
            let mut end = at;
            if !d.literal.is_empty() && start >= literal_at {
                start += literal_width;
                end += literal_width;
            }
            let from = seg.start.min(readings.len());
            let to = seg.end.min(readings.len()).max(from);
            segments.push(
                CompSegment::new(
                    start..end,
                    readings[from..to].join(" "),
                    to - from,
                    Lang::Zh,
                    Owner::Auto,
                )
                .with_keys(zh_keys_for_range_in(
                    d.zh_syllable_keys,
                    d.syllables_len,
                    from,
                    to,
                )),
            );
        }
        if !d.literal.is_empty() {
            segments.push(CompSegment::literal(
                literal_at..literal_at + literal_width,
                "",
                0,
                Owner::Auto,
            ));
        }
        let mut text = base;
        if !d.literal.is_empty() {
            text.insert_str(literal_offset, d.literal);
        }
        if !d.pending.is_empty() {
            let start = crate::output::rune_len(&text);
            text.push_str(d.pending);
            segments.push(CompSegment::new(
                start..start + crate::output::rune_len(d.pending),
                "",
                0,
                Lang::Zh,
                Owner::Auto,
            ));
        }
        segments.sort_by_key(|segment| segment.span.start);
        // 顯示游標是 `Session::cursor()` 的責任；`Composition` 不再保存游標。
        composition.replace_segments(text, segments);
    }
}

/// 把（候選, 動作）清單拆成候選與平行動作；不做全域去重。
pub(crate) fn split_choices(
    out: Vec<(Candidate, CandidateAction)>,
) -> (Vec<Candidate>, Vec<Option<CandidateAction>>) {
    let mut set = CandidateSet::new(String::new(), usize::MAX, SurfaceMatch::Exact);
    for (candidate, action) in out {
        set.push_with_action(candidate, Some(action));
    }
    let assembled = set.assemble(AssemblyOptions {
        display_first: false,
    });
    (assembled.candidates, assembled.actions)
}

/// 移除尾端那一個與第二項相同的候選。
///
/// 實機回報候選清單最後一項又出現一次 `[1]` 的拆解（原始輸入／注音字面）。
/// 只處理最後一項，不動中間或前面的重複：那些由來源與 `split_choices` 的
/// 規則決定，不能在這裡做全域去重。
pub(crate) fn trim_duplicate_tail(
    candidates: &mut Vec<Candidate>,
    choices: &mut Vec<Option<CandidateAction>>,
) {
    let last = candidates.len().saturating_sub(1);
    if candidates.len() > 2 && candidates[last].surface == candidates[1].surface {
        candidates.pop();
        choices.pop();
    }
}

/// 候選清單版本：只移除尾端與第二項相同的候選。
///
/// 只有測試直接呼叫；production 的清單修剪在 `zh_choice_candidates` 內用
/// [`trim_duplicate_tail`]，混打不再自己修剪。
#[cfg(test)]
pub(crate) fn trim_candidate_tail(candidates: &mut Vec<Candidate>) {
    let last = candidates.len().saturating_sub(1);
    if candidates.len() > 2 && candidates[last].surface == candidates[1].surface {
        candidates.pop();
    }
}

/// 把注音讀音、原始按鍵、無聲調按鍵與日文解讀排進候選。
pub(crate) fn push_decomposition(
    out: &mut Vec<(Candidate, CandidateAction)>,
    reading: &str,
    raw: &str,
    raw_toneless: &str,
    tone_key: Option<char>,
    span: usize,
    start: usize,
) {
    let push = |out: &mut Vec<(Candidate, CandidateAction)>,
                surface: String,
                keys: Option<String>,
                choice: CandidateAction| {
        if surface.is_empty() {
            return;
        }
        if out
            .iter()
            .any(|(candidate, _)| candidate.surface == surface)
        {
            return;
        }
        let mut candidate =
            Candidate::new(surface, reading.to_string(), 0, CandidateSource::Literal)
                .with_span(span)
                .with_start(start)
                .with_language(crate::candidate::LanguageId::Zh);
        if let Some(keys) = keys {
            candidate.keys = Some(keys);
        }
        out.push((candidate, choice));
    };
    push(
        out,
        reading.to_string(),
        Some(raw.to_string()),
        CandidateAction {
            insert: reading.to_string(),
            leftover: String::new(),
            force_literal: true,
            // 注音字面整段凍結；游標留在尾端，Backspace 可刪聲調。
            cursor: ChoiceCursor::AfterInsert,
            syllable_edit: None,
            ..CandidateAction::default()
        },
    );
    if !raw.is_empty() {
        push(
            out,
            raw.to_string(),
            Some(raw.to_string()),
            CandidateAction {
                insert: raw.to_string(),
                leftover: String::new(),
                force_literal: true,
                cursor: ChoiceCursor::AfterInsert,
                syllable_edit: None,
                ..CandidateAction::default()
            },
        );
    }
    if !raw_toneless.is_empty() && raw_toneless != raw {
        push(
            out,
            raw_toneless.to_string(),
            Some(raw_toneless.to_string()),
            CandidateAction {
                insert: raw_toneless.to_string(),
                leftover: tone_key.map(|key| key.to_string()).unwrap_or_default(),
                force_literal: true,
                cursor: ChoiceCursor::AfterInsert,
                syllable_edit: None,
                ..CandidateAction::default()
            },
        );
    }
    // 同一串按鍵在日文解讀下成立的かな；聲調鍵原樣留在後面。
    if !raw_toneless.is_empty() {
        let config = crate::mixed::Config::default();
        if let Some((kana, pending)) = crate::mixed::kana_for(raw_toneless, &config, None) {
            if !kana.is_empty() && pending.is_empty() {
                let surface = format!(
                    "{}{}",
                    kana,
                    tone_key.map(|key| key.to_string()).unwrap_or_default()
                );
                push(
                    out,
                    surface.clone(),
                    Some(raw.to_string()),
                    CandidateAction {
                        insert: surface,
                        leftover: String::new(),
                        // かな分解也是凍結字面：選了之後按鍵流只剩かな，
                        // 要靠 `literal_spans` 記下的讀音才拆得回原音節。
                        force_literal: true,
                        cursor: ChoiceCursor::AfterInsert,
                        syllable_edit: None,
                        ..CandidateAction::default()
                    },
                );
            }
        }
    }
}

/// 把原始按鍵拆成無聲調按鍵與聲調鍵。
pub(crate) fn split_tone_key(raw: &str) -> (String, Option<char>) {
    let Some(last) = raw.chars().last() else {
        return (String::new(), None);
    };
    let is_tone = Keyboard::standard()
        .symbol(last)
        .is_some_and(|symbol| class_of(symbol) == Class::Tone);
    if !is_tone {
        return (raw.to_string(), None);
    }
    let toneless: String = raw.chars().take(raw.chars().count() - 1).collect();
    (toneless, Some(last))
}

/// 只比注音符號：聲調與音節邊界固定，相同讀音不算。
///
/// 對照上游 `oneSymbolApart`。
pub(crate) fn one_symbol_apart(a: &Syllable, b: &Syllable) -> bool {
    if a.tone() != b.tone() || a == b {
        return false;
    }
    let mut x: Vec<char> = a.base().as_str().chars().collect();
    let mut y: Vec<char> = b.base().as_str().chars().collect();
    if x.len() > y.len() {
        std::mem::swap(&mut x, &mut y);
    }
    if y.len() - x.len() > 1 {
        return false;
    }
    let (mut i, mut j) = (0, 0);
    let mut edits = 0;
    while i < x.len() && j < y.len() {
        if x[i] == y[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        if x.len() == y.len() {
            i += 1;
        }
        j += 1;
    }
    edits + y.len() - j == 1
}

/// 與指定音節只差一個注音符號的音節表；第一次使用時由音節表建立。
pub(crate) fn phonetic_neighbours(syllable: &Syllable) -> Vec<Syllable> {
    static TABLE: OnceLock<HashMap<String, Vec<Syllable>>> = OnceLock::new();
    let base = syllable.base();
    TABLE
        .get_or_init(|| {
            let inventory = crate::zh::pinyin::inventory();
            let mut table: HashMap<String, Vec<Syllable>> = HashMap::new();
            for left in &inventory {
                for right in &inventory {
                    if one_symbol_apart(left, right) {
                        table
                            .entry(left.as_str().to_string())
                            .or_default()
                            .push(right.clone());
                    }
                }
            }
            table
        })
        .get(base.as_str())
        .cloned()
        .unwrap_or_default()
}

/// 有 bigram 時建立內插評分器；`lm.bin` 沒有 bigram 時回傳 `None`，
/// 解碼完全走原本的 unigram 成本。
pub(crate) fn zh_scorer<'a>(
    ctx: &'a ScoreContext,
    lm: Option<&'a crate::score::ZhLm>,
) -> Option<crate::score::LmScorer<'a>> {
    lm.filter(|lm| lm.bigrams() > 0)
        .map(|lm| crate::score::LmScorer::new(ctx, lm))
}

/// 建立注音解碼器；有 bigram 時接上評分器並套用 beam 上限。
pub(crate) fn zh_decoder<'a>(
    lex: &'a InMemoryLexicon,
    ctx: &'a ScoreContext,
    scorer: Option<&'a crate::score::LmScorer<'a>>,
) -> Decoder<'a> {
    let mut decoder = match scorer {
        Some(scorer) => Decoder::new(lex, ctx).with_scorer(scorer),
        None => Decoder::new(lex, ctx),
    };
    if scorer.is_some() {
        decoder.beam = crate::decode::DEFAULT_BEAM;
    }
    decoder
}

/// 把整段候選的字面剝成游標片段的字面。
///
/// `prefix`／`suffix` 是游標片段前後已解碼的顯示字；候選字面必須同時帶有
/// 這兩段才算是同一個切分路徑。剝不準時回 `None`，呼叫端不把它放進局部清單。
pub(crate) fn strip_range_surface(surface: &str, prefix: &str, suffix: &str) -> Option<String> {
    let rest = if prefix.is_empty() {
        surface
    } else {
        surface.strip_prefix(prefix)?
    };
    let rest = if suffix.is_empty() {
        rest
    } else {
        rest.strip_suffix(suffix)?
    };
    Some(rest.to_string())
}

/// BopoMola 的 log10 扣分換成 ht 的詞典成本（`-ln(p) × 1000`）。
pub(crate) fn log10_cost(delta: f64) -> i32 {
    (delta * std::f64::consts::LN_10 * 1000.0).round() as i32
}

/// 模糊音候選的按鍵：候選自己的讀音對應的正規按鍵。
///
/// `raw` 只用來確認 target 真的有原始按鍵流；候選的讀音和使用者打的讀音
/// 不同，重播必須用能解回候選讀音的正規鍵序。這個結果直接存在
/// [`crate::Candidate::keys`]，套用端不得再從 `reading`／`surface` 重算。
pub(crate) fn fuzzy_candidate_keys(raw: &str, reading: &str) -> Option<String> {
    if raw.is_empty() || !raw.is_ascii() {
        return None;
    }
    let syllables = parse_reading(reading);
    if syllables.is_empty() {
        return None;
    }
    let keyboard = Keyboard::standard();
    let mut out = String::new();
    for syllable in syllables {
        out.push_str(&keyboard.keys(&syllable).ok()?);
    }
    Some(out)
}
