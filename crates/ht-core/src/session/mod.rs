//! 輸入工作階段：把注音／羅馬字輸入、分段、路由與轉換串成一次完整輸入。
//!
//! [`Session`] 是外殼唯一需要持有的狀態。每次 [`Session::press`] 都回傳完整
//! [`Snapshot`]，外殼不必自己組字；[`Session::commit`] 取走目前結果。
//!
//! 三條路徑共用同一個介面：
//! - 注音：`zh::input::ZhInput` 累積音節，`decode::Decoder` 在詞格上解碼。
//! - 日文：`ja::input::RomajiInput` 累積かな，`ja::decode::JaDecoder` 轉換。
//! - 英文與混合：混合模式由 `mixed::AsciiInput` 推斷英數按鍵，其餘交給
//!   `mixed::Router` 逐段路由。
//!
//! 沒有詞典時注音與日文仍可運作：詞格只有未知詞邊，輸出等於讀音本身，
//! 方便在沒有資料的環境跑協定與薄層行為測試。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

mod backends;
pub(crate) mod cand_pool;
pub(crate) mod candidate_set;
mod command;
mod composition;
mod composition_model;
mod core;
mod epoch;
mod input_style;
mod key_policy;
pub mod misc;
mod mixed;
pub mod neural;
pub(crate) mod segments;
pub mod symbols;
pub(crate) mod units;
mod zh_settle;

pub use cand_pool::{candidate_parallel_stats, CandidateParallelStats};
pub use input_style::{
    full_width_idle_keys, halfwidth_shift_keys, idle_keys, warn_space_selects_ignored,
    zhuyin_key_action, InputStyle, KeyAction,
};
pub use neural::{
    ContextChars, NeuralConfig, NeuralDecision, NeuralEngine, NeuralError, NeuralInput,
    NeuralModel, NeuralRequest, NeuralRuntime, NeuralStatsSnapshot, RejectReason, Validation,
    DEFAULT_GAP_THRESHOLD, DEFAULT_LEFT_CONTEXT_CHARS, DEFAULT_MIN_MEAN_CANDIDATES,
    DEFAULT_RIGHT_CONTEXT_CHARS, DEFAULT_TIMEOUT_MS, QUALITY_GAP_THRESHOLD,
};
pub use segments::tone_mark_keys;
pub use units::{DisplayUnit, DisplayUnitMeta};
pub use zh_settle::{
    redecode_full, SettleRequest, SettleResult, ZhSettleConfig, ZhSettleStats, SETTLE_BUDGET,
    SETTLE_CAP_MAX, SETTLE_CAP_MIN, SETTLE_CAP_START,
};

use self::zh_settle::ZhSettle;
use key_policy::KeyOutcome;

use crate::candidate::{Candidate, CandidateSource, LearningHint};
use crate::composition::Composition;
use crate::decode::{Decoder, Hypothesis, Locks};
use crate::emoji::{self, Stat};
use crate::engine::{
    AsciiEngine, EngineRegistry, InputContext, Interest, JaEngine, LaneView, LanguageId,
    PrefixEffect, Route, ZhEngine,
};
use crate::ja::decode::{JaClause, JaContext, JaDecoder, JaResult};
use crate::ja::input::RomajiInput;
use crate::ja::live::{self, Controller as LiveController, Plan as LivePlan};
use crate::ja::personal as ja_personal;
use crate::key::{Key, KeyCode};
use crate::lang::{Lang, Mode};
use crate::lattice::{InMemoryLexicon, Lattice};
use crate::learn::writer::{self, LearnOp};
use crate::learn::LearningEngine;
use crate::mixed::{default_english, space_text, English, Spacing};
use crate::output::{rune_offset, utf16_offset, MenuKind, MenuState, Snapshot};
use crate::personal::PersonalStore;
use crate::punct::{self, Edit};
use crate::reading::Unit;
use crate::score::ScoreContext;
use crate::segment::{Script, Segment};
use crate::zh::han::is_han;
use crate::zh::input::ZhInput;
use crate::zh::syllable::Syllable;
use mixed::AsciiInput;

/// 沒有 Shift 的大寫字母：舊外殼把 Caps Lock 的字母直接送成 `A` 而
/// `shift=false`。這種編碼沒有 caps 旗標，仍當字面；帶 `caps` 旗標的按鍵
/// 不套這條，交由一般路由處理。
fn capital_letter_literal(key: &Key) -> Option<char> {
    if key.shift || key.caps {
        return None;
    }
    let KeyCode::Char(code) = key.code else {
        return None;
    };
    let ch = key.text.unwrap_or(code);
    ch.is_ascii_uppercase().then_some(ch)
}

/// 這個 crate 的語意版本，供協定握手與診斷使用。
pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 預設候選數：200。
///
/// 數值不是版面推導，而是量測結果：k=200 相對 40 的單鍵成本最多 +0.11 ms
/// （`ㄧˋ` 0.766→0.880 ms），最差單鍵總成本約 0.93 ms，遠低於 16.7 ms 的
/// 影格預算；k=500 只多出 40–130 個極罕用候選，不值得。量測與方法見
/// `docs/port/candidate-unify.md`。
///
/// 上限只決定「最多保留幾項」，不改變候選排序：解碼器照原本分數輸出，截斷
/// 發生在尾端。直向一頁 10 項、四欄一頁 40 項，分頁由版面另外決定。
pub const DEFAULT_MAX_CANDIDATES: usize = 200;

/// 直向版面的頁面大小（十列一頁）。
///
/// 由 [`crate::output::CANDIDATE_PAGE_SIZE`] 轉出，避免 `session` 內外各留
/// 一份常數。四欄展開後一頁是 `列數 × 欄數`，要用
/// [`Session::page_size`]／[`crate::candidate_layout::CandidateLayout`] 取得，
/// 不是這個常數。
pub use crate::output::CANDIDATE_PAGE_SIZE as PAGE_SIZE;

/// 模糊音最多展開幾種讀音組合。
pub(super) const FUZZY_COMBINATIONS: usize = 16;

/// 讀音容錯（模糊音／變調／輕聲）合計最多展開的變體數。
pub(crate) const NEAR_COMBINATIONS: usize = FUZZY_COMBINATIONS;

/// 三聲變調回推的扣分，單位是 log10，對照 BopoMola `tone3::DELTA_TONE3`。
pub(crate) const TONE3_DELTA_LOG10: f64 = 3.0;

/// 輕聲回推的扣分，單位是 log10，對照 BopoMola `tone3::DELTA_NEUTRAL`。
pub(crate) const NEUTRAL_DELTA_LOG10: f64 = 4.0;

/// 預設開啟的模糊音配對：ㄗ／ㄓ、ㄘ／ㄔ、ㄙ／ㄕ、ㄣ／ㄥ。
pub const DEFAULT_FUZZY_PAIRS: [(char, char); 4] =
    [('ㄗ', 'ㄓ'), ('ㄘ', 'ㄔ'), ('ㄙ', 'ㄕ'), ('ㄣ', 'ㄥ')];

/// 累積幾次學習事件後清理一次個人資料。
pub(super) const LEARN_PRUNE_INTERVAL: usize = 64;

/// 左文保留的字元上限，對齊前身 `MaxLeftContextUnits`。
pub(super) const MAX_LEFT_CONTEXT_UNITS: usize = 128;

/// 建立 [`Session`] 所需的設定。
///
/// 資料來源以值持有：注音詞典是小型記憶體詞典，日文解碼器用 [`Arc`] 共用。
/// 沒有給詞典時，該語言仍可組字，只是轉換結果等於讀音。
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// 主要輸入模式。
    pub mode: Mode,
    /// 混合模式但只走羅馬字：原本的手動日文入口，現在不再切換輸入模式。
    pub ja_only: bool,
    /// 一次轉換保留幾個候選。
    pub max_candidates: usize,
    /// 注音詞典；`None` 時注音只做原樣輸出。
    pub zh_lexicon: Option<Arc<InMemoryLexicon>>,
    /// 注音成本設定；`None` 用 [`ScoreContext::default`]。
    pub zh_ctx: Option<ScoreContext>,
    /// 注音 bigram 語言模型（`lm.bin`）；`None` 或沒有 bigram 時只用 unigram。
    pub zh_lm: Option<Arc<crate::score::ZhLm>>,
    /// 英文詞表；`None` 時使用行程共用的 [`crate::mixed::default_english`]。
    ///
    /// 引擎從自己的資料根目錄載入 `english/` 後放進來，安裝版因此不必依賴
    /// `HT_IMEDATA` 或 `HT_ENGLISH_PACK`。`ht-cli` 仍可直接用全域詞表。
    pub english: Option<Arc<English>>,
    /// 日文解碼器；`None` 時日文只做原樣輸出。
    pub ja: Option<Arc<JaDecoder>>,
    /// 日文神經轉換（Jinen）設定；預設開啟，但沒有注入模型時完全不呼叫。
    ///
    /// 統計結果永遠先算好；只有成本差小於
    /// [`NeuralConfig::gap_threshold`] 且平均候選數大於
    /// [`NeuralConfig::min_mean_candidates`] 時才問模型，通過五條驗證才替換。
    /// `--neural off` 把 [`NeuralConfig::enabled`] 設成 `false`，回到舊路徑。
    pub ja_neural: NeuralConfig,
    /// 日文逐字変換設定；預設關閉，關閉時日文走一般変換流程。
    pub ja_live: live::Config,
    /// 打錯注音時擋聲調：沒有字的讀音按聲調時不收，留在暫存等使用者改。
    ///
    /// 對照上游 `ZhuyinErrorHint`。預設關閉，讓沒有詞典的情境仍能原樣留下
    /// 注音；由外殼依設定開啟。
    pub zhuyin_error_hint: bool,
    /// Ctrl 標點：`Ctrl+,` 輸出全形逗號。
    pub ctrl_punct: bool,
    /// 模糊音配對；每一項是兩個可互換的注音符號。預設四組全開。
    pub fuzzy_pairs: Vec<(char, char)>,
    /// 神經重排的固定替身設定。
    pub rerank: Option<RerankOptions>,
    /// 提交前補標點：在最後一個漢字前插入這個字元。
    pub punct_mark: Option<char>,
    /// 送出時在漢字與 ASCII 英文字母之間補半形空格。
    pub cjk_latin_space: bool,
    /// 繁體轉簡體的轉換器；`None` 時原樣送出。
    pub simplified: Option<Arc<crate::zhconv::Converter>>,
    /// 個人化學習資料；預設為空。搭配 [`SessionConfig::learning`] 生效。
    pub personal: PersonalStore,
    /// 個人化學習是否啟用；預設啟用，關閉時只讀不寫。
    pub learning: bool,
    /// 最短觸發長度：讀音短於這個字元數時，只記錄證據，不改變候選排序。
    ///
    /// 對照 Mozkey 的 feedback 最短自動套用長度（7 字元），預設
    /// [`crate::personal::MIN_TRIGGER_LEN`]。被動接受的提交受這個門檻限制；
    /// 明確手選是使用者意圖，不受限制。注音的 `eval zh-golden` 學習案例都是
    /// 手選，因此門檻不影響驗收。
    pub min_trigger_len: usize,
    /// 文件層文脈是否可用；預設開啟。
    ///
    /// 目前只影響 [`Session::document_left`] 與 [`Session::committed_tail`]
    /// 的查詢；解碼評分尚未混入文件前文。
    pub document_context: bool,
    /// 輸入風格與鍵位；預設零規則，沿用既有鍵位。
    pub style: InputStyle,
    /// 日文片段假名切換鍵；預設 F7。
    pub ja_toggle_key: KeyCode,
    /// 注音 settle 整句重解設定；預設啟用。
    ///
    /// `HT_SETTLE_REDECODE=off` 或 [`ZhSettleConfig::enabled`] = false 關閉；
    /// 關閉時行為與沒有這套機制逐位元相同。
    pub zh_settle: ZhSettleConfig,
    /// 注音選字（zh-select）前文：送已 commit 左文尾端幾個字；`0` 表示不送
    /// （現況）。不含目前尚未送出的組字。
    pub select_context_chars: usize,
    /// 注音選字只重排前幾名候選；`0` 表示全部（現況）。
    pub select_gate_top: usize,
}

/// 固定替身重排設定。
///
/// 只啟用重排路徑，不是模型本身：候選字包含 [`RerankOptions::prefer`] 任一項
/// 時，成本扣掉 `weight * prefer_score` 換算後的毫成本。
#[derive(Debug, Clone, PartialEq)]
pub struct RerankOptions {
    /// 重排權重。
    pub weight: f64,
    /// 偏好的候選字串。
    pub prefer: Vec<String>,
    /// 偏好候選的原始分數；0 代表 10。
    pub prefer_score: f64,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Mixed,
            ja_only: false,
            max_candidates: DEFAULT_MAX_CANDIDATES,
            zh_lexicon: None,
            zh_ctx: None,
            zh_lm: None,
            english: None,
            ja: None,
            ja_neural: NeuralConfig::default(),
            ja_live: live::Config::default(),
            zhuyin_error_hint: false,
            ctrl_punct: false,
            fuzzy_pairs: DEFAULT_FUZZY_PAIRS.to_vec(),
            rerank: None,
            punct_mark: None,
            cjk_latin_space: false,
            simplified: None,
            personal: PersonalStore::new(),
            learning: true,
            min_trigger_len: crate::personal::MIN_TRIGGER_LEN,
            document_context: true,
            style: InputStyle::default(),
            ja_toggle_key: KeyCode::F(7),
            zh_settle: ZhSettleConfig::default(),
            select_context_chars: 0,
            select_gate_top: 0,
        }
    }
}

impl SessionConfig {
    /// 用指定模式建立預設設定。
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }
}

/// 開啟中的候選選單。
#[derive(Debug, Clone, Copy)]
pub(super) struct Menu {
    /// 選單種類。
    pub(super) kind: MenuKind,
    /// 目前分頁序號。
    pub(super) tab: usize,
}

/// 正在編輯的片段視窗。
///
/// `start`、`len` 都是音節索引；候選清單只解碼這一段，選字也只鎖定這一段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditWindow {
    /// 視窗起點（音節索引）。
    pub(crate) start: usize,
    /// 視窗長度（音節數）。
    pub(crate) len: usize,
}

/// 使用者固定成字面的按鍵範圍（相對 `AsciiInput::typed`）。
///
/// `reading` 是這段字面原本的注音讀音。選了かな分解（`じ3`）後，按鍵流只剩
/// かな，無法再用按鍵反推讀音；記下來，重開候選窗才能還原整個音節。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LiteralSpan {
    /// 按鍵流起點（位元組）。
    pub(super) start: usize,
    /// 按鍵流終點（位元組，不含）。
    pub(super) end: usize,
    /// 原本的注音讀音；英文／符號等非注音字面為 `None`。
    pub(super) reading: Option<String>,
    /// 這段字面在按鍵流的原始 keys；顯示被換成非 ASCII 時仍要保留。
    pub(super) keys: Option<String>,
}

impl LiteralSpan {
    /// 不含讀音的字面範圍。
    pub(super) fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            reading: None,
            keys: None,
        }
    }

    /// 附上原本注音讀音的字面範圍。
    pub(super) fn with_reading(start: usize, end: usize, reading: impl Into<String>) -> Self {
        Self {
            start,
            end,
            reading: Some(reading.into()),
            keys: None,
        }
    }

    /// 附上這段字面的原始按鍵。
    pub(super) fn with_keys(mut self, keys: impl Into<String>) -> Self {
        self.keys = Some(keys.into());
        self
    }
}

/// 混打 handoff 保留的注音手選片段。
///
/// 注音 lane 的手選由 [`Composition`](crate::composition::Composition) 的
/// `User` 標記表示；交回混打管線時按鍵流改成原始注音鍵，解碼器會重新猜字。
/// 這裡把「使用者在 lane 裡選定的字面」和它在 `AsciiInput::typed` 的位元組
/// 範圍一起帶過去，讓顯示與學習都以實際選字為準，不再重新解碼。
///
/// `keys` 是原本的注音按鍵（例如 `su3`），重建前用它確認這段按鍵流沒有被
/// 編輯改掉；對不上就視為失效，寧可回到一般解碼也不套錯字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FixedZhSpan {
    /// 按鍵流起點（位元組，相對 `AsciiInput::typed`）。
    pub(super) start: usize,
    /// 按鍵流終點（位元組，不含）。
    pub(super) end: usize,
    /// 原來的注音按鍵；用來確認按鍵流仍是同一段。
    pub(super) keys: String,
    /// 手選片段的讀音（多音節以空白分隔）。
    pub(super) reading: String,
    /// 手選的顯示字面。
    pub(super) surface: String,
}

impl FixedZhSpan {
    /// 這個範圍是否仍對應目前的按鍵流。
    pub(super) fn matches(&self, typed: &str) -> bool {
        typed.get(self.start..self.end) == Some(self.keys.as_str())
    }

    /// 讀音佔幾個音節。
    pub(super) fn syllables(&self) -> usize {
        self.reading.split_whitespace().count()
    }
}

/// 混打 lane 內手選的注音字面。
///
/// 混打 lane 選漢字時按鍵流仍放選定的字面（切分器不會把前段已完成的
/// 注音鏈連英數尾巴一起退回原始按鍵），所以 `AsciiInput::typed` 上是
/// 「泥」而不是 `su3`。原本的注音按鍵與讀音記在這裡，重建 provenance 時
/// 用實際字面的位元組範圍把 unit 換回 Zh／Han；keys 與 reading 都保留，
/// commit 的 zh 學習才不會只看到字面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PickedZhSpan {
    /// 手選字面在按鍵流裡的起點（位元組）。
    pub(super) start: usize,
    /// 手選字面在按鍵流裡的終點（位元組，不含）。
    pub(super) end: usize,
    /// 手選的顯示字面。
    pub(super) surface: String,
    /// 原來的注音按鍵；例如 `su3`。
    pub(super) keys: String,
    /// 手選片段的讀音（多音節以空白分隔）。
    pub(super) reading: String,
}

impl PickedZhSpan {
    /// 這個範圍是否仍對應目前的按鍵流。
    pub(super) fn matches(&self, typed: &str) -> bool {
        typed.get(self.start..self.end) == Some(self.surface.as_str())
    }
}

/// 候選窗目前鎖定的字元目標。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MixedTarget {
    /// 目標在 `AsciiInput::typed()` 的位元組範圍。
    pub(super) typed: (usize, usize),
    /// 使用者實際按下的原始按鍵（例如 `ji3`）。
    pub(super) raw: String,
    /// 去掉結尾聲調鍵的原始按鍵（例如 `ji`）。
    pub(super) raw_toneless: String,
    /// 被拆掉的聲調鍵（例如 `3`）。
    pub(super) tone_key: Option<char>,
    /// 目標字面的 rune 起點。
    pub(super) rune_start: usize,
    /// 目標字面的 rune 長度。
    pub(super) rune_len: usize,
    /// 注音音節在 `syllables` 的索引；不是注音時為 `None`。
    pub(super) syllable: Option<usize>,
    /// 這個目標的注音讀音（例如 `ㄨㄛˇ`）。
    pub(super) reading: Option<String>,
    /// 這個目標是日文片段；候選要接かな漢字変換。
    pub(super) ja: bool,
    /// 目標是未轉換的注音符號（`ㄨ`、`ㄛ`、`ˇ`）；套用時前段照畫面保留。
    pub(super) zhuyin: bool,
}

/// 注音視窗快取的失效 key。
///
/// 只有讀音與鎖定會改變解碼結果；字面、編輯與未完成注音由
/// [`Session::zh_window_key`] 先排除，不進入這裡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZhWindowKey {
    pub(crate) readings: Vec<String>,
    pub(crate) locks: Locks,
    /// PERF-5：會改變候選清單的設定一起進鍵（舊鍵漏了這三項，設定
    /// 變動時會沿用舊清單）。
    pub(crate) max_candidates: usize,
    pub(crate) fuzzy_pairs: Vec<(char, char)>,
    pub(crate) learning: bool,
    /// 排序資料的世代；學習、忘記或反悔時遞增，讓舊 state 失配但仍保留
    /// 前後已釘住的片段供局部重解。
    pub(crate) rank_epoch: u64,
}

impl ZhWindowKey {
    pub(crate) fn new(
        readings: Vec<String>,
        locks: Locks,
        rank_epoch: u64,
        config: &SessionConfig,
    ) -> Self {
        Self {
            readings,
            locks,
            max_candidates: config.max_candidates,
            fuzzy_pairs: config.fuzzy_pairs.clone(),
            learning: config.learning,
            rank_epoch,
        }
    }
}

/// 上一次注音重建的完整結果，供下一次只重解尾巴視窗。
///
/// `key` 保存上次解碼的讀音與鎖定；`segments` 是整段組字的顯示片段。
/// 視窗外的片段直接沿用，不再送進解碼器。結構性編輯（中間插入／刪除）
/// 讓前後讀音對不上時退回整段解碼。
#[derive(Debug, Clone)]
pub(crate) struct ZhWindowState {
    pub(crate) key: ZhWindowKey,
    pub(crate) segments: Vec<crate::decode::Seg>,
    /// 已完成音節的顯示 unit 數；未完成注音每次重按時另外接上。
    pub(crate) unit_count: usize,
    /// 已完成音節的片段數；未完成注音每次重按時另外接上。
    pub(crate) segment_count: usize,
    /// 最後一次實際送去解碼的音節範圍。
    #[allow(dead_code)] // 只給單元測試檢查視窗大小。
    pub(crate) span: (usize, usize),
    /// 組裝完成、尚未依游標範圍修剪的候選清單。
    ///
    /// 游標移動只讓修剪失效；重新修剪時從這份清單剝前後的字面，不重新解碼。
    /// 與 `key` 同生命週期：讀音、鎖定或排序世代一變就隨新 state 失效。
    pub(crate) full: Vec<Candidate>,
    /// 範圍內各音節的單音節候選快取；索引＝音節，空 Vec＝還沒算。
    ///
    /// 游標在最前時清單要含各音節的單音節候選（你／妳）；同一組讀音只解一次，
    /// 方向鍵往返沿用，不改按鍵手感。
    pub(crate) syllable_cands: Vec<Vec<Candidate>>,
}

/// 每鍵只重解尾巴（或游標附近）幾個音節。
pub(crate) const ZH_WINDOW_SYLLABLES: usize = 4;

/// 視窗左右再多帶幾個已釘住的音節當語言模型上下文。
pub(crate) const ZH_WINDOW_CONTEXT: usize = 2;

/// 一個候選套用後要怎麼改狀態。
///
/// 這是「套用什麼」的唯一資料來源：`choose_candidate` 只找 action、交給
/// [`Session::apply`] 執行、再收尾；`finish_composition` 也用同一份 action
/// 判斷 Enter 要先套用還是直接送出。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct CandidateAction {
    /// 套用的語意種類；不是語言 lane。
    pub(crate) kind: ApplyKind,
    /// 這個動作要交給哪個引擎更新內部狀態；`None` 表示沿用舊路徑。
    ///
    /// P1 的 adapter 還不接管 lane 狀態，所有既有建構子都沿用 `Default`
    /// 的 `None`；P2 接上 `apply()` 後才開始填值。
    pub(crate) engine: Option<LanguageId>,
    /// 候選在目前清單裡的索引；學習與片段套用要用。
    pub(crate) index: usize,
    /// 要取代的原始按鍵範圍；搭配 [`Self::kind`] 決定是 `typed()` 還是
    /// 顯示字元串接的 keys。
    pub(crate) typed_span: Option<(usize, usize)>,
    /// 要取代的顯示範圍（rune 起點與長度）；沒有時為 `None`。
    pub(crate) rune_span: Option<(usize, usize)>,
    /// 這個動作鎖定的顯示字元 target；套用端不再回頭猜 lane 或游標。
    pub(crate) target: Option<MixedTarget>,
    /// 插進按鍵流的字面。
    pub(crate) insert: String,
    /// 候選字自己的讀音按鍵；模糊音等詞面與按鍵不對應時，套用要換成
    /// 這串 ASCII，而不是把字面塞進按鍵流。
    pub(crate) insert_keys: Option<String>,
    /// 插在字面後面、仍屬於原本音節的尾巴（例如 `ji3` 的 `3`）。
    pub(crate) leftover: String,
    /// 插入的是不是會被管線重新解讀的 ASCII 字面。
    pub(crate) force_literal: bool,
    /// 套用後游標要放在哪裡。
    pub(crate) cursor: ChoiceCursor,
    /// 走既有的音節片段選字，不重播按鍵流。
    pub(crate) syllable_edit: Option<EditWindow>,
    /// 直接送出時要從組字移除的 unit 範圍（半開區間）。
    ///
    /// `None` 表示候選涵蓋整段組字；有值時只送出這個範圍、其餘 unit 留在
    /// 組字裡（§7.3 Select 步驟 4）。由建立動作時決定，套用端不再重推。
    pub(crate) unit_span: Option<(usize, usize)>,
    /// 成功套用後要不要記一次學習；只在套用成功後執行，且每次套用只執行一次。
    pub(crate) learn: bool,
    /// 反引號前導的變體窗為 `true`：高亮項就是組字現值時，Enter
    /// 直接送出整段，不讓使用者為沒有變化的套用多按一次。
    ///
    /// 一般英文候選即使第一項是目前的字面，Enter 仍要走兩段式。
    pub(crate) skip_when_current_literal: bool,
}

/// 候選套用的語意種類；語言差異只留在產生清單與解碼器。
///
/// `candidate_action()` 在建立動作時就決定好這一格，`apply()` 只依它分派，
/// 不再回頭讀 `live`、`literal_tail` 或 `in_ja_lane()` 猜要做哪一種替換。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ApplyKind {
    /// 沒有 target，直接插入字面並送出整段組字。
    #[default]
    Insert,
    /// 符號／表情選單：插入即送出。
    Menu,
    /// 整段英文 run 的補全／拼字修正；改寫 `AsciiInput::typed()`。
    Run,
    /// 走既有的音節片段選字，只換 action 指定的音節。
    Edit,
    /// 改寫 `AsciiInput::typed()` 的 action 範圍。
    TypedReplace,
    /// 改寫 `compute_units()` 串接的顯示字元 keys。
    UnitReplace,
    /// 日文 lane 的字面 unit：直接換顯示範圍，不重播按鍵。
    JaLiteralUnit,
    /// 日文 live 控制器的 unit 修正；失敗時退回 `UnitReplace`。
    JaUnitFix,
    /// 字面尾巴上的羅馬字音節，只換那幾個字元。
    LiteralToken,
}

impl ApplyKind {
    /// 這一種動作是否會先套用片段、保留組字。
    ///
    /// Enter 的兩段式判斷只對這幾種生效；選單、整段 run 補全與純插入仍
    /// 維持原本的一次送出。
    pub(crate) fn replaces_target(self) -> bool {
        matches!(
            self,
            Self::Edit
                | Self::TypedReplace
                | Self::UnitReplace
                | Self::JaLiteralUnit
                | Self::JaUnitFix
                | Self::LiteralToken
        )
    }
}

/// 套用候選後的游標位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ChoiceCursor {
    /// 留在目標起點（選回原始按鍵）。
    Start,
    /// 放在插入字面的第一個 rune 之後。
    AfterFirst,
    /// 放在整個插入字面之後。
    #[default]
    AfterInsert,
    /// 放在整段組字結尾；整串英文候選（拼字建議）用。
    TokenEnd,
}

/// 一次輸入的工作階段。
///
/// 只保留組字所需的狀態；送出後立即清空，因此呼叫端每次都用快照重畫。
pub struct Session {
    pub(super) config: SessionConfig,
    /// P1 語言引擎註冊表；owned adapter 不借用 `Session`。
    ///
    /// 這一輪只用 `interest()` 選出快速路徑；`feed()` 與候選仍走既有 lane。
    pub(super) engines: EngineRegistry,
    /// 注音候選組裝引擎（P3）。
    ///
    /// 這是 production 的注音候選入口，`Session::rebuild_zh()` 把工作交給
    /// 它；`engines` 註冊表裡的注音引擎只做路由的 `interest()` 判斷，不讀寫
    /// session 狀態。
    pub(super) zh_engine: ZhEngine,
    /// 日文候選組裝引擎（ja-lane）。
    ///
    /// 這是 production 的日文候選入口，`Session::rebuild_ja()` 把統計解碼、
    /// 門檻、神經判定、學習排序與候選組裝交給它；`Session` 只分派與縫合
    /// （composition 同步、原始輸入候選）。按鍵、顯示狀態與非同步控制器仍由
    /// `Session` 持有。`engines` 註冊表裡的日文引擎只做路由的 `interest()`
    /// 判斷。
    pub(super) ja_engine: JaEngine,
    /// 測試專用：強制走既有 lane 決策，用來對照快速路徑。
    #[cfg(test)]
    pub(super) legacy_routing: bool,
    pub(super) zh: ZhInput,
    /// 已完成的注音音節；組字游標與片段編輯都以這份清單為準。
    ///
    /// `ZhInput` 只負責尚未完成的注音；音節打完就搬進這裡，才能在中間插入
    /// 與刪除。對照上游 `s.syls`。
    pub(super) syllables: Vec<Syllable>,
    /// 組字游標的唯一來源：顯示字串的 rune 位移。
    ///
    /// 注音音節格、日文 byte 位移與混打 rune 位移都是推導值，由
    /// [`Session::to_lane_cursor`]／[`Session::from_lane_cursor`] 換算。
    /// [`Self::MIXED_CURSOR_END`] 代表結尾；打字時一律回到結尾，方向鍵與刪除
    /// 才會把游標停在字元之間。候選固定作用在游標右側的那一個字元。
    pub(super) cursor_rune: usize,
    /// 游標是否停在未完成注音的區塊內；值是區塊內的 rune 位移。
    ///
    /// 只佔 `0..=pending`；`None` 表示游標在一般字串位置。注音 lane 的
    /// 游標平常記在穩定字串（`cursor_rune`），未完成注音固定接在它後面，
    /// 所以游標進到注音符號之間時要用這個位移另外表示，才能在那裡插入與
    /// 刪除，而不是一律落到整段結尾。
    pub(super) pending_cursor: Option<usize>,
    /// 剛插入的音節格；下一次注音重建後把游標放回這個音節後面。
    ///
    /// 顯示字會隨解碼在漢字與注音字面之間變長變短，插入當下算出的 rune
    /// 位移在重建後可能失效；記住音節格比記住 rune 穩定。
    pub(super) zh_insert_cell: Option<usize>,
    /// 顯示字元的 provenance；`units.surface` 串接等於目前 `preedit`。
    pub(super) units: Vec<DisplayUnit>,
    /// 與 [`Session::units`] 平行：每個字元在 `AsciiInput::typed()` 的位元組範圍。
    pub(super) unit_spans: Vec<(usize, usize)>,
    /// 日文 lane 的 units + cursor；插入與刪除都先改這裡。
    ///
    /// 顯示 units 是推導結果，游標是 unit 索引而不是顯示 rune。中間插入
    /// 就是 `cursor != units.len()`，不記錄游標是怎麼來的。
    pub(super) ja_units: composition_model::Composition,
    /// 注音候選套用的階段快照（待套用／已套用）。
    ///
    /// 不是第二份真相：keys 仍由各 lane 的按鍵流決定，畫面一變就丟掉重算。
    /// 選字、刪除與關閉 live 快取後用它保留已完成 unit，避免從讀音重解。
    pub(super) unit_override: Option<units::UnitOverride>,
    /// 候選窗是否已展開成四欄；第一次按 → 展開，Esc 或重新開窗時重設。
    pub(super) candidate_expanded: bool,
    /// 這一次開啟的候選窗要作用在哪裡；`None` 時沿用舊的片段／音節路徑。
    pub(super) mixed_target: Option<MixedTarget>,
    /// 與 [`Session::candidates`] 平行的套用動作；`None` 表示走既有路徑。
    pub(super) mixed_choices: Vec<Option<CandidateAction>>,
    /// 使用者把某些原始按鍵固定成字面的範圍（相對 `AsciiInput::typed`）。
    pub(super) literal_spans: Vec<LiteralSpan>,
    /// 注音 lane 交回混打時保留的手選片段（相對 `AsciiInput::typed`）。
    pub(super) fixed_zh: Vec<FixedZhSpan>,
    /// 混打 lane 內手選的注音字面（相對 `AsciiInput::typed`）。
    pub(super) picked_zh: Vec<PickedZhSpan>,
    /// 游標所在片段的編輯視窗；有值時候選清單只算這一段。
    pub(super) edit: Option<EditWindow>,
    /// 換字後是否保留候選窗，直到 Esc 或游標離開目前片段。
    pub(super) keep_candidates: bool,
    pub(super) romaji: RomajiInput,
    pub(super) lexicon: Arc<InMemoryLexicon>,
    /// 不含自訂詞的原始詞典；自訂詞變動時由它重建 [`Session::lexicon`]。
    pub(super) base_lexicon: Arc<InMemoryLexicon>,
    /// 個人化學習資料。
    pub(super) personal: PersonalStore,
    /// 學習引擎（P2）：只持有自己的快取與暫時證據，**不持有 `personal` 的
    /// 快照**；`prepare` 直接借用 `personal` 產生 hint。
    ///
    /// 這一包只接「讀」；學習寫入仍走 `personal`（事件留給下一包），所以
    /// `observe` 不被呼叫。
    pub(super) learning: LearningEngine,
    /// `learning.prepare` 產生、供引擎候選排序讀 `rank` 與 `boost_lift` 的提示。
    pub(super) hint: Arc<LearningHint>,
    /// `hint` 對應的 `personal.revision()`。
    ///
    /// 學習紀錄沒變時 `refresh_hint` 不重建 rank 表：不 clone store、不重折
    /// rank；但 keys／left 變了仍要重折 boost（見 [`Session::hint_keys`]）。
    pub(super) hint_revision: u64,
    /// `hint` 的 boost 對應的按鍵緩衝（`zh_syllable_keys` 串接）。
    ///
    /// 與 [`hint_revision`](Self::hint_revision)、[`hint_tail`](Self::hint_tail)
    /// 一起構成 `refresh_hint` 的守門：三個都沒變才跳過。按鍵變、revision
    /// 沒變時走 [`LearningEngine::refresh_boost`]（只重折 boost，不重建
    /// rank 表）。
    pub(super) hint_keys: String,
    /// `hint` 的 boost 對應的左文尾端（`text_tail(Zh, committed)`）。
    ///
    /// 與寫入端存鍵時同一個正規化；左文是已送出的 `committed` 文字，不是
    /// 組字中的 units。
    pub(super) hint_tail: String,
    /// ST-11：hint 對應的 pending（未完成注音）與 store 身分世代。
    /// `set_personal_store` 換 store 時世代 +1，即使 revision 相同也不沿用。
    pub(super) hint_pending: String,
    pub(super) hint_store_gen: u64,
    pub(super) personal_gen: u64,
    pub(super) ctx: ScoreContext,
    pub(super) zh_lm: Option<Arc<crate::score::ZhLm>>,
    /// 注音以外的字面按鍵（標點、英文、直接輸入的注音符號）。
    pub(super) literal: String,
    /// 字面按鍵是在幾個已完成音節之後打的；用來插回轉換結果中間。
    pub(super) literal_anchor: usize,
    /// 字面按鍵在目前轉換結果中的位元組位置。
    pub(super) literal_offset: usize,
    /// 英文模式或 Shift＋可列印鍵附加的字面尾巴。
    ///
    /// 這一段不進混打規劃，永遠接在目前組字最後；因此前面的中文不會被
    /// 整段重讀成英文字面，所有權也維持原狀（`Auto`）。
    pub(super) literal_tail: String,
    /// 目前 `literal` 是否來自英文／Shift 附加的字面尾巴。
    ///
    /// 只有這種字面可以在下一個一般按鍵前併回按鍵流，取得自己的插入點；
    /// 一般標點與數字字面仍留在 `literal`，不能提前混進混打規劃。
    pub(super) literal_tail_absorbed: bool,
    pub(super) candidates: Vec<Candidate>,
    pub(super) highlighted: usize,
    /// 候選視窗是否由 Tab／方向鍵開啟；數字鍵只在開啟時選字。
    pub(super) candidate_window: bool,
    /// 這份候選清單每一項涵蓋的 unit range（`start..end`）；`None` 表示清單
    /// 是整段或由其他 lane 產生，套用時再由讀音判定。內層 `None` 表示該候選
    /// 涵蓋整段組字。
    ///
    /// 候選清單、`CandidateAction.unit_span` 與選字套用都讀這一份，範圍只由
    /// core 算一次（I-7、§8）。
    pub(super) candidate_spans: Option<Vec<Option<(usize, usize)>>>,
    /// 游標移動後未開窗清單已失效；下一次重建時只重新修剪，不重新解碼。
    ///
    /// `ArrowLeft`／`ArrowRight` 只移游標並標記失效（按需重建）；真正需要清單
    /// 時（同鍵快照、選字、開窗）才用已解碼的假設重新修剪範圍。注音 lane
    /// 以外或視窗開著時這個標記沒有意義，重建時一併清掉。
    pub(super) cand_dirty: bool,
    /// 目前日文候選清單是否是整段組字的候選。
    ///
    /// Tab 也可能用自動產生的目前轉換打開候選窗；那種清單不是片段候選，
    /// Enter 不能拿它去替換游標所在片段。

    /// 使用者是否已進入明確的候選選取模式。
    ///
    /// 對照上游 `navigating`：候選窗顯示中不代表要選字；方向鍵、翻頁鍵或
    /// 上下鍵進入後才為 `true`。打字、選字、關窗與送出都會離開這個模式。
    pub(super) navigating: bool,
    pub(super) segments: Vec<Segment>,
    /// 語言無關的組字模型；`Auto`／`User` 所有權的唯一來源。
    ///
    /// 注音與日文都只透過 [`Composition`] 判斷哪一段被使用者固定；語言後端
    /// 的原生表示由 [`Session::sync_zh_locks`] 與 [`Session::sync_ja_users`]
    /// 推導，不再各自維護鎖定。
    pub(super) composition: Composition,
    /// 注音解碼器的片段鎖定；由 [`Session::composition`] 的 `User` 標記推導。
    pub(super) locks: Locks,
    /// 手動編輯過的片段副本；下一次按鍵後由組字狀態重新推導。
    pub(super) segment_manual: Option<Vec<Segment>>,
    /// 剛按下的孤立聲調鍵；緊接的空白會把它換成聲調符號。
    pub(super) pending_tone: Option<segments::PendingTone>,
    /// 已轉換的部分。
    pub(super) base: String,
    /// 已送出的文字尾巴；下一次轉換當左文用（前身 `lang.Context.Left`）。
    pub(super) committed: String,
    /// 尚未轉換的尾巴（未完成的注音或羅馬字）。
    pub(super) pending: String,
    /// `Enter` 先放進這裡，下一次 [`Session::commit`] 取走。
    pub(super) pending_commit: Option<String>,
    /// [`Session::pending_commit`] 是局部選字送出的結果時為 `true`。
    ///
    /// 這時 `commit()` 只取走文字，組字裡沒被選到的 unit 要留著；一般
    /// Enter／選單／整段插入仍會清空組字。
    pub(super) pending_commit_keeps_composition: bool,
    /// Tab 接受的補全結果；有值時取代組字結果。
    pub(super) accepted_completion: Option<String>,
    /// 尾端補全建議。
    pub(super) suggestion: Option<String>,
    /// 待選路徑的快照；提交時用來依實際片段學習。
    pub(super) last_hypotheses: Vec<Hypothesis>,
    /// 最後一次模糊音候選的讀音與結果。
    ///
    /// 一個音節的聲調鍵打完前，`syllables`／讀音不會變；逐鍵重建時同一組
    /// 讀音會重跑最多 16 次完整解碼。快取只在讀音、詞典或模糊音設定變動時
    /// 失效，結果與重算完全相同。
    pub(super) fuzzy_cache: RefCell<Option<((Vec<String>, Vec<(char, char)>), Vec<Candidate>)>>,
    /// 上一次注音重建的讀音與片段；下一次只重解尾巴視窗，前面釘住。
    pub(super) zh_window: Option<ZhWindowState>,
    /// 排序資料（個人學習、忘記、反悔）的世代。
    pub(super) zh_rank_epoch: u64,
    /// 這次注音組字已經在片段選字時寫過手選學習。
    ///
    /// 手選是強訊號：選字當下就寫詞級紀錄（surface／reading／context）。
    /// 之後按 Enter 送出同一段組字時不能再走一次被動學習，否則會用重整後
    /// 的候選首選（decode 猜的字）蓋掉使用者真正選的字。組字被清掉或
    /// 音節結構改變時歸零。
    pub(super) zh_manual_learned: bool,
    /// §5 版本號：`press()` 入口與非鍵組字入口各 +1（[`Session::bump_epoch`]）。
    ///
    /// 引擎從 `InputContext::epoch` 蓋 `StateToken` 的章，不自己遞增；
    /// 不進 `Snapshot`（不是 wire 資料，golden 比對不破）。
    pub(super) epoch: u64,
    /// 注音 settle 整句重解的執行期狀態；`config.zh_settle.enabled` 時建立。
    ///
    /// 關閉時為 `None`，行為與沒有這套機制逐位元相同。不進 `Snapshot`。
    pub(super) zh_settle: Option<ZhSettle>,
    /// 測試專用：注音視窗快取命中／未命中次數。
    #[cfg(test)]
    pub(super) zh_window_hits: usize,
    #[cfg(test)]
    pub(super) zh_window_misses: usize,
    /// 日文待選結果的快照；提交時用來依文節學習。
    pub(super) last_ja_results: Vec<JaResult>,
    /// 混合模式的英數按鍵推斷。
    pub(super) ascii: AsciiInput,
    /// 這次組字是否走純注音路徑。
    ///
    /// 混打從第一個注音鍵開始先走注音狀態機；遇到打不成注音的英數按鍵時
    /// 整段交回混打管線（`ascii`）。
    pub(super) zh_lane: bool,
    /// 注音路徑中按過空白，等下一個字元進來才把整段交回混打管線。
    ///
    /// 空白本身是字面字元，不能當成音節分隔；但立即交回管線會讓注音的
    /// 候選清單消失，所以延到真的還有輸入時才處理。
    pub(super) zh_space_closed: bool,
    /// 已完成的注音音節實際按下的按鍵；與 [`Session::syllables`] 平行。
    ///
    /// 候選與顯示 provenance 要用使用者真正按的順序（`ij3`），不能事後用
    /// [`crate::zh::keyboard::Keyboard::keys`] 還原成正規順序（`ji3`）。
    pub(super) zh_syllable_keys: Vec<String>,
    /// 注音路徑目前尚未完成音節的原始按鍵。
    ///
    /// 由注音轉混打時要和 [`Session::zh_syllable_keys`] 一起重播整段按鍵；
    /// 這一份只記最後一個還沒完成的音節。
    pub(super) zh_pending_keys: String,
    /// 與 `zh_pending_keys` 等長；Caps Lock 位元，退回混打時才套用大小寫。
    pub(super) zh_pending_caps: String,
    /// Mixed 的純注音候選窗是否只列最後一個音節。
    ///
    /// 按 ↓／空白開窗時成立；候選只顯示游標那一格，但 Enter 仍送出整段。
    /// Mixed 純注音組字中按過空白的位置（音節索引）。
    ///
    /// 空白在混打管線裡切開拉丁 run；顯示片段合併時不能跨過它。
    pub(super) zh_run_breaks: Vec<usize>,
    /// 混合模式依按鍵推斷出來的日文片段。
    ///
    /// 有值時 [`Session::config`] 的 `mode` 暫時是 `Mixed` 但只走羅馬字（`ja_only`），送出或取消後
    /// 回到原本的模式（對照 `ja_mixed.go` 的 `japaneseRun`）。
    pub(super) ja_run: bool,
    /// 剛送出一段日文組字；下一個小寫羅馬字按鍵先交給混打管線判斷。
    ///
    /// 送出不代表使用者切換語言：`今日はいい` 送出後直接打 `n`，仍應是
    /// `ん`，而不是重新從注音 lane 的 `ㄙ` 開始。生命週期：
    ///
    /// - 送出內容含かな，或送出的 segments 有日文片段時重新裝上。
    /// - 只有第一個小寫 ASCII 字母（無 Ctrl／Alt／Shift／Caps）會消費。
    /// - 其他任何按鍵在 `press()` 入口就清掉，包含被 `segments_press()`
    ///   吃掉的孤立聲調鍵、方向鍵、Enter 與空白。
    /// - `Idle` 與 `clear_composition()`／`reset()` 也會清掉。
    /// - 焦點切換沒有協定事件可測；外殼若送 `Idle`，會走同一條清理路徑。
    pub(super) ja_lane_grace: bool,
    /// 日文推斷從混合模式接手時吃掉的原始羅馬字按鍵。
    ///
    /// 推斷結束要交回混打時，用這串按鍵重新走統一管線，不能直接送出已顯示
    /// 的かな：`rishiree` 會顯示成 `りしれえ`，但批次規劃會把 `e` 留給後面的
    /// 注音（`rishire`＋`ej/`）。
    pub(super) ja_run_keys: String,
    /// 刪除後要凍結的日文顯示字面；下一次逐字変換重建時套成 User 片段。
    ///
    /// 只保存刪除後剩下的可見字串，讓 live 不重轉已存在的字元；用過即清。
    pub(super) ja_delete_surface: Option<String>,
    /// 目前開啟的候選選單。
    pub(super) menu: Option<Menu>,
    /// 表情分頁的最後選擇；下次開選單時沿用。
    pub(super) palette_tab: usize,
    /// 符號選單「最近」分頁的順序。
    pub(super) symbol_recent: Vec<String>,
    /// 符號「最近」清單的常用分數。
    pub(super) symbol_stats: HashMap<String, Stat>,
    /// 表情選單「最近」分頁的順序。
    pub(super) emoji_recent: Vec<String>,
    /// 表情「最近」清單的常用分數。
    pub(super) emoji_stats: HashMap<String, Stat>,
    /// 日文逐字変換控制器；關閉時為 `None`，日文走一般変換。
    pub(super) live: Option<LiveController>,
    /// 最近一次逐字変換的決定，供 debounce 到期後重畫。
    pub(super) live_plan: Option<LivePlan>,
    /// 候選套用後要放回的游標；`finish_choice()` 重建後套用一次。
    pub(super) pending_choice_cursor: Option<usize>,
    /// 下一次重建保留目前的日文顯示，不重跑逐字変換。
    ///
    /// 候選只換一個字面 unit（`わtaし` 的 `ta` 選 `た`）時，顯示已由
    /// `apply_ja_literal_unit` 直接改好；重建不能再讓 live 的舊 draft 蓋回去。
    /// 只用一次，下一次按鍵照一般路徑重算。
    pub(super) ja_manual_display: bool,
    /// 上次清理個人資料後累積的學習事件數。
    pub(super) learn_events: usize,
    /// 重播請求時暫停學習：不寫個人資料、不改統計。
    pub(super) suppress_learn: bool,
    /// 目前按鍵是否來自私密欄位；每個按鍵明確覆寫，commit／cancel 後歸零。
    pub(super) private: bool,
    /// 上一次 `press` 是否真的被吃掉；Tab 沒有補全時為 `false`。
    pub(super) key_consumed: bool,
    /// 輸入風格與鍵位；由設定複製進來。
    pub(super) style: InputStyle,
    /// 是否為全形（Shift＋空白切換）；風格狀態，不存檔。
    pub(super) full_width: bool,
    /// 前導開始後才插入的 literal 是否把反引號留在一般組字。
    ///
    /// 此時引擎的 raw_len 仍包含反引號，但畫面改寫要跳過那一個字元。
    pub(super) prefix_mark_literal: bool,
    /// 執行期是否把送出的文字轉成簡體。
    ///
    /// 與 [`SessionConfig::simplified`] 分開：轉換器是資料依賴，這個旗標才是
    /// 使用者的即時開關。沒有轉換器時一律保持 `false`。
    pub(super) output_simplified: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(SessionConfig::default())
    }
}

impl Session {
    /// 混合模式游標代表「在整段結尾」的哨兵值。
    pub(crate) const MIXED_CURSOR_END: usize = usize::MAX;

    /// 依設定建立工作階段。
    pub fn new(config: SessionConfig) -> Self {
        let ctx = config.zh_ctx.clone().unwrap_or_default();
        // 共用同一份詞典：`config` 的 `Arc` 由引擎的設定工廠提供，多個
        // session（多個程式）與 `lexicon`／`base_lexicon` 都指向同一塊記憶體。
        let base_lexicon = config
            .zh_lexicon
            .clone()
            .unwrap_or_else(|| Arc::new(InMemoryLexicon::new()));
        let personal = config.personal.clone();
        let personal_revision = personal.revision();
        // P2：學習引擎不持有 `personal` 的快照（連空殼都不收）；`prepare` 直接
        // 借用 `personal` 讀 rank，`refresh_hint` 因此不必再整份 clone。這一包仍
        // 只接「讀」：不呼叫 observe、寫入仍走 `personal`。`observe` 的語意與
        // 測試保持 P7 不變（Session 不呼叫它）。
        let mut learning = LearningEngine::new();
        let hint = learning.prepare(&personal, crate::candidate::LanguageId::Zh, "", "");
        let lexicon = personal.augment_lexicon(&base_lexicon);
        let zh_lm = config.zh_lm.clone();
        let style = config.style.clone();
        let english = config.english.clone();
        // 逐字変換控制器與日文解碼器共用同一份詞典；關閉時完全不建立。
        //
        // 神經轉換開啟且模型已載入時，逐字路徑才拿到採用器；關閉或模型
        // 缺席時 `ja_live` 完全走原本的統計路徑。
        let live = if config.ja_live.enabled {
            config.ja.as_ref().map(|decoder| {
                let mut live_config = config.ja_live.clone();
                live_config.neural = neural::live_gate(&config.ja_neural);
                LiveController::new(decoder.as_ref().clone(), live_config)
            })
        } else {
            None
        };
        // 注音 settle 整句重解：啟用時建立執行期狀態（執行緒延遲建立）；
        // 關閉時為 `None`，行為與沒有這套機制相同。
        let zh_settle = if config.zh_settle.enabled {
            Some(ZhSettle::new(&config.zh_settle))
        } else {
            None
        };
        let mut engines = EngineRegistry::new();
        // 路由用註冊表：三個語言引擎只服務 `interest()` 的快速路徑判斷
        // （O(1) lane 旗標），不接詞典與解碼器；production 的候選組裝由
        // `zh_engine`／`ja_engine` 兩個引擎擁有資源。
        engines.register(Box::new(ZhEngine::new()));
        engines.register(Box::new(JaEngine::new()));
        engines.register(Box::new(AsciiEngine::new()));
        // `config` 稍後搬進 struct；production 日文引擎的解碼器先在外面取
        // 出來（與 `config.ja` 同一份 `Arc`）。
        let ja_decoder = config.ja.clone();
        let mut session = Self {
            config,
            engines,
            // P4：production 注音引擎擁有與 Session 同源的詞庫／ctx／zh_lm，
            // 組裝（`engine::zh_candidates`）用引擎自己的資源，不再整體借用
            // `Session`。個人學習換詞庫時由 `set_lexicon` 同步。
            zh_engine: ZhEngine::new().with_production(
                Arc::clone(&lexicon),
                ctx.clone(),
                zh_lm.clone(),
            ),
            // ja-lane：production 日文引擎擁有與 `SessionConfig::ja` 同一份
            // 解碼器；組裝（`engine::ja_candidates`）用引擎自己的資源，
            // `Session` 的顯示狀態經 `JaAssembly` 借用。
            ja_engine: JaEngine::with_production(ja_decoder),
            #[cfg(test)]
            legacy_routing: false,
            zh: ZhInput::standard(),
            syllables: Vec::new(),
            zh_syllable_keys: Vec::new(),
            cursor_rune: Self::MIXED_CURSOR_END,
            pending_cursor: None,
            zh_insert_cell: None,
            units: Vec::new(),
            unit_spans: Vec::new(),
            ja_units: composition_model::Composition::new(),
            unit_override: None,
            candidate_expanded: false,
            mixed_target: None,
            mixed_choices: Vec::new(),
            literal_spans: Vec::new(),
            fixed_zh: Vec::new(),
            picked_zh: Vec::new(),
            edit: None,
            keep_candidates: false,
            romaji: RomajiInput::new(),
            lexicon,
            base_lexicon,
            personal,
            learning,
            hint,
            hint_revision: personal_revision,
            // 與上面 `prepare(&personal, Zh, "", &[])` 同一組輸入：空按鍵、
            // 空左文（尾端也是空字串）。
            hint_keys: String::new(),
            hint_tail: String::new(),
            hint_pending: String::new(),
            hint_store_gen: 0,
            personal_gen: 0,
            ctx,
            zh_lm,
            literal: String::new(),
            literal_anchor: 0,
            literal_offset: 0,
            literal_tail: String::new(),
            literal_tail_absorbed: false,
            candidates: Vec::new(),
            highlighted: 0,
            candidate_window: false,
            candidate_spans: None,
            cand_dirty: false,
            navigating: false,
            segments: Vec::new(),
            composition: Composition::new(),
            locks: Locks::new(),
            segment_manual: None,
            pending_tone: None,
            base: String::new(),
            committed: String::new(),
            pending: String::new(),
            pending_commit: None,
            pending_commit_keeps_composition: false,
            accepted_completion: None,
            suggestion: None,
            last_hypotheses: Vec::new(),
            last_ja_results: Vec::new(),
            ascii: AsciiInput::new().with_english(english),
            zh_lane: false,
            zh_space_closed: false,
            zh_pending_keys: String::new(),
            zh_pending_caps: String::new(),
            zh_run_breaks: Vec::new(),
            fuzzy_cache: RefCell::new(None),
            zh_window: None,
            zh_rank_epoch: 0,
            zh_manual_learned: false,
            epoch: 0,
            zh_settle,
            #[cfg(test)]
            zh_window_hits: 0,
            #[cfg(test)]
            zh_window_misses: 0,
            ja_run: false,
            ja_lane_grace: false,
            ja_run_keys: String::new(),
            ja_delete_surface: None,
            menu: None,
            palette_tab: 0,
            symbol_recent: Vec::new(),
            symbol_stats: HashMap::new(),
            emoji_recent: Vec::new(),
            emoji_stats: HashMap::new(),
            live,
            live_plan: None,
            pending_choice_cursor: None,
            ja_manual_display: false,
            learn_events: 0,
            suppress_learn: false,
            private: false,
            key_consumed: true,
            style,
            full_width: false,
            prefix_mark_literal: false,
            output_simplified: false,
        };
        session.install_tone_gate();
        session
    }

    /// 目前模式。
    pub fn mode(&self) -> Mode {
        self.config.mode
    }

    /// 這個工作階段使用的英文詞表。
    ///
    /// 設定沒有指定時退回行程共用的 [`crate::mixed::default_english`]，
    /// 因此既有呼叫端不必改。
    pub fn english(&self) -> &English {
        match &self.config.english {
            Some(english) => english,
            None => default_english(),
        }
    }

    /// 目前英文詞表的詞數；health 用來確認載入的是資料包而不是原型。
    pub fn english_words(&self) -> usize {
        self.english().dictionary().len()
    }

    /// 建立與這個工作階段相同英文詞表的 [`AsciiInput`]。
    fn ascii_input(&self) -> AsciiInput {
        AsciiInput::new().with_english(self.config.english.clone())
    }

    /// 目前組字是否走注音路徑。
    ///
    /// 從純注音按鍵開始的這次組字走注音路徑，才會有一致的候選、游標、
    /// 鎖定與聲調閘門。混打片段仍在 [`AsciiInput`] 管線裡。
    pub(super) fn in_zh_lane(&self) -> bool {
        self.zh_lane
    }

    /// 目前組字是否走日文羅馬字路徑。
    ///
    /// `ja_run` 是混打自動推斷的日文片段；`ja_only` 是「Mixed 但只走羅馬字」
    /// 的手動入口。兩者共用同一條日文轉換路徑，不再切換輸入模式。
    pub(super) fn in_ja_lane(&self) -> bool {
        self.ja_run || self.config.ja_only
    }

    /// 目前是否把送出的文字轉成簡體。
    pub fn output_simplified(&self) -> bool {
        self.output_simplified
    }

    /// 設定是否把送出的文字轉成簡體。
    ///
    /// 沒有載入轉換器時保持關閉；這個狀態只影響 [`Session::commit`]，組字中的
    /// 預覽仍是繁體。
    pub fn set_output_simplified(&mut self, on: bool) {
        self.bump_epoch();
        self.output_simplified = on && self.config.simplified.is_some();
    }

    /// 目前的個人化學習資料；宿主用它存檔。
    ///
    /// [`Session::new`] 會複製 [`SessionConfig::personal`]，因此學習結果只在
    /// 這份工作階段內；要持久化時由宿主在適當時間取出並寫檔。
    pub fn personal(&self) -> &PersonalStore {
        &self.personal
    }

    /// 重播期間暫停學習：不寫 personal、不改統計。回傳先前的值。
    ///
    /// 引擎把來源 session 的請求 log 重播到新 session 時使用；log 裡的 Enter
    /// 或選字不該再算一次學習。
    pub fn set_suppress_learn(&mut self, suppress: bool) -> bool {
        self.bump_epoch();
        std::mem::replace(&mut self.suppress_learn, suppress)
    }

    /// 目前是否暫停學習；診斷與 replay 抑制測試用。
    pub fn suppress_learn(&self) -> bool {
        self.suppress_learn
    }

    /// 這個 session 累積的學習事件數；診斷與重播測試用。
    pub fn learn_events(&self) -> usize {
        self.learn_events
    }

    /// 換掉這個工作階段的個人化資料，並重建個人詞典。
    ///
    /// engine 在開 session 時用它把全行程共用的一份學習資料灌進新工作階段。
    /// 重建詞典是必要的，因為 [`Session::base_lexicon`] 之上還疊了個人片語與
    /// 自訂詞，只換 `personal` 會讓這些詞在畫面上消失。組字中的其他狀態不動。
    pub fn set_personal_store(&mut self, store: PersonalStore) {
        self.bump_epoch();
        self.lexicon = store.augment_lexicon(&self.base_lexicon);
        // P4：注音引擎擁有自己的詞庫，換學習資料時一起同步（同一份 Arc）。
        self.zh_engine.set_lexicon(Arc::clone(&self.lexicon));
        self.config.personal = store.clone();
        // P2：學習引擎只留快取與暫時證據，不持有 store 的快照；hint 直接借新
        // store 算，不 clone。
        self.learning = LearningEngine::new();
        let revision = store.revision();
        self.hint = self
            .learning
            .prepare(&store, crate::candidate::LanguageId::Zh, "", "");
        self.hint_revision = revision;
        // 與 `prepare(&store, Zh, "", "")` 同一組輸入：空按鍵、空左文。
        self.hint_keys = String::new();
        self.hint_tail = String::new();
        self.hint_pending = String::new();
        self.personal_gen = self.personal_gen.wrapping_add(1);
        self.hint_store_gen = self.personal_gen;
        self.personal = store;
        self.fuzzy_cache.borrow_mut().take();
    }

    /// 目前高亮的候選索引。
    pub fn highlighted(&self) -> usize {
        self.highlighted
            .min(self.candidates.len().saturating_sub(1))
    }

    /// 目前候選頁碼（0 起算）。
    ///
    /// 頁碼不另存，一律由 `highlighted / page_size` 推導。這樣翻頁、方向鍵與
    /// 直接指定高亮都只有一份頁邊界。
    pub fn current_page(&self) -> usize {
        self.highlighted / self.page_size().max(1)
    }

    /// 目前候選清單。
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// 目前組字字串。
    pub fn preedit(&self) -> String {
        self.composed_text()
    }

    /// 處理一個按鍵並回傳完整快照。
    ///
    /// `Enter` 會把組字結果放進待提交區，下一次 [`Session::commit`] 取走；
    /// `Escape` 先關候選窗、再清未完成的注音，最後才清整段組字。上下鍵與
    /// 左右方向鍵移動候選或組字游標；Home／End 沒有輸入法功能，直接交還
    /// 應用程式。字面尾巴（英文模式或 Shift 字面）存在且沒有補全建議時，
    /// Tab 是 no-op：英文模式是 raw input，沒有東西可以補全。
    pub fn press(&mut self, key: Key) -> Snapshot {
        self.press_key(key)
    }

    /// [`Session::press`] 的本體；Caps Lock 轉小寫、Shift 補大小寫後分派。
    fn press_key(&mut self, mut key: Key) -> Snapshot {
        self.key_consumed = true;
        // 下一鍵之前：先把上一個 settle 已完成的重解結果套用（防護與 epoch
        // 檢查在 `apply_settle_result` 內）。這一步在 `bump_epoch` 之前，結果
        // 的 epoch 才對得上；同步執行器（測試）沒有背景結果，這裡是 no-op。
        self.zh_settle_apply_pending();
        // §5：epoch 在 press() 入口遞增；不論走哪條分支（提前 return、
        // 具名鍵、no-op 鍵）每鍵都恰好 +1。引擎從 ctx 蓋章，不自己遞增。
        self.bump_epoch();
        // SEC-5：private 先更新，三條 early return（候選窗 printable、前導
        // 引擎、字面尾巴刪除）才不會沿用上一欄位的私密狀態。
        self.private = key.private;
        // 記錄這次輸入的時刻；settle 判定（停頓多久）從這裡起算。
        self.zh_settle_note_input();
        // grace 只留給送出日文後的第一個小寫 ASCII 字母。其他按鍵在這裡
        // 就清掉，包含 `segments_press()` 會直接吃掉的孤立聲調鍵與空白；
        // 不能等到 `press_char()`，否則 `4`、方向鍵、Enter 會讓 grace 殘留。
        if self.ja_lane_grace
            && !(matches!(key.code, KeyCode::Char(ch) if ch.is_ascii_lowercase())
                && !key.ctrl
                && !key.alt
                && !key.shift
                && !key.caps)
        {
            self.ja_lane_grace = false;
        }
        self.expire_segment_view();
        // 候選窗開著時 printable 在進入任何 lane 前就忽略；只有數字選字
        // 與既有的 j／k 移動例外。這一步必須早於 `key_preprocess`，否則
        // 注音的聲調／切音會先把窗關掉。
        if self.candidate_window && self.navigating && self.menu.is_none() {
            if let KeyCode::Char(ch) = key.code {
                if self.selection_index(ch).is_none() && !matches!(ch, 'j' | 'k') {
                    self.sync_units();
                    return self.snapshot();
                }
            }
        }
        // Caps Lock 的路由一律用基礎小寫；大小寫只在最後插入字面時套用。
        // 這樣外殼即使仍把大寫字元放進 text，也不會改變注音鍵的身分。
        if key.caps {
            if let KeyCode::Char(ch) = key.code {
                if ch.is_ascii_alphabetic() {
                    let base = ch.to_ascii_lowercase();
                    key.code = KeyCode::Char(base);
                    key.text = Some(base);
                }
            }
        }
        // 0c 協定把 Shift+A 編成小寫鍵碼加 Shift；風格規則（commit／lower）
        // 用 `text` 判斷大小寫，這裡先補成大寫，兩種外殼編碼才會一致。
        if let Some(text) = Self::shift_literal_text(&key) {
            key.text = text.chars().next();
        }
        // 前導控制引擎先接手：反引號、`u`／`b` 碼位與前導中的任何鍵都在
        // 這裡攔下，Backspace 不會先被字面尾巴的刪除邏輯吃掉。
        if !key.ctrl && self.prefix_engine_claims(&key) && self.press_prefix_engine(&key) {
            self.rebuild();
            return self.snapshot();
        }
        // 字面尾巴只刪一個字元，不重算前面的組字；重建會把剩下的英文重新
        // 判成注音或かな。兩個刪除鍵共用同一個可見 rune 位置。
        if !self.literal_tail.is_empty() && matches!(key.code, KeyCode::Backspace | KeyCode::Delete)
        {
            let at = self.cursor_runes();
            let forward = key.code == KeyCode::Delete;
            let target = if forward {
                if at >= self.rune_count() {
                    None
                } else {
                    Some(at)
                }
            } else if at == 0 {
                None
            } else {
                Some(at - 1)
            };
            if let Some(target) = target {
                if self.delete_literal_tail_rune(target) {
                    self.close_candidate_ui_keep_layout();
                    self.edit = None;
                    self.suggestion = None;
                    self.candidates.clear();
                    self.cursor_rune = if forward { at } else { at - 1 };
                    self.sync_units();
                    return self.snapshot();
                }
            }
        }
        // 私密狀態已在入口更新（SEC-5）。
        // 私密欄位裡的反悔鍵不該動到前一個一般欄位的學習。
        if !self.private {
            self.resolve_pending_learning(&key);
        }
        // R24：沒有組字、沒有候選窗時，Shift＋符號直接送出半形字元。
        // 有組字時照原規則插入字面，不改變組字內容。
        if let Some(ch) = Self::shift_symbol_direct(&key) {
            if self.preedit().is_empty()
                && !self.candidate_window
                && self.menu.is_none()
                && self.candidates.is_empty()
            {
                self.pending_tone = None;
                self.commit_style_text(ch.to_string());
                self.rebuild();
                return self.snapshot();
            }
        }
        if key.ctrl {
            self.pending_tone = None;
            self.press_ctrl(key);
        } else if let Some(text) = capital_letter_literal(&key) {
            // Caps Lock（或外殼送來的大寫但沒有 Shift）不是 IME 的 Shift
            // 模式：一律照字面接在組字後面，不進注音狀態機、不套
            // `shift_letter`。Shift＋字母仍走下面的風格路徑。
            self.pending_tone = None;
            if self.in_zh_lane() || self.in_ja_lane() || !self.literal_tail.is_empty() {
                // 注音／日文狀態機接不住大寫，硬送會讓整段重播；接到字面
                // 尾巴才不會動到已完成的片段，也能維持後續按鍵的順序。
                self.literal_inner(&text.to_string());
            } else {
                // 混打的英數流本來就把大寫留在字面；照一般路徑走，空白與
                // 後續小寫才會保持原本的相對順序（`ABC DEF`）。
                self.press_char(text, false);
            }
        } else if !self.style_key(&key) && !self.menu_key(&key) {
            // 組字中的 Shift＋字母是字面：保留未完成的注音與既有片段，只把字面
            // 接在最後。風格已處理的 `shift_letter`（commit／lower）先走原路徑。
            if let Some(text) = Self::shift_literal_output(&key) {
                return self.append_shift_literal(&text);
            }
            if !self.key_preprocess(&key) && self.key_policy(key) == KeyOutcome::Unchanged {
                // Tab 在沒有補全可用的字面尾巴上是 no-op：不要重建畫面，
                // 並讓引擎明確回 handled=false。
                self.key_consumed = false;
                self.sync_units();
                return self.snapshot();
            }
        } else {
            self.pending_tone = None;
        }
        // Esc 是取消：處理完就離開私密狀態，下一次按鍵再明確帶值。
        if key.code == KeyCode::Escape {
            self.private = false;
        }
        self.rebuild();
        self.snapshot()
    }

    /// 上一次 [`Session::press`] 是否真的處理了這一鍵。
    ///
    /// 只有 Tab 在混合英文沒有補全時回 `false`；引擎用它回 `handled=false`，
    /// 外殼才能把 Tab 交還應用程式。
    pub fn last_key_consumed(&self) -> bool {
        self.key_consumed
    }

    /// 切換到指定模式；清空目前組字，並丟掉先前記錄的 Shift 切換來源。
    pub fn set_mode(&mut self, mode: Mode) -> Snapshot {
        // 非鍵入口：組字被清空，§5 epoch +1，在飛的結果全部過期。
        self.bump_epoch();
        self.clear_composition();
        self.config.mode = mode;
        self.rebuild();
        self.snapshot()
    }

    /// 把 `text` 原樣接在目前組字最後，不進混打規劃。
    ///
    /// 這是英文模式與 Shift＋可列印鍵的唯一入口。字面尾巴顯示在未完成的
    /// 注音之後，`Enter` 送出整段、`Esc` 丟掉整段、`Backspace` 只刪一個
    /// 字元；候選與 suggestion 一律清空。
    pub fn literal(&mut self, text: &str) -> Snapshot {
        self.bump_epoch();
        self.literal_inner(text)
    }

    /// `literal()` 本體；`press()` 路徑已在入口 bump，不重複計。
    pub(super) fn literal_inner(&mut self, text: &str) -> Snapshot {
        if text.is_empty() {
            return self.snapshot();
        }
        self.close_candidate_ui_keep_layout();
        self.edit = None;
        self.accepted_completion = None;
        self.suggestion = None;
        self.candidates.clear();
        // 游標不在結尾時，字面要插在游標，不是固定接在整段最後。各 lane
        // 用自己的 units 表示插入點；結尾仍走下面的字面尾巴路徑。
        if self.cursor_runes() < self.rune_count() {
            let inserted = if self.in_zh_lane() {
                self.insert_zh_literal_at_cursor(text)
            } else if self.in_ja_lane()
                || self
                    .units
                    .iter()
                    .any(|unit| unit.meta == DisplayUnitMeta::Kana)
            {
                self.insert_ja_literal_at_cursor(text)
            } else {
                self.insert_mixed_text_at_cursor(text, true)
            };
            if inserted {
                return self.snapshot();
            }
        }
        // 前導開始後才收到的 literal：反引號已被引擎算進 raw，但使用者把
        // literal 插在兩者之間；把反引號留在一般組字，後續碼位才會接在
        // literal 之後，完成時也只替換真正的碼位。
        let detach_mark = self.engines.prefix().is_active()
            && !self.prefix_mark_literal
            && self.literal_tail.is_empty()
            && self.engines.prefix().raw() == "`";
        if detach_mark {
            self.clear_prefix_mark();
            self.push_literal("`");
            // `clear_prefix_mark()` 改了按鍵流；重建後 base 才不會留著舊的
            // 反引號，snapshot 也會是 `` `A `` 而不是 `` ``A ``。
            self.rebuild();
            self.prefix_mark_literal = true;
        }
        let at_end = self.cursor_runes() >= self.rune_count();
        self.literal_tail.push_str(text);
        if at_end {
            // 字面尾巴接在最後；游標原本就在結尾時跟著到新的結尾，下一次
            // 字面才不會被當成「插在尾巴前面」而切開。
            self.cursor_rune = Self::MIXED_CURSOR_END;
        }
        self.sync_units();
        self.snapshot()
    }

    /// 開啟符號選單；有最近使用的符號時從「最近」開，否則從第一個分類開。
    pub fn open_symbol_menu(&mut self) -> Snapshot {
        // 「最近」永遠是第一個分頁；沒有紀錄時第一個分頁就是「標點」。
        self.open_menu(MenuKind::Symbols, 0)
    }

    /// 依名稱開啟符號分頁；名稱不存在時回到第一個分頁。
    pub fn open_symbol_tab(&mut self, name: &str) -> Snapshot {
        let names = self.menu_tab_names(MenuKind::Symbols);
        let tab = names.iter().position(|item| *item == name).unwrap_or(0);
        self.open_menu(MenuKind::Symbols, tab)
    }

    /// 開啟表情選單，沿用上次真的選了東西的分頁。
    pub fn open_palette(&mut self) -> Snapshot {
        self.open_menu(MenuKind::Emoji, self.palette_tab)
    }

    /// 依種類開啟表情分頁；`"kaomoji"` 是顏文字，其他值開表情。
    pub fn open_emoji(&mut self, kind: &str) -> Snapshot {
        let tab = usize::from(kind == "kaomoji");
        self.open_menu(MenuKind::Emoji, tab)
    }

    /// 符號選單「最近」分頁保存的順序。
    pub fn symbol_recent(&self) -> &[String] {
        &self.symbol_recent
    }

    /// 表情選單「最近」分頁保存的順序。
    pub fn emoji_recent(&self) -> &[String] {
        &self.emoji_recent
    }

    /// 目前選單分頁的名稱；沒有開選單時回傳 `None`。
    pub fn menu_tab(&self) -> Option<&'static str> {
        let menu = self.menu?;
        self.menu_tab_names(menu.kind).get(menu.tab).copied()
    }

    /// 翻到候選的第 `page` 頁；頁面大小由目前版面決定（直向十項、四欄四十項）。
    ///
    /// 目前候選清單保留全部候選，翻頁只是把高亮移到該頁第一項；頁碼超出
    /// 範圍時不改變狀態。`PageUp`／`PageDown` 不再由輸入法處理，外殼要換頁
    /// 時直接呼叫這個方法。
    pub fn page(&mut self, page: usize) -> Snapshot {
        self.bump_epoch();
        let index = page.saturating_mul(self.page_size());
        if index < self.candidates.len() {
            self.highlighted = index;
            self.candidate_window = true;
        }
        self.rebuild();
        self.snapshot()
    }

    /// 關閉候選 UI 並回到一般打字狀態。
    ///
    /// 五個收尾欄位一起歸零：關窗、退出選取、撤銷 keep、收合四欄、清高亮。
    /// 少清任何一個都會留下 stale 狀態。需要保留欄數偏好時改用
    /// [`Session::close_candidate_ui_keep_layout`]。
    fn close_candidate_ui(&mut self) {
        self.candidate_window = false;
        self.candidate_expanded = false;
        self.navigating = false;
        self.keep_candidates = false;
        self.highlighted = 0;
    }

    /// 關閉候選 UI，但保留四欄展開偏好。
    ///
    /// 字面輸入與清空組字等路徑關窗後仍沿用使用者上次的欄數；這些站點
    /// 不能順手收合，否則下一次開窗的版面會變。
    fn close_candidate_ui_keep_layout(&mut self) {
        self.candidate_window = false;
        self.navigating = false;
        self.keep_candidates = false;
        self.highlighted = 0;
    }

    /// 只關候選窗並退出選取模式。
    ///
    /// 高亮、`keep_candidates` 與欄數由呼叫端自行決定；選單關閉、數字
    /// 選字等路徑會保留其中一兩項。
    fn close_candidate_window(&mut self) {
        self.candidate_window = false;
        self.navigating = false;
    }

    /// 把候選高亮歸零，不動窗與選取模式。
    fn clear_candidate_highlight(&mut self) {
        self.highlighted = 0;
    }

    /// 目前高亮的候選字串；沒有候選時回傳 `None`。
    pub fn highlighted_text(&self) -> Option<&str> {
        self.candidates
            .get(self.highlighted)
            .map(|candidate| candidate.surface.as_str())
    }

    /// 直接指定高亮的候選；超出範圍時回到 0。
    pub fn select(&mut self, index: usize) -> Snapshot {
        self.bump_epoch();
        if index < self.candidates.len() {
            self.highlighted = index;
            self.candidate_window = true;
        } else {
            self.clear_candidate_highlight();
        }
        self.rebuild();
        self.snapshot()
    }

    /// 是否有等待取走的字元送出結果。
    ///
    /// 引擎在按鍵後用它判斷這一鍵是否已經直接產生提交（`Shift+符號`、
    /// 選單候選），要回 `Committed` 而不是只更新組字。
    pub fn has_pending_commit(&self) -> bool {
        self.pending_commit.is_some()
    }

    /// 待提交結果是否只送出候選涵蓋的 unit range、保留其餘組字。
    ///
    /// 引擎靠它決定這一鍵要不要照樣回 `Committed`；局部送出的組字非空，
    /// 不能用 `composing()` 推斷。
    pub fn pending_commit_keeps_composition(&self) -> bool {
        self.pending_commit_keeps_composition
    }

    /// 送出的文字是否為日文；grace 的重新安裝只看內容，不看當下 lane。
    ///
    /// 單鍵 `n` 的 `ん` 是混打管線推斷出來的，`try_japanese_run()` 要求
    /// 至少兩個按鍵，因此送出時 `ja_run` 可能仍是 false；只看 lane 會漏掉
    /// 這種短かな。內容有かな，或 segments 有日文片段，都算日文。
    fn committed_is_japanese(&self, text: &str) -> bool {
        text.chars()
            .any(|ch| crate::segment::detect(ch) == Script::Kana)
            || self.segments.iter().any(|segment| segment.mode == Lang::Ja)
    }

    /// 這次 commit 後要不要重新裝 grace；空 Commit 一律不裝。
    fn grace_for_commit(&self, text: &str) -> bool {
        !text.is_empty() && self.committed_is_japanese(text)
    }

    /// 丟掉日文 lane grace。
    ///
    /// 引擎處理不經過 `Session::press()` 的輸入（Alt 組合鍵、快捷鍵、
    /// `Request::Literal`）時呼叫，避免 grace 跨過一個非羅馬字事件。
    pub fn clear_ja_lane_grace(&mut self) {
        self.bump_epoch();
        self.ja_lane_grace = false;
    }

    /// 送出目前的組字結果並清空狀態。
    ///
    /// 有 `Enter` 放進來的結果時直接回傳它；否則送出目前高亮的候選或組字
    /// 字串。沒有組字內容時回傳空字串。
    pub fn commit(&mut self) -> String {
        self.bump_epoch();
        // 取走這個欄位最後一個按鍵留下的私密狀態；提交後歸零，不跨欄位殘留。
        let private = self.private;
        self.private = false;
        let pending = self.pending_commit.take();
        let keep_composition = pending.is_some() && self.pending_commit_keeps_composition;
        self.pending_commit_keeps_composition = false;
        let from_pending = pending.is_some();
        let text = if let Some(text) = pending {
            // `stage_final_lane()` 已套過標點與中英空格，這裡只做輸出轉換。
            text
        } else if let Some(text) = self.commit_menu_choice() {
            text
        } else {
            if !private {
                self.remember_selection();
            }
            if self.in_ja_lane() {
                // 直接 commit（沒有走 Enter）也是邊界，單獨的 `n` 要在這裡
                // 變成「ん」。
                self.flush_ja_pending();
            } else if !self.in_zh_lane() {
                self.ascii.flush();
            }
            self.finalize(self.commit_text())
        };
        let text = self.output_text(text);
        // pending 路徑的 grace 已在清狀態前排進 `ja_lane_grace`；其餘路徑
        // 仍看目前的片段，日文轉換成漢字時才不會漏掉。
        let ja = if from_pending {
            !text.is_empty() && (self.ja_lane_grace || self.committed_is_japanese(&text))
        } else {
            self.grace_for_commit(&text)
        };
        if keep_composition {
            // 局部選字：被選的 range 已送出，其他 unit 留在組字。這裡只
            // 收起候選介面，不呼叫 `clear_composition()`。
            self.close_candidate_ui();
            self.mixed_target = None;
            self.mixed_choices.clear();
            self.rebuild();
        } else {
            self.clear_composition();
        }
        self.ja_lane_grace = ja;
        // SEC-5：私密欄位送出的文字不進左文（左文會餵給學習與模型前文）。
        if !private {
            self.remember_committed(&text);
        }
        text
    }

    /// 目前已送出的左文。
    pub fn committed(&self) -> &str {
        &self.committed
    }

    /// 清空組字狀態，包含尚未取走的提交結果。
    ///
    /// 已送出的左文保留；那是文件內容，不屬於組字狀態。
    pub fn reset(&mut self) {
        self.bump_epoch();
        self.pending_commit = None;
        self.pending_commit_keeps_composition = false;
        self.private = false;
        self.clear_composition();
    }

    /// 對游標所在的日文片段套用假名或英數轉換（非鍵入口，epoch +1）。
    pub fn ja_transform(&mut self, transform: live::KanaTransform) -> Snapshot {
        self.bump_epoch();
        self.ja_transform_inner(transform)
    }

    /// 切換平假名／片假名（非鍵入口，epoch +1）。
    pub fn ja_toggle_script(&mut self) -> Snapshot {
        self.bump_epoch();
        self.ja_toggle_script_inner()
    }

    /// 還原日文轉換（非鍵入口，epoch +1）。
    pub fn ja_unconvert(&mut self) -> Snapshot {
        self.bump_epoch();
        self.ja_unconvert_inner()
    }

    /// 日文神經轉換是否開啟（模型是否載入不影響這個值）。
    pub fn ja_neural_enabled(&self) -> bool {
        self.config.ja_neural.enabled
    }

    /// 日文神經轉換的累計統計；模型未載入時為 `None`。
    pub fn ja_neural_stats(&self) -> Option<NeuralStatsSnapshot> {
        self.config
            .ja_neural
            .runtime
            .as_ref()
            .map(|runtime| runtime.stats())
    }

    /// 日文逐字変換是否開啟。
    /// 對游標所在的日文片段套用假名或英數轉換。
    ///
    /// 純字串轉換，不呼叫統計解碼或模型；其他片段與讀音都不變。外殼把
    /// `F6`／`F7`／`F8`／`F9`／`F10` 對到 [`live::KanaTransform`] 即可。
    pub(super) fn ja_transform_inner(&mut self, transform: live::KanaTransform) -> Snapshot {
        if !self.script_transform_applies() {
            return self.snapshot();
        }
        if self.transform_ja_model(transform) {
            return self.snapshot();
        }
        self.clear_user_fix_for_script();
        if let Some((index, _)) = self.ja_active_span() {
            let changed = self
                .live
                .as_mut()
                .is_some_and(|live| live.transform_clause(index, transform));
            if changed {
                if let Some(live) = self.live.as_mut() {
                    if !live.sentence_mode() {
                        live.lock_through(index);
                    }
                }
                self.capture_ja_users();
                self.finish_ja_script_edit(index);
                return self.snapshot();
            }
        }
        // 候選套用後 segment 可能還沒同步（或 live 片段已被換掉），這時
        // 以顯示 unit 的讀音轉換；否則 F7 會只清掉固定、畫面不變。
        self.transform_active_unit(transform);
        self.snapshot()
    }

    /// 切換游標所在片段的平假名／全角片假名。
    ///
    /// 漢字片段先還原成讀音；切換後鎖定該片段，後續輸入不會改回去。
    pub(super) fn ja_toggle_script_inner(&mut self) -> Snapshot {
        if !self.script_transform_applies() {
            return self.snapshot();
        }
        if self.toggle_ja_model() {
            return self.snapshot();
        }
        self.clear_user_fix_for_script();
        if let Some((index, span)) = self.ja_active_span() {
            let changed = self
                .live
                .as_mut()
                .is_some_and(|live| live.toggle_script(span).is_some());
            if changed {
                if let Some(live) = self.live.as_mut() {
                    if !live.sentence_mode() {
                        live.lock_through(index);
                    }
                }
                self.capture_ja_users();
                self.finish_ja_script_edit(index);
                return self.snapshot();
            }
        }
        self.toggle_active_unit();
        self.snapshot()
    }

    /// 把游標所在片段還原成讀音，並搬回未鎖定的尾巴。
    ///
    /// 後續按鍵會從這個讀音重新切分與轉換；已鎖定的前綴保持不變。
    pub(super) fn ja_unconvert_inner(&mut self) -> Snapshot {
        if let Some((index, span)) = self.ja_active_span() {
            let changed = self
                .live
                .as_mut()
                .is_some_and(|live| live.unconvert(span).is_some());
            if changed {
                self.clear_applied_unit_override();
                self.capture_ja_users();
                self.refresh_ja_live();
                let end = self
                    .segments()
                    .get(index)
                    .map(|segment| segment.end)
                    .unwrap_or_else(|| self.base.len());
                self.set_ja_byte(end.min(self.base.len()));
            }
        }
        self.snapshot()
    }

    /// 字形轉換前先讓選過的字回到 live 讀音。
    ///
    /// 候選選字會把 unit 固定成 `User`；F7／F8 這類明確的字形轉換要以該字
    /// 的讀音重新轉換。清除必須發生在 `ja_active_span` 之前，並且重建一次
    /// 讓 `segments()` 與 live 片段同步，否則固定 unit 會讓一次轉換只清掉
    /// 固定、第二次才真的變字形。
    fn clear_user_fix_for_script(&mut self) {
        let has_user = self.applied_unit_override().is_some_and(|(units, _)| {
            units
                .iter()
                .any(|unit| unit.owner == crate::composition::Owner::User)
        });
        if has_user {
            self.clear_applied_unit_override();
            self.rebuild();
        }
    }

    /// 字形轉換是否該作用：日文 lane，或游標 unit 帶著かな讀音。
    ///
    /// 候選套用後 session 可能暫時離開日文 lane，但 unit 仍保有 `か` 這種
    /// 讀音；只看 `in_ja_lane()` 會讓 F7 在這種情況什麼都不做。注音選字
    /// （例如 `ㄨㄛˇ`）沒有かな讀音，所以不會被 F7 清掉。
    fn script_transform_applies(&self) -> bool {
        if self.in_ja_lane() {
            return true;
        }
        let Some(index) = self.active_unit_index() else {
            return false;
        };
        let Some(unit) = self.units.get(index) else {
            return false;
        };
        let kana = |ch: char| {
            ('ぁ'..='ゖ').contains(&ch)
                || ('ァ'..='ヺ').contains(&ch)
                || ch == 'ゝ'
                || ch == 'ゞ'
                || ch == 'ヽ'
                || ch == 'ヾ'
        };
        unit.reading.as_deref().is_some_and(|r| r.chars().any(kana))
            || unit.surface.chars().any(kana)
    }

    /// 游標所在顯示 unit 的索引；游標在結尾時取最後一個 unit。
    fn active_unit_index(&self) -> Option<usize> {
        if self.units.is_empty() {
            return None;
        }
        Some(
            self.unit_index_at_rune(self.cursor())
                .min(self.units.len() - 1),
        )
    }

    /// 用顯示 unit 自己的讀音做字形轉換，並把結果固定成 `User`。
    ///
    /// 這是 live 片段轉換的後備：候選套用後 `segments()` 可能是空的（或
    /// 片段索引對不上），但 `units` 一定帶著選定字的讀音。沒有這個後備，
    /// F7／F8 只會清掉固定、畫面停在原本的字。
    fn transform_active_unit(&mut self, transform: live::KanaTransform) -> bool {
        use crate::ja::live::KanaTransform;

        let Some(index) = self.active_unit_index() else {
            return false;
        };
        let Some(unit) = self.units.get(index).cloned() else {
            return false;
        };
        let text = match transform {
            KanaTransform::Hiragana | KanaTransform::Katakana | KanaTransform::HalfwidthKana => {
                unit.reading
                    .clone()
                    .filter(|reading| !reading.is_empty())
                    .unwrap_or_else(|| unit.surface.clone())
            }
            KanaTransform::FullwidthLatin | KanaTransform::HalfwidthLatin => unit.surface.clone(),
        };
        let surface = transform.apply(&text);
        if surface == unit.surface {
            return false;
        }
        let mut units = self.units.clone();
        if let Some(unit) = units.get_mut(index) {
            unit.surface = surface;
            unit.owner = crate::composition::Owner::User;
            unit.meta = match transform {
                KanaTransform::Hiragana
                | KanaTransform::Katakana
                | KanaTransform::HalfwidthKana => DisplayUnitMeta::Kana,
                KanaTransform::FullwidthLatin | KanaTransform::HalfwidthLatin => {
                    DisplayUnitMeta::Literal
                }
            };
        }
        self.override_units(units);
        true
    }

    /// 顯示 unit 版的平假名／片假名切換；語意和 `live::toggle_script` 相同。
    fn toggle_active_unit(&mut self) -> bool {
        use crate::ja::rewrite::{to_hiragana, to_katakana};

        let Some(index) = self.active_unit_index() else {
            return false;
        };
        let Some(unit) = self.units.get(index).cloned() else {
            return false;
        };
        let reading = unit
            .reading
            .clone()
            .filter(|reading| !reading.is_empty())
            .unwrap_or_else(|| unit.surface.clone());
        let has_katakana = unit
            .surface
            .chars()
            .any(|ch| ('ァ'..='ヺ').contains(&ch) || ('｡'..='ﾟ').contains(&ch));
        let has_hiragana = unit
            .surface
            .chars()
            .any(|ch| ('ぁ'..='ゖ').contains(&ch) || ch == 'ゝ' || ch == 'ゞ');
        let surface = if has_katakana {
            to_hiragana(&unit.surface)
        } else if has_hiragana {
            to_katakana(&unit.surface)
        } else {
            to_hiragana(&reading)
        };
        if surface == unit.surface {
            return false;
        }
        let mut units = self.units.clone();
        if let Some(unit) = units.get_mut(index) {
            unit.surface = surface;
            unit.owner = crate::composition::Owner::User;
            unit.meta = DisplayUnitMeta::Kana;
        }
        self.override_units(units);
        true
    }

    /// 游標所在日文片段的索引與讀音範圍。
    fn ja_active_span(&self) -> Option<(usize, crate::ja::decode::JaSpan)> {
        if !self.in_ja_lane() {
            return None;
        }
        let index = self.active_segment()?;
        let span = self.live.as_ref()?.clause_spans().get(index).cloned()?;
        // `JaSpan` 的第二個參數是長度，不是結束位置。
        Some((
            index,
            crate::ja::decode::JaSpan::new(span.start, span.end - span.start),
        ))
    }

    /// 片段選字或變換後重畫，游標停在該片段結尾。
    fn finish_ja_script_edit(&mut self, index: usize) {
        self.refresh_ja_live();
        let end = self
            .segments()
            .get(index)
            .map(|segment| segment.end)
            .unwrap_or_else(|| self.base.len());
        self.set_ja_byte(end.min(self.base.len()));
    }

    pub fn ja_live_enabled(&self) -> bool {
        self.live.as_ref().is_some_and(LiveController::enabled)
    }

    /// 逐字変換的累計統計；功能關閉時為 `None`。
    ///
    /// `conversions` 是實際呼叫轉換器的次數，`neural_requests` 是送進
    /// 神經採用器的請求數。外殼與量測用同一份計數。
    pub fn ja_live_stats(&self) -> Option<live::Stats> {
        self.live.as_ref().map(LiveController::stats)
    }

    /// debounce 是否還在等待；外殼據此安排計時器。
    pub fn ja_live_pending(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.pending() || live.idle_pending())
    }

    /// debounce 到期時間；沒有待處理轉換時為 `None`。
    pub fn ja_live_deadline(&self) -> Option<std::time::Instant> {
        let idle = self.live.as_ref().and_then(LiveController::idle_deadline);
        let debounce = self.live_plan.as_ref().and_then(|plan| plan.deadline);
        match (debounce, idle) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// 立即觸發日文停頓轉換；外殼計時器與測試共用。
    pub fn ja_live_idle(&mut self) -> Snapshot {
        // epoch 是在飛補正的請求戳記，idle 本身不 bump（與 zh_settle 同理）；
        // 真的套用 plan 時才 bump。
        // 停頓代表使用者離開剛才的輸入節奏；grace 不跨 Idle。
        self.ja_lane_grace = false;
        // 停頓是邊界：先把 pending 的單獨 `n` 變成「ん」，再讓 live 轉換。
        self.flush_ja_pending();
        let plan = match &mut self.live {
            Some(live) => {
                // §5：idle 把目前的 epoch 回報給控制器；不改讀音的鍵已讓
                // epoch 前進，在飛補正在 poll_neural 過期。
                let (plan, changed) = live.idle(self.epoch);
                changed.then_some(plan)
            }
            None => None,
        };
        if let Some(plan) = plan {
            let units = self.romaji.units().to_vec();
            let reading: String = units.iter().map(Unit::as_str).collect();
            self.apply_live_plan(&plan, &units, &reading);
            self.bump_epoch();
        }
        self.snapshot()
    }

    /// 輸入結束時把日文尚未轉換的讀音補齊。
    ///
    /// 只對非延遲整句的逐字変換有效；延遲整句模式請用
    /// [`Session::ja_live_idle`]。回傳轉換後的快照。
    pub fn ja_live_flush(&mut self) -> Snapshot {
        // 輸入結束也是邊界：先 flush pending 的單獨 `n`。
        self.flush_ja_pending();
        let plan = match self.live.as_mut() {
            Some(live) => {
                let (plan, converted) = live.flush(self.epoch);
                converted.then_some(plan)
            }
            None => None,
        };
        if let Some(plan) = plan {
            let units = self.romaji.units().to_vec();
            let reading: String = units.iter().map(Unit::as_str).collect();
            self.apply_live_plan(&plan, &units, &reading);
            self.bump_epoch();
        }
        self.snapshot()
    }

    /// 檢查日文逐字変換的 debounce 期限；到期就轉換並更新組字狀態。
    ///
    /// 期限未到或功能關閉時回傳目前快照，不改變狀態。
    pub fn tick_live(&mut self) -> Snapshot {
        let plan = match &mut self.live {
            Some(live) => {
                let (plan, converted) = live.tick();
                converted.then_some(plan)
            }
            None => None,
        };
        if let Some(plan) = plan {
            let units = self.romaji.units().to_vec();
            let reading: String = units.iter().map(Unit::as_str).collect();
            self.apply_live_plan(&plan, &units, &reading);
            self.bump_epoch();
        }
        self.snapshot()
    }

    /// 目前的完整快照。
    pub fn snapshot(&self) -> Snapshot {
        let preedit = self.composed_text();
        let byte = self.cursor_byte();
        let segments = self.segments();
        let owners = self.segment_owners(&preedit, &segments);
        let layout = self.candidate_layout();
        Snapshot {
            cursor_utf16: utf16_offset(&preedit, byte),
            cursor_rune: rune_offset(&preedit, byte),
            preedit,
            segments,
            owners,
            candidates: self.candidates.clone(),
            // ST-4：highlighted 永遠夾在候選範圍內（空清單為 0）。
            highlighted: self
                .highlighted
                .min(self.candidates.len().saturating_sub(1)),
            suggestion: self.snapshot_suggestion(),
            label: self.highlighted_label().map(str::to_string),
            navigating: self.navigating,
            rows: layout.rows(),
            columns: layout.columns(),
            menu: self.menu.map(|menu| MenuState {
                kind: menu.kind,
                title: self.menu_title().unwrap_or_default(),
                tabs: self
                    .menu_tab_names(menu.kind)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                tab: menu.tab,
            }),
        }
    }

    /// 游標位置，以 UTF-16 code unit 計算。
    pub fn cursor_utf16(&self) -> usize {
        utf16_offset(&self.composed_text(), self.cursor_byte())
    }

    /// 反悔最近一次分語言學習；回傳是否有可反悔的紀錄。
    ///
    /// 只還原共用 store 記下的語言學習（日文與後續接上的語言），不影響注音的
    /// 階層式計數。重建中組字內容後，排序會回到學習前的狀態。
    pub fn undo_learning(&mut self) -> bool {
        // 非鍵入口：排序資料可能變，§5 epoch +1，在飛的結果全部過期。
        self.bump_epoch();
        self.personal.accept_learning();
        let undone = writer::undo(&mut self.personal);
        if undone {
            // 排名資料變了，讓視窗 key 失配但保留前後已釘住的片段。
            self.zh_rank_epoch = self.zh_rank_epoch.wrapping_add(1);
            // 排名資料變了，已鎖定的文節不能沿用；重建時重新轉換。
            if let Some(live) = &mut self.live {
                live.reset();
            }
            self.rebuild();
        }
        undone
    }

    /// 撤銷與某個詞有關的學習；供 `forget` 協定請求使用。
    ///
    /// tombstone 只寫這個詞所屬語言的表（I-8：zh 的「不要」不擋 ja）；legacy
    /// 全域 `tombstones` 仍可被讀取（既有使用者資料），但不再由這裡寫入。
    pub fn forget_word(&mut self, word: &str) -> bool {
        // 非鍵入口：學習資料可能變，§5 epoch +1，在飛的結果全部過期。
        self.bump_epoch();
        self.personal.accept_learning();
        let language = self.forget_language_of(word);
        let op = LearnOp::Forget {
            language,
            word: word.to_string(),
        };
        let changed = writer::commit(&mut self.personal, &[op]).forget_changed;
        if changed {
            self.clear_candidate_highlight();
            // 排名資料變了，讓視窗 key 失配但保留前後已釘住的片段。
            self.zh_rank_epoch = self.zh_rank_epoch.wrapping_add(1);
        }
        changed
    }

    /// 決定 `forget_word` 要寫哪個語言的 tombstone。
    ///
    /// 先看哪個語言的 namespace 真的有這個詞面；注音 hierarchy（`is_learned`）
    /// 一律算成 `Zh`。都沒有時預設 `Zh`，避免把注音的「不要」誤寫成不分語言的
    /// 全域而擋到日文。
    fn forget_language_of(&self, word: &str) -> crate::personal::LanguageId {
        use crate::personal::LanguageId;
        if self.personal.language_surface_count(LanguageId::Zh, word) > 0
            || self.personal.is_learned(word)
        {
            LanguageId::Zh
        } else if self.personal.language_surface_count(LanguageId::Ja, word) > 0 {
            LanguageId::Ja
        } else {
            LanguageId::Zh
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::Owner;
    use crate::lattice::LexEntry;
    use crate::learn::writer::HierarchyKind;

    fn lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading) in [
            ("我", "ㄨㄛˇ"),
            ("想", "ㄒㄧㄤˇ"),
            ("吃", "ㄔ"),
            ("風", "ㄈㄥ"),
            ("景", "ㄐㄧㄥˇ"),
            ("風景", "ㄈㄥ ㄐㄧㄥˇ"),
            ("麻婆豆腐", "ㄇㄚˊ ㄆㄛˊ ㄉㄡˋ ㄈㄨˇ"),
            ("城市", "ㄔㄥˊ ㄕˋ"),
            ("程式", "ㄔㄥˊ ㄕˋ"),
            ("你", "ㄋㄧˇ"),
            ("宗", "ㄗㄨㄥ"),
            ("中", "ㄓㄨㄥ"),
            ("麻", "ㄇㄚˊ"),
            ("煩", "ㄈㄢˊ"),
            ("窩", "ㄨㄛ"),
            ("龍", "ㄌㄨㄥˊ"),
            ("風", "ㄈㄥ"),
            ("學", "ㄒㄩㄝˊ"),
            ("國", "ㄍㄨㄛˊ"),
            ("台", "ㄊㄞˊ"),
            ("灣", "ㄨㄢ"),
        ] {
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        lex
    }

    fn session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        Session::new(config)
    }

    fn type_syllable(session: &mut Session, reading: &str) {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for syllable in crate::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                session.press(Key::char(ch, false));
            }
        }
    }

    fn type_syllable_private(session: &mut Session, reading: &str, private: bool) {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for syllable in crate::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                let mut key = Key::char(ch, false);
                key.private = private;
                session.press(key);
            }
        }
    }

    #[test]
    fn candidate_ui_helpers_reset_only_documented_fields() {
        let mut s = session();
        s.candidate_window = true;
        s.candidate_expanded = true;
        s.navigating = true;
        s.keep_candidates = true;
        s.highlighted = 3;

        s.close_candidate_window();
        assert!(!s.candidate_window);
        assert!(!s.navigating);
        assert!(s.candidate_expanded, "只關窗不得收合四欄");
        assert!(s.keep_candidates, "只關窗不得撤銷 keep");
        assert_eq!(s.highlighted, 3, "只關窗不得清高亮");

        s.candidate_window = true;
        s.navigating = true;
        s.clear_candidate_highlight();
        assert_eq!(s.highlighted, 0);
        assert!(s.candidate_window, "只清高亮不得關窗");
        assert!(s.navigating, "只清高亮不得退出選取");

        s.candidate_expanded = true;
        s.keep_candidates = true;
        s.highlighted = 2;
        s.close_candidate_ui_keep_layout();
        assert!(!s.candidate_window);
        assert!(!s.navigating);
        assert!(!s.keep_candidates);
        assert_eq!(s.highlighted, 0);
        assert!(s.candidate_expanded, "保留欄數偏好");

        s.candidate_window = true;
        s.candidate_expanded = true;
        s.navigating = true;
        s.keep_candidates = true;
        s.highlighted = 1;
        s.close_candidate_ui();
        assert!(!s.candidate_window);
        assert!(!s.candidate_expanded);
        assert!(!s.navigating);
        assert!(!s.keep_candidates);
        assert_eq!(s.highlighted, 0);
    }

    #[test]
    fn test_commit_exactly_once() {
        let mut s = session();
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "風景");
        assert_eq!(snap.preedit, "");
        assert!(snap.candidates.is_empty());
        // 已無組字時再按 Enter 不得重複提交。
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "");
    }

    /// Shift＋符號直接送出：待提交區只取一次，重複 commit 不得再送出。
    #[test]
    fn test_shift_symbol_pending_commit_once() {
        let mut s = session();
        let snap = s.press(Key::new(KeyCode::Char('!'), Some('!'), true));
        assert_eq!(snap.preedit, "");
        assert!(s.has_pending_commit(), "Shift＋符號要排進待提交區");
        assert_eq!(s.commit(), "!");
        assert!(!s.has_pending_commit(), "取走後不得留下待提交結果");
        assert_eq!(s.commit(), "", "重複 commit 不得再送出");
    }

    /// 選單候選也是一次插入：套用後待提交區只取一次。
    #[test]
    fn test_menu_choice_pending_commit_once() {
        let mut s = session();
        let snap = s.open_symbol_menu();
        let expected = snap.candidates[0].surface.clone();
        s.choose_candidate(0).expect("選單第一項要能套用");
        assert!(s.has_pending_commit(), "選單候選要排進待提交區");
        assert!(
            s.snapshot().preedit.is_empty(),
            "一次插入不留在組字區：{:?}",
            s.snapshot().preedit
        );
        assert_eq!(s.commit(), expected);
        assert!(!s.has_pending_commit(), "取走後不得留下待提交結果");
        assert_eq!(s.commit(), "", "重複 commit 不得再送出");
    }

    #[test]
    fn test_private_keys_skip_learning_and_clear_after_commit() {
        let mut s = session();
        let before = s.personal().clone();

        type_syllable_private(&mut s, "ㄈㄥ", true);
        type_syllable_private(&mut s, "ㄐㄧㄥˇ", true);
        let mut down = Key::new(KeyCode::Down, None, false);
        down.private = true;
        s.press(down);
        let mut enter = Key::new(KeyCode::Enter, None, false);
        enter.private = true;
        s.press(enter);
        assert!(s.private, "提交前仍要記得這是私密欄位");
        assert_eq!(s.commit(), "風景");
        assert!(!s.private, "commit 後 private 必須歸零");
        assert_eq!(s.personal(), &before, "私密欄位不得寫入個人學習");

        // 下一個一般欄位的按鍵明確帶 false，要能正常學習。
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "風景");
        assert!(s.personal().is_learned("景"), "游標右側的字要學起來");
        assert_ne!(s.personal(), &before);
    }

    #[test]
    fn test_private_escape_cancels_state_without_learning() {
        let mut s = session();
        let before = s.personal().clone();
        type_syllable_private(&mut s, "ㄐㄧㄥˇ", true);
        let mut escape = Key::new(KeyCode::Escape, None, false);
        escape.private = true;
        s.press(escape);
        assert!(!s.private, "cancel 後 private 必須歸零");
        assert_eq!(s.personal(), &before);
    }

    /// rollback window：提交後立刻退格，這次學習要補償回提交前。
    #[test]
    fn test_commit_then_backspace_reverts_learning() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        // 開候選窗再送出手選，確保有明確學習紀錄。
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "景");
        assert!(s.personal().is_learned("景"));
        assert!(s.personal().has_pending_learning());

        s.press(Key::new(KeyCode::Backspace, None, false));
        assert!(!s.personal().is_learned("景"), "窗口內退格要撤銷學習");
        assert!(s.personal().uni.is_empty());
        assert!(s.personal().picked.is_empty());
        assert!(!s.personal().has_pending_learning());
    }

    /// rollback window：下一個輸入不是撤銷鍵，就把學習留下。
    #[test]
    fn test_next_input_keeps_learning() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "景");

        type_syllable(&mut s, "ㄈㄥ");
        assert!(s.personal().is_learned("景"));
        assert!(!s.personal().has_pending_learning());
    }

    /// 弱負向訊號的接線：跳過已學過的候選時記一次跳過。
    ///
    /// 連續跳過到門檻後如何降權由 `personal` 的排序測試涵蓋；這裡只確認
    /// 選字路徑真的把訊號寫進個人資料。
    #[test]
    fn test_skipping_learned_candidate_records_signal() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("井", "ㄐㄧㄥˇ", 0, 0));
        lex.push(LexEntry::new("景", "ㄐㄧㄥˇ", 40, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        writer::commit(
            &mut config.personal,
            &[LearnOp::Seed {
                word: "井".to_string(),
                units: 1.0,
            }],
        );
        let mut s = Session::new(config);

        type_syllable(&mut s, "ㄐㄧㄥˇ");
        assert_eq!(s.candidates()[0].surface, "井", "學過的詞先排第一");
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "景")
            .expect("景 是候選");
        s.select(index);
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "景");
        assert_eq!(s.personal().skip_count("井"), 1, "被跳過的學習詞記一次");
    }

    /// 弱負向訊號會自我修復：選回來一次就清掉計數。
    #[test]
    fn test_selecting_skipped_candidate_clears_skip() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("井", "ㄐㄧㄥˇ", 0, 0));
        lex.push(LexEntry::new("景", "ㄐㄧㄥˇ", 40, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut ops = vec![LearnOp::Seed {
            word: "井".to_string(),
            units: 1.0,
        }];
        for _ in 0..crate::personal::SKIP_LIMIT {
            ops.push(LearnOp::Skip {
                word: "井".to_string(),
            });
        }
        writer::commit(&mut config.personal, &ops);
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        assert_ne!(s.candidates()[0].surface, "井", "跳過 3 次的詞不再排第一");

        // 選回被跳過的詞：清掉計數，下一次回到原本優先度。
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "井")
            .expect("井 仍在候選中");
        s.select(index);
        assert_eq!(s.highlighted_text(), Some("井"));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "井");
        assert_eq!(s.personal().skip_count("井"), 0);

        type_syllable(&mut s, "ㄐㄧㄥˇ");
        assert_eq!(s.candidates()[0].surface, "井");
    }

    #[test]
    fn test_commit_accumulates_left_context() {
        let mut s = session();
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        assert_eq!(s.commit(), "風景");
        assert_eq!(s.committed(), "風景");
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.commit(), "我");
        assert_eq!(s.committed(), "風景我");
        // Enter 先放進 pending_commit 的路徑也要計入。
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "吃");
        assert_eq!(s.committed(), "風景我吃");
    }

    #[test]
    fn test_committed_left_context_is_capped() {
        let mut s = session();
        for _ in 0..80 {
            type_syllable(&mut s, "ㄈㄥ");
            type_syllable(&mut s, "ㄐㄧㄥˇ");
            s.commit();
        }
        assert_eq!(s.committed().chars().count(), MAX_LEFT_CONTEXT_UNITS);
        assert!(s.committed().ends_with("風景"), "{}", s.committed());
    }

    #[test]
    fn test_long_word_stays_merged() {
        let mut s = session();
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "風景");
        assert_eq!(snap.segments.len(), 1);
    }

    #[test]
    fn test_backspace_removes_last_syllable() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.snapshot().preedit, "我");
    }

    #[test]
    fn test_escape_clears_composition() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "");
        assert_eq!(s.commit(), "");
    }

    #[test]
    fn test_candidates_are_ranked_and_tab_moves_highlight() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        let snap = s.snapshot();
        assert!(!snap.candidates.is_empty());
        let first = snap.candidates[0].surface.clone();
        assert_eq!(snap.preedit, first);
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.highlighted(), 1 % snap.candidates.len().max(1));
    }

    #[test]
    fn test_digit_selects_candidate() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let candidates = s.candidates().to_vec();
        s.press(Key::char('2', false));
        assert_eq!(s.commit(), candidates[1].surface);
    }

    /// Caps Lock 開著、候選窗選取中，1–0 仍是選列。
    #[test]
    fn test_caps_lock_keeps_digit_selection_in_candidate_window() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let candidates = s.candidates().to_vec();
        s.press(Key::char('2', false).with_caps());
        assert_eq!(s.commit(), candidates[1].surface);
    }

    /// 原始輸入固定在第二項，數字鍵 `2` 要能直接選回原始按鍵。
    #[test]
    fn test_digit_selects_raw_input_candidate() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(s.candidates()[1].surface, "ji3", "第二項是原始輸入");
        let snap = s.press(Key::char('2', false));
        assert_eq!(snap.preedit, "ji3");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "ji3");
    }

    /// 數字鍵與 `choose_candidate` 在一般路徑要得到完全相同的結果。
    #[test]
    fn test_choose_candidate_matches_digit_selection() {
        let mut digit = session();
        type_syllable(&mut digit, "ㄐㄧㄥˇ");
        digit.press(Key::new(KeyCode::Down, None, false));
        let mut chosen = session();
        type_syllable(&mut chosen, "ㄐㄧㄥˇ");
        chosen.press(Key::new(KeyCode::Down, None, false));

        // 索引 1 是原始輸入候選。`choose_candidate` 回的是重建前的快照，
        // 兩條路徑要再重建一次才能比較同一份清單。
        let from_digit = digit.press(Key::char('2', false));
        let from_choose = chosen.choose_candidate(1).expect("索引 1 應可選");
        assert_eq!(from_choose.preedit, from_digit.preedit);
        digit.rebuild();
        chosen.rebuild();
        assert_eq!(digit.snapshot().candidates, chosen.snapshot().candidates);
        assert_eq!(chosen.commit(), digit.commit());
    }

    /// 逐字元候選：滑鼠點選與數字鍵都要只換游標右側那一個字。
    #[test]
    fn test_choose_candidate_matches_digit_in_edit_window() {
        let mut digit = two_syllable_session();
        digit.press(Key::new(KeyCode::Down, None, false));
        let mut chosen = two_syllable_session();
        chosen.press(Key::new(KeyCode::Down, None, false));
        assert!(chosen.candidate_window, "↓ 開候選窗");
        assert_eq!(chosen.snapshot().cursor_rune, 1, "結尾 ↓ 先左移一格");

        let from_digit = digit.press(Key::char('1', false));
        let from_choose = chosen.choose_candidate(0).expect("索引 0 應可選");
        assert_eq!(from_choose.preedit, from_digit.preedit);
        assert_eq!(from_choose.candidates, from_digit.candidates);
        assert_eq!(
            chosen.snapshot().preedit,
            from_choose.preedit,
            "只換片段，不送出"
        );
        assert_eq!(chosen.commit(), digit.commit());
    }

    /// Mixed 的候選只涵蓋游標右側的字；兩條路徑結果要相同。
    #[test]
    fn test_choose_candidate_matches_digit_for_cursor_target() {
        let mut digit = two_syllable_session();
        digit.press(Key::new(KeyCode::Down, None, false));
        assert!(digit.candidate_window, "↓ 開候選窗");
        let mut chosen = two_syllable_session();
        chosen.press(Key::new(KeyCode::Down, None, false));
        assert!(chosen.candidate_window);

        let from_digit = digit.press(Key::char('1', false));
        let from_choose = chosen.choose_candidate(0).expect("索引 0 應可選");
        assert_eq!(from_choose.preedit, from_digit.preedit);
        assert_eq!(from_choose.candidates, from_digit.candidates);
        assert_eq!(chosen.commit(), digit.commit());
    }

    /// 重播期間的 suppress_learn 要擋住片段候選的學習。
    #[test]
    fn suppress_learn_blocks_window_candidate_learning() {
        let mut blocked = session();
        type_syllable(&mut blocked, "ㄐㄧㄥˇ");
        blocked.press(Key::new(KeyCode::Down, None, false));
        let before = blocked.personal().clone();
        blocked.set_suppress_learn(true);
        blocked.choose_candidate(0).expect("應可套用片段候選");
        assert_eq!(
            blocked.personal(),
            &before,
            "suppress_learn 開啟時不得寫片段候選學習"
        );

        let mut learned = session();
        type_syllable(&mut learned, "ㄐㄧㄥˇ");
        learned.press(Key::new(KeyCode::Down, None, false));
        let before = learned.personal().clone();
        learned.choose_candidate(0).expect("應可套用片段候選");
        assert_ne!(
            learned.personal(),
            &before,
            "suppress_learn 關閉時仍要學習片段候選"
        );
    }

    /// 重播期間的 suppress_learn 要擋住 Down 後數字鍵的片段學習。
    #[test]
    fn suppress_learn_blocks_digit_window_learning() {
        let mut blocked = session();
        type_syllable(&mut blocked, "ㄐㄧㄥˇ");
        blocked.press(Key::new(KeyCode::Down, None, false));
        let before = blocked.personal().clone();
        blocked.set_suppress_learn(true);
        blocked.press(Key::char('1', false));
        assert_eq!(
            blocked.personal(),
            &before,
            "suppress_learn 開啟時數字鍵不得寫片段學習"
        );

        let mut learned = session();
        type_syllable(&mut learned, "ㄐㄧㄥˇ");
        learned.press(Key::new(KeyCode::Down, None, false));
        let before = learned.personal().clone();
        learned.press(Key::char('1', false));
        assert_ne!(
            learned.personal(),
            &before,
            "suppress_learn 關閉時數字鍵仍要學習"
        );
    }

    /// 重播期間的 suppress_learn 要擋住英文修正學習。
    #[test]
    fn suppress_learn_blocks_english_correction_learning() {
        let mut blocked = english_session();
        type_keys(&mut blocked, "recieve");
        blocked.press(Key::new(KeyCode::Tab, None, false));
        let index = candidate_index(&blocked, "receive").expect("receive 候選");
        blocked.select(index);
        let before = blocked.personal().clone();
        blocked.set_suppress_learn(true);
        blocked.choose_candidate(index).expect("應可套用英文修正");
        assert_eq!(
            blocked.personal(),
            &before,
            "suppress_learn 開啟時不得寫英文修正"
        );
        assert_eq!(blocked.personal().english_correction("recieve"), None);

        let mut learned = english_session();
        type_keys(&mut learned, "recieve");
        learned.press(Key::new(KeyCode::Tab, None, false));
        let index = candidate_index(&learned, "receive").expect("receive 候選");
        learned.select(index);
        let before = learned.personal().clone();
        learned.choose_candidate(index).expect("應可套用英文修正");
        assert_ne!(
            learned.personal(),
            &before,
            "suppress_learn 關閉時仍要學英文修正"
        );
        assert_eq!(
            learned.personal().english_correction("recieve"),
            Some("receive")
        );
    }

    /// 越界時 `choose_candidate` 不動狀態，對應引擎的 handled=false。
    #[test]
    fn test_choose_candidate_out_of_range_keeps_state() {
        let mut s = session();
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let before = s.snapshot();
        assert!(s.choose_candidate(999).is_none());
        assert_eq!(s.snapshot(), before);
    }

    fn two_syllable_session() -> Session {
        let mut s = session();
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s
    }

    #[test]
    fn test_without_lexicon_commits_reading() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for ch in keyboard
            .keys(&crate::zh::syllable::Syllable::parse("ㄇㄚ").unwrap())
            .unwrap()
            .chars()
        {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "ㄇㄚ");
    }

    #[test]
    fn test_ctrl_comma_inserts_fullwidth_comma() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.ctrl_punct = true;
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Char(','), Some(','), false).with_ctrl());
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我，想");
    }

    #[test]
    fn test_punctuator_inserts_mark_before_last_han() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.punct_mark = Some('，');
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "風，景");
    }

    #[test]
    fn test_commit_keeps_text_verbatim() {
        let mut s = session();
        type_syllable(&mut s, "ㄈㄥ");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "風景");
    }

    #[test]
    fn test_rerank_prefers_configured_candidate() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.rerank = Some(RerankOptions {
            weight: 1.0,
            prefer: vec!["城市".to_string()],
            prefer_score: 10.0,
        });
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄔㄥˊ");
        type_syllable(&mut s, "ㄕˋ");
        assert_eq!(s.candidates()[0].surface, "城市");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "城市");
    }

    #[test]
    fn test_fuzzy_candidates_appear_before_literal() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.fuzzy_pairs = vec![('ㄗ', 'ㄓ')];
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄗㄨㄥ");
        let surfaces: Vec<&str> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(
            surfaces,
            ["宗", "yj/ ", "中", "ㄗㄨㄥ"],
            "[0] 目前值、[1] 原始輸入，推薦與注音字面接在後面"
        );
    }

    #[test]
    fn test_forget_candidate_rebuilds_learned_window() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("景", "ㄐㄧㄥˇ", 0, 0));
        lex.push(LexEntry::new("井", "ㄐㄧㄥˇ", 5, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);

        // 手選井，讓它變成第一群；送出後重打同一個讀音。
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "井");
        s.press(Key::new(KeyCode::Enter, None, false));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "井");

        type_syllable(&mut s, "ㄐㄧㄥˇ");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(opened.candidates[0].surface, "井", "學到的井排第一");

        // ShiftDelete 忘記井之後，畫面與清單要立刻回到系統詞頻。
        let forgotten = s.press(Key::new(KeyCode::Delete, None, true));
        assert_eq!(forgotten.preedit, "景", "忘記後 preedit 立即重畫");
        assert_eq!(
            forgotten.candidates[0].surface, "景",
            "忘記的井要移出第一群"
        );
        // I-8：忘記只寫該語言自己的 tombstone，legacy 全域表不再寫。
        assert!(
            s.personal().tombstones.is_empty(),
            "ShiftDelete 忘記不寫 legacy 全域 tombstone"
        );
        assert!(
            s.personal()
                .language_tombstones
                .get(crate::personal::LanguageId::Zh.as_str())
                .is_some_and(|words| words.contains("井")),
            "ShiftDelete 忘記寫進 zh 的 tombstone 表"
        );
    }

    /// P8b：Session 的忘記只寫該語言自己的 tombstone（I-8），legacy 全域
    /// `tombstones` 不再由 forget 寫入（但舊資料仍可讀，見 learn 的測試）。
    #[test]
    fn test_forget_word_writes_language_tombstone_not_legacy() {
        use crate::personal::LanguageId;

        let mut config = SessionConfig::new(Mode::Mixed);
        let mut personal = PersonalStore::new();
        writer::commit(
            &mut personal,
            &[LearnOp::Hierarchy {
                surface: "井".to_string(),
                reading: "ㄐㄧㄥˇ".to_string(),
                syllables: 1,
                kind: HierarchyKind::Manual,
            }],
        );
        config.personal = personal;
        let mut s = Session::new(config);

        assert!(s.forget_word("井"));
        assert!(
            s.personal().tombstones.is_empty(),
            "forget 不再寫 legacy 全域 tombstone"
        );
        assert!(
            s.personal()
                .language_tombstones
                .get(LanguageId::Zh.as_str())
                .is_some_and(|words| words.contains("井")),
            "注音的「不要」寫進 zh 的 tombstone 表"
        );
        assert!(
            !s.personal()
                .language_tombstones
                .contains_key(LanguageId::Ja.as_str()),
            "zh forget 不碰 ja 的 tombstone 表"
        );
        assert!(
            s.personal().forgotten(LanguageId::Zh, "井"),
            "讀取端要看得到 zh tombstone"
        );
        assert!(
            !s.personal().forgotten(LanguageId::Ja, "井"),
            "zh forget 不擋 ja 的同形詞"
        );

        // 被動學習不能把忘記的詞學回來。
        let mut personal = s.personal().clone();
        writer::commit(
            &mut personal,
            &[
                LearnOp::Hierarchy {
                    surface: "井".to_string(),
                    reading: "ㄐㄧㄥˇ".to_string(),
                    syllables: 1,
                    kind: HierarchyKind::Passive,
                },
                LearnOp::Hierarchy {
                    surface: "井".to_string(),
                    reading: String::new(),
                    syllables: 0,
                    kind: HierarchyKind::Short,
                },
                LearnOp::Seed {
                    word: "井".to_string(),
                    units: 1.0,
                },
            ],
        );
        s.set_personal_store(personal);
        assert!(!s.personal().is_learned("井"), "忘記後被動學習不得再寫 uni");
        assert!(
            !s.personal().evidence_by_word.contains_key("井"),
            "忘記後短讀音也不得寫證據"
        );

        // 手動再選一次：清掉 zh tombstone，字可以再學。
        let mut personal = s.personal().clone();
        writer::commit(
            &mut personal,
            &[LearnOp::Hierarchy {
                surface: "井".to_string(),
                reading: "ㄐㄧㄥˇ".to_string(),
                syllables: 1,
                kind: HierarchyKind::Manual,
            }],
        );
        s.set_personal_store(personal);
        assert!(!s.personal().forgotten(LanguageId::Zh, "井"));
        assert!(s.personal().is_learned("井"), "手選可以再學");
    }

    #[test]
    fn test_fuzzy_pick_then_reopen_keeps_siblings() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.fuzzy_pairs = vec![('ㄗ', 'ㄓ')];
        let mut s = Session::new(config);
        // 打 ㄗㄨㄥ：宗（本讀音）與中（模糊音 ㄓㄨㄥ）都應在清單。
        type_syllable(&mut s, "ㄗㄨㄥ");
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "中");
        s.press(Key::new(KeyCode::Enter, None, false));
        // 選了模糊音候選「中」後重開候選窗：不能只剩中，宗（同音）要在。
        let reopened = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = reopened
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert!(
            surfaces.len() > 1,
            "選字後重開候選應多於一個，實際 {surfaces:?}"
        );
        assert!(
            surfaces.contains(&"中"),
            "重開候選應含剛選的「中」，實際 {surfaces:?}"
        );
        assert!(
            surfaces.contains(&"宗"),
            "重開候選應含同音的「宗」（模糊音另一側），實際 {surfaces:?}"
        );
    }

    #[test]
    fn test_fuzzy_candidates_survive_cursor_window() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.fuzzy_pairs = vec![('ㄗ', 'ㄓ')];
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄗㄨㄥ");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = opened
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(
            &surfaces[..3],
            ["宗", "yj/ ", "中"],
            "↓ 的逐字元候選窗也要帶入模糊音，位置與未開窗清單一致"
        );
    }

    #[test]
    fn test_learning_enabled_by_default_changes_first_candidate() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("窩", "ㄨㄛˇ", 5, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        assert!(s.config.learning, "學習預設必須開啟");
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.candidates()[0].surface, "我");
        // 開候選窗，移到「窩」，用 Enter 送出手選。
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "窩");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "窩");
        // 同一讀音再打一次：手選過的字排第一。
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.candidates()[0].surface, "窩");
    }

    #[test]
    fn test_learning_disabled_keeps_statistical_order() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("窩", "ㄨㄛˇ", 5, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.learning = false;
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "窩");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "窩");
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.candidates()[0].surface, "我");
    }

    #[test]
    fn test_default_fuzzy_pairs_cover_four_groups() {
        assert_eq!(SessionConfig::default().fuzzy_pairs, DEFAULT_FUZZY_PAIRS);
    }

    #[test]
    fn test_page_moves_highlight_to_page_start() {
        let mut lexicon = InMemoryLexicon::new();
        for (index, surface) in ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"]
            .iter()
            .chain(["子", "丑"].iter())
            .enumerate()
        {
            lexicon.push(LexEntry::new(*surface, "ㄐㄧ", index as i32, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon));
        config.max_candidates = 20;
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄐㄧ");
        s.page(1);
        assert_eq!(s.highlighted(), PAGE_SIZE, "翻頁把高亮移到頁首");
        assert_eq!(
            s.highlighted_text(),
            s.candidates().get(PAGE_SIZE).map(|c| c.surface.as_str())
        );
    }

    /// 18 個同音候選、頁面 10 項：第二頁按 `1` 選第 11 個，不是第 1 個。
    #[test]
    fn test_digit_on_second_page_selects_page_offset() {
        let mut s = two_page_candidates_session();
        type_syllable(&mut s, "ㄕˋ");
        assert_eq!(
            s.candidates().len(),
            20,
            "要剛好兩頁：19 個詞典候選＋原始按鍵（目前值已在詞典候選內）"
        );
        s.press(Key::new(KeyCode::Down, None, false));
        s.page(1);
        assert_eq!(s.current_page(), 1, "page(1) 到第二頁");
        assert_eq!(s.page_size(), 10);

        let want = s.candidates()[10].surface.clone();
        s.press(Key::char('1', false));
        assert_eq!(s.commit(), want, "第二頁的 1 是第 11 個候選");
    }

    /// 頁碼由 `highlighted / page_size` 推導：同頁內移動高亮後，數字鍵仍以
    /// 頁首為基準。
    #[test]
    fn test_digit_selection_uses_page_derived_from_highlight() {
        let mut s = two_page_candidates_session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.page(1);
        assert_eq!(s.highlighted(), 10);
        s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(s.highlighted(), 11);

        let want = s.candidates()[11].surface.clone();
        s.press(Key::char('2', false));
        assert_eq!(s.commit(), want, "頁內第 2 項是索引 11");
    }

    /// 四欄時數字鍵只選目前直排的列號：欄 2 列 3 按 5，選欄 2 列 5。
    #[test]
    fn test_digit_selects_row_in_current_column() {
        let mut s = many_candidates_session(50);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        s.select(12);
        assert_eq!(s.candidate_layout().cell(12), (2, 1), "欄 2、列 3");

        let want = s.candidates()[14].surface.clone();
        s.press(Key::char('5', false));
        assert_eq!(s.commit(), want, "欄 2 列 5");
    }

    /// 左右鍵在直排之間移動，列號不變。
    #[test]
    fn test_arrow_left_right_switches_column_same_row() {
        let mut s = many_candidates_session(50);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        s.select(12);
        assert_eq!(s.candidate_layout().cell(12), (2, 1));

        let right = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(right.highlighted, 22, "欄 3、列 3");
        assert_eq!(s.candidate_layout().cell(right.highlighted), (2, 2));
        let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(left.highlighted, 12, "回到欄 2、列 3");
    }

    /// 直向模式按數字鍵選頁內該列。
    #[test]
    fn test_digit_in_vertical_mode_selects_item() {
        let mut s = many_candidates_session(25);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.select(3);
        assert_eq!(s.candidate_layout().cell(3), (3, 0));

        let want = s.candidates()[4].surface.clone();
        s.press(Key::char('5', false));
        assert_eq!(s.commit(), want, "直向第 5 項");
    }

    /// 四欄時 ↓ 走過欄邊界：第 1 欄第 10 列 -> 第 2 欄第 1 列。
    #[test]
    fn test_down_crosses_column_boundary() {
        let mut s = many_candidates_session(50);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        s.select(9);
        assert_eq!(s.candidate_layout().cell(9), (9, 0));
        let next = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(next.highlighted, 10, "跨到第 2 欄第一列");
        assert_eq!(s.candidate_layout().cell(next.highlighted), (0, 1));
    }

    /// 四欄時 ↑ 反向走過欄邊界：第 2 欄第 1 列 -> 第 1 欄第 10 列。
    #[test]
    fn test_up_crosses_column_boundary_backwards() {
        let mut s = many_candidates_session(50);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        s.select(10);
        let prev = s.press(Key::new(KeyCode::Up, None, false));
        assert_eq!(prev.highlighted, 9, "回到第 1 欄最後一列");
        assert_eq!(s.candidate_layout().cell(prev.highlighted), (9, 0));
    }

    /// 直向時 ↓ 到頁尾不是循環，而是下一頁第一項；最後一頁停住。
    #[test]
    fn test_vertical_down_at_page_end_crosses_page() {
        let mut s = default_cap_candidates_session(90);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.select(9);
        let next = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(next.highlighted, 10, "第 10 項接到第 11 項");
        assert_eq!(s.current_page(), 1, "順便換到第 2 頁");

        let last = s.candidates().len() - 1;
        s.select(last);
        let end = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(end.highlighted, last, "最後一項停住，不回捲");
    }

    /// 直向（未展開）25 項：↓ 跨頁時 page 跟著 highlighted 走，
    /// 畫面顯示第 11–20 項，不是停在第 0 頁。
    #[test]
    fn test_vertical_down_crosses_page_and_updates_page() {
        // 上限設剛好 25，讓清單正好 25 項（否則解碼器會多帶一條字面候選）。
        let mut s = many_candidates_session(25);
        type_syllable(&mut s, "ㄕˋ");
        assert_eq!(s.candidates().len(), 25);
        // 現行手感：第一次 ↓ 只開窗／進入選取，之後每按一次移動一項。
        s.press(Key::new(KeyCode::Down, None, false));
        for _ in 0..10 {
            s.press(Key::new(KeyCode::Down, None, false));
        }
        let snap = s.snapshot();
        assert_eq!(snap.highlighted, 10, "第 11 項");
        assert_eq!(snap.columns, 1);
        assert_eq!(s.current_page(), 1, "page 由 highlighted 推導");
        let size = s.page_size();
        assert_eq!(s.current_page() * size, 10, "可見頁起點是索引 10");
        assert_eq!(s.current_page() * size + size, 20, "可見頁顯示 11–20 項");
    }

    /// 再按 ↓ 10 次：索引 20、page 2（最後一頁只有 21–25 項）。
    #[test]
    fn test_vertical_down_twenty_times_reaches_page_two() {
        let mut s = many_candidates_session(25);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        for _ in 0..20 {
            s.press(Key::new(KeyCode::Down, None, false));
        }
        let snap = s.snapshot();
        assert_eq!(snap.highlighted, 20, "第 21 項");
        assert_eq!(s.current_page(), 2, "page 2");
        let start = s.current_page() * s.page_size();
        assert_eq!(start, 20);
        assert_eq!(
            s.candidates().len() - start,
            7,
            "最後一頁顯示 21–27 項（25 個詞典候選＋目前值＋原始按鍵）"
        );
    }

    /// 換頁 API 不改變目前欄數。
    #[test]
    fn test_page_api_keeps_column_count() {
        let mut s = many_candidates_session(50);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(s.snapshot().columns, 4);

        let page = s.page(1);
        assert_eq!(page.columns, 4, "page(1) 維持四欄");
        assert_eq!(page.rows, 10);
        assert_eq!(page.highlighted, 40, "換到下一頁頁首");
    }

    /// 預設上限是量測後的 200；四欄一頁 40 項一定填得滿，且還有後續頁。
    #[test]
    fn test_candidate_cap_allows_four_columns() {
        assert_eq!(
            DEFAULT_MAX_CANDIDATES, 200,
            "預設上限固定 200，量測見 docs/port/candidate-unify.md"
        );
        let page =
            crate::candidate_layout::DEFAULT_ROWS * crate::candidate_layout::EXPANDED_COLUMNS;
        assert!(
            DEFAULT_MAX_CANDIDATES >= page,
            "預設上限 {DEFAULT_MAX_CANDIDATES} 不足四欄一頁 {page}"
        );

        let mut s = default_cap_candidates_session(90);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        let expanded = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(expanded.columns, 4);
        assert!(
            s.candidates().len() >= page,
            "預設上限下四欄要排得滿一頁，實際 {} 項",
            s.candidates().len()
        );
        // 新排序：[0] 目前值、[1] 原始按鍵，詞典候選從第 3 項開始。
        assert_eq!(s.candidates()[0].surface, "字");
        let raw = crate::zh::keyboard::Keyboard::standard()
            .keys(
                &crate::zh::syllable::parse_reading("ㄕˋ")
                    .into_iter()
                    .next()
                    .expect("一個音節"),
            )
            .expect("音節有按鍵");
        assert_eq!(s.candidates()[1].surface, raw, "第二項是原始按鍵");
        // 推薦段要精確是 40 個單字詞典候選，順序照解碼。
        let ranked: Vec<String> = s.candidates()[2..]
            .iter()
            .take(40)
            .map(|candidate| candidate.surface.clone())
            .collect();
        let want: Vec<String> = (1..41).map(candidate_surface).collect();
        assert_eq!(ranked, want, "推薦段內容與順序");
    }

    /// `ㄧˋ` 這種多候選音節在 k=200 時候選數 > 40，四欄第一頁仍能翻到第二頁。
    #[test]
    fn test_many_candidates_exceed_forty_at_cap() {
        let mut s = default_cap_candidates_session_for("ㄧˋ", 120);
        type_syllable(&mut s, "ㄧˋ");
        assert!(
            s.candidates().len() > 40,
            "k=200 時 ㄧˋ 應超過四欄一頁，實際 {} 項",
            s.candidates().len()
        );
        // 直向第 2 頁仍正常。
        s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(s.page(1).highlighted, 10);
        // 四欄：從第一頁翻到第二頁（索引 40）。
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(s.snapshot().columns, 4);
        let second = s.page(1);
        assert_eq!(second.highlighted, 40, "四欄第 2 頁頁首");
        assert_eq!(second.columns, 4);
    }

    /// 直向仍是一頁十項。
    #[test]
    fn test_vertical_page_size_is_ten() {
        let mut s = default_cap_candidates_session(90);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(s.snapshot().columns, 1);
        assert_eq!(s.page_size(), 10);
        assert_eq!(s.page(1).highlighted, 10);
    }

    /// 四欄時一頁四十項。
    #[test]
    fn test_four_column_page_size_is_forty() {
        let mut s = default_cap_candidates_session(90);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(s.page_size(), 40);
        assert_eq!(s.snapshot().columns, 4);
        assert_eq!(s.snapshot().rows, 10);
    }

    /// 四欄時 page(1) 直接到第 41 項；↓ 仍可在頁內跨欄。
    #[test]
    fn test_page_api_after_forty() {
        let mut s = default_cap_candidates_session(90);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));

        s.select(9);
        assert_eq!(
            s.press(Key::new(KeyCode::Down, None, false)).highlighted,
            10
        );
        s.select(39);
        let page = s.page(1);
        assert_eq!(page.highlighted, 40, "page(1) 到第 41 項");
        assert_eq!(page.columns, 4);
        s.select(39);
        let cross = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(cross.highlighted, 40, "↓ 從第 40 項接到第 41 項");
    }

    /// 候選不足一頁時，超出範圍的數字鍵被吃掉，狀態不變。
    #[test]
    fn test_digit_beyond_candidate_count_keeps_state() {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in ["甲", "乙", "丙"].iter().enumerate() {
            lex.push(LexEntry::new(*surface, "ㄕˋ", index as i32, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.max_candidates = DEFAULT_MAX_CANDIDATES;
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        let before = s.snapshot();

        let after = s.press(Key::char('9', false));
        assert_eq!(after.preedit, before.preedit, "組字不變");
        assert_eq!(after.candidates, before.candidates, "候選不變");
        assert_eq!(after.highlighted, 0, "高亮不變");
        assert!(after.navigating, "仍在選取模式，沒有退回注音鍵");
    }

    /// 同音候選剛好 18 個的注音 session。
    fn two_page_candidates_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in "是事市試式世室士視示適勢誓釋逝飾侍嗜".chars().enumerate()
        {
            lex.push(LexEntry::new(
                surface.to_string(),
                "ㄕˋ",
                index as i32 * 10,
                0,
            ));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.max_candidates = DEFAULT_MAX_CANDIDATES;
        Session::new(config)
    }

    /// 指定數量的同音候選；測四欄與換頁時需要超過一頁 40 項。
    /// 測試用的單字候選；從「字」開始遞增，確保一個顯示字元就是一個 unit。
    fn candidate_surface(index: usize) -> String {
        char::from_u32(0x5b57 + index as u32)
            .expect("單字候選")
            .to_string()
    }

    fn many_candidates_session(count: usize) -> Session {
        let mut lex = InMemoryLexicon::new();
        for index in 0..count {
            lex.push(LexEntry::new(
                candidate_surface(index),
                "ㄕˋ",
                index as i32,
                0,
            ));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.max_candidates = count.max(1);
        Session::new(config)
    }

    /// 同上，但保留預設候選上限；測上限本身用。
    fn default_cap_candidates_session(count: usize) -> Session {
        default_cap_candidates_session_for("ㄕˋ", count)
    }

    /// 指定讀音與數量的同音候選，保留預設上限。
    fn default_cap_candidates_session_for(reading: &str, count: usize) -> Session {
        let mut lex = InMemoryLexicon::new();
        for index in 0..count {
            lex.push(LexEntry::new(
                candidate_surface(index),
                reading.to_string(),
                index as i32,
                0,
            ));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        Session::new(config)
    }

    fn mixed_session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        Session::new(config)
    }

    fn type_keys(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            session.press(key);
        }
    }

    /// Caps Lock 開著時打一串鍵；`text` 仍是基礎字元，caps 走旗標。
    fn type_caps_keys(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false).with_caps()
            } else {
                Key::char(ch, false).with_caps()
            };
            session.press(key);
        }
    }

    /// 對照 `TestAutomaticMixedChineseEnglishChinese`：英數鍵在注音組字中
    /// 由聲調鍵或空白決定是中文還是英文。
    #[test]
    fn test_automatic_mixed_chinese_english_chinese() {
        for (keys, want) in [
            ("ji3hellot ", "我hello吃"),
            ("helloji3", "hello我"),
            ("t ", "吃"),
            ("a86z06", "麻煩"),
            ("ji3hello worldji3", "我hello world我"),
        ] {
            let mut s = mixed_session();
            type_keys(&mut s, keys);
            let snap = s.press(Key::new(KeyCode::Enter, None, false));
            assert_eq!(s.commit(), want, "{keys:?}");
            assert_eq!(snap.preedit, "");
        }
    }

    /// 對照 `TestMixedCompleteEnglishWordKeepsSpace`：完整英文詞接空白保留
    /// 空白，組得成注音的字尾讓給中文。
    #[test]
    fn test_mixed_complete_english_word_keeps_space() {
        for (keys, want) in [
            ("hello ", "hello "),
            ("helloji ", "hello窩"),
            ("ji3hello ji3", "我hello 我"),
        ] {
            let mut s = mixed_session();
            type_keys(&mut s, keys);
            assert_eq!(s.snapshot().preedit, want, "{keys:?}");
            s.press(Key::new(KeyCode::Enter, None, false));
            assert_eq!(s.commit(), want, "{keys:?}");
        }
    }

    #[test]
    fn test_mixed_english_suggestion_opens_candidate_window() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut s = Session::new(config);
        type_keys(&mut s, "ji3hellp");
        assert_eq!(s.snapshot().preedit, "我hellp");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, "我hellp", "Tab 只能開窗，不能直接套用");
        assert!(tab.navigating, "Tab 要進入選取模式");
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert_eq!(surfaces.first().map(String::as_str), Some("hellp"));
        assert_eq!(surfaces.get(1).map(String::as_str), Some("hello"));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.snapshot().preedit, "我hello");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我hello");
    }

    /// 含本任務路徑所需讀音的混合 session；`su` 的注音前綴需要 ㄋㄧ 可查。
    fn mixed_zhuyin_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading) in [
            ("你", "ㄋㄧˇ"),
            ("好", "ㄏㄠˇ"),
            ("這", "ㄓㄜˋ"),
            ("尼", "ㄋㄧ"),
        ] {
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        Session::new(config)
    }

    /// `su` 是未完成的注音前綴：英文補全只留在提示，數字鍵補聲調而非選補全。
    #[test]
    fn test_su_prefix_tone_key_wins_over_digit_selection() {
        let mut s = mixed_zhuyin_session();
        type_keys(&mut s, "su");
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(
            !surfaces
                .iter()
                .any(|text| text.starts_with("su") && text.len() > 2),
            "未完成注音不該有英文補全候選：{surfaces:?}"
        );
        // 新外殼不再在數字前補 Down；直接打完聲調與後續音節。
        type_keys(&mut s, "3cl3");
        assert_eq!(s.snapshot().preedit, "你好");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "你好");
    }

    /// `5k4` 不回歸：數字是聲調鍵，完成 ㄓㄜˋ。
    #[test]
    fn test_5k4_tone_key_not_regressed() {
        let mut s = mixed_zhuyin_session();
        type_keys(&mut s, "5k4");
        assert_eq!(s.snapshot().preedit, "這");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "這");
    }

    /// 英文前綴不是注音：Tab 開候選窗，數字鍵套用補全；沒有補全時 Tab 不處理。
    #[test]
    fn test_hello_tab_opens_candidates_and_digit_applies() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut s = Session::new(config);
        type_keys(&mut s, "hellp");
        assert_eq!(s.snapshot().suggestion, None, "按鍵路徑不算拼字修正");
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(!surfaces.iter().any(|text| text == "hello"), "{surfaces:?}");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, "hellp", "Tab 開窗但不套用");
        assert!(tab.navigating && !tab.candidates.is_empty(), "{tab:?}");
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(surfaces.iter().any(|text| text == "hello"), "{surfaces:?}");
        type_keys(&mut s, "2");
        assert_eq!(s.snapshot().preedit, "hello");
        // 完整英文詞沒有補全，Tab 交還應用程式。
        let before = s.snapshot();
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, before.preedit);
        assert!(!s.last_key_consumed(), "沒有補全時 Tab 不得吃掉");
    }

    /// 混合英文沒有補全時，Tab 不改畫面也不吃掉按鍵。
    #[test]
    fn test_mixed_tab_without_completion_is_not_consumed() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut s = Session::new(config);
        type_keys(&mut s, "zzzz");
        assert!(s.snapshot().suggestion.is_none(), "測試字串不能有補全");
        let before = s.snapshot();
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, before.preedit, "Tab 不得改組字");
        assert!(!tab.navigating, "沒有補全不得開選取模式");
        assert!(!s.last_key_consumed(), "沒有補全時 Tab 要交還應用程式");
    }

    /// 固定英文詞表的設定；拼字候選權重決定清單順序。
    fn english_completion_config() -> SessionConfig {
        let words: Vec<crate::mixed::Word> = [("hello", 3.0), ("help", 2.0), ("hell", 1.0)]
            .into_iter()
            .map(|(word, weight)| crate::mixed::Word::new(word, weight))
            .collect();
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.english = Some(std::sync::Arc::new(crate::mixed::English::new(Some(
            crate::mixed::Dictionary::new(words),
        ))));
        config
    }

    /// 固定英文詞表的 session；拼字候選權重決定清單順序。
    fn english_completion_session() -> Session {
        Session::new(english_completion_config())
    }

    fn surfaces(session: &Session) -> Vec<String> {
        session
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect()
    }

    /// 一般英文按鍵不掃拼字修正；Tab 開窗才掃一次。
    #[test]
    fn test_english_press_defers_spelling_corrections() {
        let mut s = english_completion_session();
        crate::mixed::reset_correction_calls();
        type_keys(&mut s, "zzzzqqqqxxxx");
        assert_eq!(
            crate::mixed::correction_calls(),
            0,
            "按鍵路徑不得呼叫拼字修正"
        );
        let mut s = english_completion_session();
        crate::mixed::reset_correction_calls();
        type_keys(&mut s, "hellp");
        assert_eq!(crate::mixed::correction_calls(), 0, "hellp 同樣延後");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(
            crate::mixed::correction_calls(),
            1,
            "Tab 開窗只算一次拼字修正"
        );
    }

    /// `hellp` 的清單固定是字面、補全、兩個更正；不含單字元或全形拆解。
    /// 不是完整詞時高亮直接落在第一個建議。
    #[test]
    fn test_english_candidate_list_shape() {
        let mut s = english_completion_session();
        type_keys(&mut s, "hellp");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, "hellp", "Tab 只開窗，不能直接套用");
        assert!(tab.navigating, "Tab 要進入選取模式");
        assert_eq!(tab.highlighted, 1, "hellp 不是完整詞，要高亮 hello");
        assert_eq!(
            surfaces(&s),
            vec!["hellp", "hello", "help", "hell"],
            "清單只放字面與真正的補全詞"
        );
        // 第一次 Enter 套用高亮項，組字還在；第二次才送出。
        let first = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(first.preedit, "hello", "第一次 Enter 直接換成 hello");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "hello");
    }

    /// 字面本身是完整詞時，高亮留在字面，Tab＋Enter 不會換成別的詞。
    #[test]
    fn test_english_tab_keeps_complete_word_highlight() {
        let words: Vec<crate::mixed::Word> = [("hello", 3.0), ("hellos", 2.0)]
            .into_iter()
            .map(|(word, weight)| crate::mixed::Word::new(word, weight))
            .collect();
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.english = Some(std::sync::Arc::new(crate::mixed::English::new(Some(
            crate::mixed::Dictionary::new(words),
        ))));
        let mut s = Session::new(config);
        type_keys(&mut s, "hello");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert!(tab.navigating, "完整詞仍可開補全窗");
        assert_eq!(tab.highlighted, 0, "完整詞要高亮字面");
        assert_eq!(surfaces(&s)[0], "hello");
        assert!(surfaces(&s).contains(&"hellos".to_string()));
        let first = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(first.preedit, "hello", "Tab＋Enter 要保留 hello");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "hello");
    }

    /// 高亮在第一個建議後，↓ 要能移到下一個建議。
    #[test]
    fn test_english_tab_highlight_moves_to_next_suggestion() {
        let mut s = english_completion_session();
        type_keys(&mut s, "hellp");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(surfaces(&s)[s.highlighted()], "hello");
        s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(surfaces(&s)[s.highlighted()], "help");
    }

    /// 移到 `hell` 後套用：第一次 Enter 的 preedit 是 `hell`，第二次才 commit。
    #[test]
    fn test_english_enter_is_two_stage() {
        let mut s = english_completion_session();
        type_keys(&mut s, "hellp");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.highlighted, 1, "hellp 先高亮 hello");
        for _ in 0..2 {
            s.press(Key::new(KeyCode::Down, None, false));
        }
        assert_eq!(s.highlighted(), 3, "↓ 移到 hell");
        let first = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(first.preedit, "hell", "第一次 Enter 只套用候選");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "hell", "第二次 Enter 才送出");
    }

    /// 實機路徑：`hellp` 後切英文再打 `x`，組字保留；↓ 開候選後
    /// 第一次 Enter 只套用高亮，第二次才送出。
    #[test]
    fn test_down_enter_after_shift_literal_is_two_stage() {
        let mut s = english_completion_session();
        type_keys(&mut s, "hellp");
        // 外殼可能送大寫鍵碼，也可能送小寫鍵碼配 shift；兩者都保留組字。
        s.press(Key::char('x', true));
        assert_eq!(s.snapshot().preedit, "hellpX", "Shift 字面不能清掉組字");
        let down = s.press(Key::new(KeyCode::Down, None, false));
        assert!(down.navigating, "↓ 要開候選窗");
        assert!(
            down.candidates
                .first()
                .is_some_and(|candidate| candidate.surface == "X"),
            "高亮第一項是 Shift 字面：{:?}",
            down.candidates
        );

        let first = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(first.preedit, "hellpX", "第一次 Enter 只套用高亮");
        assert!(s.pending_commit.is_none(), "第一次 Enter 不能送出");
        assert!(!s.candidate_window, "套用後關窗");

        let second = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(second.preedit, "", "第二次 Enter 才清空組字");
        assert_eq!(s.commit(), "hellpX", "第二次才送出整段");
    }

    /// 英文 run 的 Tab 固定出拼字建議，沒有對應的設定項。
    #[test]
    fn test_english_tab_completion_needs_no_setting() {
        let mut s = Session::new(english_completion_config());
        type_keys(&mut s, "hellp");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert!(tab.navigating, "預設設定按 Tab 要直接開候選");
        assert_eq!(tab.highlighted, 1, "hellp 要高亮第一個建議");
        assert!(
            surfaces(&s).contains(&"hello".to_string()),
            "Tab 要出拼字建議：{:?}",
            surfaces(&s)
        );
    }

    /// `sug` 已不是合法注音前綴，Down + 數字照舊選英文候選。
    #[test]
    fn test_sug_digit_selects_english_candidate() {
        let mut s = mixed_zhuyin_session();
        type_keys(&mut s, "sug");
        // 整段英文補全由 Tab 明確開啟；↓ 只對游標字母，不再冒充整詞。
        s.press(Key::new(KeyCode::Tab, None, false));
        // 補全候選來自英文詞表；詞表是不是完整取決於資料包，CI 上可能只有
        // 內建原型詞。這裡不假設固定索引，挑第一個比 `sug` 長的英文補全。
        let candidates = s.candidates();
        let (index, expected) = candidates
            .iter()
            .enumerate()
            .find(|(_, candidate)| {
                candidate.surface.starts_with("sug") && candidate.surface.chars().count() > 3
            })
            .map(|(index, candidate)| (index, candidate.surface.clone()))
            .expect("sug 應該有英文補全候選");
        assert!(index < 9, "測試只按 1 到 9 選候選，實際索引 {index}");
        type_keys(&mut s, &(index + 1).to_string());
        assert_eq!(s.snapshot().preedit, expected);
        assert_ne!(s.snapshot().preedit, "sug3");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), expected);
    }

    /// `ji3hellp` 不回歸：注音完成後英文補全改由 Tab 開候選窗。
    #[test]
    fn test_ji3hellp_completion_not_regressed() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut s = Session::new(config);
        type_keys(&mut s, "ji3hellp");
        assert_eq!(s.snapshot().preedit, "我hellp");
        let tab = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(tab.preedit, "我hellp", "Tab 只開窗");
        assert!(tab.navigating);
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.snapshot().preedit, "我hello");
    }

    /// 對照 `TestCJKLatinSpaceInMixedInput`：組字區照打的顯示，送出時才補空格。
    #[test]
    fn test_cjk_latin_space_in_mixed_input() {
        for (keys, off, on) in [
            ("ji3hellot ", "我hello吃", "我 hello 吃"),
            ("ji3hello su3", "我hello 你", "我 hello 你"),
        ] {
            for space in [false, true] {
                let mut config = SessionConfig::new(Mode::Mixed);
                config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
                config.cjk_latin_space = space;
                let mut s = Session::new(config);
                type_keys(&mut s, keys);
                assert_eq!(s.snapshot().preedit, off, "{keys:?}");
                s.press(Key::new(KeyCode::Enter, None, false));
                assert_eq!(s.commit(), if space { on } else { off }, "{keys:?}");
            }
        }
    }

    #[test]
    fn test_simplified_output_converts_commit_only() {
        // 引擎生產路徑用編進 ht-core 的 tw2s，不讀資料根目錄的 opencc/。
        let converter = crate::zhconv::tw2s_embedded().expect("內建 tw2s 字典");
        let mut config = SessionConfig::new(Mode::Mixed);
        let mut lex = lexicon();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("灣", "ㄨㄢ", 0, 0));
        lex.push(LexEntry::new("設", "ㄕㄜˋ", 0, 0));
        lex.push(LexEntry::new("定", "ㄉㄧㄥˋ", 0, 0));
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.simplified = Some(converter);
        let mut s = Session::new(config);
        assert!(!s.output_simplified(), "預設不轉簡體");

        // 關閉時原樣送出，組字預覽也保持繁體。
        type_syllable(&mut s, "ㄊㄞˊ");
        type_syllable(&mut s, "ㄨㄢ");
        assert_eq!(s.snapshot().preedit, "台灣");
        assert_eq!(s.commit(), "台灣");

        // 開啟後，一般 commit 路徑轉成簡體；預覽仍是繁體。
        s.set_output_simplified(true);
        assert!(s.output_simplified());
        type_syllable(&mut s, "ㄕㄜˋ");
        type_syllable(&mut s, "ㄉㄧㄥˋ");
        assert_eq!(s.snapshot().preedit, "設定");
        assert_eq!(s.commit(), "设定");

        // Enter 先放進 pending_commit 的路徑也要轉換。
        type_syllable(&mut s, "ㄊㄞˊ");
        type_syllable(&mut s, "ㄨㄢ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台湾");

        // 再關閉就回到繁體。
        s.set_output_simplified(false);
        type_syllable(&mut s, "ㄊㄞˊ");
        type_syllable(&mut s, "ㄨㄢ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台灣");
    }

    #[test]
    fn test_output_simplified_without_converter_stays_off() {
        let mut s = session();
        s.set_output_simplified(true);
        assert!(!s.output_simplified(), "沒有轉換器時不得宣告開啟");
    }

    #[test]
    fn test_reset_clears_pending_commit() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        s.reset();
        assert_eq!(s.commit(), "");
        assert_eq!(s.snapshot().preedit, "");
    }

    /// 對照 `TestSymbolMenuTabs`：反引號從標點開，Tab／Shift＋Tab 換分頁，
    /// 選了就插入目前組字尾端。
    #[test]
    fn test_symbol_menu_tabs() {
        let mut s = session();
        let snap = s.open_symbol_menu();
        assert_eq!(s.menu_tab(), Some("標點"));
        assert_eq!(snap.candidates[0].surface, "，");
        assert!(snap.candidates.len() > PAGE_SIZE);
        let menu = snap.menu.as_ref().expect("開選單要帶 menu 狀態");
        assert_eq!(menu.kind, MenuKind::Symbols);
        assert_eq!(menu.title, "標點 · Tab → 括號引號");
        assert_eq!(menu.tabs.first().map(String::as_str), Some("標點"));
        assert_eq!(menu.tab, 0);

        let mut seen = Vec::new();
        for _ in 0..symbols::TABS.len() {
            seen.push(s.menu_tab().unwrap_or(""));
            s.press(Key::new(KeyCode::Tab, None, false));
        }
        assert_eq!(
            seen,
            ["標點", "括號引號", "數學", "箭頭", "圖形", "編號", "注音"]
        );
        assert_eq!(s.menu_tab(), Some("標點"), "Tab 頭尾相接");

        let snap = s.press(Key::new(KeyCode::ShiftTab, None, true));
        assert_eq!(s.menu_tab(), Some("注音"), "Shift＋Tab 往前");
        assert_eq!(snap.menu.as_ref().map(|menu| menu.tab), Some(6));

        type_syllable(&mut s, "ㄨㄛˇ");
        s.open_symbol_menu();
        assert_eq!(s.snapshot().preedit, "我", "開選單不動組字");
        s.press(Key::char('7', false)); // 標點分頁第 7 項是「；」
        assert_eq!(s.commit(), "我；");
        assert_eq!(s.symbol_recent(), ["；"]);
    }

    /// 選單開著時上下鍵只在目前分頁內移動，Enter 插入一次並關閉。
    #[test]
    fn test_symbol_menu_arrows_and_enter() {
        let mut s = session();
        let snap = s.open_symbol_menu();
        assert_eq!(snap.highlighted, 0);
        assert_eq!(snap.menu.as_ref().map(|menu| menu.tab), Some(0));

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.highlighted, 1, "↓ 在目前分頁內往下");
        assert_eq!(snap.menu.as_ref().map(|menu| menu.tab), Some(0), "不換分頁");
        let snap = s.press(Key::new(KeyCode::Up, None, false));
        assert_eq!(snap.highlighted, 0, "↑ 回到上一項");

        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert!(snap.menu.is_none(), "Enter 後關閉選單");
        assert!(snap.candidates.is_empty());
        assert_eq!(s.commit(), "，", "只插入高亮的一項");
    }

    /// 對照 `TestSymbolMenuRecentTab`：有紀錄時從「最近」開，只放一頁。
    #[test]
    fn test_symbol_menu_recent_tab() {
        let mut s = session();
        s.open_symbol_menu();
        s.press(Key::char('1', false)); // 「，」
        assert_eq!(s.commit(), "，");
        assert_eq!(s.symbol_recent(), ["，"]);
        let snap = s.open_symbol_menu();
        assert_eq!(s.menu_tab(), Some(symbols::RECENT));
        assert_eq!(snap.candidates.len(), 1);
        assert_eq!(snap.candidates[0].surface, "，");

        // Esc 關閉選單，保留原本組字。
        type_syllable(&mut s, "ㄨㄛˇ");
        s.open_symbol_menu();
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "我");
        assert!(s.menu_tab().is_none(), "Esc 只關選單");
    }

    /// 前身 `symbolGroups` 會用到的鍵盤標點與多字元符號都要在選單目錄裡。
    #[test]
    fn test_symbol_menu_keeps_every_keyboard_symbol() {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for key in "<>?:\"!~[]{}\\()&'^_".chars() {
            if let Some(punct) = keyboard.punct(key) {
                assert!(
                    symbols::contains(punct),
                    "符號選單少了鍵盤 {key:?} 的 {punct:?}"
                );
            }
        }
        for item in ["……", "——", "←", "→", "↑", "↓"] {
            assert!(symbols::contains(item), "符號選單少了 {item:?}");
        }
    }

    /// 對照 `TestPaletteDirectSelectionAndEscapes` 的表情選單：由外殼呼叫
    /// `open_palette` 開啟，Tab 換顏文字，選了就記下最近使用。
    #[test]
    fn test_emoji_palette_selection_and_recent() {
        let mut s = session();
        let snap = s.open_palette();
        assert_eq!(s.menu_tab(), Some("emoji"));
        assert_eq!(snap.candidates[0].surface, "=");
        assert_eq!(snap.candidates[1].surface, "😀");

        s.press(Key::char('2', false)); // 第二項「😀」
        assert_eq!(s.commit(), "😀");
        assert_eq!(s.emoji_recent(), ["😀"]);

        s.open_palette();
        assert_eq!(s.menu_tab(), Some("emoji"));
        assert_eq!(s.candidates()[1].surface, "😀", "最近使用的排前面");

        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.menu_tab(), Some("kaomoji"));
        s.press(Key::char('1', false));
        assert_eq!(s.commit(), "(^_^)");
        assert_eq!(s.emoji_recent(), ["😀", "(^_^)"]);

        // 下次直接開在上次選用的分頁。
        s.open_palette();
        assert_eq!(s.menu_tab(), Some("kaomoji"));
    }

    /// 等號是字面標點；選單第一項的「=」不會被記成最近使用的表情。
    #[test]
    fn test_emoji_palette_equals_is_literal() {
        let mut s = session();
        let snap = s.press(Key::char('=', false));
        assert_eq!(snap.preedit, "=", "一般標點照字面插入");
        assert!(s.menu_tab().is_none(), "等號不再開表情選單");
        assert_eq!(s.commit(), "=");

        // 選單第一項仍是等號；選它不記最近使用。
        s.open_palette();
        s.press(Key::char('1', false));
        assert_eq!(s.commit(), "=");
        assert!(s.emoji_recent().is_empty());
    }

    /// 全形數字：混合模式的英數字面候選提供 `０-９` 變體。
    ///
    /// 英文直出模式已移除；等價路徑是混合模式待定英數按鍵的寬度候選。
    #[test]
    fn test_full_width_digit_candidates() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "123".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "123");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.candidates()[1].surface, "１２３");
        s.press(Key::char('2', false));
        assert_eq!(s.commit(), "１２３");
    }

    /// 單按 Shift 由外殼處理；引擎只回快照，不切換核心模式也不清組字。
    #[test]
    fn test_snapshot_keeps_mixed_composition() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        type_syllable(&mut s, "ㄨㄛˇ");
        let before = s.snapshot().preedit;
        assert_eq!(s.mode(), Mode::Mixed);
        assert_eq!(s.snapshot().preedit, before, "切英文不清緩衝");
        assert_eq!(s.mode(), Mode::Mixed);
        assert_eq!(s.snapshot().preedit, before);
    }

    /// 混合輸入中真正的日文片段也一樣：外殼切換不改變核心狀態。
    #[test]
    fn test_snapshot_keeps_japanese_run() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(LiveTestSource(
            Vec::new(),
        )))));
        let mut s = Session::new(config);
        type_ja(&mut s, "watashi");
        let before = s.snapshot().preedit;
        assert_eq!(before, "わたし", "要先建立 romaji → kana 的日文片段");
        assert!(s.ja_run, "這段組字必須是日文推斷出來的 ja_run");

        assert_eq!(s.mode(), Mode::Mixed);
        assert_eq!(s.snapshot().preedit, before, "切英文後日文片段仍在");
        assert_eq!(s.mode(), Mode::Mixed);
        assert_eq!(s.snapshot().preedit, before, "切回中文後日文片段仍在");
    }

    /// 送出日文後的第一個羅馬字仍走日文，不從注音 `ㄙ` 重新開始。
    #[test]
    fn test_committed_japanese_keeps_romaji_lane() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(LiveTestSource(
            Vec::new(),
        )))));
        let mut s = Session::new(config);
        type_ja(&mut s, "watashi");
        assert!(s.ja_run, "先建立日文推斷");
        assert_eq!(s.commit(), "わたし");

        let snap = s.press(Key::char('n', false));
        assert_eq!(snap.preedit, "ん", "n 要留在日文 lane");
        assert!(!snap.preedit.contains('ㄙ'), "n 不能變成注音 ㄙ");
        let snap = s.press(Key::char('a', false));
        assert_eq!(snap.preedit, "な");
    }

    /// 日文 lane 收到數字：結束推斷，把數字交回混打，不當成注音聲調。
    #[test]
    fn test_nontone_digit_in_japanese_run_returns_to_mixed() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(LiveTestSource(
            Vec::new(),
        )))));
        let mut s = Session::new(config);
        type_ja(&mut s, "watashi");
        assert!(s.ja_run, "先建立日文推斷");
        let snap = s.press(Key::char('1', false));
        assert!(!s.ja_run, "數字要結束日文推斷");
        assert!(
            snap.preedit.ends_with('1'),
            "數字留在字面：{}",
            snap.preedit
        );
        assert!(
            !snap.preedit.contains('ˇ'),
            "日文 lane 的數字不能變成聲調：{}",
            snap.preedit
        );
    }

    /// 標準注音鍵盤的 3／4／6／7 是聲調鍵；日文 lane 要把它們當普通數字，
    /// 下一鍵（空白）也不能把孤立的數字補成聲調符號。
    #[test]
    fn test_tone_digits_in_japanese_run_stay_literal() {
        for digit in ['3', '4', '6', '7'] {
            let mut config = SessionConfig::new(Mode::Mixed);
            config.ja = Some(Arc::new(JaDecoder::new(Arc::new(LiveTestSource(
                Vec::new(),
            )))));
            let mut s = Session::new(config);
            type_ja(&mut s, "watashi");
            assert!(s.ja_run, "{digit}：先建立日文推斷");
            let snap = s.press(Key::char(digit, false));
            assert!(!s.ja_run, "{digit}：數字要結束日文推斷");
            assert!(
                snap.preedit.ends_with(digit),
                "{digit}：數字留在字面：{}",
                snap.preedit
            );
            // 聲調鍵的差別在下一鍵：注音路徑會把孤立數字換成聲調符號。
            let spaced = s.press(Key::new(KeyCode::Space, None, false));
            assert!(
                spaced.preedit.ends_with(&format!("{digit} ")),
                "{digit}：空白要照字面接在數字後：{}",
                spaced.preedit
            );
            for tone in ['ˇ', 'ˋ', 'ˊ', '˙'] {
                assert!(
                    !spaced.preedit.contains(tone),
                    "{digit}：日文 lane 的數字不能變成聲調 {tone}：{}",
                    spaced.preedit
                );
            }
            assert!(
                s.pending_tone.is_none(),
                "{digit}：日文 lane 不該留下待補聲調"
            );
        }
    }

    /// NonConvert 拆回讀音；Convert 交給核心開候選，不再被外殼擋掉。
    #[test]
    fn test_convert_keys_reach_the_japanese_run() {
        let source = LiveTestSource(vec![
            ja_entry("東京", "とうきょう", 1_000),
            ja_entry("に", "に", 500),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        let mut s = Session::new(config);
        type_ja(&mut s, "toukyou");
        assert_eq!(s.snapshot().preedit, "東京");
        let converted = s.press(Key::new(KeyCode::Convert, None, false));
        assert!(
            converted.composing(),
            "Convert 要由核心處理並保留組字：{}",
            converted.preedit
        );
        let plain = s.press(Key::new(KeyCode::NonConvert, None, false));
        assert!(
            plain.preedit.contains("とうきょう"),
            "NonConvert 要拆回讀音：{}",
            plain.preedit
        );
    }

    /// 引擎一律停在 Mixed，沒有其他輸入模式。
    #[test]
    fn test_mixed_is_the_only_mode() {
        let s = english_session();
        assert_eq!(s.mode(), Mode::Mixed);
    }

    /// 外部 `set_mode` 後仍停在 Mixed。
    #[test]
    fn test_set_mode_stays_mixed() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        s.set_mode(Mode::Mixed);
        assert_eq!(s.mode(), Mode::Mixed);
    }

    /// 沒有 Shift 的大寫字母（Caps Lock 或外殼送來的 text）一律是字面英文，
    /// 接在未完成的注音後面，不能進注音狀態機。
    #[test]
    fn test_uppercase_without_shift_is_literal() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        assert_eq!(s.snapshot().preedit, "台ㄨㄢ");
        let snap = s.press(Key::char('A', false));
        assert_eq!(snap.preedit, "台ㄨㄢA");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台ㄨㄢA");
    }

    /// Caps Lock 旗標只改字面大小寫，不改變路由：w96j0 的 w、j 仍是注音鍵。
    #[test]
    fn test_caps_lock_w96j0_stays_zhuyin() {
        let mut caps = session();
        type_caps_keys(&mut caps, "w96j0");
        let caps_snap = caps.snapshot();

        let mut plain = session();
        type_keys(&mut plain, "w96j0");
        assert_eq!(
            caps_snap.preedit,
            plain.snapshot().preedit,
            "Caps Lock 不能把注音鍵變成英文字面"
        );
        assert_eq!(caps_snap.preedit, "台ㄨㄢ");

        // 補上一聲（空白）後完成同一個詞，Caps Lock 不影響轉換結果。
        let mut caps = session();
        type_caps_keys(&mut caps, "w96j0");
        caps.press(Key::new(KeyCode::Space, None, false).with_caps());
        assert_eq!(caps.snapshot().preedit, "台灣");
        caps.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(caps.commit(), "台灣");
    }

    /// Caps Lock 的英文 run 最後留下字面時才轉大寫。
    #[test]
    fn test_caps_lock_latin_run_becomes_uppercase() {
        let mut caps = session();
        type_caps_keys(&mut caps, "hello");
        assert_eq!(caps.snapshot().preedit, "HELLO");
        caps.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(caps.commit(), "HELLO ");

        let mut plain = session();
        type_keys(&mut plain, "hello");
        plain.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(plain.commit(), "hello ", "Caps Lock 關閉時行為不變");
    }

    /// Caps Lock＋Shift 照系統反轉成小寫；Shift 字面的既有行為不變。
    #[test]
    fn test_caps_lock_shift_letter_is_lowercase() {
        for text in ['a', 'A'] {
            let mut s = session();
            type_keys(&mut s, "w96j0");
            let snap = s.press(Key::char(text, true).with_caps());
            assert_eq!(snap.preedit, "台ㄨㄢa", "text={text}");
        }

        let mut plain = session();
        type_keys(&mut plain, "w96j0");
        let snap = plain.press(Key::char('A', true));
        assert_eq!(snap.preedit, "台ㄨㄢA", "Caps Lock 關閉時 Shift+A 仍是大寫");
    }

    /// 混打的英文待定按鍵後面接沒有 Shift 的大寫，兩者直接相連。
    #[test]
    fn test_uppercase_after_english_literal() {
        let mut s = session();
        type_keys(&mut s, "abc");
        assert_eq!(s.snapshot().preedit, "abc");
        let snap = s.press(Key::char('X', false));
        assert_eq!(snap.preedit, "abcX");
    }

    /// 大寫不能讓已轉換的片段重播；只接在目前組字後面。
    #[test]
    fn test_uppercase_does_not_replay_composition() {
        let mut s = session();
        type_keys(&mut s, "ji3");
        assert_eq!(s.snapshot().preedit, "我");
        let snap = s.press(Key::char('B', false));
        assert_eq!(snap.preedit, "我B");
    }

    /// 小寫字母仍走注音，不受大寫字面規則影響。
    #[test]
    fn test_lowercase_still_uses_zhuyin() {
        let mut s = session();
        type_keys(&mut s, "w96");
        assert_eq!(s.snapshot().preedit, "台");
    }

    /// 「字面 A ＋注音＋字面 B」：字面尾巴要維持在注音之後，不能和前面的
    /// 字面黏在同一個插入點。
    #[test]
    fn test_literal_zhuyin_literal_keeps_order() {
        let mut s = session();
        s.press(Key::char('中', false));
        type_syllable(&mut s, "ㄨㄛˇ");
        s.literal("X");
        let snap = s.press(Key::new(KeyCode::Char('a'), Some('A'), true));
        assert_eq!(snap.preedit, "中我XA");
    }

    /// 候選窗開著時按 Shift＋字母：先關窗再附加字面，preedit 長度與游標要一致。
    #[test]
    fn test_shift_literal_with_candidate_window_is_ignored() {
        let mut s = session();
        type_keys(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(!s.snapshot().candidates.is_empty(), "↓ 要開候選窗");

        let snap = s.press(Key::new(KeyCode::Char('a'), Some('A'), true));
        assert_eq!(snap.preedit, "我", "候選窗開著時 Shift＋字母不得插入");
        assert!(snap.navigating, "窗仍開著");
    }

    /// 候選窗開著時 Shift＋字母也要被擋下，不能偷偷改成 literal。
    #[test]
    fn test_shift_literal_after_candidate_window_keeps_window() {
        let mut s = session();
        type_keys(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(s.snapshot().navigating, "↓ 進入候選選取");

        let snap = s.press(Key::new(KeyCode::Char('a'), Some('A'), true));
        assert!(!snap.candidates.is_empty(), "候選窗不能關");
        assert!(snap.navigating);
        assert_eq!(snap.preedit, "我");
        assert!(!snap.preedit.contains('A'), "不得插入 literal");
    }

    /// 字面與一般按鍵交錯時，每段字面保有自己的位置：`abcXdYe`，不會兩段
    /// 字面都黏在第一個插入點。
    #[test]
    fn test_interleaved_literals_keep_their_own_positions() {
        let mut s = session();
        for ch in "abc".chars() {
            s.press(Key::char(ch, false));
        }
        s.literal("X");
        s.press(Key::char('d', false));
        s.literal("Y");
        let snap = s.press(Key::char('e', false));
        assert_eq!(snap.preedit, "abcXdYe");
    }

    /// 組字中按 Shift＋字母是字面：未完成的注音要留在原處，不能整段重播成
    /// 原始按鍵。
    #[test]
    fn test_shift_literal_keeps_pending_zhuyin() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        assert_eq!(s.snapshot().preedit, "台ㄨㄢ");

        // 外殼送來的 Shift+A：鍵碼是小寫 `a`，`text` 是大寫、`shift` 為 true。
        let snap = s.press(Key::new(KeyCode::Char('a'), Some('A'), true));
        assert_eq!(snap.preedit, "台ㄨㄢA");
        assert!(snap.candidates.is_empty(), "字面輸入不產生候選");

        // 另一種外殼編碼：鍵碼本身就是大寫。
        let snap = s.press(Key::char('B', true));
        assert_eq!(snap.preedit, "台ㄨㄢAB");
    }

    /// 連續 Shift 字面要依序接在已完成與未完成的注音後面，Backspace 只刪
    /// 一個字面字元。
    #[test]
    fn test_shift_literal_keeps_completed_syllables() {
        let mut s = session();
        type_keys(&mut s, "su3");
        assert_eq!(s.snapshot().preedit, "你");

        let snap = s.press(Key::new(KeyCode::Char('a'), Some('A'), true));
        assert_eq!(snap.preedit, "你A");
        let snap = s.press(Key::new(KeyCode::Char('b'), Some('B'), true));
        assert_eq!(snap.preedit, "你AB");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "你A", "Backspace 只刪一個字面字元");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "你");
    }

    /// 英文模式的字面尾巴依序附加；下一個按鍵把尾巴併回組字時不得把英文
    /// 搬到最前面。
    #[test]
    fn test_english_literal_appends_in_order() {
        let mut s = session();
        for ch in "abc".chars() {
            s.press(Key::char(ch, false));
        }
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "abc");

        // Shift 大寫字母是字面尾巴；下一個鍵才把它併回一般組字。
        let snap = s.literal("X");
        assert_eq!(snap.preedit, "abcX");

        let snap = s.press(Key::char('4', false));
        assert_eq!(snap.preedit, "abcX4", "字面尾巴不得被搬到最前面");
    }

    /// 中文未完成注音後面切英文再打字，字面要接在注音之後，不能整段重播。
    #[test]
    fn test_english_literal_after_zh_syllable() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        for ch in "abc".chars() {
            s.literal(&ch.to_string());
        }
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "台ㄨㄢabc");
    }

    /// 既有片段的相對順序不因字面尾巴併回組字而改變。
    #[test]
    fn test_literal_does_not_move_existing_text() {
        let mut s = session();
        for ch in "abc".chars() {
            s.press(Key::char(ch, false));
        }
        s.literal("X");
        let snap = s.press(Key::char('4', false));
        assert_eq!(snap.preedit, "abcX4");
        assert!(
            snap.preedit.starts_with("abcX"),
            "前面的英文片段順序不變：{:?}",
            snap.preedit
        );
    }

    /// 字面輸入接在未完成的注音後面，不重新規劃前面的中文，也不鎖定任何片段。
    #[test]
    fn test_literal_appends_after_unfinished_zhuyin_without_user_owners() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        assert_eq!(s.snapshot().preedit, "台ㄨㄢ");
        let snap = s.literal("A");
        assert_eq!(snap.preedit, "台ㄨㄢA");
        assert!(snap.candidates.is_empty(), "字面輸入不產生候選");
        assert!(snap.suggestion.is_none(), "字面輸入不產生 suggestion");
        assert!(
            !snap.owners.contains(&Owner::User),
            "字面輸入不得鎖定片段：{:?}",
            snap.owners
        );
        assert_eq!(s.press(Key::new(KeyCode::Enter, None, false)).preedit, "");
        assert_eq!(s.commit(), "台ㄨㄢA");
    }

    /// 切英文後再打英文字面，同一段繼續；Enter 送整段、Esc 丟整段。
    #[test]
    fn test_english_literal_keeps_buffer_and_commits_whole_segment() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        let snap = s.literal("hello");
        assert_eq!(snap.preedit, "台ㄨㄢhello");
        assert!(snap.candidates.is_empty());
        assert!(snap.suggestion.is_none());
        assert!(!snap.owners.contains(&Owner::User));

        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台ㄨㄢhello");

        type_keys(&mut s, "w96j0");
        s.literal("hello");
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "");
        assert_eq!(s.commit(), "");
    }

    /// 英文模式的空白是字面空白，Backspace 只刪一個字元。
    #[test]
    fn test_english_literal_space_and_backspace() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        s.literal("hello");
        let snap = s.literal(" ");
        assert_eq!(snap.preedit, "台ㄨㄢhello ");
        assert_eq!(s.literal("world").preedit, "台ㄨㄢhello world");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "台ㄨㄢhello worl");
        assert!(snap.candidates.is_empty());
    }

    /// 英文模式組字中：Enter 送出整段、組字清空。
    #[test]
    fn test_english_enter_commits_composition() {
        let mut s = session();
        s.literal("abc");
        assert_eq!(s.snapshot().preedit, "abc");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "");
        assert_eq!(s.commit(), "abc");
    }

    /// 英文模式組字中：Backspace 只刪一個字元，不送出。
    #[test]
    fn test_english_backspace_deletes_one_rune_only() {
        let mut s = session();
        s.literal("abc");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "ab");
        assert!(s.pending_commit.is_none(), "Backspace 不得順便送出");
        assert!(!snap.preedit.is_empty(), "刪完仍要在組字中");
    }

    /// 英文模式組字只剩一個字元：Backspace 清空組字，不送出空字串。
    #[test]
    fn test_english_backspace_on_last_rune_does_not_commit() {
        let mut s = session();
        s.literal("a");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "");
        assert!(s.pending_commit.is_none(), "刪到空也不得送出");
        assert!(s.snapshot().preedit.is_empty());
    }

    /// 英文模式組字中：Esc 只清掉組字，不送出。
    #[test]
    fn test_english_escape_discards_composition() {
        let mut s = session();
        s.literal("abc");
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "");
        assert!(s.pending_commit.is_none(), "Esc 只清組字，不得送出");
    }

    /// 英文模式沒有補全建議：Tab 不送出、不改組字、也不進選取模式。
    #[test]
    fn test_english_tab_is_noop_without_suggestion() {
        let mut s = session();
        s.literal("abc");
        let snap = s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(snap.preedit, "abc");
        assert!(s.pending_commit.is_none(), "Tab 不得送出");
        assert!(snap.suggestion.is_none());
        assert!(snap.candidates.is_empty(), "Tab 不得讓候選冒出來");
        assert!(!snap.navigating, "英文模式組字中 Tab 不該進選取模式");
        assert!(!s.last_key_consumed(), "沒有補全時 Tab 要交還應用程式");
        assert_eq!(s.snapshot().preedit, "abc");
    }

    /// 中文組字後切英文再打字：四個特殊鍵都照英文模式規則處理，
    /// Enter 送出整段（含前面的中文緩衝）。
    #[test]
    fn test_english_keys_with_zh_composition_retained() {
        let enter = |s: &mut Session| {
            let snap = s.press(Key::new(KeyCode::Enter, None, false));
            assert_eq!(snap.preedit, "");
            assert_eq!(s.commit(), "台ㄨㄢabc");
        };
        let backspace = |s: &mut Session| {
            let snap = s.press(Key::new(KeyCode::Backspace, None, false));
            assert_eq!(snap.preedit, "台ㄨㄢab");
            assert!(s.pending_commit.is_none(), "Backspace 不得順便送出");
        };
        let escape = |s: &mut Session| {
            let snap = s.press(Key::new(KeyCode::Escape, None, false));
            assert_eq!(snap.preedit, "");
            assert!(s.pending_commit.is_none(), "Esc 只清組字，不得送出");
        };
        let tab = |s: &mut Session| {
            let snap = s.press(Key::new(KeyCode::Tab, None, false));
            assert_eq!(snap.preedit, "台ㄨㄢabc");
            assert!(s.pending_commit.is_none(), "Tab 不得送出");
            assert!(!snap.navigating, "英文模式組字中 Tab 不該進選取模式");
        };
        for check in [enter, backspace, escape, tab] {
            let mut s = session();
            type_keys(&mut s, "w96j0");
            s.literal("abc");
            assert_eq!(s.snapshot().preedit, "台ㄨㄢabc");
            check(&mut s);
        }
    }

    /// 取兩次快照都保留整段緩衝，owners 仍是 Auto。
    #[test]
    fn test_snapshot_twice_keeps_literal_buffer() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        s.literal("hello");
        for _ in 0..2 {
            let snap = s.snapshot();
            assert_eq!(snap.preedit, "台ㄨㄢhello");
            assert!(!snap.owners.contains(&Owner::User));
        }
    }

    /// Shift 字面不影響游標回到中文段之後的選字。
    #[test]
    fn test_literal_keeps_chinese_segment_editable() {
        let mut s = session();
        type_keys(&mut s, "w96j0");
        s.literal("A");
        // 完成未完成的注音後游標才能回到「台」。
        s.press(Key::new(KeyCode::Space, None, false));
        assert!(s.move_cursor_to(0));
        assert!(!s.candidates.is_empty(), "游標回到台仍要有候選");
        let before = s.snapshot().preedit;
        assert!(before.ends_with('A'), "字面尾巴要留在組字最後：{before:?}");
        assert!(!s.snapshot().owners.contains(&Owner::User));
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::char('1', false));
        let after = s.snapshot().preedit;
        assert!(after.ends_with('A'), "選字不得吃掉字面尾巴：{after:?}");
        assert!(
            s.snapshot().owners.contains(&Owner::User),
            "使用者選過的字才由既有的所有權機制鎖定"
        );
    }

    /// 英文拼錯時，候選在原字後面補上拼字建議；打對的字沒有拼字建議。
    #[test]
    fn test_english_candidates_include_spelling_suggestions() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "recieve".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Tab, None, false));
        let surfaces: Vec<&str> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(surfaces.first().copied(), Some("recieve"));
        let at = surfaces
            .iter()
            .position(|text| *text == "receive")
            .expect("要有 receive 的拼字建議");
        assert!(at > 0, "拼字建議要排在原字後面：{surfaces:?}");

        let mut correct = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "hello".chars() {
            correct.press(Key::char(ch, false));
        }
        let alternatives: Vec<&str> = correct
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .filter(|text| text.len() == 5 && !text.eq_ignore_ascii_case("hello"))
            .collect();
        assert!(
            alternatives.is_empty(),
            "打對的字不該有建議：{alternatives:?}"
        );
    }

    fn english_session() -> Session {
        // 混合模式需要注音詞典才會把打不成注音的短字判成英文；英文直出
        // 模式已移除，這裡用等價的 Mixed 設定重現原本的英文候選路徑。
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        Session::new(config)
    }

    fn candidate_index(session: &Session, surface: &str) -> Option<usize> {
        session
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == surface)
    }

    fn accept_english(session: &mut Session, surface: &str) -> String {
        // 拼字修正在按鍵路徑延後，選之前先按 Tab 開窗；開窗後直接指定
        // 高亮再按數字鍵，不能再按 Down 把高亮多移一格。
        session.press(Key::new(KeyCode::Tab, None, false));
        let index = candidate_index(session, surface).expect("候選要有指定的字面");
        session.select(index);
        let digit = char::from_digit((index % crate::session::PAGE_SIZE) as u32 + 1, 10)
            .expect("候選在頁內");
        session.press(Key::char(digit, false));
        session.commit()
    }

    /// 接受 `recieve → receive` 後，再打同一個拼法時字面仍第一，學到的修正排第二。
    #[test]
    fn test_english_learned_correction_follows_the_literal() {
        let mut s = english_session();
        type_keys(&mut s, "recieve");
        assert_eq!(accept_english(&mut s, "receive"), "receive");

        type_keys(&mut s, "recieve");
        assert_eq!(s.candidates()[0].surface, "recieve", "字面永遠第一");
        assert_eq!(s.candidates()[1].surface, "receive", "學過的修正排第二");
    }

    /// 連續跳過學過的修正 3 次後不再優先，但仍在候選中。
    #[test]
    fn test_english_skip_demotes_learned_correction() {
        let mut s = english_session();
        type_keys(&mut s, "recieve");
        assert_eq!(accept_english(&mut s, "receive"), "receive");

        for _ in 0..crate::personal::SKIP_LIMIT {
            type_keys(&mut s, "recieve");
            assert_eq!(accept_english(&mut s, "recieve"), "recieve");
        }

        type_keys(&mut s, "recieve");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.candidates()[0].surface, "recieve", "字面永遠第一");
        assert!(
            s.personal().skip_count("recieve") >= crate::personal::SKIP_LIMIT,
            "學過的修正已被跳過而降權"
        );
        assert!(
            candidate_index(&s, "receive").is_some(),
            "降權不是刪除，修正仍要留在候選裡"
        );
    }

    /// 跳過降權之後手選一次修正，下一次就恢復第一。
    #[test]
    fn test_english_manual_choice_restores_learned_correction() {
        let mut s = english_session();
        type_keys(&mut s, "recieve");
        assert_eq!(accept_english(&mut s, "receive"), "receive");
        for _ in 0..crate::personal::SKIP_LIMIT {
            type_keys(&mut s, "recieve");
            assert_eq!(accept_english(&mut s, "recieve"), "recieve");
        }
        type_keys(&mut s, "recieve");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(
            s.candidates()[0].surface,
            "recieve",
            "字面永遠排第一，學習修正接在後面"
        );
        assert_ne!(candidate_index(&s, "receive"), Some(0));

        assert_eq!(accept_english(&mut s, "receive"), "receive");
        type_keys(&mut s, "recieve");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.candidates()[0].surface, "recieve");
        assert_eq!(candidate_index(&s, "receive"), Some(1), "學過的修正排第二");
    }

    /// 5 個字母的拼法只記錄證據，排序維持原樣。
    #[test]
    fn test_english_short_correction_records_only() {
        let mut s = english_session();
        type_keys(&mut s, "hellp");
        assert_eq!(accept_english(&mut s, "hello"), "hello");
        assert_eq!(
            s.personal().english_correction("hellp"),
            None,
            "短於最短觸發長度只記錄"
        );

        type_keys(&mut s, "hellp");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.candidates()[0].surface, "hellp");
        assert!(
            candidate_index(&s, "hello").is_some(),
            "內建拼字建議不受學習影響"
        );
    }

    /// 沒有學習紀錄時，英文候選與改動前相同：原字第一，拼字建議在後面。
    #[test]
    fn test_english_without_learning_keeps_existing_order() {
        let mut s = english_session();
        type_keys(&mut s, "recieve");
        s.press(Key::new(KeyCode::Tab, None, false));
        assert_eq!(s.candidates()[0].surface, "recieve");
        assert!(candidate_index(&s, "receive").is_some());

        let mut correct = english_session();
        type_keys(&mut correct, "hello");
        let candidates = correct.candidates();
        assert_eq!(candidates[0].surface, "hello", "原字仍是第一");
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.source != CandidateSource::Personal),
            "沒有學習紀錄時不得出現個人化候選"
        );
        // 打對的完整單字不該有拼字建議；更長的前綴補完照舊。
        let same_length: Vec<&str> = candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .filter(|text| {
                text.chars().count() == 5
                    && text.chars().all(|ch| ch.is_ascii_alphabetic())
                    && !text.eq_ignore_ascii_case("hello")
            })
            .collect();
        assert!(same_length.is_empty(), "拼字建議：{same_length:?}");
        for candidate in &candidates[1..] {
            assert!(
                candidate.surface.to_lowercase().starts_with("hello"),
                "補完要以原字開頭：{candidate:?}"
            );
        }
    }

    /// 混合模式的待定英文詞也能看到拼字建議，選了就取代原按鍵。
    #[test]
    fn test_mixed_candidates_include_spelling_suggestions() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut s = Session::new(config);
        type_keys(&mut s, "recieve");
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(
            !surfaces.iter().any(|text| text == "receive"),
            "按鍵路徑不得先算拼字建議：{surfaces:?}"
        );
        s.press(Key::new(KeyCode::Tab, None, false));
        let surfaces: Vec<String> = s
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert_eq!(surfaces.first().map(String::as_str), Some("recieve"));
        let at = surfaces
            .iter()
            .position(|text| text == "receive")
            .expect("要有 receive 的拼字建議");
        assert!(at > 0, "拼字建議要排在原字後面：{surfaces:?}");

        let at = candidate_index(&s, "receive").expect("要有 receive 的拼字建議");
        s.select(at);
        let digit =
            char::from_digit((at % crate::session::PAGE_SIZE) as u32 + 1, 10).expect("候選在頁內");
        s.press(Key::char(digit, false));
        assert_eq!(s.snapshot().preedit, "receive");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "receive");
    }

    /// 最小日文詞條來源，讓日文 session 不必載入 pack 也能轉換。
    struct LiveTestSource(Vec<crate::ja::lexicon::JaEntry<'static>>);

    impl crate::ja::decode::JaWordSource for LiveTestSource {
        fn longest_reading_units(&self) -> usize {
            self.0.iter().map(|entry| entry.units()).max().unwrap_or(0)
        }

        fn matches<'a>(
            &'a self,
            reading: &[char],
            start: usize,
            out: &mut dyn FnMut(crate::ja::decode::JaWordMatch<'a>),
        ) {
            for entry in &self.0 {
                let units: Vec<char> = entry.reading.chars().collect();
                let end = start + units.len();
                if end > reading.len() || reading[start..end] != units[..] {
                    continue;
                }
                out(crate::ja::decode::JaWordMatch {
                    end,
                    entry: entry.clone(),
                    left_id: None,
                    right_id: None,
                });
            }
        }

        fn exact<'a>(&'a self, reading: &[char]) -> Vec<crate::ja::lexicon::JaEntry<'a>> {
            self.0
                .iter()
                .filter(|entry| entry.reading.chars().eq(reading.iter().copied()))
                .cloned()
                .collect()
        }

        fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<crate::ja::lexicon::JaEntry<'a>> {
            self.0
                .iter()
                .filter(|entry| {
                    let units: Vec<char> = entry.reading.chars().collect();
                    units.len() >= reading.len() && units[..reading.len()] == *reading
                })
                .cloned()
                .collect()
        }
    }

    fn ja_live_session(config: live::Config) -> Session {
        let entry = crate::ja::lexicon::JaEntry {
            surface: "今日".into(),
            reading: "きょう".into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost: 0,
            split: crate::ja::lexicon::Split::C,
        };
        let decoder = Arc::new(JaDecoder::new(Arc::new(LiveTestSource(vec![entry]))));
        let mut session_config = SessionConfig::new(Mode::Mixed);
        session_config.ja = Some(decoder);
        session_config.ja_only = true;
        session_config.ja_live = config;
        Session::new(session_config)
    }

    fn type_ja(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }

    /// 純日文かな組字：沿用測試用的逐字変換 session，畫面停在かな。
    fn ja_kana_session() -> Session {
        ja_romaji_session()
    }

    /// 所有 lane 共用：Delete 刪右一個可見字元，Backspace 刪左一個。
    #[test]
    fn test_delete_and_backspace_remove_one_visible_rune() {
        fn keys(session: &mut Session, text: &str) {
            for ch in text.chars() {
                session.press(Key::char(ch, false));
            }
        }

        // 日文：わ|たし Delete 刪 た；き|ゃ Backspace 刪 き。
        let mut ja = ja_kana_session();
        type_ja(&mut ja, "watashi");
        ja.press(Key::new(KeyCode::ArrowLeft, None, false));
        ja.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = ja.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "わし");

        let mut ja = ja_kana_session();
        type_ja(&mut ja, "kya");
        let snap = ja.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "", "拗音是一個 unit，Backspace 刪整個音節");

        // 注音：我|吃 Delete 刪 吃；我|吃 Backspace 刪 我。
        let mut zh = session();
        type_syllable(&mut zh, "ㄨㄛˇ");
        type_syllable(&mut zh, "ㄔ");
        zh.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = zh.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "我");

        let mut zh = session();
        type_syllable(&mut zh, "ㄨㄛˇ");
        type_syllable(&mut zh, "ㄔ");
        zh.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = zh.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "吃");

        // 漢字字面：我|愛 兩個方向都只刪一個字。
        let mut han = english_session();
        han.press(Key::char('我', false));
        han.press(Key::char('愛', false));
        han.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(
            han.press(Key::new(KeyCode::Delete, None, false)).preedit,
            "我"
        );
        let mut han = english_session();
        han.press(Key::char('我', false));
        han.press(Key::char('愛', false));
        han.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(
            han.press(Key::new(KeyCode::Backspace, None, false)).preedit,
            "愛"
        );

        // 英文：hello| Backspace 刪 o；|hello Delete 刪 h。
        let mut en = english_session();
        keys(&mut en, "hello");
        let snap = en.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "hell");

        let mut en = english_session();
        keys(&mut en, "hello");
        for _ in 0..5 {
            en.press(Key::new(KeyCode::ArrowLeft, None, false));
        }
        let snap = en.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "ello");
    }

    /// 候選窗開著時兩個刪除鍵都先關窗，再照同一條 rune 規則刪。
    #[test]
    fn test_delete_and_backspace_close_candidate_window_first() {
        for backspace in [false, true] {
            let mut zh = session();
            type_syllable(&mut zh, "ㄨㄛˇ");
            type_syllable(&mut zh, "ㄔ");
            zh.press(Key::new(KeyCode::ArrowLeft, None, false));
            zh.candidate_window = true;
            zh.navigating = true;
            let code = if backspace {
                KeyCode::Backspace
            } else {
                KeyCode::Delete
            };
            let snap = zh.press(Key::new(code, None, false));
            assert!(!snap.navigating);
            assert_eq!(snap.preedit, if backspace { "吃" } else { "我" });
        }
    }

    /// 邊界不動作：Delete 在結尾、Backspace 在開頭。
    #[test]
    fn test_delete_and_backspace_boundaries_are_noop() {
        let mut ja = ja_kana_session();
        type_ja(&mut ja, "watashi");
        let snap = ja.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "わたし");
        assert_eq!(snap.cursor_rune, 3);

        let mut en = english_session();
        for ch in "hello".chars() {
            en.press(Key::char(ch, false));
        }
        for _ in 0..5 {
            en.press(Key::new(KeyCode::ArrowLeft, None, false));
        }
        let snap = en.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "hello");
        assert_eq!(snap.cursor_rune, 0);

        let mut empty = english_session();
        assert_eq!(
            empty.press(Key::new(KeyCode::Delete, None, false)).preedit,
            ""
        );
        assert_eq!(
            empty
                .press(Key::new(KeyCode::Backspace, None, false))
                .preedit,
            ""
        );
    }

    /// 未完成注音也是可見字元：Backspace 只刪最後一個符號。
    #[test]
    fn test_zh_pending_backspace_removes_one_symbol() {
        let mut s = session();
        for ch in "su".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "ㄋㄧ");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "ㄋ");

        // 剩下的不完整注音可以繼續輸入。
        let snap = s.press(Key::char('u', false));
        assert_eq!(snap.preedit, "ㄋㄧ");
    }

    /// 日文轉換後的詞面也按可見字元刪，不擴大刪整個文節。
    #[test]
    fn test_ja_delete_visible_surface_rune_real_data() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.ja_live_idle();
        type_ja(&mut s, "shi");
        let shown = s.ja_live_idle();
        assert_eq!(shown.preedit, "私し");
        assert_eq!(shown.cursor_rune, 2);

        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "私");
        assert_eq!(snap.cursor_rune, 1);

        let mut s = real_ja_live_session().expect("載入 ja pack");
        type_ja(&mut s, "watashi");
        s.ja_live_idle();
        type_ja(&mut s, "shi");
        s.ja_live_idle();
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "私");
        assert_eq!(snap.cursor_rune, 1);
    }

    /// 刪除後凍結剩下的可見字面，live 不能把 わし 重轉成 はし。
    #[test]
    fn test_ja_delete_freeze_keeps_surviving_surface_real_data() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        let hira = s.press(Key::new(KeyCode::F(6), None, false));
        assert_eq!(hira.preedit, "わたし");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 1);

        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "わし", "只刪 た，不重轉剩下的 わし");
        assert_eq!(snap.cursor_rune, 1);

        // 候選窗開著時同樣先關窗再刪，剩下的字面也不重轉。
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.press(Key::new(KeyCode::F(6), None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 2);
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "わた");
        assert_eq!(snap.cursor_rune, 2);
    }

    /// 一漢字多讀音單位：刪可見字元時要把對應的全部單位一起刪掉。
    #[test]
    fn test_ja_delete_removes_all_units_of_visible_hanzi_real_data() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.ja_live_idle();
        type_ja(&mut s, "shi");
        let shown = s.ja_live_idle();
        assert_eq!(shown.preedit, "私し");
        assert_eq!(shown.cursor_rune, 2);

        // 私|し Backspace 刪 私（わたし 三個單位），游標到 0。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 1);
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "し");
        assert_eq!(snap.cursor_rune, 0);
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "し", "沒有更左的字元，不再刪隱藏單位");
        assert_eq!(snap.cursor_rune, 0);

        // cursor 0 Delete：先刪 私 整個字，再刪 し，中間不能冒出別的字。
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.ja_live_idle();
        type_ja(&mut s, "shi");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 0);
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "し");
        assert_eq!(snap.cursor_rune, 0);
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "");
        assert_eq!(snap.cursor_rune, 0);

        // 方向鍵到開頭再 Delete，序列同上，不出現 獅子。
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.ja_live_idle();
        type_ja(&mut s, "shi");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 0);
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "し");
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "");
    }

    /// preedit 扣掉尾巴未完成的羅馬字與最後一個かな單位。
    fn prev_prefix(preedit: &str) -> &str {
        let without_pending = preedit.trim_end_matches(|ch: char| ch.is_ascii_lowercase());
        without_pending
            .char_indices()
            .next_back()
            .map(|(at, _)| &without_pending[..at])
            .unwrap_or(without_pending)
    }

    fn ja_entry(
        surface: &'static str,
        reading: &'static str,
        cost: i32,
    ) -> crate::ja::lexicon::JaEntry<'static> {
        crate::ja::lexicon::JaEntry {
            surface: surface.into(),
            reading: reading.into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost,
            split: crate::ja::lexicon::Split::C,
        }
    }

    /// 真實 ja pack 的ライブ変換 session：停頓後轉換，助詞讀音交替開啟。
    fn real_ja_live_session() -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(std::sync::Arc::new(decoder));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        Some(Session::new(config))
    }

    /// 真實 ja pack 的混打 session：注音與日文共用同一個組字。
    fn real_ja_live_mixed_session() -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        config.zh_lexicon = Some(Arc::new(lexicon()));
        config.ja_live = live::Config {
            enabled: true,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        Some(Session::new(config))
    }

    /// 真實 ja pack、逐字変換關閉（使用者的 `ja_live_conversion: false`）。
    fn real_ja_static_session() -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(std::sync::Arc::new(decoder));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: false,
            ..live::Config::default()
        };
        Some(Session::new(config))
    }

    /// 日文邊界測試用 session：`primary_ja` 對應 `primary_language=ja`，
    /// `live` 對應 `ja_conversion=live`／`sentence`。
    fn ja_boundary_session(live: bool, primary_ja: bool) -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(std::sync::Arc::new(decoder));
        config.ja_only = primary_ja;
        config.ja_live = live::Config {
            enabled: live,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        Some(Session::new(config))
    }

    /// 邊界測試用的日文 lane。`primary_ja=false` 代表 mixed；直接設
    /// `ja_run` 跳過英數推斷，只驗日文 lane 的 flush，不重測推斷規則。
    fn ja_boundary_ready(live: bool, primary_ja: bool) -> Option<Session> {
        let mut s = ja_boundary_session(live, primary_ja)?;
        if !primary_ja {
            s.ja_run = true;
        }
        Some(s)
    }

    /// Enter 是邊界：單獨的 `n` 要先 flush 成「ん」，再交給 live／sentence。
    #[test]
    fn test_ja_boundary_flushes_lone_n_on_enter() {
        let exact = [
            ("nihon", "日本"),
            ("shinbun", "新聞"),
            ("hon", "本"),
            ("sen", "線"),
            ("nn", "ん"),
        ];
        for live in [true, false] {
            for primary_ja in [true, false] {
                for (keys, want) in exact {
                    let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                        ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
                        return;
                    };
                    type_ja(&mut s, keys);
                    s.press(Key::new(KeyCode::Enter, None, false));
                    let got = s.commit();
                    assert_eq!(
                        got, want,
                        "live={live} primary_ja={primary_ja} {keys}：Enter 沒有 flush 成正確結果"
                    );
                    assert!(!got.contains('n'), "{keys}：commit 仍有拉丁 n：{got:?}");
                    assert!(
                        !got.contains("んん"),
                        "{keys}：`nn` 只能是一個 ん，得到 {got:?}"
                    );
                }

                // live 的鎖定前綴會讓 `sumimasen` 少一個「み」；這裡只要求
                // 不再出現拉丁 n，且 flush 後的「ん」真的有接進結果。
                let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                    return;
                };
                type_ja(&mut s, "sumimasen");
                s.press(Key::new(KeyCode::Enter, None, false));
                let got = s.commit();
                assert!(
                    !got.contains('n'),
                    "live={live} primary_ja={primary_ja} sumimasen：commit 仍有拉丁 n：{got:?}"
                );
                assert!(
                    got.contains('ん'),
                    "live={live} primary_ja={primary_ja} sumimasen：沒有接進 ん：{got:?}"
                );
                if !live {
                    assert_eq!(got, "すみません", "sentence 的 sumimasen 應完整轉換");
                }
            }
        }
    }

    /// Space 與 Enter 共用同一個 flush：空白前的單獨 `n` 也要變成「ん」。
    #[test]
    fn test_ja_boundary_flushes_lone_n_on_space() {
        for live in [true, false] {
            for primary_ja in [true, false] {
                for (keys, want) in [("nihon", "日本"), ("shinbun", "新聞")] {
                    let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                        ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
                        return;
                    };
                    type_ja(&mut s, keys);
                    let snap = s.press(Key::new(KeyCode::Space, None, false));
                    assert_eq!(
                        snap.preedit,
                        format!("{want} "),
                        "live={live} primary_ja={primary_ja} {keys}：Space 沒有 flush"
                    );
                    assert!(
                        !snap.preedit.contains('n'),
                        "{keys}：Space 後仍有拉丁 n：{:?}",
                        snap.preedit
                    );
                }

                for keys in ["sumimasen", "hon", "sen", "nn"] {
                    let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                        return;
                    };
                    type_ja(&mut s, keys);
                    let snap = s.press(Key::new(KeyCode::Space, None, false));
                    assert!(
                        !snap.preedit.contains('n'),
                        "live={live} primary_ja={primary_ja} {keys}：Space 後仍有拉丁 n：{:?}",
                        snap.preedit
                    );
                    assert!(
                        snap.preedit.ends_with(' '),
                        "{keys}：Space 應保留字面空白：{:?}",
                        snap.preedit
                    );
                    if matches!(keys, "sumimasen" | "nn") {
                        assert!(
                            snap.preedit.contains('ん'),
                            "live={live} primary_ja={primary_ja} {keys}：Space 沒有接進 ん：{:?}",
                            snap.preedit
                        );
                    }
                }
            }
        }
    }

    /// 停頓與直接送出也是邊界：單獨的 `n` 同樣要 flush 成「ん」。
    #[test]
    fn test_ja_boundary_flushes_lone_n_on_idle_and_commit() {
        for live in [true, false] {
            for primary_ja in [true, false] {
                for (keys, want) in [("nihon", "日本"), ("shinbun", "新聞")] {
                    let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                        return;
                    };
                    type_ja(&mut s, keys);
                    let snap = s.ja_live_idle();
                    assert_eq!(
                        snap.preedit, want,
                        "live={live} primary_ja={primary_ja} {keys}：停頓沒有 flush"
                    );

                    let Some(mut s) = ja_boundary_ready(live, primary_ja) else {
                        return;
                    };
                    type_ja(&mut s, keys);
                    let got = s.commit();
                    assert_eq!(
                        got, want,
                        "live={live} primary_ja={primary_ja} {keys}：直接送出沒有 flush"
                    );
                }
            }
        }
    }

    /// C（`ja_live_conversion: false`）：`わたし` + `kana` 後 Backspace×2
    /// 只刪尾巴，不能把整個組字清掉。
    #[test]
    fn test_live_off_watashi_kana_backspace_keeps_watashi() {
        let Some(mut s) = real_ja_static_session() else {
            return;
        };
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let idx = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("要有 わたし 候選");
        assert!(s.choose_candidate(idx).is_some(), "選 わたし 要生效");
        assert_eq!(s.snapshot().preedit, "わたし");

        let mut seen = Vec::new();
        for ch in "kana".chars() {
            seen.push(s.press(Key::char(ch, false)).preedit);
        }
        assert_eq!(seen, ["わたしk", "わたしか", "わたしかn", "わたしかな"]);

        let after_first = s.press(Key::new(KeyCode::Backspace, None, false)).preedit;
        assert_eq!(after_first, "わたしか", "第一次 Backspace 刪掉 な");
        let after_second = s.press(Key::new(KeyCode::Backspace, None, false)).preedit;
        assert_eq!(after_second, "わたし", "第二次 Backspace 刪掉 か");
        assert_eq!(s.commit(), "わたし");
    }

    /// D（`ja_live_conversion: false`）：`わたs|hi` 選 `ひ` 不能吃掉 `s`。
    #[test]
    fn test_live_off_incomplete_romaji_prefix_survives_kana_choice() {
        let Some(mut s) = real_ja_static_session() else {
            return;
        };
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Down, None, false));
        let idx = s
            .snapshot()
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("要有 わたし 候選");
        assert!(s.choose_candidate(idx).is_some(), "選 わたし 要生效");
        assert_eq!(s.snapshot().preedit, "わたし");

        // 游標回到 し，選回原始按鍵 `shi`。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let idx = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "shi")
            .expect("し 要有 shi 候選");
        assert!(s.choose_candidate(idx).is_some(), "選 shi 要生效");
        assert_eq!(s.snapshot().preedit, "わたshi");

        // 往左兩格停在 `s` 後面；候選以 `hi` 為 target。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let idx = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "ひ")
            .expect("hi 要有 ひ 候選");
        assert!(s.choose_candidate(idx).is_some(), "選 ひ 要生效");
        assert_eq!(s.snapshot().preedit, "わたsひ", "不完整的 s 不能消失");
        assert_eq!(s.commit(), "わたsひ");
    }

    /// live 開啟時，Idle 不能把 Backspace 刪掉的かな轉回來。
    ///
    /// 刪除後重建走釘住字面的路徑，控制器若還留著刪除前的讀音，下一次
    /// Idle 會把 `わたしかな` 整個轉回來，下一次 Backspace 就刪錯字。
    #[test]
    fn test_live_on_idle_after_backspace_keeps_deleted_kana() {
        let Some(mut s) = real_ja_live_session() else {
            return;
        };
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        s.ja_live_idle();
        // 使用者路徑：↓ 開窗、移到 わたし、Enter 選字。
        for _ in 0..3 {
            s.press(Key::new(KeyCode::Down, None, false));
        }
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.snapshot().preedit, "わたし");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "わたし");

        for ch in "kana".chars() {
            s.press(Key::char(ch, false));
        }
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "わたしかな");
        assert_eq!(
            s.press(Key::new(KeyCode::Backspace, None, false)).preedit,
            "わたしか"
        );
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "わたしか", "Idle 不能復活 な");
        assert_eq!(
            s.press(Key::new(KeyCode::Backspace, None, false)).preedit,
            "わたし"
        );
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "わたし", "Idle 不能復活 か");
    }

    /// commit 清掉快照後，下一次組字與選字要從乾淨狀態開始。
    #[test]
    fn test_live_off_commit_then_compose_again() {
        let Some(mut s) = real_ja_static_session() else {
            return;
        };
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let idx = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("要有 わたし 候選");
        assert!(s.choose_candidate(idx).is_some());
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "わたし");

        for ch in "kana".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "かな", "commit 後不能殘留 わたし");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let idx = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "名")
            .expect("な 要有 名 候選");
        assert!(s.choose_candidate(idx).is_some());
        assert_eq!(s.snapshot().preedit, "か名", "commit 後選字要換掉尾巴");
        assert_eq!(s.commit(), "か名");
    }

    /// 逐鍵輸入時，未完成的羅馬字留在尾巴，已顯示的前綴不抽動。
    #[test]
    fn test_ja_live_partial_romaji_and_stable_prefix() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        let base = s.snapshot().preedit;
        assert!(base == "私" || base == "わたし", "watashi → {base:?}");
        let prefix = base.clone();
        let mut prev = base;
        for ch in "wa t".chars().filter(|ch| !ch.is_whitespace()) {
            let next = s.press(Key::char(ch, false)).preedit;
            assert!(
                next.starts_with(&prefix),
                "未完成單位 {ch:?} 讓前綴變動：{prev:?} → {next:?}"
            );
            if ch == 'w' || ch == 't' {
                assert!(next.ends_with(ch), "未完成的羅馬字 {ch:?} 消失在 {next:?}");
            }
            assert!(
                prev_prefix(&next).starts_with(prev_prefix(&prev)),
                "已確定前綴被改掉：{prev:?} → {next:?}"
            );
            prev = next;
        }
        // 未完成的 `t` 先留在畫面；游標停在它前面，Delete 刪掉下一個可見字元。
        assert!(prev.ends_with('t'), "未完成的羅馬字消失：{prev:?}");
        s.press(Key::new(KeyCode::Delete, None, false));
        // 停頓補完最後一個文節；已顯示的前綴不得退回かな。
        let idled = s.ja_live_idle().preedit;
        assert!(idled.starts_with(&prefix), "停頓後退回前綴：{idled:?}");
        assert_eq!(idled, "私は", "停頓要補完最後一個文節");

        // 停頓後繼續打字：已顯示的漢字不能退回平假名。
        for ch in "desu".chars() {
            let next = s.press(Key::char(ch, false)).preedit;
            assert!(next.starts_with("私"), "停頓後退回かな：{next:?}");
        }
        let done = s.ja_live_idle().preedit;
        assert!(done.starts_with("私"), "第二次停頓退回かな：{done:?}");
        assert!(!done.contains("わたし"), "已顯示的漢字被退回：{done:?}");
    }

    /// `keisanki` 逐鍵預覽鎖成「慶3期」；停頓後要解鎖重轉成統計整句結果。
    #[test]
    fn test_ja_live_idle_reconverts_locked_keisanki() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "keisanki");
        let keyboard = s.snapshot().preedit;
        assert_ne!(
            keyboard, "計算機",
            "逐鍵預覽不應先跳到停頓後的整句結果：{keyboard:?}"
        );
        let idled = s.ja_live_idle();
        assert_eq!(
            idled.preedit, "計算機",
            "停頓後仍鎖住錯誤前綴：{keyboard:?} → {:?}",
            idled.preedit
        );
        assert_eq!(s.commit(), "計算機", "停頓修正後送出的字面要一致");
    }

    /// `tokkyuuryokou` 逐鍵鎖成「取っ旧旅行」；停頓後要變成「特急旅行」。
    #[test]
    fn test_ja_live_idle_reconverts_locked_tokkyuuryokou() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "tokkyuuryokou");
        let keyboard = s.snapshot().preedit;
        assert_ne!(
            keyboard, "特急旅行",
            "逐鍵預覽不應先跳到停頓後的整句結果：{keyboard:?}"
        );
        let idled = s.ja_live_idle();
        assert_eq!(
            idled.preedit, "特急旅行",
            "停頓後仍鎖住錯誤前綴：{keyboard:?} → {:?}",
            idled.preedit
        );
        assert_eq!(s.commit(), "特急旅行", "停頓修正後送出的字面要一致");
    }

    /// 停頓重轉只改 idle 路徑；打字中的逐鍵預覽必須與改動前相同。
    #[test]
    fn test_ja_live_per_key_preview_unchanged_while_typing() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut seen = Vec::new();
        for ch in "keisanki".chars() {
            seen.push(s.press(Key::char(ch, false)).preedit);
        }
        // 這串是改動前就有的逐鍵畫面；停頓重轉只能改 idle 的結果。
        assert_eq!(
            seen,
            [
                "k",
                "け",
                "けい",
                "けいs",
                "慶さ",
                "慶さn",
                "慶さんk",
                "慶3期"
            ],
            "逐鍵預覽的鎖定結果改變了"
        );
    }

    /// 手動選字（切成平假名）後停頓，重轉不得蓋掉使用者固定片段。
    #[test]
    fn test_ja_live_idle_keeps_manual_selection() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "toukyou");
        assert_eq!(s.ja_live_idle().preedit, "東京");
        s.ja_toggle_script();
        assert_eq!(s.snapshot().preedit, "とうきょう", "手動切成平假名");
        let again = s.ja_live_idle();
        assert_eq!(again.preedit, "とうきょう", "停頓重轉把手選片段改回漢字");
    }

    /// 停頓修正後再打字，新的読み要接在修正結果後面。
    #[test]
    fn test_ja_live_idle_reconvert_then_continue_typing() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "keisanki");
        assert_eq!(s.ja_live_idle().preedit, "計算機");
        type_ja(&mut s, "desu");
        let done = s.ja_live_idle();
        assert_eq!(done.preedit, "計算機です", "停頓後接續打字結果錯誤");
    }

    /// 混打模式：注音送出後再接日文，停頓重轉要正常且保留注音結果。
    #[test]
    fn test_ja_live_idle_after_mixed_zh_ja() {
        let Some(mut s) = real_ja_live_mixed_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "ji3");
        assert_eq!(s.commit(), "我", "注音要先解出 我");
        assert_eq!(s.committed(), "我");

        type_ja(&mut s, "keisanki");
        let idled = s.ja_live_idle();
        assert_eq!(
            idled.preedit, "計算機",
            "混打模式停頓沒有重轉日文：{:?}",
            idled.preedit
        );
        assert_eq!(s.commit(), "計算機");
        assert_eq!(s.committed(), "我計算機", "已送出的注音不能被改掉");
    }

    /// 同一鍵序停頓後，live 要與 sentence 的結果一致。
    #[test]
    fn test_ja_live_idle_matches_sentence() {
        for keys in ["keisanki", "tokkyuuryokou"] {
            let Some(mut live) = real_ja_live_session() else {
                ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
                return;
            };
            let Some(mut sentence) = real_ja_static_session() else {
                return;
            };
            type_ja(&mut live, keys);
            type_ja(&mut sentence, keys);
            let live_out = live.ja_live_idle().preedit;
            let sentence_out = sentence.ja_live_idle().preedit;
            assert_eq!(
                live_out, sentence_out,
                "{keys}：live 停頓與 sentence 不一致"
            );
        }
    }

    /// 逐鍵轉換成本：10／20／40 音節都要落在互動預算內。
    ///
    /// 預算斷言量**CPU time**（共用 helper `ht_testdata::cpu`）：逐鍵 `press`
    /// 是純解碼計算，平行負載下 wall-clock 會被排程拉長而偽失敗（2026-12 在
    /// gate 紅過三次，單跑都過），所以 wall-clock 一併記錄印出、不當延遲門檻
    /// ——見 docs/port/testing.md「預算測試量 CPU time」。
    ///
    /// 但 CPU time 抓不到「阻塞型」退化：按鍵路徑裡的 `thread::sleep` 或同步
    /// IO 不耗 CPU 卻會凍結 UI。所以 wall-clock 留一張阻塞網：同一鍵序跑
    /// [`WALL_ROUNDS`] 輪、逐鍵取 **min**。排程噪音是暫時的，min 濾得掉；真
    /// 阻塞每輪都會出現。時間斷言只在 release 生效，debug 只驗行為並印數字。
    #[test]
    fn test_ja_live_per_key_cost_budget() {
        let Some(decoder) = crate::test_support::ja_decoder() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let decoder = Arc::new((*decoder).clone().with_particle_rewrite(true));
        /// wall-clock 輪數：逐鍵取 min 濾掉排程噪音，保留阻塞網（sleep／IO）。
        const WALL_ROUNDS: usize = 3;
        let mut table = Vec::new();
        for (label, repeat) in [("10", 2usize), ("20", 4), ("40", 8)] {
            let keys = "watashidesu".repeat(repeat);
            let mut cpu_max = std::time::Duration::ZERO;
            let mut wall_min = vec![std::time::Duration::MAX; keys.chars().count()];
            let mut first_round = Vec::with_capacity(keys.len());
            let mut idle = None;
            for round in 0..WALL_ROUNDS {
                let mut config = SessionConfig::new(Mode::Mixed);
                config.ja = Some(Arc::clone(&decoder));
                config.ja_only = true;
                config.ja_live = live::Config {
                    enabled: true,
                    idle_delay: std::time::Duration::ZERO,
                    ..live::Config::default()
                };
                let mut s = Session::new(config);
                for (i, ch) in keys.chars().enumerate() {
                    let wall = std::time::Instant::now();
                    let cpu_start = ht_testdata::cpu::now();
                    s.press(Key::char(ch, false));
                    let cpu = ht_testdata::cpu::elapsed(&cpu_start);
                    let wall = wall.elapsed();
                    cpu_max = cpu_max.max(cpu);
                    wall_min[i] = wall_min[i].min(wall);
                    if round == 0 {
                        first_round.push((cpu, wall));
                    }
                }
                if round + 1 == WALL_ROUNDS {
                    let wall = std::time::Instant::now();
                    let cpu_start = ht_testdata::cpu::now();
                    s.ja_live_idle();
                    idle = Some((ht_testdata::cpu::elapsed(&cpu_start), wall.elapsed()));
                }
            }
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1_000.0;
            let mut cpus: Vec<f64> = first_round.iter().map(|(c, _)| ms(*c)).collect();
            let mut walls: Vec<f64> = first_round.iter().map(|(_, w)| ms(*w)).collect();
            cpus.sort_by(f64::total_cmp);
            walls.sort_by(f64::total_cmp);
            let pct = |v: &[f64], q: usize| v[(v.len() * q / 100).min(v.len() - 1)];
            let wall_min_max = *wall_min.iter().max().expect("有按鍵");
            let (idle_cpu, idle_wall) = idle.expect("最後一輪有量停頓");
            eprintln!(
                "ja 逐鍵成本 {label} 音節：按鍵 {}，CPU p50 {:.2} ms、p95 {:.2} ms、max {:.2} ms，全輪 CPU max {:.2} ms；wall p50 {:.2} ms、p95 {:.2} ms、max {:.2} ms；wall min-of-{WALL_ROUNDS} max {:.2} ms；停頓 {:.2} ms（CPU {:.2} ms）",
                keys.chars().count(),
                pct(&cpus, 50),
                pct(&cpus, 95),
                *cpus.last().expect("有按鍵"),
                ms(cpu_max),
                pct(&walls, 50),
                pct(&walls, 95),
                *walls.last().expect("有按鍵"),
                ms(wall_min_max),
                ms(idle_wall),
                ms(idle_cpu),
            );
            table.push((label, ms(cpu_max), ms(wall_min_max)));
            #[cfg(not(debug_assertions))]
            {
                assert!(
                    ms(cpu_max) < 100.0,
                    "{label} 音節單鍵 CPU {:.2} ms 超過互動預算 100 ms",
                    ms(cpu_max)
                );
                assert!(
                    ms(wall_min_max) < 100.0,
                    "{label} 音節單鍵 wall-clock min-of-{WALL_ROUNDS} 輪 {:.2} ms 超過互動預算 100 ms：疑似按鍵路徑阻塞（sleep／IO），不是排隊",
                    ms(wall_min_max)
                );
            }
        }
        assert_eq!(table.len(), 3);
    }

    /// 日文的 ↓ 不移動游標，只鎖定游標右側的最後一個顯示字元。
    #[test]
    fn test_ja_down_targets_last_display_unit() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashiwa");
        assert_eq!(s.ja_live_idle().preedit, "私は");
        let before = s.snapshot();
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(
            snap.cursor_rune,
            before.cursor_rune - 1,
            "↓ 在結尾先把游標左移到最後一個字元"
        );
        assert!(s.candidate_window, "↓ 要開候選窗");
        assert!(snap.navigating, "↓ 進入候選選取");
        assert_eq!(
            snap.candidates[0].surface, "は",
            "target 是最後一個顯示字元"
        );
        // 使用者打的是 `watashiwa`；助詞 `は` 的 provenance 按鍵是 `wa`。
        assert_eq!(snap.candidates[1].surface, "wa", "第二項是該字元的按鍵");
        assert_eq!(
            s.candidate_target(),
            Some((1, 1, "wa".to_string())),
            "候選 target 只有一個顯示字元"
        );
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert!(!surfaces.contains(&"私は"), "不能列整段組字：{surfaces:?}");
        let chosen = s.choose_candidate(0).expect("選目前值");
        assert_eq!(chosen.preedit, "私は", "只套用 は，前面的 私 不變");
        assert!(!chosen.navigating);
    }

    /// 日文組字結尾按 → 只停在結尾，不開候選窗、不進入選取。
    #[test]
    fn test_ja_arrow_right_at_end_does_not_open_window() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashiwa");
        s.ja_live_idle();
        let before = s.snapshot();
        let snap = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(snap.cursor_rune, before.cursor_rune, "→ 在結尾不移動游標");
        assert!(!snap.navigating, "→ 在結尾不進入選取");
        assert!(!s.candidate_window, "→ 在結尾不開候選窗");
    }

    /// 使用者手選的片段在後續停頓重轉時保持不變。
    #[test]
    fn test_ja_deferred_sentence_keeps_user_segment_on_reconvert() {
        let source = LiveTestSource(vec![
            ja_entry("今日", "きょう", 1_000),
            ja_entry("は", "は", 500),
            ja_entry("いい", "いい", 500),
            ja_entry("天気", "てんき", 900),
            ja_entry("です", "です", 500),
            ja_entry("ね", "ね", 500),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            idle_delay: std::time::Duration::ZERO,
            deferred_sentence: true,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "kyouhaiitenki");
        let first = s.ja_live_idle();
        assert_eq!(first.preedit, "今日はいい天気");

        // 游標移到「天気」片段，手動切換成平假名。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let picked = s.ja_toggle_script();
        assert_eq!(picked.preedit, "今日はいい てんき".replace(' ', ""));
        assert!(picked.preedit.ends_with("てんき"));

        // 繼續打「ですね」，停頓重轉；手選的てんき必須保留。
        type_ja(&mut s, "desune");
        let again = s.ja_live_idle();
        assert!(
            again.preedit.ends_with("てんきですね"),
            "重轉洗掉手選片段：{}",
            again.preedit
        );
        assert!(!again.preedit.contains("天気"), "{}", again.preedit);
        assert_eq!(
            again.preedit,
            "今日はいい てんきですね".replace(' ', ""),
            "手選片段保留率應為 100%"
        );
    }

    /// F7 切換假名後，停頓重轉不得改回漢字。
    #[test]
    fn test_ja_deferred_sentence_keeps_toggled_segment_on_reconvert() {
        let source = LiveTestSource(vec![
            ja_entry("東京", "とうきょう", 1_000),
            ja_entry("に", "に", 500),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            idle_delay: std::time::Duration::ZERO,
            deferred_sentence: true,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "toukyou");
        assert_eq!(s.ja_live_idle().preedit, "東京");

        s.ja_toggle_script();
        assert!(
            s.user_marks().iter().any(|mark| mark.lang == Lang::Ja),
            "切換假名要留下語言無關的 User 標記"
        );

        type_ja(&mut s, "ni");
        let again = s.ja_live_idle();
        assert_eq!(again.preedit, "とうきょうに", "F7 固定片段被重轉改寫");
    }

    /// 拆回讀音後，該片段仍是 User，重轉不會再變成漢字。
    #[test]
    fn test_ja_deferred_sentence_keeps_unconverted_segment() {
        let source = LiveTestSource(vec![
            ja_entry("東京", "とうきょう", 1_000),
            ja_entry("に", "に", 500),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            idle_delay: std::time::Duration::ZERO,
            deferred_sentence: true,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "toukyou");
        s.ja_live_idle();
        s.ja_unconvert();

        type_ja(&mut s, "ni");
        let again = s.ja_live_idle();
        assert_eq!(again.preedit, "とうきょうに", "拆回讀音後又被重轉成漢字");
    }

    /// `東京` 是一個詞典 unit；候選只列這個 unit 的漢字與かな變體。
    #[test]
    fn test_ja_live_candidates_include_all_kana_scripts() {
        let source = LiveTestSource(vec![
            ja_entry("東京", "とうきょう", 1_000),
            ja_entry("とうきょう", "とうきょう", 2_000),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            trigger: live::Trigger::EveryKey,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "toukyou");
        // 非延遲模式在輸入結束時補齊尚未轉換的讀音。
        s.ja_live_flush();
        assert_eq!(s.snapshot().preedit, "東京");
        let shown = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = shown
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(surfaces.first().copied(), Some("東京"), "{surfaces:?}");
        for want in ["東京", "toukyou", "とうきょう", "トウキョウ", "ﾄｳｷｮｳ"] {
            assert!(surfaces.contains(&want), "缺少 {want}：{surfaces:?}");
        }
        assert!(
            !surfaces.contains(&"東京は"),
            "不能把下一個文節收進 target：{surfaces:?}"
        );
    }

    /// 漢字片段按一次 F7 變平假名，再按變全角片假名。
    #[test]
    fn test_ja_toggle_script_from_kanji() {
        let mut s = ja_live_session(live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        });
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日");
        assert_eq!(s.ja_toggle_script().preedit, "きょう");
        assert_eq!(s.ja_toggle_script().preedit, "キョウ");
    }

    /// 平假名片段切到片假名，再切回平假名。
    #[test]
    fn test_ja_toggle_script_from_hiragana() {
        let mut s = ja_live_session(live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        });
        type_ja(&mut s, "kyou");
        s.ja_toggle_script();
        assert_eq!(s.snapshot().preedit, "きょう");
        assert_eq!(s.ja_toggle_script().preedit, "キョウ");
        assert_eq!(s.ja_toggle_script().preedit, "きょう");
    }

    /// 拆回讀音後，讀音回到尾巴，補上後續輸入可重新切分。
    #[test]
    fn test_ja_unconvert_returns_reading_to_tail() {
        let source = LiveTestSource(vec![
            ja_entry("東京", "とうきょう", 1_000),
            ja_entry("東京都", "とうきょうと", 100),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "toukyou");
        assert_eq!(s.snapshot().preedit, "東京");
        assert_eq!(s.ja_unconvert().preedit, "とうきょう", "片段拆回讀音");
        type_ja(&mut s, "to");
        assert_eq!(s.snapshot().preedit, "東京都", "讀音回到尾巴後可重新切分");
    }

    /// 一個顯示字元的讀音對到多個かな時，平假名候選仍只出現一次。
    #[test]
    fn test_ja_live_candidates_dedup_hiragana() {
        let source = LiveTestSource(vec![ja_entry("京", "きょう", 1_000)]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            trigger: live::Trigger::EveryKey,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "kyou");
        let shown = s.press(Key::new(KeyCode::Down, None, false));
        let count = shown
            .candidates
            .iter()
            .filter(|candidate| candidate.surface == "きょう")
            .count();
        assert_eq!(count, 1, "平假名候選不得重複");
    }

    /// 日文候選也走固定順序：目前值、原始羅馬字、其餘轉換。
    fn ja_romaji_session() -> Session {
        let source = LiveTestSource(vec![ja_entry("酢", "す", 0)]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            trigger: live::Trigger::EveryKey,
            deferred_sentence: false,
            ..live::Config::default()
        };
        Session::new(config)
    }

    /// 候選窗已開時，按 ↓ 把反白移到指定字面。
    ///
    /// 候選順序改變或有候選消失時，固定次數內找不到就直接失敗，不能讓
    /// 測試無限迴圈到 CI timeout。
    fn highlight_surface(session: &mut Session, surface: &str) {
        for _ in 0..30 {
            if session.highlighted_text() == Some(surface) {
                return;
            }
            session.press(Key::new(KeyCode::Down, None, false));
        }
        let list: Vec<&str> = session
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        panic!("候選 {surface} 找不到：{list:?}");
    }

    /// 按 ↓ 開日文候選，並選取指定字面。
    fn ja_choose(session: &mut Session, surface: &str) -> Snapshot {
        let opened = session.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = opened
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        let index = opened
            .candidates
            .iter()
            .position(|candidate| candidate.surface == surface)
            .unwrap_or_else(|| panic!("找不到日文候選 {surface}：{surfaces:?}"));
        session.choose_candidate(index).expect("套用日文候選")
    }

    /// 中間插入：游標停在 わ|たし 時打 `ka`，新かな就地插入，前後 unit 不變。
    #[test]
    fn test_ja_middle_insert_keeps_neighbors() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "watashi");
        assert_eq!(s.snapshot().preedit, "わたし");

        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 1, "游標停在 た 之前");

        let snap = s.press(Key::char('k', false));
        assert_eq!(snap.preedit, "わkたし", "未完成按鍵就地顯示");
        assert_eq!(snap.cursor_rune, 2);

        let snap = s.press(Key::char('a', false));
        assert_eq!(snap.preedit, "わかたし", "新音節插在游標，不是接在尾端");
        assert_eq!(snap.cursor_rune, 2);
        let surfaces: Vec<&str> = s.units().iter().map(|unit| unit.surface.as_str()).collect();
        assert_eq!(surfaces, ["わ", "か", "た", "し"]);
    }

    /// 中間插入拗音：`ky` 留在字面，`a` 完成 きゃ 並只佔一個 unit。
    #[test]
    fn test_ja_middle_insert_unfinished_youon() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "watashi");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));

        assert_eq!(s.press(Key::char('k', false)).preedit, "わkたし");
        assert_eq!(s.press(Key::char('y', false)).preedit, "わkyたし");
        let snap = s.press(Key::char('a', false));
        assert_eq!(snap.preedit, "わきゃたし");
        assert_eq!(snap.cursor_rune, 3, "きゃ 是一個 unit");
        let surfaces: Vec<&str> = s.units().iter().map(|unit| unit.surface.as_str()).collect();
        assert_eq!(surfaces, ["わ", "きゃ", "た", "し"]);
    }

    /// 中間插入後 Backspace 只刪剛插入的 unit。
    #[test]
    fn test_ja_middle_insert_then_backspace() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "watashi");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        type_ja(&mut s, "ka");
        assert_eq!(s.snapshot().preedit, "わかたし");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "わたし", "只刪掉插入的 か");
        assert_eq!(snap.cursor_rune, 1);

        // 未完成的字面也只刪一個按鍵。
        type_ja(&mut s, "ky");
        assert_eq!(s.snapshot().preedit, "わkyたし");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "わkたし");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "わたし", "刪完字面前綴就回到原字");
    }

    /// 中間刪除後繼續打字：游標留在刪除的位置。
    #[test]
    fn test_ja_middle_delete_then_type() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "watashi");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "わし", "刪掉游標前的 た，後面的 し 不動");
        assert_eq!(snap.cursor_rune, 1);

        let snap = s.press(Key::char('k', false));
        assert_eq!(snap.preedit, "わkし");
        let snap = s.press(Key::char('a', false));
        assert_eq!(snap.preedit, "わかし", "刪除後繼續輸入，游標留在原位置");
        assert_eq!(snap.cursor_rune, 2);
    }

    /// 刪到空再重打：不留半截字面，新的輸入從乾淨狀態開始。
    #[test]
    fn test_ja_delete_to_empty_then_retype() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        let first = s.snapshot().preedit;
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "");
        assert!(snap.segments.is_empty());
        assert_eq!(snap.cursor_rune, 0);

        type_ja(&mut s, "su");
        assert!(!first.is_empty());
        assert_eq!(s.snapshot().preedit, first, "重打要重新組字");
    }

    #[test]
    fn test_ja_candidates_second_is_raw_romaji() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, snap.preedit, "第一項是目前值");
        assert_eq!(snap.candidates[1].surface, "su", "第二項是原始羅馬字");
    }

    #[test]
    fn test_ja_katakana_can_revert_to_romaji() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        let chosen = ja_choose(&mut s, "ス");
        assert_eq!(chosen.preedit, "ス");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert!(
            snap.candidates
                .iter()
                .any(|candidate| candidate.surface == "su"),
            "轉成カナ後仍要有 su：{:?}",
            snap.candidates
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect::<Vec<_>>()
        );
        let reverted = ja_choose(&mut s, "su");
        assert_eq!(reverted.preedit, "su", "選 su 要退回原始羅馬字");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "su");
    }

    #[test]
    fn test_ja_selection_keeps_full_candidate_list() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        let chosen = ja_choose(&mut s, "ス");
        assert_eq!(chosen.preedit, "ス");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert!(surfaces.len() > 1, "選カナ後清單不能只剩一項：{surfaces:?}");
        for want in ["su", "す", "ス"] {
            assert!(surfaces.contains(&want), "{want} 不在 {surfaces:?}");
        }
    }

    /// preedit 裡相鄰重複的片段（長度至少 2，包含前後重疊）。
    ///
    /// 正常轉換不會把同一段接兩次；`ワタしワタしわ` 這種「前段＋新內容＋舊
    /// 尾巴」也會命中 `ワタし`。
    fn repeated_fragment(text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        for len in 2..=chars.len() / 2 {
            for at in 0..=chars.len() - 2 * len {
                let first: String = chars[at..at + len].iter().collect();
                let second: String = chars[at + len..at + 2 * len].iter().collect();
                if first == second {
                    return Some(first);
                }
            }
        }
        None
    }

    /// 延遲整句模式把游標移到後段時，↓ 要列該段的目前值、原始羅馬字與推薦。
    #[test]
    fn test_ja_down_inside_segment_lists_kana_and_raw() {
        let source = LiveTestSource(vec![
            ja_entry("私", "わたし", 10),
            ja_entry("詩", "し", 30),
            ja_entry("し", "し", 20),
        ]);
        let decoder = Arc::new(JaDecoder::new(Arc::new(source)));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(decoder);
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "watashishi");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "私し", "先分成兩個片段");
        // 游標移到最後一段「し」之前。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let down = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = down.candidates.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces[0], "し", "第 0 項是該段目前值：{surfaces:?}");
        assert_eq!(surfaces[1], "shi", "第 1 項是該段原始羅馬字：{surfaces:?}");
        assert!(
            surfaces[2..].contains(&"詩"),
            "推薦候選接在後面：{surfaces:?}"
        );
        // Enter 套用目前值、關窗；第二次 Enter 才送出。
        let picked = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(picked.preedit, "私し", "選目前值要保留整段");
        let committed = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(committed.preedit, "");
        assert_eq!(s.commit(), "私し");
    }

    /// 片段候選換掉推薦詞時只換該段，前面的片段不能消失。
    #[test]
    fn test_ja_segment_candidate_keeps_earlier_clause() {
        let source = LiveTestSource(vec![
            ja_entry("私", "わたし", 10),
            ja_entry("詩", "し", 30),
            ja_entry("し", "し", 20),
        ]);
        let decoder = Arc::new(JaDecoder::new(Arc::new(source)));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(decoder);
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "watashishi");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let down = s.press(Key::new(KeyCode::Down, None, false));
        let index = down
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "詩")
            .expect("詩 候選");
        let picked = s.choose_candidate(index).expect("選推薦詞");
        assert_eq!(picked.preedit, "私詩", "只換第二段，前段保留");
        let committed = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(committed.preedit, "");
        assert_eq!(s.commit(), "私詩");
    }

    /// Tab 用自動產生的整段轉換開窗時，Enter 不得拿它去替換片段而疊字。
    #[test]
    fn test_ja_tab_candidate_does_not_duplicate_prefix() {
        assert_eq!(
            repeated_fragment("ワタしワタしわ").as_deref(),
            Some("ワタし"),
            "重疊也要抓"
        );
        let mut s = ja_live_session(live::Config::default());
        let mut preedits = Vec::new();
        for ch in "watashi".chars() {
            preedits.push(s.press(Key::char(ch, false)).preedit);
        }
        preedits.push(s.press(Key::new(KeyCode::F(6), None, false)).preedit);
        preedits.push(s.press(Key::char('a', false)).preedit);
        preedits.push(s.press(Key::new(KeyCode::Tab, None, false)).preedit);
        let enter = s.press(Key::new(KeyCode::Enter, None, false));
        preedits.push(enter.preedit.clone());
        for preedit in &preedits {
            assert_eq!(
                repeated_fragment(preedit),
                None,
                "preedit 疊字：{preedit:?}；序列={preedits:?}"
            );
        }
        assert_eq!(enter.preedit, "", "Enter 應送出整段");
        assert_eq!(s.commit(), "わたしあ", "不得疊成 わたしわたしあ");
    }

    /// 逐字変換的顯示字元游標與 Enter 套用；只換被鎖定的那一個字元。
    #[test]
    fn test_ja_live_cursor_and_segment_candidates() {
        use crate::ja::live::{KanaTransform, Trigger};

        let source = LiveTestSource(vec![ja_entry("京", "きょう", 10), ja_entry("は", "は", 5)]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            trigger: Trigger::EveryKey,
            deferred_sentence: false,
            neural: None,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "kyouha");
        s.ja_live_flush();
        assert_eq!(s.snapshot().preedit, "京は");

        // 游標從結尾移到 `京` 前，再按 ↓ 只開 `京` 的候選。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(left.cursor_rune, 0, "← 移動日文組字游標");
        assert_eq!(left.preedit, "京は", "移動游標不改組字");

        let shown = s.press(Key::new(KeyCode::Down, None, false));
        assert!(shown.navigating, "第一次 ↓ 開候選並進入選取模式");
        assert_eq!(shown.candidates[0].surface, "京");
        assert!(shown
            .candidates
            .iter()
            .any(|candidate| candidate.surface == "きょう"));
        assert!(shown
            .candidates
            .iter()
            .any(|candidate| candidate.surface == "キョウ"));

        // 再按 ↓ 移到「きょう」。
        highlight_surface(&mut s, "きょう");
        let picked = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(picked.preedit, "きょうは", "選字只換游標所在字元");

        // 選字後游標在轉換段結尾；往左一格回到該段再轉換。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let kata = s.ja_transform(KanaTransform::Katakana);
        assert_eq!(kata.preedit, "キョウは", "F7 由該字讀音轉全角片假名");
    }

    /// R25 追加：候選套用後按 F7，一次就要清掉固定並轉成片假名。
    #[test]
    fn test_f7_after_candidate_selection_transforms_in_one_press() {
        use crate::ja::live::{KanaTransform, Trigger};

        let source = LiveTestSource(vec![ja_entry("化", "か", 0), ja_entry("京", "きょう", 10)]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            trigger: Trigger::EveryKey,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);

        for (typed, surface, expected) in [("ca", "化", "カ"), ("kyou", "京", "キョウ")] {
            type_ja(&mut s, typed);
            s.ja_live_flush();
            let opened = s.press(Key::new(KeyCode::Down, None, false));
            let index = opened
                .candidates
                .iter()
                .position(|candidate| candidate.surface == surface)
                .unwrap_or_else(|| panic!("{typed} 的候選缺 {surface}：{:?}", opened.candidates));
            let applied = s.choose_candidate(index).expect("候選要能套用");
            assert_eq!(applied.preedit, surface);
            let transformed = s.ja_transform(KanaTransform::Katakana);
            assert_eq!(
                transformed.preedit, expected,
                "{surface} 按 F7 要一次轉成 {expected}"
            );
            s.commit();
        }
    }

    /// 日文候選窗的 Enter：只套用 target，不送出整段。
    #[test]
    fn test_enter_in_ja_candidate_window_keeps_existing_ja_semantics() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "ス");

        let picked = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(picked.preedit, "ス", "日文 Enter 只換 target");
        assert!(s.pending_commit.is_none(), "日文候選 Enter 不送出整段");
    }

    /// `CandidateAction` 的日文文節 Enter：換掉游標所在文節，不送出整段。
    #[test]
    fn test_candidate_action_ja_clause_enter_keeps_composition() {
        let mut s = ja_romaji_session();
        type_ja(&mut s, "su");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        assert!(
            opened
                .candidates
                .iter()
                .any(|candidate| candidate.surface == "ス"),
            "日文候選要有 ス：{:?}",
            opened
                .candidates
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect::<Vec<_>>()
        );
        highlight_surface(&mut s, "ス");

        let applied = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(applied.preedit, "ス", "Enter 只換文節");
        assert!(!applied.preedit.is_empty(), "換文節不能送出整段");

        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "ス", "第二次 Enter 才送出");
    }

    /// 同讀音、成本差距可被學習翻盤的日文 session。
    fn ja_learning_session(learning: bool) -> Session {
        let source = LiveTestSource(vec![
            ja_entry("境", "きょう", 1_000),
            ja_entry("京", "きょう", 1_400),
            ja_entry("きょう", "きょう", 3_000),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.learning = learning;
        Session::new(config)
    }

    /// 手選「京」後，同讀音的首選會改變；undo 回到原狀。
    #[test]
    fn test_ja_learning_ranks_manual_choice_first_and_undo_restores() {
        use crate::personal::LanguageId;

        let mut s = ja_learning_session(true);
        type_ja(&mut s, "kyou");
        // 預設延遲整句：停頓後才轉換並產生候選。
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "境");
        // 第一次 ↓ 開候選窗，再移到「京」。
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "京");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "京");
        assert_eq!(
            s.personal()
                .language_reading_count(LanguageId::Ja, "き ょ う", "京"),
            2,
            "明確手選記兩倍證據"
        );

        // 同一讀音再打一次：學習後的首選是剛剛手選的詞。
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "京");

        // 反悔後回到統計順序。
        assert!(s.undo_learning());
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "境");
    }

    /// 學習關閉時，手選「京」不會改變下一次的首選。
    #[test]
    fn test_ja_learning_disabled_keeps_statistical_order() {
        let mut s = ja_learning_session(false);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "京");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "京");
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "境");
    }

    /// 單次被動接受不足以翻掉明顯的統計差距。
    #[test]
    fn test_ja_passive_learning_keeps_clear_statistical_winner() {
        let mut s = ja_learning_session(true);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "境");
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "境");
    }

    /// 最短觸發長度：3 個假名不到 7 字元，被動接受只留證據、不改排序。
    #[test]
    fn test_ja_short_reading_records_evidence_only() {
        use crate::personal::LanguageId;

        let mut s = ja_learning_session(true);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "境");
        assert_eq!(
            s.personal().language_surface_count(LanguageId::Ja, "境"),
            1,
            "證據要記錄"
        );
        assert_eq!(
            s.personal()
                .language_reading_count(LanguageId::Ja, "き ょ う", "境"),
            0,
            "短讀音不進讀音表"
        );

        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.candidates()[0].surface, "境", "排序不變");
    }

    /// 沒有開啟逐字変換時，日文走原本的 nbest 流程，結果與先前相同。
    #[test]
    fn test_ja_live_disabled_by_default_keeps_plain_conversion() {
        let mut s = ja_live_session(live::Config {
            enabled: false,
            ..live::Config::default()
        });
        assert!(!s.ja_live_enabled());
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "今日");
    }

    /// 開啟逐字変換後，輸入到詞邊界就顯示轉換結果，不必等 Enter。
    #[test]
    fn test_ja_live_enabled_converts_without_enter() {
        let config = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = ja_live_session(config);
        assert!(s.ja_live_enabled());
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "今日");
    }

    /// 測試用神經引擎：固定回覆，可選延遲與呼叫計數。
    struct StubEngine {
        reply: &'static str,
        delay: std::time::Duration,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl neural::NeuralEngine for StubEngine {
        fn convert(
            &mut self,
            _request: &neural::NeuralRequest,
            _cancel: &std::sync::atomic::AtomicU64,
            _epoch: u64,
        ) -> Result<String, neural::NeuralError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            Ok(self.reply.to_string())
        }
    }

    /// 同讀音兩個詞、成本差 400 的日文 session 設定；可選擇接上神經引擎。
    fn ja_neural_config(
        second_cost: i32,
        runtime: Option<Arc<neural::NeuralRuntime>>,
        timeout_ms: u64,
    ) -> SessionConfig {
        let source = LiveTestSource(vec![
            ja_entry("今日", "きょう", 1_000),
            ja_entry("京", "きょう", second_cost),
            ja_entry("きょう", "きょう", 3_000),
            // 同讀音候選湊到 8 個詞面，讓預設 `mean_candidates > 5.98` 成立。
            ja_entry("凶", "きょう", 3_100),
            ja_entry("況", "きょう", 3_200),
            ja_entry("教", "きょう", 3_300),
            ja_entry("郷", "きょう", 3_400),
            ja_entry("協", "きょう", 3_500),
        ]);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
        config.ja_only = true;
        config.ja_neural = neural::NeuralConfig {
            timeout_ms,
            runtime,
            ..neural::NeuralConfig::default()
        };
        config
    }

    /// 同讀音兩個詞、成本差 400 的日文 session；可選擇接上神經引擎。
    fn ja_neural_session(
        second_cost: i32,
        runtime: Option<Arc<neural::NeuralRuntime>>,
        timeout_ms: u64,
    ) -> (Session, Arc<std::sync::atomic::AtomicUsize>) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Session::new(ja_neural_config(second_cost, runtime, timeout_ms)),
            calls,
        )
    }

    fn stub_runtime(
        reply: &'static str,
        delay: std::time::Duration,
        calls: &Arc<std::sync::atomic::AtomicUsize>,
    ) -> Arc<neural::NeuralRuntime> {
        Arc::new(neural::NeuralRuntime::spawn(Box::new(StubEngine {
            reply,
            delay,
            calls: Arc::clone(calls),
        })))
    }

    /// 門檻命中且輸出通過驗證時，採用 Jinen 的結果。
    #[test]
    fn test_ja_neural_replaces_when_gap_below_threshold() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let (mut s, _) = ja_neural_session(1_400, Some(runtime), 180);
        type_ja(&mut s, "kyou");
        // 延遲整句：停頓後才轉換，神經門檻也在這時候跑。
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "京");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "京");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// 成本差超過門檻時完全不呼叫模型。
    #[test]
    fn test_ja_neural_skips_when_gap_above_threshold() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let (mut s, _) = ja_neural_session(2_000, Some(runtime), 180);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "今日");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "今日");
    }

    /// 組字中的半截讀音不送 Jinen；完整讀音才送一次。
    #[test]
    fn test_ja_neural_not_called_for_incomplete_reading() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let (mut s, _) = ja_neural_session(1_400, Some(runtime), 180);

        type_ja(&mut s, "ky");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "半截讀音不呼叫神經模型"
        );

        type_ja(&mut s, "ou");
        s.ja_live_idle();
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "完整讀音才送模型"
        );
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "京");
    }

    /// 平均候選數沒有超過下限時不呼叫模型；就算 gap 很小也一樣。
    #[test]
    fn test_ja_neural_skips_when_mean_candidates_below_min() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        // 逐字変換的門檻在建立 Session 時就複製給控制器，必須先改設定。
        let mut config = ja_neural_config(1_400, Some(runtime), 180);
        config.ja_neural.min_mean_candidates = 9.0;
        let mut s = Session::new(config);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "今日");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "今日");
    }

    /// 推論超過預算就沿用統計結果。
    #[test]
    fn test_ja_neural_timeout_keeps_statistical_result() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::from_millis(80), &calls);
        let (mut s, _) = ja_neural_session(1_400, Some(runtime), 5);
        type_ja(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "今日");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "今日");
        let stats = s.ja_neural_stats().expect("要能取得統計");
        assert_eq!(stats.timeouts, 1);
    }

    /// 模型缺席或關閉時，輸出與純統計完全相同。
    #[test]
    fn test_ja_neural_unavailable_keeps_statistical_result() {
        let (mut missing, _) = ja_neural_session(1_400, None, 180);
        let (mut disabled, _) = ja_neural_session(1_400, None, 180);
        disabled.config.ja_neural.enabled = false;
        for session in [&mut missing, &mut disabled] {
            type_ja(session, "kyou");
            session.ja_live_idle();
            assert_eq!(session.snapshot().preedit, "今日");
            session.press(Key::new(KeyCode::Enter, None, false));
            assert_eq!(session.commit(), "今日");
        }
        assert!(missing.ja_neural_stats().is_none());
    }

    /// 逐字変換加上神經轉換的 session 設定。
    fn ja_live_neural_session(
        second_cost: i32,
        runtime: Option<Arc<neural::NeuralRuntime>>,
    ) -> Session {
        let mut config = ja_neural_config(second_cost, runtime, 180);
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            // 這個測試驗的是即時逐字路徑；停頓補正走更嚴的門檻。
            neural_timing: live::NeuralTiming::Inline,
            ..live::Config::default()
        };
        Session::new(config)
    }

    /// 逐字変換＋延遲補正＋神經轉換的 session 設定。
    ///
    /// 統計結果先顯示，補正請求留在控制器裡等停頓；`ja_live_idle()` 才送
    /// 模型。成本差要小到通過補正的嚴格門檻（`correction_gap_ratio`）。
    fn ja_live_deferred_session(
        second_cost: i32,
        runtime: Option<Arc<neural::NeuralRuntime>>,
    ) -> Session {
        let mut config = ja_neural_config(second_cost, runtime, 180);
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            neural_timing: live::NeuralTiming::Deferred,
            ..live::Config::default()
        };
        Session::new(config)
    }

    /// 逐字路徑只在完整讀音時呼叫模型，結果與一般路徑一致。
    #[test]
    fn test_ja_live_neural_adopts_complete_reading_only() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let mut s = ja_live_neural_session(1_400, Some(runtime));
        assert!(s.ja_live_enabled());
        type_ja(&mut s, "kyou");
        // 輸入結束時補齊讀音；停頓再把最後一個文節送神經門檻。
        s.ja_live_flush();
        assert_eq!(s.snapshot().preedit, "京");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "半截讀音（き、きょ）不得呼叫模型"
        );
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "京");
    }

    /// `--neural off` 時逐字路徑完全不呼叫模型，結果回到統計值。
    #[test]
    fn test_ja_live_neural_off_keeps_statistical_result() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let mut config = ja_neural_config(1_400, Some(runtime), 180);
        config.ja_neural.enabled = false;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// 三個 lane 的共同契約：候選窗開著時 Esc 只關窗、組字不動；第二次
    /// Esc 才清整段。任何一條 lane 都不能因為自己的狀態多清或少清。
    #[test]
    fn test_key_policy_candidate_escape_common_contract() {
        let mut zh = session();
        type_syllable(&mut zh, "ㄨㄛˇ");
        zh.press(Key::new(KeyCode::Down, None, false));
        let zh_before = zh.snapshot().preedit;
        assert!(!zh_before.is_empty());
        zh.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(zh.snapshot().preedit, zh_before, "注音 lane 只關窗");
        zh.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(zh.snapshot().preedit, "", "第二次才清整段");

        let mut mixed = mixed_session();
        type_keys(&mut mixed, "ji3");
        mixed.press(Key::new(KeyCode::Down, None, false));
        let mixed_before = mixed.snapshot().preedit;
        assert!(!mixed_before.is_empty());
        mixed.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(mixed.snapshot().preedit, mixed_before, "混打 lane 只關窗");
        mixed.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(mixed.snapshot().preedit, "", "第二次才清整段");

        let mut ja = ja_romaji_session();
        type_ja(&mut ja, "su");
        ja.press(Key::new(KeyCode::Down, None, false));
        let ja_before = ja.snapshot().preedit;
        assert!(!ja_before.is_empty());
        ja.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(ja.snapshot().preedit, ja_before, "日文 lane 只關窗");
        ja.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(ja.snapshot().preedit, "", "第二次才清整段");
    }

    /// 逐字路徑的門檻與一般路徑相同：平均候選數不足就不呼叫。
    #[test]
    fn test_ja_live_neural_respects_mean_candidates() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let mut config = ja_neural_config(1_400, Some(runtime), 180);
        config.ja_neural.min_mean_candidates = 9.0;
        config.ja_live = live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            deferred_sentence: false,
            ..live::Config::default()
        };
        let mut s = Session::new(config);
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// 延遲補正的 golden：epoch 沒有前進時，停頓照常採用補正。
    ///
    /// `ja_live_idle()` 不是按鍵入口，不推進 §5 epoch；補正請求的 epoch
    /// 與目前相同，模型呼叫與採用都不變。
    #[test]
    fn test_ja_live_deferred_correction_applies_on_idle() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let mut s = ja_live_deferred_session(1_100, Some(runtime));
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日", "前置：畫面先顯示統計結果");
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "京", "epoch 沒有前進時停頓要採用補正");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// 行為收緊：不改讀音的鍵也丟在飛補正。
    ///
    /// ↓ 開候選窗、§5 epoch +1，但讀音不變、控制器不會收到新的 `input()`；
    /// 補正請求的 epoch 落後，下一次 `ja_live_idle()` 直接丟棄，不呼叫模型。
    /// 已顯示的統計結果不受影響（丟棄只針對尚未套用的背景結果）。
    #[test]
    fn test_ja_live_deferred_correction_dropped_after_navigation_key() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = stub_runtime("京", std::time::Duration::ZERO, &calls);
        let mut s = ja_live_deferred_session(1_100, Some(runtime));
        type_ja(&mut s, "kyou");
        assert_eq!(s.snapshot().preedit, "今日", "前置：畫面先顯示統計結果");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(s.candidate_window, "前置：↓ 要開候選窗");
        s.ja_live_idle();
        assert_eq!(
            s.snapshot().preedit,
            "今日",
            "不改讀音的鍵讓 epoch 前進後，在飛補正要被丟棄"
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "epoch 不符時不得呼叫模型"
        );
        let stats = s.ja_live_stats().expect("要能取得統計");
        assert_eq!(stats.stale_discards, 1, "丟棄要計進 stale_discards");
    }

    /// 逐字変換只是快取：關掉之後重建，選過的字與新打的かな都要留著。
    ///
    /// `わたし` 選完再打 `kana`，畫面上的 units 已經是 `わたしかな`。
    /// 重建若回頭拿原始讀音重解，會變成 `は確かな`（選過的字整段消失）。
    #[test]
    fn test_live_cache_off_keeps_selected_kana() {
        let Some(mut s) = real_ja_live_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        type_ja(&mut s, "watashi");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .snapshot()
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("候選缺 わたし");
        s.choose_candidate(index).expect("選 わたし");
        assert_eq!(s.snapshot().preedit, "わたし");
        type_ja(&mut s, "kana");
        assert_eq!(s.snapshot().preedit, "わたしかな");

        let mut config = s.config_snapshot();
        config.ja_live = live::Config {
            enabled: false,
            ..live::Config::default()
        };
        s.apply_config(config);
        // 游標移動觸發重建；關掉快取不能改變顯示。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().preedit, "わたしかな", "快取關掉後重建遺失選字");
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(
            s.press(Key::new(KeyCode::Backspace, None, false)).preedit,
            "わたしか"
        );
        assert_eq!(
            s.press(Key::new(KeyCode::Backspace, None, false)).preedit,
            "わたし"
        );
        assert_eq!(s.commit(), "わたし");
    }

    /// 注音候選套用後游標左移：已選字面不能因重建被快照蓋回。
    ///
    /// 涵蓋 `rebuild()` 對 `!in_zh_lane()` 的清除，以及套用快照與顯示字元的
    /// 失效順序；游標左移後 Backspace 只刪游標前那個字元。
    #[test]
    fn test_zh_candidate_pin_dropped_on_cursor_move() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.choose_candidate(1).expect("選原始輸入");
        assert_eq!(s.snapshot().preedit, "ji3", "套用快照要寫進顯示");

        let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(snap.preedit, "ji3", "游標左移不得改動已套用字面");
        assert_eq!(snap.cursor_rune, 2);

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "j3", "只刪游標前的 i，不得復活整段快照");
        assert_eq!(snap.cursor_rune, 1);
    }

    /// 注音候選套用後直接輸入下一個注音：舊快照不能吃掉新音節。
    #[test]
    fn test_zh_candidate_pin_dropped_on_next_syllable() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "想")
            .expect("想 應在候選中");
        s.select(index);
        s.choose_candidate(index).expect("選 想");
        assert_eq!(s.snapshot().preedit, "我想");

        type_syllable(&mut s, "ㄔ");
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "我想吃", "新音節要接在已選字面後");
        assert_eq!(snap.cursor_rune, 3);
    }

    /// 注音候選套用後 Backspace：只刪已選的那一個字，不留殘影。
    #[test]
    fn test_zh_candidate_pin_dropped_on_backspace() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "想")
            .expect("想 應在候選中");
        s.select(index);
        s.choose_candidate(index).expect("選 想");
        assert_eq!(s.snapshot().preedit, "我想");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "我", "Backspace 刪掉剛選的字");
        assert_eq!(snap.cursor_rune, 1);

        type_syllable(&mut s, "ㄔ");
        assert_eq!(s.snapshot().preedit, "我吃", "刪除後仍能接新音節");
    }

    /// 注音候選套用後切到混打／日文 lane：注音快照失效，但字面保留。
    #[test]
    fn test_zh_unit_override_cleared_when_leaving_zh_lane() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        s.choose_candidate(1).expect("選原始輸入");
        assert_eq!(s.snapshot().preedit, "ji3");

        // 逗號不屬於注音鍵：整段交回混打，注音 lane 結束。
        let snap = s.press(Key::char(',', false));
        assert_eq!(snap.preedit, "我,", "離開注音 lane 後回到已解碼字面");
        assert!(!s.in_zh_lane());

        for ch in "ka".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "我,か", "後續羅馬字要接在後面");
    }

    /// `edit` 片段存在時選字：快照只換這一段，失效後不得蓋回舊片段。
    #[test]
    fn test_zh_unit_override_invalidated_with_edit_window() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, true));
        assert!(s.edit.is_some(), "調整詞長後要有片段編輯視窗");
        assert_eq!(s.snapshot().preedit, "我想吃");

        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "vu;3")
            .expect("原始輸入候選");
        s.select(index);
        s.choose_candidate(index).expect("選片段原始輸入");
        assert_eq!(s.snapshot().preedit, "我vu;3吃", "只換片段，前後字不動");

        type_syllable(&mut s, "ㄔ");
        assert_eq!(
            s.snapshot().preedit,
            "我想吃吃",
            "失效後重建不得留下片段快照"
        );
    }

    /// 日文候選選完再接注音：`ja_units` 不因注音輸入被改寫。
    #[test]
    fn test_ja_selection_keeps_ja_units_before_zh_input() {
        let mut s = session();
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "シ")
            .expect("片假名候選");
        s.select(index);
        s.choose_candidate(index).expect("選 シ");
        assert_eq!(s.snapshot().preedit, "わたシ");
        let ja_units = s.ja_units.clone();

        type_syllable(&mut s, "ㄔ");
        assert_eq!(s.snapshot().preedit, "わたシ吃", "注音接在日文字面後");
        assert_eq!(s.ja_units, ja_units, "注音輸入不得改寫 ja_units");
    }
}
