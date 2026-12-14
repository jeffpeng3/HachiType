//! 日文かな漢字変換的統計核心：かな lattice 上的完整 Viterbi。
//!
//! 流程與前身 `core/ja/decode` 相同：依讀音建立かな lattice，用 Viterbi
//! 選出最低成本的詞序列，再依詞性與連接成本合併成文節（[`JaClause`]）。
//! 對外輸出 [`Conversion`]，`segments` 是文節在 `surface` 上的位元組範圍，
//! 供 `ht-eval` 計算 `boundary_exact`。
//!
//! 成本尺度沿用 `j2-ja-lexicon`：詞成本與連接成本都是 `i32`（Mozc 原始整數，
//! 越小越優先），DP 內部除以 1000 對齊前身的浮點尺度。
//!
//! context ID 的處理與前身一致：狀態鍵保留前一個詞的 right context ID，
//! 詞弧保留 left context ID；只有兩邊都有 ID 且設定了 [`JaContextCost`] 時
//! 才走 context 矩陣，否則退回詞性連接成本。pack v1 沒有 context ID，所以
//! 正式詞典一律走詞性表；介面先留給帶 ID 的資料來源。
//!
//! 這個 module 不碰檔案系統與 session；詞典由呼叫端開啟後注入。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use unicode_script::{Script as UnicodeScript, UnicodeScript as _};

use crate::candidate::PosTable;
use crate::decode::Conversion;
use crate::ja::lexicon::{
    unknown_entry, ConnectionCost, JaConnectionCost, JaEntry, JaError, JaLexicon, JaPosClass,
    SingleColumnCost, DEFAULT_CONNECTION_COST, UNKNOWN_WORD_COST,
};
use crate::ja::rewrite::particle_reading_alternative;
use crate::lang::Lang;
use crate::segment::{Script, Segment};

/// 單一詞條可佔用的讀音單位數上限，對齊前身 `lang.DefaultLimits().MaxWordUnits`。
pub const DEFAULT_MAX_WORD_UNITS: usize = 32;

/// 一次列出的候選數上限，對齊前身 `lang.DefaultLimits().MaxCandidates`。
pub const DEFAULT_MAX_CANDIDATES: usize = 16;

/// 未知詞 fallback 的單一かな成本，沿用 [`UNKNOWN_WORD_COST`]。
pub const DEFAULT_UNKNOWN_WORD_COST: i32 = UNKNOWN_WORD_COST;

/// 詞典成本與前身浮點尺度之間的換算；pack 的 `i32` 是 Mozc 原始整數。
const COST_SCALE: f64 = 1_000.0;

/// 片假名詞面的容忍度（詞成本差距 500），對齊前身 `katakanaMargin = 0.5`。
pub const KATAKANA_MARGIN: i32 = 500;

/// 詞性 `other` 的片假名容忍度（2000），對齊前身 `katakanaUnknownPOSMargin = 2.0`。
pub const KATAKANA_UNKNOWN_POS_MARGIN: i32 = 2_000;

/// 轉換時可用的上下文。
///
/// 對齊前身 `lang.Context`：`left` 是已確定的左側文字，`right` 是已存在的
/// 右側文字。學習與驗證鉤子可以讀取，解碼器不會修改。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JaContext {
    /// 左側文字。
    pub left: String,
    /// 右側文字。
    pub right: String,
}

/// 要列候選的讀音範圍，以かな單位編號，範圍是 `[start, start + length)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JaSpan {
    /// 起點（含）。
    pub start: usize,
    /// 長度。
    pub length: usize,
}

impl JaSpan {
    /// 建立範圍。
    pub fn new(start: usize, length: usize) -> Self {
        Self { start, length }
    }

    /// 結束位置（不含）。
    pub fn end(self) -> usize {
        self.start.saturating_add(self.length)
    }
}

/// 文節內部的一段詞，保留讀音與詞面的對應。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JaClauseSegment {
    /// 這一小段的讀音。
    pub reading: String,
    /// 這一小段的詞面。
    pub surface: String,
    /// 詞條在 pack 的 POS id；未知詞或自訂來源沒有詞性時是 `None`。
    pub pos: Option<u32>,
}

/// 一個文節。
///
/// `cost` 只含詞成本與詞性連接成本（與前身 `Clause.Score` 相同，不含 LM），
/// 用來讓外殼比較同句不同切分的統計品質。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JaClause {
    /// 文節讀音。
    pub reading: String,
    /// 文節詞面。
    pub surface: String,
    /// 文節內的詞。
    pub segments: Vec<JaClauseSegment>,
    /// 文節成本，越小越優先。
    pub cost: i32,
}

impl JaClause {
    /// 文節分數，等於 `-cost`，越大越優先（對齊前身 `Clause.Score`）。
    pub fn score(&self) -> f64 {
        -f64::from(self.cost)
    }
}

/// 一條完整轉換路徑。
#[derive(Debug, Clone, PartialEq)]
pub struct JaResult {
    /// 文節序列。
    pub clauses: Vec<JaClause>,
    /// 搜尋成本（前身的浮點尺度），越小越優先。
    pub cost: f64,
    /// 排序分數，等於 `-cost` 加上驗證器加分。
    pub score: f64,
}

impl JaResult {
    /// 串接所有文節詞面。
    pub fn surface(&self) -> String {
        self.clauses.iter().map(|c| c.surface.as_str()).collect()
    }

    /// 候選的 POS id。
    ///
    /// 取第一個文節的第一個詞段，也就是主要詞的詞性；只有附屬語或未知詞
    /// 時回傳 `None`。對外顯示的名稱由詞典的 POS 表查。
    pub fn pos_id(&self) -> Option<u32> {
        self.clauses
            .first()
            .and_then(|clause| clause.segments.first())
            .and_then(|segment| segment.pos)
    }

    /// 轉成 `ht-core` 的 [`Conversion`]。
    ///
    /// `segments` 是每個文節在 `surface` 上的 UTF-8 位元組範圍，連續且覆蓋
    /// 整個字串；`cost` 換算回詞典的原始整數尺度。
    pub fn conversion(&self) -> Conversion {
        let mut surface = String::new();
        let mut segments = Vec::with_capacity(self.clauses.len());
        for clause in &self.clauses {
            let start = surface.len();
            surface.push_str(&clause.surface);
            let end = surface.len();
            segments.push(Segment::new(start, end, Lang::Ja, Script::Kana));
        }
        Conversion {
            surface,
            segments,
            cost: raw_cost(self.cost),
        }
    }
}

/// top-1 路徑上每個詞段的候選詞面數。
///
/// 詞段是 [`JaClause::segments`] 的一項；候選詞面是同讀音在詞典中所有詞條
/// 的詞面去重後的數量。查不到詞條的未知詞段記 1。回傳順序與詞段順序一致。
///
/// 這是 gating 實驗的 `mean_candidates` 與 `ambiguous_ratio` 的共同來源：
/// eval 與 Session 都呼叫這一份，不各自重寫。
pub fn segment_candidate_counts(result: &JaResult, source: &dyn JaWordSource) -> Vec<usize> {
    let mut counts = Vec::new();
    for clause in &result.clauses {
        for segment in &clause.segments {
            let reading: Vec<char> = segment.reading.chars().collect();
            let entries = source.exact(&reading);
            let mut surfaces: Vec<&str> =
                entries.iter().map(|entry| entry.surface.as_ref()).collect();
            surfaces.sort_unstable();
            surfaces.dedup();
            counts.push(surfaces.len().max(1));
        }
    }
    counts
}

/// top-1 路徑上每個詞段（同讀音去重後）的平均候選詞面數。
///
/// 沒有詞段時回傳 1.0。這個值在統計轉換完成時就算好，門檻判斷只讀結果，
/// 不會在等候模型的路徑上重新解碼。
pub fn mean_candidates(result: &JaResult, source: &dyn JaWordSource) -> f32 {
    let counts = segment_candidate_counts(result, source);
    if counts.is_empty() {
        return 1.0;
    }
    counts.iter().sum::<usize>() as f32 / counts.len() as f32
}

/// 統計解碼與神經門檻所需的訊號。
///
/// 成本與平均候選數都取學習排序前的 top-1，與 gating 實驗一致；
/// 學習排序由呼叫端決定，不影響這裡的數值。三個入口（session、逐字変換、
/// CLI 評測）共用 [`decode_with_gate`]，不再各自準備。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateDecision {
    /// top-1 統計路徑的原始成本。
    pub statistical_cost: i32,
    /// 次佳路徑的原始成本；`None` 表示沒有備案，門檻一定觸發。
    pub runner_up_cost: Option<i32>,
    /// top-1 路徑上每個詞段的平均候選詞面數。
    pub mean_candidates: f32,
}

impl GateDecision {
    /// 沒有轉換結果時的門檻訊號。
    const fn empty() -> Self {
        Self {
            statistical_cost: 0,
            runner_up_cost: None,
            mean_candidates: 1.0,
        }
    }

    /// 成本差與平均候選數是否通過門檻。
    ///
    /// 與 [`crate::session::neural::maybe_convert`] 的判定共用同一份規則；
    /// 啟用與否、模型是否載入仍由呼叫端先判斷。
    pub fn passes_gate(&self, gap_threshold: f32, min_mean_candidates: f32) -> bool {
        if let Some(runner_up) = self.runner_up_cost {
            let gap = runner_up.saturating_sub(self.statistical_cost);
            if gap as f32 >= gap_threshold {
                return false;
            }
        }
        self.mean_candidates > min_mean_candidates
    }
}

/// 統計解碼，並在同一次搜尋準備好神經門檻訊號。
///
/// `n` 同時決定回傳的候選數；門檻的成本差一律取最前面兩條原始路徑，
/// 與 `n` 無關。回傳的結果維持統計順序，學習排序留給呼叫端。
pub fn decode_with_gate(
    decoder: &JaDecoder,
    reading: &[char],
    ctx: &JaContext,
    n: usize,
) -> (Vec<JaResult>, GateDecision) {
    let (results, gap) = decoder.results_with_gap(reading, ctx, n);
    let decision = match results.first() {
        Some(best) => {
            let cost = best.conversion().cost;
            GateDecision {
                statistical_cost: cost,
                runner_up_cost: gap.map(|gap| cost.saturating_add(gap)),
                mean_candidates: mean_candidates(best, decoder.source().as_ref()),
            }
        }
        None => GateDecision::empty(),
    };
    (results, decision)
}

/// 日文候選的來源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JaCandidateSource {
    /// 統計轉換（Viterbi 路徑或同讀音詞條）。
    Convert,
    /// 讀音前綴預測。
    Predict,
    /// 原讀音的平假名。
    Hiragana,
    /// 全角片假名。
    Katakana,
    /// 半角片假名。
    HalfwidthKana,
}

/// 候選視窗的一項。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JaCandidate {
    /// 輸出詞面。
    pub surface: String,
    /// 對應讀音。
    pub reading: String,
    /// 路徑成本，越小越優先。
    pub cost: i32,
    /// 來源。
    pub source: JaCandidateSource,
}

/// 依讀音查詞條的來源。
///
/// 正式實作是 [`JaDictionary`]；測試或小型情境可以直接提供自己的實作。
/// `matches` 必須走訪 `reading[start..]` 的所有前綴，讓可変長讀音被展開。
/// 回傳的詞條借用來源，正式實作直接指向 pack 映射。
pub trait JaWordSource: Send + Sync {
    /// 最長詞條的讀音單位數。
    fn longest_reading_units(&self) -> usize;

    /// 依序回報從 `start` 開始的每個詞條讀音與結束位置。
    fn matches<'a>(&'a self, reading: &[char], start: usize, out: &mut dyn FnMut(JaWordMatch<'a>));

    /// 回傳讀音完全相等的詞條。
    fn exact<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>>;

    /// 回傳讀音以 `reading` 開頭的詞條，含完全相等者。
    fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>>;

    /// 是否有任何詞條的讀音可以從 `reading` 的起點開始，含完全相等者。
    ///
    /// 逐鍵早退只在乎「這裡還拼不拼得出詞」，不需要列出全部詞條。判斷比
    /// 「整段讀音是不是某個詞的前綴」寬：尾巴可能已含助詞或前一個詞，
    /// 只要起點有詞能接就算有候選。預設實作走 [`JaWordSource::matches`]。
    fn has_word_at_start(&self, reading: &[char]) -> bool {
        if reading.is_empty() {
            return false;
        }
        let mut found = false;
        self.matches(reading, 0, &mut |_| found = true);
        found
    }

    /// 詞性字串對應的 POS id；沒有 POS 表的來源回傳 `None`。
    fn pos_id(&self, _pos: &str) -> Option<u32> {
        None
    }

    /// 依 POS id 查名稱；沒有 POS 表的來源回傳 `None`。
    fn pos_name(&self, _id: u32) -> Option<&str> {
        None
    }

    /// 候選共用的 POS 名稱表；沒有 POS 表的來源回傳 `None`。
    fn pos_table(&self) -> Option<PosTable> {
        None
    }
}

/// 一次前綴查詢的結果。
#[derive(Debug, Clone)]
pub struct JaWordMatch<'a> {
    /// 讀音結束位置（不含）。
    pub end: usize,
    /// 詞條。
    pub entry: JaEntry<'a>,
    /// 來源的 left context ID；沒有就是 `None`。
    pub left_id: Option<u16>,
    /// 來源的 right context ID；沒有就是 `None`。
    pub right_id: Option<u16>,
}

/// 以 [`JaLexicon`] 為底、依讀音索引的詞典。
///
/// pack 只提供依詞面排序的索引；かな lattice 需要依讀音查詢，因此這裡建
/// 一份依讀音排序的詞條編號陣列。陣列本體是 4 bytes × 詞條數，查詢用二分
/// 搜尋並向兩側展開相同讀音的區間，讀音本身仍從 pack 借用。
pub struct JaDictionary {
    lex: Arc<JaLexicon>,
    /// 依讀音排序的詞條編號；同一讀音內保持 pack 的原始順序。
    by_reading: Vec<u32>,
    /// 不同讀音的種類數。
    reading_count: usize,
    pos_ids: HashMap<Box<str>, u32>,
    pos_table: PosTable,
    longest: usize,
}

impl std::fmt::Debug for JaDictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JaDictionary")
            .field("entries", &self.lex.len())
            .field("readings", &self.reading_count)
            .field("longest", &self.longest)
            .finish()
    }
}

impl JaDictionary {
    /// 開啟 pack 並建立讀音索引。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, JaError> {
        Ok(Self::new(Arc::new(JaLexicon::open(path)?)))
    }

    /// 用已開啟的詞典建立讀音索引。
    pub fn new(lex: Arc<JaLexicon>) -> Self {
        let pack = lex.pack();
        let mut by_reading: Vec<u32> = (0..lex.len() as u32).collect();
        // 以詞條編號當同讀音的次序鍵：等於穩定排序保留 pack 的原始順序，
        // 與舊版逐筆 push 的 HashMap 值順序一致，又能用不穩定排序。
        by_reading.sort_unstable_by(|&a, &b| {
            let left = pack
                .entry_reading(a as usize)
                .expect("詞條編號來自 pack 長度");
            let right = pack
                .entry_reading(b as usize)
                .expect("詞條編號來自 pack 長度");
            left.cmp(right).then_with(|| a.cmp(&b))
        });
        let mut reading_count = 0usize;
        let mut previous: Option<&str> = None;
        for &id in &by_reading {
            let reading = pack
                .entry_reading(id as usize)
                .expect("詞條編號來自 pack 長度");
            if previous != Some(reading) {
                reading_count += 1;
                previous = Some(reading);
            }
        }
        let pos_ids: HashMap<Box<str>, u32> = lex
            .pack()
            .pos_list()
            .iter()
            .enumerate()
            .map(|(id, name)| (Box::from(name.as_str()), id as u32))
            .collect();
        let pos_table = lex.pos_table();
        Self {
            longest: lex.longest_reading_units(),
            lex,
            by_reading,
            reading_count,
            pos_ids,
            pos_table,
        }
    }

    /// 底層詞典。
    pub fn lexicon(&self) -> &JaLexicon {
        &self.lex
    }

    /// 讀音種類數。
    pub fn reading_count(&self) -> usize {
        self.reading_count
    }

    /// 指定詞條編號的讀音。
    fn reading_of(&self, id: u32) -> &str {
        self.lex
            .pack()
            .entry_reading(id as usize)
            .expect("詞條編號來自 pack 長度")
    }

    /// 讀音完全相等的第一個位置。
    fn lower_bound(&self, reading: &[char]) -> usize {
        self.by_reading.partition_point(|&id| {
            self.reading_of(id)
                .chars()
                .cmp(reading.iter().copied())
                .is_lt()
        })
    }

    /// 讀音完全相等的區間。
    fn reading_range(&self, reading: &[char]) -> std::ops::Range<usize> {
        let start = self.lower_bound(reading);
        let mut end = start;
        while end < self.by_reading.len()
            && self
                .reading_of(self.by_reading[end])
                .chars()
                .eq(reading.iter().copied())
        {
            end += 1;
        }
        start..end
    }

    /// 以 `reading` 為前綴的第一個位置。
    ///
    /// 只比較前 `reading.len()` 個字元；比前綴短的讀音排在同一個位置之前，
    /// 因此二分搜尋仍然單調。
    fn prefix_lower_bound(&self, reading: &[char]) -> usize {
        let len = reading.len();
        self.by_reading.partition_point(|&id| {
            self.reading_of(id)
                .chars()
                .take(len)
                .cmp(reading.iter().copied())
                .is_lt()
        })
    }
}

impl JaWordSource for JaDictionary {
    fn longest_reading_units(&self) -> usize {
        self.longest
    }

    fn matches<'a>(&'a self, reading: &[char], start: usize, out: &mut dyn FnMut(JaWordMatch<'a>)) {
        if start >= reading.len() {
            return;
        }
        let last = start.saturating_add(self.longest).min(reading.len());
        for end in start + 1..=last {
            let range = self.reading_range(&reading[start..end]);
            for &id in &self.by_reading[range] {
                let raw = self
                    .lex
                    .pack()
                    .entry(id as usize)
                    .expect("詞條編號來自 pack 長度");
                out(JaWordMatch {
                    end,
                    entry: self.lex.build_entry(raw),
                    left_id: raw.left_id(),
                    right_id: raw.right_id(),
                });
            }
        }
    }

    fn exact<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
        let range = self.reading_range(reading);
        self.by_reading[range]
            .iter()
            .filter_map(|&id| self.lex.entry(id as usize))
            .collect()
    }

    fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
        if reading.is_empty() {
            return Vec::new();
        }
        let len = reading.len();
        let start = self.prefix_lower_bound(reading);
        let mut out: Vec<JaEntry<'a>> = Vec::new();
        for &id in &self.by_reading[start..] {
            if !self
                .reading_of(id)
                .chars()
                .take(len)
                .eq(reading.iter().copied())
            {
                break;
            }
            if let Some(entry) = self.lex.entry(id as usize) {
                out.push(entry);
            }
        }
        out.sort_by(|a, b| {
            a.cost
                .cmp(&b.cost)
                .then_with(|| a.surface.cmp(&b.surface))
                .then_with(|| a.reading.cmp(&b.reading))
        });
        out
    }

    fn has_word_at_start(&self, reading: &[char]) -> bool {
        if reading.is_empty() {
            return false;
        }
        let last = self.longest.min(reading.len());
        for end in 1..=last {
            let prefix = &reading[..end];
            let start = self.lower_bound(prefix);
            if self.by_reading.get(start).is_some_and(|&id| {
                self.reading_of(id)
                    .chars()
                    .take(end)
                    .eq(prefix.iter().copied())
            }) {
                return true;
            }
        }
        false
    }

    fn pos_id(&self, pos: &str) -> Option<u32> {
        self.pos_ids.get(pos).copied()
    }

    fn pos_name(&self, id: u32) -> Option<&str> {
        self.pos_table.name(id)
    }

    fn pos_table(&self) -> Option<PosTable> {
        Some(self.pos_table.clone())
    }
}

/// lattice 上的一條弧：從 `start` 走到 `end` 的一個詞。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JaNode<'a> {
    /// 起點，以かな單位計。
    pub start: usize,
    /// 終點（不含），以かな單位計。
    pub end: usize,
    /// 詞條。
    pub entry: JaEntry<'a>,
    /// 是否為未知詞 fallback。
    pub unknown: bool,
    /// left context ID；未知詞固定 `None`。
    pub left_id: Option<u16>,
    /// right context ID；未知詞固定 `None`。
    pub right_id: Option<u16>,
    /// 詞條的 POS id；未知詞或來源沒有 POS 表時是 `None`。
    pub pos_id: Option<u32>,
}

impl<'a> JaNode<'a> {
    /// 建立詞弧。
    pub fn new(start: usize, end: usize, entry: JaEntry<'a>) -> Self {
        Self {
            start,
            end,
            entry,
            unknown: false,
            left_id: None,
            right_id: None,
            pos_id: None,
        }
    }

    /// 詞弧的讀音單位數。
    pub fn units(&self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// 依起點分組的詞弧。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lattice<'a> {
    starts: Vec<Vec<JaNode<'a>>>,
}

impl<'a> Lattice<'a> {
    /// 回傳從 `pos` 開始的所有詞弧；超出範圍回傳空切片。
    pub fn nodes(&self, pos: usize) -> &[JaNode<'a>] {
        self.starts.get(pos).map(Vec::as_slice).unwrap_or(&[])
    }

    /// 位置數（等於讀音單位數）。
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// 是否為空 lattice。
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }
}

/// 依讀音建立かな lattice。
///
/// 每個起點都走訪詞典的所有讀音前綴，另外固定加入一個單字かな的未知詞
/// fallback。`prefer_hiragana` 開啟時套用 [`apply_script_policy`]。
#[derive(Default)]
pub struct JaBuilder<'a> {
    /// 詞條來源；`None` 時只有未知詞。
    pub source: Option<&'a dyn JaWordSource>,
    /// 單一詞條可佔用的讀音單位數；0 使用 [`DEFAULT_MAX_WORD_UNITS`]。
    pub max_word_units: usize,
    /// 未知詞的單一かな成本；0 使用 [`DEFAULT_UNKNOWN_WORD_COST`]。
    pub unknown_word_cost: i32,
    /// 對平假名讀音套用詞面書寫系統偏好。
    pub prefer_hiragana: bool,
    /// 對助詞同音かな額外嘗試另一種讀音（わ→は、え→へ、お→を）。
    pub particle_rewrite: bool,
}

impl<'a> JaBuilder<'a> {
    /// 建立 lattice。
    pub fn build(&self, reading: &[char]) -> Lattice<'a> {
        if reading.is_empty() {
            return Lattice::default();
        }
        let max_units = if self.max_word_units == 0 {
            DEFAULT_MAX_WORD_UNITS
        } else {
            self.max_word_units
        };
        let unknown_cost = if self.unknown_word_cost <= 0 {
            DEFAULT_UNKNOWN_WORD_COST
        } else {
            self.unknown_word_cost
        };
        let mut starts = Vec::with_capacity(reading.len());
        let mut swapped = reading.to_vec();
        let ambiguous: Vec<(usize, char)> = reading
            .iter()
            .enumerate()
            .filter_map(|(pos, &unit)| particle_reading_alternative(unit).map(|alt| (pos, alt)))
            .collect();
        for start in 0..reading.len() {
            let mut nodes: Vec<JaNode<'a>> = Vec::new();
            if let Some(source) = self.source {
                let mut push = |start: usize, m: JaWordMatch<'a>| {
                    if m.end.saturating_sub(start) > max_units {
                        return;
                    }
                    let entry = m.entry;
                    let pos_id = source.pos_id(entry.pos.as_ref());
                    nodes.push(JaNode {
                        start,
                        end: m.end,
                        entry,
                        unknown: false,
                        left_id: m.left_id,
                        right_id: m.right_id,
                        pos_id,
                    });
                };
                source.matches(reading, start, &mut |m| push(start, m));
                if self.particle_rewrite {
                    // 只在一個詞的長度範圍內替換讀音，避免為整句每個同音かな
                    // 都重建一次索引查詢。
                    let longest = source.longest_reading_units().max(1);
                    let stop = reading.len().min(start.saturating_add(longest));
                    for &(pos, alt) in ambiguous
                        .iter()
                        .filter(|(pos, _)| *pos >= start && *pos < stop)
                    {
                        let original = swapped[pos];
                        let offset = pos - start;
                        swapped[pos] = alt;
                        source.matches(&swapped, start, &mut |m| {
                            // 只收真正用到交替讀音的詞條；其餘與原本查詢重複。
                            if m.entry.reading.chars().nth(offset) != Some(alt) {
                                return;
                            }
                            if !particle_alternation_allowed(original, &m.entry) {
                                return;
                            }
                            push(start, m);
                        });
                        swapped[pos] = original;
                    }
                }
            }
            if self.prefer_hiragana {
                apply_script_policy(&mut nodes, reading, start);
            }
            let unit: String = reading[start].to_string();
            let mut entry = unknown_entry(&unit);
            entry.cost = unknown_cost;
            nodes.push(JaNode {
                start,
                end: start + 1,
                entry,
                unknown: true,
                left_id: None,
                right_id: None,
                pos_id: None,
            });
            starts.push(nodes);
        }
        Lattice { starts }
    }
}

/// 交替讀音是否可以用在這筆詞條。
///
/// 「わ→は」除了助詞，還要允許 `こんにちは`、`あるいは` 這種整詞讀音本來就
/// 以「は」表記的詞條，否則使用者把整詞打成同音かな時無法還原。「え→へ」與
/// 「お→を」只接受助詞，避免把 `えき` 讀成 `へき`（壁）這類同音詞。
fn particle_alternation_allowed(original: char, entry: &JaEntry<'_>) -> bool {
    if entry.pos_class() == JaPosClass::Particle {
        return true;
    }
    original == 'わ' && entry.reading.chars().count() > 1
}

/// 文節分割器。
///
/// 規則是固定的：付属語依附前一個詞，接頭詞與下一個詞黏在一起，自立語
/// 開始新文節；只有 `merge_cost > 0` 且連接成本不超過它時才合併複合詞。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JaSegmenter {
    /// 複合詞合併門檻（成本）；0 表示不合併。
    pub merge_cost: i32,
}

impl JaSegmenter {
    /// 建立分割器。
    pub fn new(merge_cost: i32) -> Self {
        Self { merge_cost }
    }

    /// `cur` 是否要開始一個新文節。
    pub fn should_break(
        &self,
        prev: &JaEntry<'_>,
        cur: &JaEntry<'_>,
        conn: &dyn ConnectionCost,
    ) -> bool {
        let prev_pos = prev.pos_class();
        if prev.surface.is_empty() || prev_pos == JaPosClass::Bos {
            return false;
        }
        if prev_pos == JaPosClass::Prefix {
            return false;
        }
        let cur_pos = cur.pos_class();
        if cur_pos == JaPosClass::Prefix {
            return true;
        }
        if is_dependent(cur_pos) {
            return false;
        }
        if is_dependent(prev_pos) {
            return true;
        }
        if !is_independent(cur_pos) {
            return false;
        }
        if self.merge_cost > 0 && conn.cost(prev_pos, cur_pos) <= self.merge_cost {
            return false;
        }
        true
    }
}

/// 把詞序列合併成文節。
///
/// `nodes` 必須依序列順序排列且覆蓋完整讀音。
pub fn clauses(nodes: &[JaNode<'_>], conn: &dyn ConnectionCost, seg: JaSegmenter) -> Vec<JaClause> {
    let refs: Vec<&JaNode<'_>> = nodes.iter().collect();
    clauses_from_refs(&refs, conn, seg)
}

fn clauses_from_refs(
    nodes: &[&JaNode<'_>],
    conn: &dyn ConnectionCost,
    seg: JaSegmenter,
) -> Vec<JaClause> {
    if nodes.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<JaClause> = Vec::new();
    let mut group: Vec<&JaNode<'_>> = Vec::new();
    for node in nodes {
        if let Some(last) = group.last() {
            if seg.should_break(&last.entry, &node.entry, conn) {
                out.push(clause(&group, conn));
                group.clear();
            }
        }
        group.push(node);
    }
    if !group.is_empty() {
        out.push(clause(&group, conn));
    }
    out
}

fn clause(nodes: &[&JaNode<'_>], conn: &dyn ConnectionCost) -> JaClause {
    let mut surface = String::new();
    let mut reading = String::new();
    let mut segments = Vec::with_capacity(nodes.len());
    for node in nodes {
        surface.push_str(&node.entry.surface);
        reading.push_str(&node.entry.reading);
        segments.push(JaClauseSegment {
            reading: node.entry.reading.to_string(),
            surface: node.entry.surface.to_string(),
            pos: node.pos_id,
        });
    }
    JaClause {
        reading,
        surface,
        segments,
        cost: clause_cost(nodes, conn),
    }
}

fn clause_cost(nodes: &[&JaNode<'_>], conn: &dyn ConnectionCost) -> i32 {
    let mut cost = 0i32;
    let mut prev = JaPosClass::Bos;
    for node in nodes {
        let pos = node.entry.pos_class();
        cost = cost.saturating_add(node.entry.cost);
        cost = cost.saturating_add(conn.cost(prev, pos));
        prev = pos;
    }
    cost
}

/// 連接成本表的 context ID 介面。
///
/// 只有詞弧帶 left／right ID 且解碼器設定了這個矩陣時才會使用；否則一律
/// 退回 [`ConnectionCost`] 的詞性表。
pub trait JaContextCost: Send + Sync {
    /// 回傳 `left` 接 `right` 的連接成本；ID 0 是 BOS／EOS。
    fn cost(&self, left: u16, right: u16) -> i32;
}

/// 沒有 context 矩陣時的保底實作。
#[derive(Debug, Clone, Copy, Default)]
pub struct NoContextCost;

impl JaContextCost for NoContextCost {
    fn cost(&self, _: u16, _: u16) -> i32 {
        DEFAULT_CONNECTION_COST
    }
}

impl JaContextCost for JaConnectionCost {
    /// 越界或沒有矩陣時退回 [`DEFAULT_CONNECTION_COST`]，與前身
    /// `Connections.ContextCost` 的保底行為一致。
    fn cost(&self, left: u16, right: u16) -> i32 {
        JaConnectionCost::cost(self, left, right).unwrap_or(DEFAULT_CONNECTION_COST)
    }
}

/// 日文轉換器：かな字串進，N-best 的 [`Conversion`] 出。
///
/// 解碼器不保存輸入狀態，同一個實作可以同時服務多個轉換請求。
#[derive(Clone)]
pub struct JaDecoder {
    source: Arc<dyn JaWordSource>,
    conn: Arc<dyn ConnectionCost>,
    context: Option<Arc<dyn JaContextCost>>,
    segmenter: JaSegmenter,
    max_word_units: usize,
    unknown_word_cost: i32,
    max_candidates: usize,
    prefer_hiragana: bool,
    particle_rewrite: bool,
}

impl std::fmt::Debug for JaDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JaDecoder")
            .field("segmenter", &self.segmenter)
            .field("max_word_units", &self.max_word_units)
            .field("unknown_word_cost", &self.unknown_word_cost)
            .field("max_candidates", &self.max_candidates)
            .field("has_context", &self.context.is_some())
            .field("prefer_hiragana", &self.prefer_hiragana)
            .field("particle_rewrite", &self.particle_rewrite)
            .finish()
    }
}

impl JaDecoder {
    /// 建立解碼器；連接成本預設為全部 [`DEFAULT_CONNECTION_COST`]。
    pub fn new(source: Arc<dyn JaWordSource>) -> Self {
        Self {
            source,
            conn: Arc::new(SingleColumnCost::new()),
            context: None,
            segmenter: JaSegmenter::default(),
            max_word_units: 0,
            unknown_word_cost: 0,
            max_candidates: 0,
            prefer_hiragana: false,
            particle_rewrite: false,
        }
    }

    /// 開啟 pack 並建立解碼器。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, JaError> {
        Ok(Self::new(Arc::new(JaDictionary::open(path)?)))
    }

    /// 開啟 pack 並接上 context ID 連接矩陣。
    ///
    /// pack v2 會同時取得詞條的 left／right ID 與 2,672×2,672 矩陣；v1
    /// pack 仍可開啟，但查詢一律退回詞性連接成本。詞典與矩陣共用同一份
    /// 映射，不會重複解碼。
    pub fn open_with_context(path: impl AsRef<std::path::Path>) -> Result<Self, JaError> {
        let lex = Arc::new(JaLexicon::open(path)?);
        let context = Arc::new(lex.connection_cost());
        let dict = Arc::new(JaDictionary::new(Arc::clone(&lex)));
        Ok(Self::new(dict).with_context_cost(context))
    }

    /// 設定詞性連接成本。
    pub fn with_connection(mut self, conn: Arc<dyn ConnectionCost>) -> Self {
        self.conn = conn;
        self
    }

    /// 設定 context ID 連接矩陣。
    pub fn with_context_cost(mut self, context: Arc<dyn JaContextCost>) -> Self {
        self.context = Some(context);
        self
    }

    /// 設定平假名讀音的詞面偏好。
    pub fn with_prefer_hiragana(mut self, prefer: bool) -> Self {
        self.prefer_hiragana = prefer;
        self
    }

    /// 開啟或關閉助詞讀音交替。
    ///
    /// 開啟後，建立 lattice 時會對「わ」「え」「お」額外嘗試「は」「へ」「を」
    /// 的讀音，由詞典與 Viterbi 決定是否採用；詞面本身不在這裡改寫。
    pub fn with_particle_rewrite(mut self, enabled: bool) -> Self {
        self.particle_rewrite = enabled;
        self
    }

    /// 助詞讀音交替是否開啟。
    pub fn particle_rewrite(&self) -> bool {
        self.particle_rewrite
    }

    /// 詞條來源。
    pub fn source(&self) -> &Arc<dyn JaWordSource> {
        &self.source
    }

    /// 依 POS id 查詞性名稱；來源沒有 POS 表時回傳 `None`。
    pub fn pos_name(&self, id: u32) -> Option<&str> {
        self.source.pos_name(id)
    }

    /// 候選共用的 POS 名稱表；來源沒有 POS 表時回傳 `None`。
    pub fn pos_table(&self) -> Option<PosTable> {
        self.source.pos_table()
    }

    /// 詞性連接成本。
    pub fn connection(&self) -> &Arc<dyn ConnectionCost> {
        &self.conn
    }

    /// 回傳整段讀音的最佳轉換；空讀音回傳 `None`。
    pub fn convert(&self, reading: &str, ctx: &JaContext) -> Option<Conversion> {
        let units: Vec<char> = reading.chars().collect();
        if units.is_empty() {
            return None;
        }
        self.results(&units, ctx, 1)
            .into_iter()
            .next()
            .map(|r| r.conversion())
    }

    /// 回傳前 `n` 條轉換結果，依分數由高到低排序。
    pub fn nbest(&self, reading: &str, ctx: &JaContext, n: usize) -> Vec<Conversion> {
        if n == 0 {
            return Vec::new();
        }
        let units: Vec<char> = reading.chars().collect();
        self.results(&units, ctx, n)
            .into_iter()
            .map(|r| r.conversion())
            .collect()
    }

    /// 回傳前 `n` 條完整結果（含文節）；空讀音回傳空清單。
    ///
    /// `_ctx` 是呼叫端的轉換上下文；統計解碼不使用它，保留參數讓呼叫端
    /// （引擎、逐字変換）不必改呼叫形狀。
    pub fn results(&self, reading: &[char], _ctx: &JaContext, n: usize) -> Vec<JaResult> {
        if n == 0 || reading.is_empty() {
            return Vec::new();
        }
        let (hyps, finals, lat) = self.search(reading, n);
        self.results_from(&hyps, &finals, &lat)
    }

    /// 回傳前 `n` 條結果，並附上 gating 的 `gap`。
    ///
    /// `gap` 的語意與 `results(..., 2)` 相同：只看最前面兩條**原始路徑**，
    /// 詞面相同就視為沒有備案（`None`）。這裡用同一次搜尋產生候選與門檻，
    /// 呼叫端不必為了 top-2 再解一次。
    pub fn results_with_gap(
        &self,
        reading: &[char],
        _ctx: &JaContext,
        n: usize,
    ) -> (Vec<JaResult>, Option<i32>) {
        if n == 0 || reading.is_empty() {
            return (Vec::new(), None);
        }
        let (hyps, finals, lat) = self.search(reading, n.max(2));
        let gap = match (finals.first(), finals.get(1)) {
            (Some(first), Some(second)) => {
                let first_surface = self.result(&hyps, first, &lat).surface();
                let second_surface = self.result(&hyps, second, &lat).surface();
                if first_surface == second_surface {
                    None
                } else {
                    Some(((second.cost - first.cost) * COST_SCALE).round() as i32)
                }
            }
            _ => None,
        };
        let mut results = self.results_from(&hyps, &finals, &lat);
        results.truncate(n);
        (results, gap)
    }

    fn results_from(
        &self,
        hyps: &[Hypothesis],
        finals: &[SearchResult],
        lat: &Lattice<'_>,
    ) -> Vec<JaResult> {
        let mut out: Vec<JaResult> = Vec::with_capacity(finals.len());
        let mut seen: HashSet<String> = HashSet::new();
        for sr in finals {
            let result = self.result(hyps, sr, lat);
            let surface = result.surface();
            if !seen.insert(surface) {
                continue;
            }
            out.push(result);
        }
        out.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.surface().cmp(&b.surface()))
        });
        out
    }

    /// 回傳指定讀音範圍的候選，依成本由低到高排序。
    ///
    /// 範圍不合法時回傳空清單，不視為錯誤：外殼可能在游標移動後送出舊範圍。
    pub fn candidates(&self, reading: &[char], span: JaSpan, ctx: &JaContext) -> Vec<JaCandidate> {
        if span.length == 0 || span.start > reading.len() || span.end() > reading.len() {
            return Vec::new();
        }
        let limit = self.desired_candidates();
        let sub = &reading[span.start..span.end()];
        let sub_reading: String = sub.iter().collect();

        let mut cands: Vec<JaCandidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for result in self.results(sub, ctx, limit) {
            let surface = result.surface();
            if surface.is_empty() || !seen.insert(surface.clone()) {
                continue;
            }
            cands.push(JaCandidate {
                surface,
                reading: sub_reading.clone(),
                cost: raw_cost(result.cost),
                source: JaCandidateSource::Convert,
            });
        }
        for entry in self.source.exact(sub) {
            if !seen.insert(entry.surface.to_string()) {
                continue;
            }
            let cost = self.candidate_cost(&entry);
            cands.push(JaCandidate {
                surface: entry.surface.to_string(),
                reading: sub_reading.clone(),
                cost: raw_cost(cost),
                source: JaCandidateSource::Convert,
            });
        }
        cands.sort_by(|a, b| a.cost.cmp(&b.cost).then_with(|| a.surface.cmp(&b.surface)));
        cands.truncate(limit);
        cands
    }

    /// 回傳讀音以 `reading` 開頭的較長詞條，供預測補全。
    pub fn prefixes(&self, reading: &[char]) -> Vec<JaCandidate> {
        if reading.is_empty() {
            return Vec::new();
        }
        let limit = self.desired_candidates();
        let units = reading.len();
        let mut cands: Vec<JaCandidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for entry in self.source.prefixed(reading) {
            if entry.units() <= units || !seen.insert(entry.surface.to_string()) {
                continue;
            }
            cands.push(JaCandidate {
                surface: entry.surface.to_string(),
                reading: entry.reading.to_string(),
                cost: entry.cost,
                source: JaCandidateSource::Predict,
            });
        }
        cands.sort_by(|a, b| {
            a.cost
                .cmp(&b.cost)
                .then_with(|| a.surface.cmp(&b.surface))
                .then_with(|| a.reading.cmp(&b.reading))
        });
        cands.truncate(limit);
        cands
    }

    fn desired_candidates(&self) -> usize {
        if self.max_candidates == 0 {
            DEFAULT_MAX_CANDIDATES
        } else {
            self.max_candidates
        }
    }

    fn candidate_cost(&self, entry: &JaEntry<'_>) -> f64 {
        let pos = entry.pos_class();
        go_cost(entry.cost)
            + go_cost(self.conn.cost(JaPosClass::Bos, pos))
            + go_cost(self.conn.cost(pos, JaPosClass::Eos))
    }

    fn builder<'a>(&'a self) -> JaBuilder<'a> {
        JaBuilder {
            source: Some(self.source.as_ref()),
            max_word_units: self.max_word_units,
            unknown_word_cost: self.unknown_word_cost,
            prefer_hiragana: self.prefer_hiragana,
            particle_rewrite: self.particle_rewrite,
        }
    }

    fn initial_key(&self) -> StateKey {
        StateKey {
            pos: JaPosClass::Bos,
            right_id: self.context.as_ref().map(|_| 0),
        }
    }

    fn connection_cost(&self, left: &StateKey, right: &JaNode<'_>) -> i32 {
        if let Some(context) = &self.context {
            if let (Some(rid), Some(lid)) = (left.right_id, right.left_id) {
                return context.cost(rid, lid);
            }
        }
        self.conn.cost(left.pos, right.entry.pos_class())
    }

    fn final_connection_cost(&self, left: &StateKey) -> i32 {
        if let Some(context) = &self.context {
            if let Some(rid) = left.right_id {
                return context.cost(rid, 0);
            }
        }
        self.conn.cost(left.pos, JaPosClass::Eos)
    }

    fn search(
        &self,
        reading: &[char],
        k: usize,
    ) -> (Vec<Hypothesis>, Vec<SearchResult>, Lattice<'_>) {
        let k = k.max(1);
        let lat = self.builder().build(reading);
        let (hyps, finals) = self.viterbi(&lat, k);
        (hyps, finals, lat)
    }

    /// 純統計 Viterbi。
    fn viterbi(&self, lat: &Lattice<'_>, k: usize) -> (Vec<Hypothesis>, Vec<SearchResult>) {
        let len = lat.len();
        // ST-9 量測結論：狀態數隨位置線性成長，但每條 hypothesis 的 key
        // 字串逐字複製使長輸入呈 O(n^2)。長輸入（>256 單位）cap k=4 且
        // key 只留尾端 128 字元做 tie-break；正常長度結果不變。
        let k = if len > 256 { k.min(4) } else { k };
        let long = len > 128;
        let mut states: Vec<StateSet> = (0..=len).map(|_| StateSet::default()).collect();
        let mut hyps: Vec<Hypothesis> = Vec::new();
        hyps.push(Hypothesis {
            cost: 0.0,
            prev: None,
            node: None,
            key: String::new(),
        });
        states[0].add(self.initial_key(), 0, &hyps, k);

        for start in 0..len {
            if states[start].order.is_empty() {
                continue;
            }
            let current = std::mem::take(&mut states[start]);
            for (node_index, node) in lat.nodes(start).iter().enumerate() {
                let next = StateKey {
                    pos: node.entry.pos_class(),
                    right_id: node.right_id,
                };
                let entry_key = entry_key(&node.entry);
                let total = go_cost(node.entry.cost);
                for key in &current.order {
                    let conn = go_cost(self.connection_cost(key, node));
                    let hyps_for_key = current.map.get(key).map(Vec::as_slice).unwrap_or(&[]);
                    for &hyp_id in hyps_for_key {
                        let mut key_text = format!("{}\u{0}{}", hyps[hyp_id].key, entry_key);
                        if long && key_text.chars().count() > 128 {
                            let skip = key_text.chars().count() - 128;
                            key_text = key_text.chars().skip(skip).collect();
                        }
                        hyps.push(Hypothesis {
                            cost: hyps[hyp_id].cost + total + conn,
                            prev: Some(hyp_id),
                            node: Some((start, node_index)),
                            key: key_text,
                        });
                        let new_id = hyps.len() - 1;
                        states[node.end].add(next.clone(), new_id, &hyps, k);
                    }
                }
            }
            states[start] = current;
        }

        let mut finals: Vec<SearchResult> = Vec::new();
        let last = &states[len];
        for key in &last.order {
            let conn = go_cost(self.final_connection_cost(key));
            for &hyp_id in last.map.get(key).map(Vec::as_slice).unwrap_or(&[]) {
                finals.push(SearchResult {
                    hyp: hyp_id,
                    cost: hyps[hyp_id].cost + conn,
                });
            }
        }
        finals.sort_by(|a, b| {
            a.cost
                .total_cmp(&b.cost)
                .then_with(|| hyps[a.hyp].key.cmp(&hyps[b.hyp].key))
        });
        finals.truncate(k);
        (hyps, finals)
    }

    fn result(&self, hyps: &[Hypothesis], sr: &SearchResult, lat: &Lattice<'_>) -> JaResult {
        let mut nodes: Vec<&JaNode<'_>> = Vec::new();
        let mut cursor = Some(sr.hyp);
        while let Some(id) = cursor {
            let hyp = &hyps[id];
            if let Some((pos, idx)) = hyp.node {
                nodes.push(&lat.nodes(pos)[idx]);
            }
            cursor = hyp.prev;
        }
        nodes.reverse();
        JaResult {
            clauses: clauses_from_refs(&nodes, self.conn.as_ref(), self.segmenter),
            cost: sr.cost,
            score: -sr.cost,
        }
    }
}

/// Viterbi 的狀態鍵。
///
/// `pos` 是前一個詞的粗詞性；`right_id` 是前一個詞的 right context ID。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StateKey {
    pos: JaPosClass,
    right_id: Option<u16>,
}

/// 一條部分路徑。
struct Hypothesis {
    cost: f64,
    prev: Option<usize>,
    node: Option<(usize, usize)>,
    key: String,
}

/// 某個位置上的狀態集合，保留插入順序讓結果可重現。
#[derive(Default)]
struct StateSet {
    order: Vec<StateKey>,
    map: HashMap<StateKey, Vec<usize>>,
}

impl StateSet {
    fn add(&mut self, key: StateKey, hyp: usize, hyps: &[Hypothesis], k: usize) {
        match self.map.get_mut(&key) {
            Some(list) => insert_hypothesis(list, hyps, hyp, k),
            None => {
                let list = vec![hyp];
                self.map.insert(key.clone(), list);
                self.order.push(key);
            }
        }
    }
}

/// 一條完整路徑與含句尾連接成本的總成本。
struct SearchResult {
    hyp: usize,
    cost: f64,
}

fn insert_hypothesis(list: &mut Vec<usize>, hyps: &[Hypothesis], h: usize, k: usize) {
    let mut i = 0;
    while i < list.len() && !hypothesis_less(&hyps[h], &hyps[list[i]]) {
        i += 1;
    }
    if i >= k {
        return;
    }
    list.insert(i, h);
    if list.len() > k {
        list.truncate(k);
    }
}

fn hypothesis_less(a: &Hypothesis, b: &Hypothesis) -> bool {
    if a.cost != b.cost {
        return a.cost < b.cost;
    }
    a.key < b.key
}

fn entry_key(entry: &JaEntry<'_>) -> String {
    format!("{}|{}|{}", entry.surface, entry.reading, entry.pos)
}

/// 詞典成本換成 DP 使用的尺度（Mozc 原始整數除以 1000）。
fn go_cost(raw: i32) -> f64 {
    f64::from(raw) / COST_SCALE
}

/// DP 成本換回詞典的原始整數尺度。
fn raw_cost(cost: f64) -> i32 {
    if !cost.is_finite() {
        return 0;
    }
    (cost * COST_SCALE)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// 付属語：助詞、助動詞、接尾詞。
fn is_dependent(pos: JaPosClass) -> bool {
    matches!(
        pos,
        JaPosClass::Particle | JaPosClass::Auxiliary | JaPosClass::Suffix
    )
}

/// 自立語：可以開始一個新文節。
fn is_independent(pos: JaPosClass) -> bool {
    !matches!(
        pos,
        JaPosClass::Particle
            | JaPosClass::Auxiliary
            | JaPosClass::Suffix
            | JaPosClass::Prefix
            | JaPosClass::Bos
            | JaPosClass::Eos
    )
}

/// 依輸入讀音的書寫系統整理同一組候選詞。
///
/// 平假名讀音代表一般日文輸入：同讀音若已有平假名付属語，片假名與拉丁
/// 詞面視為雜訊；片假名自立語沒有明顯成本優勢時也排除。真正的外來語成本
/// 優勢通常大於容忍度，仍會保留。
fn apply_script_policy(nodes: &mut Vec<JaNode<'_>>, reading: &[char], start: usize) {
    if nodes.is_empty() {
        return;
    }
    let mut dependent_ends: HashSet<usize> = HashSet::new();
    let mut best_plain = 0i32;
    let mut have_plain = false;
    for node in nodes.iter() {
        let units = &reading[start..node.end];
        if !hiragana_units(units) {
            continue;
        }
        if !katakana_surface(&node.entry.surface)
            && !latin_surface(&node.entry.surface)
            && (!have_plain || node.entry.cost < best_plain)
        {
            best_plain = node.entry.cost;
            have_plain = true;
        }
        if is_dependent(node.entry.pos_class()) && hiragana_surface(&node.entry.surface) {
            dependent_ends.insert(node.end);
        }
    }
    nodes.retain(|node| {
        let units = &reading[start..node.end];
        if !hiragana_units(units) {
            return true;
        }
        let katakana = katakana_surface(&node.entry.surface);
        if dependent_ends.contains(&node.end) && (katakana || latin_surface(&node.entry.surface)) {
            return false;
        }
        if katakana && have_plain {
            let margin = if node.entry.pos_class() == JaPosClass::Other {
                KATAKANA_UNKNOWN_POS_MARGIN
            } else {
                KATAKANA_MARGIN
            };
            if best_plain.saturating_sub(node.entry.cost) <= margin {
                return false;
            }
        }
        true
    });
}

/// 這段讀音是否全部由平假名（含長音符、踊り字）組成。
fn hiragana_units(units: &[char]) -> bool {
    if units.is_empty() {
        return false;
    }
    units
        .iter()
        .all(|&c| matches!(c, 'ー' | 'ゝ' | 'ゞ') || c.script() == UnicodeScript::Hiragana)
}

/// 詞面是否至少有一個平假名，且其餘字元也都是平假名或長音符。
fn hiragana_surface(surface: &str) -> bool {
    let mut seen = false;
    for c in surface.chars() {
        match c {
            'ー' | 'ゝ' | 'ゞ' => {}
            _ if c.script() == UnicodeScript::Hiragana => seen = true,
            _ => return false,
        }
    }
    seen
}

/// 詞面是否至少有一個片假名，且其餘字元也都是かな或長音符。
fn katakana_surface(surface: &str) -> bool {
    let mut seen = false;
    for c in surface.chars() {
        match c {
            'ー' | 'ゝ' | 'ゞ' => {}
            _ if c.script() == UnicodeScript::Katakana => seen = true,
            _ if c.script() == UnicodeScript::Hiragana => {}
            _ => return false,
        }
    }
    seen
}

/// 詞面是否含拉丁字母（半形或全形）。
fn latin_surface(surface: &str) -> bool {
    surface.chars().any(|c| c.script() == UnicodeScript::Latin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// 測試用詞條，可附加 context ID。
    struct TestWord {
        entry: JaEntry<'static>,
        left_id: Option<u16>,
        right_id: Option<u16>,
    }

    /// 線性掃描的記憶體詞條來源，角色等同 Go 的 `lexicon.Mem`。
    struct TestSource {
        words: Vec<TestWord>,
        longest: usize,
    }

    impl TestSource {
        fn new(words: Vec<TestWord>) -> Self {
            let longest = words
                .iter()
                .map(|w| w.entry.units())
                .max()
                .unwrap_or_default();
            Self { words, longest }
        }

        fn plain(entries: Vec<JaEntry<'static>>) -> Self {
            Self::new(
                entries
                    .into_iter()
                    .map(|entry| TestWord {
                        entry,
                        left_id: None,
                        right_id: None,
                    })
                    .collect(),
            )
        }
    }

    impl JaWordSource for TestSource {
        fn longest_reading_units(&self) -> usize {
            self.longest
        }

        fn matches<'a>(
            &'a self,
            reading: &[char],
            start: usize,
            out: &mut dyn FnMut(JaWordMatch<'a>),
        ) {
            for word in &self.words {
                let units: Vec<char> = word.entry.reading.chars().collect();
                let end = start + units.len();
                if end > reading.len() || reading[start..end] != units[..] {
                    continue;
                }
                out(JaWordMatch {
                    end,
                    entry: word.entry.clone(),
                    left_id: word.left_id,
                    right_id: word.right_id,
                });
            }
        }

        fn exact<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
            self.words
                .iter()
                .filter(|w| w.entry.reading.chars().eq(reading.iter().copied()))
                .map(|w| w.entry.clone())
                .collect()
        }

        fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
            let mut out: Vec<JaEntry<'a>> = self
                .words
                .iter()
                .filter(|w| {
                    let units: Vec<char> = w.entry.reading.chars().collect();
                    units.len() >= reading.len() && &units[..reading.len()] == reading
                })
                .map(|w| w.entry.clone())
                .collect();
            out.sort_by(|a, b| {
                a.cost
                    .cmp(&b.cost)
                    .then_with(|| a.surface.cmp(&b.surface))
                    .then_with(|| a.reading.cmp(&b.reading))
            });
            out
        }
    }

    fn entry(
        surface: &'static str,
        reading: &'static str,
        cost: i32,
        pos: &'static str,
    ) -> JaEntry<'static> {
        JaEntry {
            surface: surface.into(),
            reading: reading.into(),
            pos: pos.into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost,
            split: crate::ja::lexicon::Split::C,
        }
    }

    fn with_context(entry: JaEntry<'static>, left: u16, right: u16) -> TestWord {
        TestWord {
            entry,
            left_id: Some(left),
            right_id: Some(right),
        }
    }

    fn units(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn surfaces(result: &JaResult) -> Vec<String> {
        result.clauses.iter().map(|c| c.surface.clone()).collect()
    }

    /// Go `testdata/lexicon.tsv` 的內容；成本 1.0 對應 1000。
    fn corpus_entries() -> Vec<JaEntry<'static>> {
        vec![
            entry("明日", "あした", 1_000, "noun"),
            entry("届く", "とどく", 1_000, "verb"),
            entry("らしい", "らしい", 500, "auxiliary"),
            entry("味", "あじ", 1_000, "noun"),
            entry("を", "を", 200, "particle"),
            entry("しめる", "しめる", 1_000, "verb"),
            entry("店", "みせ", 1_000, "noun"),
            entry("に", "に", 200, "particle"),
            entry("行かない", "いかない", 1_000, "verb"),
            entry("ので", "ので", 500, "particle"),
            entry("目", "め", 1_000, "noun"),
            entry("が", "が", 200, "particle"),
            entry("離せません", "はなせません", 1_000, "verb"),
            entry("醜い", "みにくい", 1_000, "adjective"),
            entry("アヒル", "あひる", 1_000, "noun"),
            entry("の", "の", 200, "particle"),
            entry("子", "こ", 1_000, "noun"),
            entry("読む", "よむ", 1_000, "verb"),
            entry("私", "わたし", 1_000, "noun"),
            entry("幸せ", "しあわせ", 1_000, "noun"),
            entry("やってくる", "やってくる", 1_000, "verb"),
            entry("のでしょうか", "のでしょうか", 500, "auxiliary"),
            entry("問題", "もんだい", 1_000, "noun"),
            entry("無い", "ない", 1_000, "adjective"),
            entry("か", "か", 200, "particle"),
            entry("確認して", "かくにんして", 1_000, "verb"),
            entry(
                "いただけないでしょうか",
                "いただけないでしょうか",
                500,
                "auxiliary",
            ),
            entry("今日", "きょう", 1_000, "noun"),
            entry("京", "きょう", 2_000, "noun"),
            entry("きょう", "きょう", 3_000, "noun"),
            entry("橋", "はし", 1_000, "noun"),
            entry("箸", "はし", 1_500, "noun"),
            entry("端", "はし", 2_000, "noun"),
        ]
    }

    fn test_source() -> Arc<TestSource> {
        Arc::new(TestSource::plain(corpus_entries()))
    }

    fn test_decoder() -> JaDecoder {
        JaDecoder::new(test_source())
    }

    /// 單假名詞與助詞也算「起點有詞」，短讀音不能被誤判成拼不出來。
    #[test]
    fn test_has_word_at_start_includes_single_kana() {
        let source = test_source();
        assert!(source.has_word_at_start(&units("を")));
        assert!(source.has_word_at_start(&units("きょう")));
        assert!(source.has_word_at_start(&units("きょうは")));
        assert!(!source.has_word_at_start(&units("ぬぬ")));
        assert!(!source.has_word_at_start(&[]));
    }

    /// 平均候選數與 eval 共用同一份統計；同讀音詞面去重後才計數。
    #[test]
    fn test_mean_candidates_counts_deduped_surfaces() {
        let decoder = test_decoder();
        let ctx = JaContext::default();
        let results = decoder.results(&units("きょう"), &ctx, 2);
        let first = results.first().expect("要有結果");
        assert_eq!(
            segment_candidate_counts(first, decoder.source().as_ref()),
            vec![3]
        );
        assert_eq!(mean_candidates(first, decoder.source().as_ref()), 3.0);
    }

    /// `results_with_gap` 的候選與 `results` 完全相同，關閉神經時才不會變。
    #[test]
    fn test_results_with_gap_candidates_match_results() {
        let decoder = test_decoder();
        let ctx = JaContext::default();
        for reading in ["きょう", "はし", "あした", "を"] {
            let (with_gap, _) = decoder.results_with_gap(&units(reading), &ctx, 5);
            let plain = decoder.results(&units(reading), &ctx, 5);
            assert_eq!(with_gap, plain, "{reading}");
        }
    }

    /// `results_with_gap` 一次給候選與 gating 的 top-2 成本差。
    #[test]
    fn test_results_with_gap_matches_top_two_paths() {
        let decoder = test_decoder();
        let ctx = JaContext::default();
        let (results, gap) = decoder.results_with_gap(&units("きょう"), &ctx, 5);
        assert_eq!(gap, Some(1_000), "今日 1000、京 2000");
        assert_eq!(results.len(), 3, "きょう 有三個不同詞面");
        assert_eq!(results[0].surface(), "今日");
        let (_, no_backup) = decoder.results_with_gap(&units("を"), &ctx, 5);
        assert_eq!(no_backup, None, "只有一條路徑時視為沒有備案");
    }

    /// 沒有詞段時平均值是 1，不是 0；門檻才不會把空結果當成「很多候選」。
    #[test]
    fn test_mean_candidates_without_segments_is_one() {
        let empty = JaResult {
            clauses: Vec::new(),
            cost: 0.0,
            score: 0.0,
        };
        assert_eq!(mean_candidates(&empty, test_source().as_ref()), 1.0);
    }

    const ANTHY_SAMPLE: &str = "\
|あした|とどくらしい| |明日|届くらしい|
|あじを|しめる| |味を|しめる|
|みせに|いかないので| |店に|行かないので|
|めが|はなせません| |目が|離せません|
|みにくい|あひるの|こを|よむ| |醜い|アヒルの|子を|読む|
|わたしに|しあわせが|やってくるのでしょうか| |私に|幸せが|やってくるのでしょうか|
|もんだいが|ないか|かくにんしていただけないでしょうか| |問題が|無いか|確認していただけないでしょうか|
";

    /// 解析 Go 的 corpus 樣本格式：`|讀音| |詞面|`。
    fn corpus() -> Vec<(Vec<char>, Vec<String>)> {
        let mut out = Vec::new();
        for line in ANTHY_SAMPLE.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut blocks = line.split("| |");
            let read_block = blocks.next().expect("讀音區塊");
            let surface_block = blocks.next().expect("詞面區塊");
            assert!(blocks.next().is_none());
            let read_segments = split_segments(read_block);
            let surface_segments = split_segments(surface_block);
            assert_eq!(read_segments.len(), surface_segments.len());
            let reading: Vec<char> = read_segments.concat().chars().collect();
            out.push((reading, surface_segments));
        }
        out
    }

    fn split_segments(block: &str) -> Vec<String> {
        let block = block.trim();
        let block = block.strip_prefix('|').unwrap_or(block);
        let block = block.strip_suffix('|').unwrap_or(block);
        if block.is_empty() {
            return Vec::new();
        }
        block
            .split('|')
            .map(|part| part.trim().to_string())
            .collect()
    }

    fn convert_surface(dec: &JaDecoder, reading: &str) -> String {
        dec.convert(reading, &JaContext::default())
            .unwrap_or_else(|| panic!("{reading} 沒有轉換結果"))
            .surface
    }

    #[test]
    fn test_decoder_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<JaDecoder>();
        assert_send_sync::<Arc<JaDecoder>>();
    }

    #[test]
    fn test_anthy_corpus_samples() {
        let dec = test_decoder();
        let cases = corpus();
        assert!(cases.len() >= 5);
        for (reading, want_segments) in cases {
            let want_surface: String = want_segments.concat();
            let result = dec
                .results(&reading, &JaContext::default(), 1)
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{want_surface}: 沒有結果"));
            assert_eq!(result.surface(), want_surface);
            assert_eq!(surfaces(&result), want_segments);
            for (i, clause) in result.clauses.iter().enumerate() {
                assert!(
                    !clause.segments.is_empty(),
                    "{want_surface} 第 {i} 文節沒有 segments"
                );
                assert!(
                    !clause.reading.is_empty(),
                    "{want_surface} 第 {i} 文節沒有讀音"
                );
            }
        }
    }

    #[test]
    fn test_anthy_corpus_boundaries_reproducible() {
        let dec = test_decoder();
        let cases = corpus();
        for (reading, want_segments) in cases {
            let want_surface: String = want_segments.concat();
            let first = dec
                .results(&reading, &JaContext::default(), 1)
                .into_iter()
                .next()
                .expect("第一次轉換");
            for i in 0..5 {
                let next = dec
                    .results(&reading, &JaContext::default(), 1)
                    .into_iter()
                    .next()
                    .expect("重複轉換");
                assert_eq!(
                    surfaces(&first),
                    surfaces(&next),
                    "{want_surface} 第 {i} 次文節邊界不同"
                );
            }
        }
    }

    #[test]
    fn test_variable_length_reading() {
        let dec = test_decoder();
        let result = dec
            .results(&units("あした"), &JaContext::default(), 1)
            .into_iter()
            .next()
            .expect("あした");
        assert_eq!(result.surface(), "明日");
        assert_eq!(result.clauses[0].reading, "あした");
        assert_eq!(result.clauses[0].segments.len(), 1);
    }

    #[test]
    fn test_builder_variable_length_lattice() {
        let source = test_source();
        let builder = JaBuilder {
            source: Some(source.as_ref()),
            ..JaBuilder::default()
        };
        let lat = builder.build(&units("あした"));
        let nodes = lat.nodes(0);
        let mut ends: Vec<usize> = nodes.iter().map(|n| n.end).collect();
        ends.sort_unstable();
        assert!(ends.contains(&3), "lattice 沒有可変長讀音：{ends:?}");
        let end3 = nodes.iter().find(|n| n.end == 3).expect("end 3 的詞弧");
        assert_eq!(end3.entry.surface.as_ref(), "明日");
        let end1 = nodes.iter().find(|n| n.end == 1).expect("end 1 的詞弧");
        assert!(end1.unknown, "單字かな fallback 標記錯誤");
        assert!(lat.nodes(3).is_empty(), "序列尾端不應有詞弧");
        assert!(lat.nodes(usize::MAX).is_empty());
    }

    #[test]
    fn test_nbest_and_candidates() {
        let dec = test_decoder();
        let results = dec.results(&units("はし"), &JaContext::default(), 3);
        assert_eq!(results.len(), 3);
        let want = ["橋", "箸", "端"];
        for result in &results {
            assert!(want.contains(&result.surface().as_str()), "{result:?}");
        }
        for pair in results.windows(2) {
            assert!(pair[0].score >= pair[1].score, "NBest 未依分數排序");
        }

        let cands = dec.candidates(&units("きょう"), JaSpan::new(0, 3), &JaContext::default());
        assert!(cands.len() >= 2, "{cands:?}");
        assert_eq!(cands[0].surface, "今日");
        assert_eq!(cands[0].reading, "きょう");
        assert_eq!(cands[0].source, JaCandidateSource::Convert);

        let seq = units("あしたをよむ");
        let cands = dec.candidates(&seq, JaSpan::new(0, 3), &JaContext::default());
        assert!(!cands.is_empty());
        assert_eq!(cands[0].surface, "明日");
    }

    #[test]
    fn test_candidates_reject_bad_span() {
        let dec = test_decoder();
        let seq = units("あした");
        for span in [
            JaSpan::new(usize::MAX, 1),
            JaSpan::new(0, 0),
            JaSpan::new(2, 2),
            JaSpan::new(4, 1),
        ] {
            assert!(
                dec.candidates(&seq, span, &JaContext::default()).is_empty(),
                "span {span:?} 應被拒絕"
            );
        }
    }

    #[test]
    fn test_prefixes() {
        let dec = test_decoder();
        let cands = dec.prefixes(&units("あし"));
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].surface, "明日");
        assert_eq!(cands[0].source, JaCandidateSource::Predict);
        assert_eq!(cands[0].reading, "あした");

        let predicted = dec.prefixes(&units("は"));
        assert_eq!(predicted.len(), 4, "{predicted:?}");
        let surfaces: HashSet<&str> = predicted.iter().map(|c| c.surface.as_str()).collect();
        for want in ["橋", "箸", "端"] {
            assert!(surfaces.contains(want), "缺少 {want}");
        }

        assert!(dec.prefixes(&units("はし")).is_empty());
        assert!(dec.prefixes(&units("きょう")).is_empty());
        assert!(dec.prefixes(&[]).is_empty());
    }

    #[test]
    fn test_unknown_fallback() {
        let dec = JaDecoder::new(Arc::new(TestSource::new(Vec::new())));
        let result = dec
            .results(&units("ぬこ"), &JaContext::default(), 1)
            .into_iter()
            .next()
            .expect("未知詞");
        assert_eq!(result.surface(), "ぬこ");
        assert_eq!(surfaces(&result), ["ぬ", "こ"]);

        assert!(dec.convert("", &JaContext::default()).is_none());
        assert!(dec.nbest("", &JaContext::default(), 3).is_empty());
        assert!(dec.results(&[], &JaContext::default(), 3).is_empty());
    }

    /// 有 ID 但沒有設定矩陣時退回 POS 成本，不 panic。
    #[test]
    fn test_context_ids_without_matrix_fall_back_to_pos() {
        let source = Arc::new(TestSource::new(vec![
            with_context(entry("A", "あ", 1, "noun"), 1, 1),
            with_context(entry("B", "あ", 2, "noun"), 2, 2),
        ]));
        let mut pos = SingleColumnCost::new();
        pos.set(JaPosClass::Noun, JaPosClass::Eos, 0);
        pos.set(JaPosClass::Bos, JaPosClass::Noun, 0);
        let dec = JaDecoder::new(source).with_connection(Arc::new(pos));
        assert_eq!(convert_surface(&dec, "あ"), "A");
    }

    #[test]
    fn test_real_v2_pack_exposes_context_matrix() {
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let conn = crate::test_support::ja_lexicon()
            .expect("開啟真實 pack")
            .connection_cost();
        assert_eq!(conn.context_count(), 2_672);
        assert!(conn.has_matrix());
        assert!(conn.cost(0, 0).is_some());
        assert!(conn.cost(1, 0).is_some());
        assert_eq!(conn.cost(2_672, 0), None);
        assert_eq!(conn.cost(u16::MAX, u16::MAX), None);
    }

    #[test]
    fn test_real_mozc_pack_watashiwa_cost_breakdown() {
        // 這一題的成本由 Mozc 的 context 連接矩陣決定：私(1902) 接 羽(1949)
        // 的連接成本 966，接 わ(431) 是 5556。詞成本差距 4346 抵不過連接成本
        // 差距 4590，所以 私羽 勝出 244。
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let dec = crate::test_support::ja_decoder_copy().expect("開啟真實 pack");
        let results = dec.results(&units("わたしわ"), &JaContext::default(), 2);
        assert_eq!(results[0].surface(), "私羽");
        assert_eq!(results[0].conversion().cost, 9_068);
        assert_eq!(results[1].surface(), "私わ");
        assert_eq!(results[1].conversion().cost, 9_312);
    }

    #[test]
    fn test_particle_rewrite_reading_alternation() {
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let plain = crate::test_support::ja_decoder_copy().unwrap();
        let rewritten = crate::test_support::ja_decoder_copy()
            .unwrap()
            .with_particle_rewrite(true);

        for (reading, want) in [
            // わ→は：助詞，以及整詞讀音本來就是「は」的詞。
            ("わたしわ", "私は"),
            ("こんにちわ", "こんにちは"),
            ("あるいわ", "あるいは"),
            // え→へ、お→を：格助詞。
            ("ほんおよむ", "本を読む"),
            ("みずおのむ", "水を飲む"),
            ("にほんえいく", "日本へ行く"),
            ("がっこうえいく", "学校へ行く"),
        ] {
            assert_eq!(
                convert_surface(&rewritten, reading),
                want,
                "助詞改寫開啟：{reading}"
            );
        }

        // 關閉時保留原本的統計結果，證明差異來自交替假設。
        assert_eq!(convert_surface(&plain, "わたしわ"), "私羽");
        assert_eq!(convert_surface(&plain, "ほんおよむ"), "本お読む");
        assert_eq!(convert_surface(&plain, "にほんえいく"), "日本栄区");

        // 一般詞不受影響：えき 不能變成 へき（壁），おちゃ 不能變成 をちゃ。
        assert_eq!(convert_surface(&rewritten, "えき"), "駅");
        assert_eq!(convert_surface(&rewritten, "おちゃ"), "お茶");
    }

    #[test]
    fn test_particle_rewrite_keeps_existing_wa_words() {
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let plain = crate::test_support::ja_decoder_copy().unwrap();
        let rewritten = crate::test_support::ja_decoder_copy()
            .unwrap()
            .with_particle_rewrite(true);

        // 這些詞本來就以「わ」表記，交替假設不得蓋掉詞典結果。
        for reading in ["すなわち", "いわば"] {
            let before = convert_surface(&plain, reading);
            let after = convert_surface(&rewritten, reading);
            assert_eq!(after, before, "{reading} 不該被改寫");
            assert_eq!(after, reading);
        }
    }

    #[test]
    fn test_connection_cost_changes_best_path() {
        let source = Arc::new(TestSource::plain(vec![
            entry("雨", "あめ", 1_000, "noun"),
            entry("飴", "あめ", 1_000, "adverb"),
        ]));
        let mut conn = SingleColumnCost::new();
        conn.set(JaPosClass::Noun, JaPosClass::Eos, 0);
        conn.set(JaPosClass::Adverb, JaPosClass::Eos, 10);
        let dec = JaDecoder::new(source).with_connection(Arc::new(conn));
        assert_eq!(convert_surface(&dec, "あめ"), "雨");
    }

    #[test]
    fn test_segmenter_clauses() {
        let conn = SingleColumnCost::new();
        let nodes = vec![
            JaNode::new(0, 2, entry("今日", "きょう", 1_000, "noun")),
            JaNode::new(2, 3, entry("は", "は", 1_000, "particle")),
            JaNode::new(3, 5, entry("いい", "いい", 1_000, "adjective")),
            JaNode::new(5, 8, entry("天気", "てんき", 1_000, "noun")),
            JaNode::new(8, 10, entry("です", "です", 1_000, "auxiliary")),
        ];
        let got: Vec<String> = clauses(&nodes, &conn, JaSegmenter::default())
            .into_iter()
            .map(|c| c.surface)
            .collect();
        assert_eq!(got, ["今日は", "いい", "天気です"]);

        let compound = vec![
            JaNode::new(0, 3, entry("日本", "にほん", 1_000, "noun")),
            JaNode::new(3, 4, entry("語", "ご", 1_000, "noun")),
        ];
        let mut conn2 = SingleColumnCost::new();
        conn2.set(JaPosClass::Noun, JaPosClass::Noun, 0);
        let merged = clauses(&compound, &conn2, JaSegmenter::new(500));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].surface, "日本語");
        assert_eq!(clauses(&compound, &conn2, JaSegmenter::default()).len(), 2);

        let prefixed = vec![
            JaNode::new(0, 1, entry("お", "お", 1_000, "prefix")),
            JaNode::new(1, 3, entry("茶", "ちゃ", 1_000, "noun")),
            JaNode::new(3, 4, entry("を", "を", 1_000, "particle")),
        ];
        let got = clauses(&prefixed, &conn2, JaSegmenter::default());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].surface, "お茶を");
    }

    #[test]
    fn test_32_kana_p95() {
        let dec = test_decoder();
        let reading = format!("{}ねこねこね", "あじをしめるみせに".repeat(3));
        let seq = units(&reading);
        assert_eq!(seq.len(), 32);
        const RUNS: usize = 200;
        let mut durations = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            assert!(dec.convert(&reading, &JaContext::default()).is_some());
            durations.push(started.elapsed());
        }
        durations.sort_unstable();
        let p95 = durations[RUNS * 95 / 100];
        assert!(
            p95 < std::time::Duration::from_millis(30),
            "32 かな P95 = {p95:?}"
        );
    }

    fn script_source() -> Arc<TestSource> {
        Arc::new(TestSource::plain(vec![
            entry("私", "わたし", 7_159, "other"),
            entry("ワタ", "わた", 7_194, "noun"),
            entry("私話", "しわ", 5_468, "noun"),
            entry("わ", "わ", 11_128, "particle"),
            entry("です", "です", 8_222, "auxiliary"),
            entry("デス", "です", 2_984, "noun"),
            entry("メール", "めーる", -252, "noun"),
            entry("めーる", "めーる", 7_769, "noun"),
        ]))
    }

    #[test]
    fn test_prefer_hiragana_keeps_plain_surfaces() {
        let source = script_source();
        let plain = JaDecoder::new(source.clone());
        assert_eq!(convert_surface(&plain, "わたしわ"), "ワタ私話");
        assert_eq!(convert_surface(&plain, "です"), "デス");

        let preferred = JaDecoder::new(source).with_prefer_hiragana(true);
        assert_eq!(convert_surface(&preferred, "わたしわ"), "私わ");
        assert_eq!(convert_surface(&preferred, "です"), "です");
    }

    #[test]
    fn test_prefer_hiragana_keeps_katakana_loanwords() {
        let dec = JaDecoder::new(script_source()).with_prefer_hiragana(true);
        assert_eq!(convert_surface(&dec, "めーる"), "メール");
    }

    /// 測試用 context 矩陣，角色等同 Go 的 `lexicon.NewContextMatrix`。
    struct TestContextCost {
        cells: HashMap<(u16, u16), i32>,
        fallback: i32,
    }

    impl TestContextCost {
        fn new(fallback: i32) -> Self {
            Self {
                cells: HashMap::new(),
                fallback,
            }
        }

        fn set(&mut self, left: u16, right: u16, cost: i32) {
            self.cells.insert((left, right), cost);
        }
    }

    impl JaContextCost for TestContextCost {
        fn cost(&self, left: u16, right: u16) -> i32 {
            self.cells
                .get(&(left, right))
                .copied()
                .unwrap_or(self.fallback)
        }
    }

    #[test]
    fn test_context_matrix_changes_path() {
        let source = Arc::new(TestSource::new(vec![
            with_context(entry("A", "あ", 1_000, "noun"), 1, 1),
            with_context(entry("B", "あ", 2_000, "noun"), 2, 2),
        ]));
        let mut pos = SingleColumnCost::new();
        pos.set(JaPosClass::Bos, JaPosClass::Noun, 0);
        pos.set(JaPosClass::Noun, JaPosClass::Eos, 0);

        let plain = JaDecoder::new(source.clone()).with_connection(Arc::new(pos.clone()));
        assert_eq!(convert_surface(&plain, "あ"), "A");

        let mut ctx = TestContextCost::new(1_000);
        ctx.set(0, 1, 2_000);
        ctx.set(0, 2, 0);
        ctx.set(1, 0, 0);
        ctx.set(2, 0, 0);
        let with_context = JaDecoder::new(source)
            .with_connection(Arc::new(pos))
            .with_context_cost(Arc::new(ctx));
        assert_eq!(convert_surface(&with_context, "あ"), "B");
    }

    // 只用出貨的 mozc pack：public-core 不在資料包內，測試不能依賴它。
    // 走生產路徑的 context matrix，不用 ja-src 的單欄成本表。
    fn real_decoder() -> Option<JaDecoder> {
        crate::test_support::ja_decoder_copy()
    }

    #[test]
    fn test_real_pack_converts_common_sentences() {
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let dec = real_decoder().expect("開啟真實 pack");
        assert_eq!(convert_surface(&dec, "きょう"), "今日");
        assert_eq!(convert_surface(&dec, "がっこう"), "学校");
        assert!(convert_surface(&dec, "にほんご").starts_with("日本語"));
    }

    #[test]
    fn test_real_pack_candidates_carry_pos() {
        let _path = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let dec = real_decoder().expect("開啟真實 pack");
        let results = dec.results(&units("きょう"), &JaContext::default(), 1);
        let id = results[0].pos_id().expect("今日 要有 POS id");
        assert_eq!(id, 34, "mozc pack 的 今日 pos id");
        assert_eq!(
            dec.pos_name(id),
            Some("名詞,副詞可能,*,*"),
            "POS id 要能查回 pack 的名稱"
        );

        let results = dec.results(&units("たべる"), &JaContext::default(), 1);
        let id = results[0].pos_id().expect("食べる 要有 POS id");
        assert_eq!(dec.pos_name(id), Some("動詞,自立,*,*"));
    }

    #[test]
    fn test_real_pack_modern_500_first_20() {
        let _pack = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
        let corpus_path = ht_testdata::require_data!("ht-testdata/ja/modern_500.json");
        let dec = real_decoder().expect("開啟真實 pack");
        let raw = std::fs::read_to_string(&corpus_path).expect("讀取題庫");
        let data: serde_json::Value = serde_json::from_str(&raw).expect("解析題庫");
        let items = data["items"].as_array().expect("items");
        assert!(items.len() >= 20);
        for item in items.iter().take(20) {
            let reading = item["reading"].as_str().expect("reading");
            let reading_units = reading.chars().count();
            let conversion = dec
                .convert(reading, &JaContext::default())
                .unwrap_or_else(|| panic!("{reading} 沒有結果"));
            assert!(!conversion.surface.is_empty(), "{reading} 轉出空字串");
            let surface_units = conversion.surface.chars().count();
            assert!(
                surface_units >= 1 && surface_units <= reading_units * 2,
                "{reading} 轉出長度 {surface_units} 不合理"
            );
            assert!(!conversion.segments.is_empty(), "{reading} 沒有詞邊界");
            let mut cursor = 0usize;
            for segment in &conversion.segments {
                assert_eq!(segment.start, cursor);
                cursor = segment.end;
            }
            assert_eq!(cursor, conversion.surface.len());
        }
    }

    #[test]
    fn long_reading_viterbi_state_is_bounded() {
        // ST-9 量測：600 單位長輸入，狀態數線性有界、結果完整。
        let dec = test_decoder();
        let reading = units(&"わたし".repeat(200));
        assert_eq!(reading.len(), 600);
        let started = std::time::Instant::now();
        let (hyps, finals, _lat) = dec.search(&reading, 16);
        let elapsed = started.elapsed();
        eprintln!(
            "ST-9 ja viterbi 600 units: hyps={} finals={} elapsed={elapsed:?}",
            hyps.len(),
            finals.len()
        );
        assert!(!finals.is_empty());
        // 每位置節點有限、k cap 4：hyps 不得隨 n^2 爆炸（寬鬆線性界）。
        assert!(hyps.len() < 600 * 64, "hyps={}", hyps.len());
        assert!(hyps.iter().all(|h| h.key.chars().count() <= 128));
        let results = dec.results(&reading, &JaContext::default(), 1);
        assert_eq!(results[0].surface(), "私".repeat(200));
    }
}
