//! 注音引擎 adapter。
//!
//! Phase 3b 起引擎能從按鍵算出讀音、產生假設與候選；Phase 4 起 production 的
//! 注音候選組裝由引擎執行：[`ZhEngine::assemble_candidates`]（實作在
//! [`crate::engine::zh_candidates`]）用引擎自己的詞庫／ctx／`zh_lm` 組裝，
//! `Session` 的注音顯示狀態（`base`／`segments`／`units`／`composition`…，
//! 同時被混打、日文與游標／提交路徑讀寫）透過 `ZhAssembly` 借用，引擎不再
//! 整體借用 `Session`。按鍵路徑與組字畫面的所有權仍在 `Session`；引擎的
//! `run` 只服務 `feed()` 的逐鍵假設（只有測試路徑呼叫）。
//! `interest()` 由 [`Router`] 用於選 lane；registry 裡的注音引擎只做這個
//! O(1) 判斷，不接詞典、不讀寫 session 狀態。
//!
//! 兩條不變（任務簡報重點）：
//!
//! - **reading 不進 [`Unit`]**：[`Unit`] 只有 `keys` 與 `surface`；讀音由 `keys`
//!   經注音鍵盤映射即時算出（[`replay`]），只在 `feed` 與 `candidates` 內部使用，
//!   永不寫回 unit（§3、I-3）。
//! - **候選不進 snapshot**：[`LanguageSnapshot`] 是狀態快照
//!   （keys／preedit／cursor／units），候選是「計算結果」，由 `candidates(range)`
//!   按需產生。把候選塞進 snapshot 會讓它變成第二套真相，違反
//!   `docs/core-invariants.md` §4（裁決：快照只描述狀態）。

use std::sync::Arc;

use crate::candidate::{Candidate, CandidateSource};
use crate::decode::{Decoder, Hypothesis as DecodeHypothesis, Locks};
use crate::key::{Key, KeyCode};
use crate::lattice::{InMemoryLexicon, Lattice};
use crate::score::ScoreContext;
use crate::session::units::{zh_reading_display, DisplayUnit};
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::{class_of, Class, Composer, Syllable, TONE1};

use super::{
    CandidateContext, CandidateOffer, CommitUnit, Cursor, Dir, Hypothesis, InputContext, Interest,
    LaneView, LangScript, LanguageEngine, LanguageId, LanguageSnapshot, Provenance, Span,
    StateToken, StyleHint, SyllableKey, Unit, UnitRange,
};

/// `candidates()` 預設回報的候選數上限；對齊 Session 候選窗的預設上限。
const MAX_CANDIDATES: usize = 20;

/// Mixed 從空白開始打注音鍵時，這一鍵會不會開啟注音 lane。
///
/// 與 `Session::mixed_zh_lane_starts()` 的按鍵分類共用，避免兩份規則漂移。
/// `keyboard` 由 `Session` 傳入，未來非標準排列也會與 `ZhInput` 一致。
/// 只看按鍵本身，不讀詞典、不掃按鍵流。
pub(crate) fn starts_key(keyboard: Keyboard, ch: char) -> bool {
    let class = class_of(ch);
    if class != Class::None {
        return class != Class::Tone;
    }
    // 鍵盤上的標點（`, . / ; -`）雖然也是注音鍵，單獨按下時是字面
    // 標點，不自動開始一個注音音節。`-` 是唯一的例外：它是 ㄦ 的
    // 注音鍵，標準排列沒有把 `-` 當標點，單獨按下就該開始一個音節。
    if ch == '-'
        && keyboard
            .symbol(ch)
            .is_some_and(|symbol| class_of(symbol) != Class::Tone)
    {
        return true;
    }
    keyboard.symbol(ch).is_some_and(|symbol| {
        class_of(symbol) != Class::Tone && (ch.is_ascii_alphabetic() || ch.is_ascii_digit())
    })
}

/// 這一鍵是不是注音鍵盤上的鍵。
pub(crate) fn key_is_zh(keyboard: Keyboard, ch: char) -> bool {
    class_of(ch) != Class::None || keyboard.symbol(ch).is_some()
}

/// 重播一次按鍵流的結果。
///
/// 全部由 [`replay`] 從原始按鍵即時算出；[`Unit`] 不帶 reading，讀音只在
/// [`ZhRun::syllables`] 與 [`ZhRun::pending`] 裡，供 `feed`／`candidates` 使用。
#[derive(Debug, Default)]
struct ZhRun {
    /// 已完成的音節（含聲調），依輸入順序。
    syllables: Vec<Syllable>,
    /// 一個注音符號一個 [`Unit`]（含顯示的聲調），依輸入順序。
    units: Vec<Unit>,
    /// 尚未完成的注音（正規順序：聲母 介音 韻母）；沒有時為空字串。
    pending: String,
    /// 每個已完成音節的 unit 索引範圍（半開），與 `syllables` 一一對應。
    syllable_spans: Vec<(usize, usize)>,
}

/// 建一個注音符號 unit；`keys` 是打出該符號的原始按鍵，`surface` 是符號本身。
fn symbol_unit(sym: char, keys: &str) -> Unit {
    Unit {
        keys: Arc::from(keys),
        surface: Arc::from(sym.to_string()),
        lang_script: LangScript::ZhBopomofo,
        provenance: Provenance::Auto,
    }
}

/// 把原始按鍵經鍵盤映射重播成音節與 unit。
///
/// 這是讀音的**唯一**產生點：reading 從 `keys` 即時算出，不寫回 [`Unit`]
/// （重點 #1）。同類別符號後者取代前者（`Composer` 的慣例），按鍵記錄保留
/// 最後一個；一聲（空白鍵 [`TONE1`]）不顯示，不產生 unit。
fn replay(keys: &str, keyboard: Keyboard) -> ZhRun {
    let mut composer = Composer::new();
    let mut run = ZhRun::default();
    // 聲母／介音／韻母三個 slot 各自的（符號, 按鍵）；同類別取代時覆寫。
    let mut slot: [(Option<char>, String); 3] = [
        (None, String::new()),
        (None, String::new()),
        (None, String::new()),
    ];

    for ch in keys.chars() {
        let Some(sym) = keyboard.symbol(ch) else {
            // 非注音鍵：`interest()` 應已過濾；防御性跳過。
            continue;
        };
        match class_of(sym) {
            Class::Tone => {
                if composer.empty() {
                    // 空組音器不接受聲調。
                    continue;
                }
                let start = run.units.len();
                // 先把目前符號（聲母 介音 韻母，正規順序）寫成 unit。
                for (sym, keys) in &slot {
                    if let Some(sym) = sym {
                        run.units.push(symbol_unit(*sym, keys));
                    }
                }
                // 顯示的聲調（ˊ ˇ ˋ ˙）也是一個 unit；一聲不顯示，不產 unit。
                if sym != TONE1 {
                    run.units.push(symbol_unit(sym, &ch.to_string()));
                }
                if let Some(syl) = composer.add(sym) {
                    run.syllable_spans.push((start, run.units.len()));
                    run.syllables.push(syl);
                }
                slot = [
                    (None, String::new()),
                    (None, String::new()),
                    (None, String::new()),
                ];
            }
            Class::None => {}
            class => {
                let idx = class as usize - 1;
                slot[idx] = (Some(sym), ch.to_string());
                composer.add(sym);
            }
        }
    }

    // 尚未完成的符號也寫成 unit（接在已完成音節之後）。
    for (sym, keys) in &slot {
        if let Some(sym) = sym {
            run.units.push(symbol_unit(*sym, keys));
        }
    }
    run.pending = composer.string();
    run
}

/// 注音組字的音節群組：一個音節一個 [`UnitRange`]，依序覆蓋全部 unit。
///
/// 已轉成漢字的音節佔 1 個 unit（該 unit 的 `reading` 就是音節讀音）；
/// 還是注音符號的音節，每個符號各一個 unit，但同屬一個 group（串接字面
/// 等於音節顯示符號才收斂）。局部選字只送出整個 group，不切在中間。
///
/// 對不上時回 `None`（例如 [`DisplayUnit::reading`] 缺漏、Rebuilt／Unknown
/// unit、符號串接湊不出顯示字面），呼叫端退回「unit 與音節一一對應」的
/// 舊規則，不猜。
pub(crate) fn zh_syllable_groups(
    units: &[DisplayUnit],
    syllables: &[Syllable],
) -> Option<Vec<UnitRange>> {
    let mut groups = Vec::with_capacity(syllables.len());
    let mut at = 0usize;
    for syllable in syllables {
        let reading = syllable.as_str();
        // 已轉換：unit 帶著完整音節讀音，一個音節一個 unit。
        if units.get(at).and_then(|unit| unit.reading.as_deref()) == Some(reading) {
            groups.push(UnitRange::new(at, at + 1));
            at += 1;
            continue;
        }
        // 未轉換：逐符號收 unit，直到串接字面等於音節的顯示符號。
        let display = zh_reading_display(reading);
        let mut surface = String::new();
        let mut end = at;
        while end < units.len() {
            let unit = &units[end];
            let Some(symbol) = unit.reading.as_deref() else {
                break;
            };
            if symbol.chars().count() != 1 {
                break;
            }
            surface.push_str(&unit.surface);
            end += 1;
            if surface == display {
                break;
            }
        }
        if surface != display || end == at {
            return None;
        }
        groups.push(UnitRange::new(at, end));
        at = end;
    }
    // group 必須覆蓋全部 unit；有剩餘（游標外多餘的 unit）時不猜。
    (at == units.len()).then_some(groups)
}

/// owned 注音 adapter。
#[derive(Debug)]
pub struct ZhEngine {
    id: LanguageId,
    lanes: LaneView,
    revision: u64,
    /// 這次 run 吃過的原始按鍵（如 `ji3su3`）；reading 由它即時算出，不進 [`Unit`]。
    run_keys: String,
    /// 重播 [`Self::run_keys`] 的結果；`feed`／`observe` 後刷新，供各方法讀取。
    run: ZhRun,
    /// 詞典：測試用 [`ZhEngine::with_lexicon`] 注入，production 由
    /// [`ZhEngine::with_production`]（`Session::new`）注入同一份。
    /// `None` 時 `feed` 的 surface 退回注音預編輯、`candidates` 回空、
    /// production 組裝不執行。
    pub(crate) lexicon: Option<Arc<InMemoryLexicon>>,
    /// 建詞格與解碼的成本設定；與 Session 的 `zh_ctx` 同源，未注入時用預設。
    pub(crate) ctx: ScoreContext,
    /// 最近一次 production 重建產生的候選清單。
    ///
    /// [`ZhEngine::assemble_candidates`]（實作在 [`crate::engine::zh_candidates`]）
    /// 從注音狀態算出使用者實際看到的那份清單，存在這裡；
    /// [`LanguageEngine::candidates`] 對整段 run 就回這份，單元測試的引擎
    /// 沒有重建過時仍走原本的即時解碼。
    pub(crate) last_candidates: Vec<Candidate>,
    /// 最近一次 production 重建涵蓋的 unit 數。
    ///
    /// [`LanguageEngine::candidates`] 的整段守衛用這個數字，不用 `feed()`
    /// 的 `run.units.len()`：production 引擎從不被 `feed()`，`run` 恆空，
    /// 守衛會退化成「`start == 0` 就回整份」。0 表示還沒重建過。
    pub(crate) last_units: usize,
    /// 最近一次 production 重建的音節群組（[`zh_syllable_groups`]）。
    ///
    /// 局部選字只送出整個 group；`Session::commit_zh_unit_range` 用同一份
    /// [`zh_syllable_groups`] 即時重算，不讀這份快取。
    pub(crate) groups: Vec<UnitRange>,
    /// production 的注音語言模型；`Session::new` 注入，與 `Session.zh_lm` 同一份。
    pub(crate) zh_lm: Option<Arc<crate::score::ZhLm>>,
}

impl Default for ZhEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ZhEngine {
    /// 注入 production 的詞庫／成本設定／語言模型（P4：引擎擁有組裝資源）。
    ///
    /// `Session::new` 與個人學習換詞庫時呼叫；`new()` 簽名不變，單元測試
    /// 引擎不受影響。
    pub(crate) fn with_production(
        mut self,
        lexicon: Arc<InMemoryLexicon>,
        ctx: ScoreContext,
        zh_lm: Option<Arc<crate::score::ZhLm>>,
    ) -> Self {
        self.lexicon = Some(lexicon);
        self.ctx = ctx;
        self.zh_lm = zh_lm;
        self
    }

    /// 個人學習換詞庫時同步引擎的詞庫（與 `Session.lexicon` 同一份 Arc）。
    pub(crate) fn set_lexicon(&mut self, lexicon: Arc<InMemoryLexicon>) {
        self.lexicon = Some(lexicon);
    }

    /// 最近一次 production 重建的音節群組（[`zh_syllable_groups`]）。
    ///
    /// `Rebuild.groups` 與局部送出的形狀；P4 的 core 重建流程接上後由它讀。
    /// 目前 [`Session::commit_zh_unit_range`] 用同一份 [`zh_syllable_groups`]
    /// 即時重算（`sync_units()` 後 units 可能與蓋章時不同），不讀這份快取。
    #[allow(dead_code)]
    pub(crate) fn groups(&self) -> &[UnitRange] {
        &self.groups
    }

    /// production 重建完成後，用最終的 units／音節同步快取。
    ///
    /// `Session::rebuild()` 在 `sync_units()` 之後呼叫：`assemble_candidates`
    /// 執行時 `Session.units` 還是這一次重建前的舊快照，unit 數與 groups
    /// 必須用 `sync_units()` 後的結果蓋章，守衛才不會拿到上一鍵的數字。
    pub(crate) fn sync_production_units(&mut self, units: &[DisplayUnit], syllables: &[Syllable]) {
        self.last_units = units.len();
        self.groups = zh_syllable_groups(units, syllables).unwrap_or_default();
    }

    /// 建立注音引擎。
    pub fn new() -> Self {
        Self {
            id: LanguageId::ZH,
            lanes: LaneView::default(),
            revision: 0,
            run_keys: String::new(),
            run: ZhRun::default(),
            lexicon: None,
            ctx: ScoreContext::default(),
            last_candidates: Vec::new(),
            last_units: 0,
            groups: Vec::new(),
            zh_lm: None,
        }
    }

    /// 注入詞典；`new()` 簽名不變，`Session`／[`EngineRegistry`] 不受影響。
    ///
    /// 只有測試使用；production 由 [`ZhEngine::with_production`] 注入。
    #[allow(dead_code)] // 只有測試呼叫；production 走 with_production。
    pub fn with_lexicon(mut self, lexicon: Arc<InMemoryLexicon>) -> Self {
        self.lexicon = Some(lexicon);
        self
    }

    /// §5：epoch 由 `Session` 在 `press()` 入口遞增；引擎只從 ctx 蓋章。
    fn token(&self, ctx: &InputContext<'_>) -> StateToken {
        StateToken {
            engine: self.id,
            epoch: ctx.epoch,
            revision: self.revision,
        }
    }

    /// 從 [`Self::run_keys`] 與目前鍵盤重算 [`Self::run`]。
    fn refresh(&mut self) {
        let run = replay(&self.run_keys, self.lanes.keyboard);
        self.run = run;
    }

    /// 讀音：已完成音節加上未完成注音，空白分隔。
    ///
    /// 由 keys 即時算出（重點 #1），只供 `feed` 的 [`Hypothesis::reading`]；
    /// 不寫回任何 [`Unit`]。
    fn reading_of(&self) -> String {
        let mut parts: Vec<String> = self
            .run
            .syllables
            .iter()
            .map(|s| s.as_str().to_string())
            .collect();
        if !self.run.pending.is_empty() {
            parts.push(self.run.pending.clone());
        }
        parts.join(" ")
    }

    /// 預編輯字面：已完成音節的注音加上未完成注音。
    fn preedit_of(&self) -> String {
        let mut out = String::new();
        for s in &self.run.syllables {
            out.push_str(s.as_str());
        }
        out.push_str(&self.run.pending);
        out
    }

    /// 用詞典把讀音音節序列解碼成 n-best；沒有詞典或沒有音節時回 `None`。
    fn decode(
        &self,
        readings: &[&str],
        lexicon: &InMemoryLexicon,
        k: usize,
    ) -> Option<Vec<DecodeHypothesis>> {
        if readings.is_empty() {
            return None;
        }
        let lattice = Lattice::build(readings, lexicon, &self.ctx).ok()?;
        let decoder = Decoder::new(lexicon, &self.ctx);
        let (found, _) = decoder.nbest(&lattice, &Locks::new(), false, k);
        Some(found)
    }

    /// `feed` 的顯示字面：有詞典時解碼成漢字（未完成注音保留注音符號），
    /// 沒有詞典或解碼失敗時退回注音預編輯。
    fn surface_of(&self) -> String {
        if let Some(lexicon) = self.lexicon.as_ref() {
            if !self.run.syllables.is_empty() {
                let readings: Vec<&str> = self.run.syllables.iter().map(|s| s.as_str()).collect();
                if let Some(found) = self.decode(&readings, lexicon, 1) {
                    if let Some(best) = found.first() {
                        let mut surface = best.text.clone();
                        if !self.run.pending.is_empty() {
                            surface.push_str(&self.run.pending);
                        }
                        return surface;
                    }
                }
            }
        }
        self.preedit_of()
    }
}

impl LanguageEngine for ZhEngine {
    fn id(&self) -> LanguageId {
        self.id
    }

    fn observe(&mut self, ctx: &InputContext<'_>) {
        self.lanes = ctx.lanes;
        // 鍵盤可能隨 lane 改變；重算一次讓 `units()`／`snapshot()` 保持最新。
        self.refresh();
    }

    fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Interest {
        if ctx.lanes.prefix_active {
            return Interest::No;
        }
        let KeyCode::Char(ch) = key.code else {
            return Interest::No;
        };
        // sticky：已經在注音 lane 就一定是我的。真正打不成注音時由既有
        // `mixed_zh_lane_continues()` 交回混打。
        if ctx.active == Some(self.id) || ctx.lanes.zh_lane {
            return Interest::Claim;
        }
        if ctx.active == Some(LanguageId::JA) || ctx.lanes.ja_lane {
            return Interest::No;
        }
        if ctx.lanes.ascii_empty && ctx.lanes.syllables_empty && starts_key(ctx.lanes.keyboard, ch)
        {
            return Interest::Claim;
        }
        if key_is_zh(ctx.lanes.keyboard, ch) {
            return Interest::Maybe;
        }
        Interest::No
    }

    fn feed(&mut self, key: &Key, ctx: &InputContext<'_>) -> Option<Hypothesis> {
        if ctx.expired() {
            return None;
        }
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        // transaction：先確認所有條件，再提交引擎狀態。
        self.run_keys.push(ch);
        self.revision = self.revision.wrapping_add(1);
        self.refresh();
        Some(Hypothesis {
            span: Span::new(0, self.run_keys.len()),
            surface: self.surface_of(),
            reading: self.reading_of(),
            score: 0,
            state_token: self.token(ctx),
        })
    }

    /// 目前引擎手上的 unit：一個注音符號一個 [`Unit`]（§3、重點 #3）。
    ///
    /// 音節不是 unit，是連續符號構成的 [`UnitRange`]（`run.syllable_spans`）。
    fn units(&self) -> &[Unit] {
        &self.run.units
    }

    /// `at` 落在哪個 unit；不在任何 unit（例如游標在結尾）就回 `None`。
    fn cursor_unit(&self, at: Cursor) -> Option<usize> {
        if at.unit < self.run.units.len() {
            Some(at.unit)
        } else {
            None
        }
    }

    /// 注音的邊界是**符號邊界**：一個符號一個 unit、不可拆，游標只能停在
    /// unit 邊界，不會切在半個音節（重點 #3、§3「ZhBopomofo 的符號是最小
    /// 可刪單位」）。`Dir::Right` 永遠往後一個 unit 邊界；`Dir::Left` 在
    /// unit 中間時先 snap 回該 unit 起點。core 負責 clamp 到合法範圍（I-1）。
    fn boundary(&self, at: Cursor, dir: Dir) -> Cursor {
        match dir {
            Dir::Left => {
                if at.offset > 0 {
                    Cursor::new(at.unit, 0)
                } else {
                    Cursor::new(at.unit.saturating_sub(1), 0)
                }
            }
            Dir::Right => Cursor::new(at.unit + 1, 0),
        }
    }

    /// owned 狀態快照（§4）。
    ///
    /// **候選不在這裡**：[`LanguageSnapshot`] 只描述狀態（keys／preedit／cursor／
    /// units），候選是計算結果，由 [`LanguageEngine::candidates`] 按需產生。
    /// 把候選塞進快照會讓它變成第二套真相（`docs/core-invariants.md` §4、裁決 B）。
    fn snapshot(&self) -> LanguageSnapshot {
        LanguageSnapshot {
            keys: Arc::from(self.run_keys.as_str()),
            preedit: Arc::from(self.preedit_of()),
            // 打字時游標一律回到結尾（插入點）。
            cursor: Cursor::new(self.run.units.len(), 0),
            units: self.run.units.clone().into(),
            left_context: Arc::from(""),
            deadline: None,
        }
    }

    /// 對 core 給的 [`UnitRange`] 產生候選，順序即建議順序（§4、I-7）。
    ///
    /// 讀音由 keys 即時算出（重點 #1）：把 range 映射到它涵蓋的**已完成**音節，
    /// 經 [`Lattice`] + [`Decoder::nbest`] 解碼。尚未完成的注音不產生候選；
    /// 不得放大 range。
    ///
    /// production 引擎重建過（[`Self::last_units`] > 0）時只認整段快取：
    /// 整段 range 回 [`Self::last_candidates`]，**局部 range 回空**——快取是
    /// 整段清單，沒有逐段版本，回整份就是放大 range（違反本文件的承諾）。
    /// 沒有重建過（單元測試引擎）時走原本的即時解碼。
    fn candidates(
        &mut self,
        range: UnitRange,
        _ctx: &InputContext<'_>,
        _hint: &crate::candidate::LearningHint,
    ) -> Vec<Candidate> {
        if self.last_units > 0 {
            // production 重建過的引擎：整段 run 就是使用者看到的那份清單；
            // 局部 range 不放大，回空。
            if range.start == 0 && range.end >= self.last_units {
                return self.last_candidates.clone();
            }
            return Vec::new();
        }
        let Some(lexicon) = self.lexicon.clone() else {
            return Vec::new();
        };
        self.refresh();
        // range 是 unit 索引；映射到與它重疊的已完成音節。
        let mut readings: Vec<String> = Vec::new();
        // 候選涵蓋的 unit 範圍就是這些音節在 run 裡的 unit 範圍。
        let mut unit_start: Option<usize> = None;
        let mut unit_end = 0usize;
        for (i, (start, end)) in self.run.syllable_spans.iter().enumerate() {
            if *start < range.end && range.start < *end {
                readings.push(self.run.syllables[i].as_str().to_string());
                unit_start.get_or_insert(*start);
                unit_end = unit_end.max(*end);
            }
        }
        if readings.is_empty() {
            return Vec::new();
        }
        let start = unit_start.unwrap_or(range.start);
        let span = unit_end.saturating_sub(start);
        let reading_refs: Vec<&str> = readings.iter().map(String::as_str).collect();
        let Some(found) = self.decode(&reading_refs, &lexicon, MAX_CANDIDATES) else {
            return Vec::new();
        };
        let reading_key = reading_refs.join(" ");
        found
            .into_iter()
            .map(|h| {
                Candidate::new(
                    h.text,
                    reading_key.clone(),
                    h.cost,
                    CandidateSource::Lexicon,
                )
                .with_span(span)
                .with_start(start)
                .with_language(crate::candidate::LanguageId::Zh)
            })
            .collect()
    }

    /// 不綁 lane：混打交出一個音節的按鍵，注音引擎自己還原讀音再組裝。
    ///
    /// 候選組裝與注音 lane 共用 [`ZhEngine::zh_choice_candidates`]：目前值、
    /// 原始輸入、模糊音、逐音節候選與拆解都在同一份規則裡，修剪也在那裡，
    /// 混打不再自己 `trim` 或另外解一次讀音。
    fn candidates_for(
        &mut self,
        keys: &[SyllableKey<'_>],
        ctx: &CandidateContext<'_>,
        hint: &crate::candidate::LearningHint,
    ) -> CandidateOffer {
        let mut readings: Vec<String> = Vec::new();
        let mut raw = String::new();
        for part in keys {
            raw.push_str(part.keys);
            let reading = match part.reading {
                Some(reading) if !reading.is_empty() => reading.to_string(),
                _ => {
                    // 沒有已知讀音時由按鍵還原；還沒完成的注音不產生候選。
                    let run = replay(part.keys, ctx.keyboard);
                    if !run.pending.is_empty() || run.syllables.is_empty() {
                        continue;
                    }
                    run.syllables
                        .iter()
                        .map(|syllable| syllable.as_str().to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            };
            if !reading.is_empty() {
                readings.push(reading);
            }
        }
        if readings.is_empty() {
            return CandidateOffer::default();
        }
        let reading = readings.join(" ");
        let current = if ctx.current.is_empty() {
            self.decode_reading(&reading, ctx.config)
        } else {
            ctx.current.to_string()
        };
        let raw = if ctx.raw.is_empty() { &raw } else { ctx.raw };
        let view = crate::engine::zh_candidates::ZhChoiceView {
            units: ctx.units,
            fuzzy_cache: ctx.fuzzy_cache,
            config: ctx.config,
            hint,
        };
        let (candidates, choices) =
            self.zh_choice_candidates(&reading, raw, &current, ctx.syllable_edit, &view);
        CandidateOffer {
            candidates,
            choices,
        }
    }

    // 選字／刪除／idle 走 Session 既有路徑（trait 骨架已刪，PERF-2）：Unit 不可變、
    // apply 是 delete + insert，但選字與刪除的接線留到 Phase 4（重點 #2）。
    // 候選組裝已在 P4 搬進引擎（詞庫／ctx／zh_lm 由引擎擁有，Session 狀態
    // 經 `ZhAssembly` 借用）；組字畫面的所有權仍由 `Session` 持有。

    fn commit_unit(&self) -> CommitUnit {
        CommitUnit::Syllable
    }

    fn style(&self) -> StyleHint {
        StyleHint::ZhFullwidth
    }

    fn reset(&mut self) {
        self.run_keys.clear();
        self.revision = 0;
        self.last_candidates.clear();
        self.last_units = 0;
        self.groups.clear();
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Mode;
    use crate::lattice::LexEntry;

    fn ctx(active: Option<LanguageId>, lanes: LaneView) -> InputContext<'static> {
        InputContext::routing(Mode::Mixed, active, lanes)
    }

    /// 我／你加上「你」的同音字，用來驗解碼與候選。
    fn test_lexicon() -> Arc<InMemoryLexicon> {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
        lex.push(LexEntry::new("泥", "ㄋㄧˇ", 10, 0));
        Arc::new(lex)
    }

    fn empty_lanes() -> LaneView {
        LaneView {
            ascii_empty: true,
            ascii_pieces_empty: true,
            syllables_empty: true,
            ..LaneView::default()
        }
    }

    #[test]
    fn starts_key_matches_the_session_classification() {
        assert!(starts_key(Keyboard::standard(), 'j'));
        // 聲調鍵不會自己開 lane。
        assert!(!starts_key(Keyboard::standard(), '3'));
        assert!(!starts_key(Keyboard::standard(), ' '));
        assert!(!starts_key(Keyboard::standard(), '!'));
    }

    #[test]
    fn tone_key_inside_the_lane_is_a_claim() {
        let engine = ZhEngine::new();
        let lanes = LaneView {
            zh_lane: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(&Key::char('3', false), &ctx(Some(LanguageId::ZH), lanes)),
            Interest::Claim
        );
    }

    #[test]
    fn starting_key_is_a_claim_only_on_an_empty_run() {
        let engine = ZhEngine::new();
        let empty = empty_lanes();
        assert_eq!(
            engine.interest(&Key::char('j', false), &ctx(None, empty)),
            Interest::Claim
        );
        let dirty = LaneView {
            ascii_empty: false,
            ascii_pieces_empty: true,
            syllables_empty: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(&Key::char('j', false), &ctx(None, dirty)),
            Interest::Maybe
        );
    }

    #[test]
    fn non_zh_ascii_is_not_a_candidate() {
        let engine = ZhEngine::new();
        assert_eq!(
            engine.interest(&Key::char('!', false), &ctx(None, LaneView::default())),
            Interest::No
        );
        assert_eq!(
            engine.interest(
                &Key::new(KeyCode::Enter, None, false),
                &ctx(None, LaneView::default())
            ),
            Interest::No
        );
    }

    #[test]
    fn an_expired_feed_does_not_advance_state() {
        let mut engine = ZhEngine::new();
        let mut context = ctx(None, LaneView::default());
        context.deadline = Some(std::time::Instant::now());
        assert_eq!(engine.feed(&Key::char('j', false), &context), None);
        let live = ctx(None, LaneView::default());
        let hypothesis = engine
            .feed(&Key::char('j', false), &live)
            .expect("未過期時要產生假設");
        assert_eq!(hypothesis.span, Span::new(0, 1));
        assert_eq!(hypothesis.state_token.engine, LanguageId::ZH);
    }

    // ── Phase 3b：真引擎、固定按鍵序列 ────────────────────────────────

    /// 驗收 #1：`ji3su3`（ㄨㄛˇ ㄋㄧˇ）解碼出「我」「你」。
    #[test]
    fn feed_decodes_ji3su3_to_ni_wo() {
        let mut engine = ZhEngine::new().with_lexicon(test_lexicon());
        let context = ctx(None, empty_lanes());
        let mut last = None;
        for ch in "ji3su3".chars() {
            last = engine.feed(&Key::char(ch, false), &context);
        }
        let hypothesis = last.expect("最後一鍵要產生假設");
        assert!(
            hypothesis.surface.contains('我') && hypothesis.surface.contains('你'),
            "surface 應含「我」「你」，實際 {:?}",
            hypothesis.surface
        );
        // reading 由 keys 即時算出：兩個已完成音節。
        assert_eq!(hypothesis.reading, "ㄨㄛˇ ㄋㄧˇ");
        assert_eq!(hypothesis.state_token.engine, LanguageId::ZH);
    }

    /// 驗收 #2：ㄋ（ㄋㄧˇ 的中途）interest = Claim，且 feed 有 reading。
    #[test]
    fn partial_syllable_claims_and_has_reading() {
        let engine = ZhEngine::new();
        let context = ctx(None, empty_lanes());
        // ㄋ（s）是注音聲母鍵，從空白 run 開啟注音 lane。
        assert_eq!(
            engine.interest(&Key::char('s', false), &context),
            Interest::Claim
        );

        let mut engine = ZhEngine::new();
        let hypothesis = engine
            .feed(&Key::char('s', false), &context)
            .expect("中途按鍵也要產生假設");
        // reading 由 keys 即時算出：尚未完成的 ㄋ 也要有 reading。
        assert_eq!(hypothesis.reading, "ㄋ");
        assert!(!hypothesis.reading.is_empty());
    }

    /// reading 由 keys 算、不進 Unit 的證據（重點 #1）：
    /// unit 只有 keys／surface（型別沒有 reading 欄位），reading 只出現在
    /// [`Hypothesis`]，且每次從 keys 重算。
    #[test]
    fn reading_is_derived_from_keys_not_stored_in_units() {
        let mut engine = ZhEngine::new();
        let context = ctx(None, empty_lanes());
        let mut last = None;
        for ch in "su3".chars() {
            last = engine.feed(&Key::char(ch, false), &context);
        }
        let hypothesis = last.expect("最後一鍵要產生假設");
        // reading 在 Hypothesis 上，由 keys「su3」即時算出。
        assert_eq!(hypothesis.reading, "ㄋㄧˇ");
        // Unit 只有 keys 與 surface：一個符號一個 unit，沒有 reading 欄位。
        let units = engine.units();
        assert_eq!(units.len(), 3, "ㄋㄧˇ = 三個符號 unit");
        assert_eq!(units[0].keys, "s".into());
        assert_eq!(units[0].surface, "ㄋ".into());
        assert_eq!(units[1].keys, "u".into());
        assert_eq!(units[1].surface, "ㄧ".into());
        assert_eq!(units[2].keys, "3".into());
        assert_eq!(units[2].surface, "ˇ".into());
        // 同一串 keys 重算兩次，reading 相同（純函式，不靠儲存狀態）。
        assert_eq!(engine.reading_of(), hypothesis.reading);
    }

    /// 驗收 #3：給 `su3` 的 range，候選含「你」與其他同音字。
    #[test]
    fn su3_candidates_include_ni_and_homophones() {
        let mut engine = ZhEngine::new().with_lexicon(test_lexicon());
        let context = ctx(None, empty_lanes());
        for ch in "su3".chars() {
            engine.feed(&Key::char(ch, false), &context);
        }
        // su3 = ㄋㄧˇ = units [ㄋ, ㄧ, ˇ]；range (0, 3)。
        let candidates = engine.candidates(
            UnitRange::new(0, 3),
            &context,
            &crate::candidate::LearningHint::none(),
        );
        let surfaces: Vec<&str> = candidates.iter().map(|c| c.surface.as_str()).collect();
        assert!(surfaces.contains(&"你"), "候選應含「你」：{surfaces:?}");
        assert!(
            candidates.len() >= 2,
            "應有其他同音字（尼／泥）：{surfaces:?}"
        );
        // 沒有詞典且沒有 production 重建時不產生候選。
        let mut bare = ZhEngine::new();
        for ch in "su3".chars() {
            bare.feed(&Key::char(ch, false), &context);
        }
        assert!(bare
            .candidates(
                UnitRange::new(0, 3),
                &context,
                &crate::candidate::LearningHint::none()
            )
            .is_empty());
    }

    /// 通用候選入口（不綁 lane）：混打交出 `su3` 片段，注音引擎自己還原
    /// 讀音並組裝；與注音 lane 的 `candidates()` 同一份清單。
    #[test]
    fn candidates_for_solves_a_key_fragment() {
        use crate::session::SessionConfig;

        let mut engine = ZhEngine::new().with_lexicon(test_lexicon());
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
                keys: "su3",
                reading: None,
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        let surfaces: Vec<&str> = offer
            .candidates
            .iter()
            .map(|c| c.surface.as_str())
            .collect();
        assert!(
            surfaces.contains(&"你"),
            "按鍵片段要解出注音候選：{surfaces:?}"
        );
        // 已知讀音與按鍵還原同一個音節時，結果相同。
        let with_reading = engine.candidates_for(
            &[SyllableKey {
                keys: "su3",
                reading: Some("ㄋㄧˇ"),
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        assert_eq!(with_reading.candidates, offer.candidates);
    }

    /// 驗收 #4：boundary 切在符號邊界（ㄋ|ㄧ），不是半個音節。
    #[test]
    fn boundary_cuts_at_symbol_boundaries() {
        let mut engine = ZhEngine::new();
        let context = ctx(None, empty_lanes());
        for ch in "su".chars() {
            // ㄋㄧ，還沒打聲調。
            engine.feed(&Key::char(ch, false), &context);
        }
        // 一個符號一個 unit：ㄋ、ㄧ。
        assert_eq!(engine.units().len(), 2);
        // ㄋ|ㄧ 的切點是 unit 邊界，不是半個音節。
        let between = engine.boundary(Cursor::new(0, 0), Dir::Right);
        assert_eq!(between, Cursor::new(1, 0));
        assert!(between.at_boundary());
        // 往左：已在最前面的 unit，邊界停在起點。
        assert_eq!(
            engine.boundary(Cursor::new(0, 0), Dir::Left),
            Cursor::new(0, 0)
        );
        // 游標落在哪個 unit。
        assert_eq!(engine.cursor_unit(Cursor::new(1, 0)), Some(1));
        assert_eq!(engine.cursor_unit(Cursor::new(2, 0)), None);
    }

    /// snapshot 表達 units + cursor + 預編輯，但**不含候選**（裁決 B）。
    #[test]
    fn snapshot_describes_state_without_candidates() {
        let mut engine = ZhEngine::new().with_lexicon(test_lexicon());
        let context = ctx(None, empty_lanes());
        for ch in "su3".chars() {
            engine.feed(&Key::char(ch, false), &context);
        }
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.keys, "su3".into());
        assert_eq!(snapshot.preedit, "ㄋㄧˇ".into());
        assert_eq!(snapshot.units.len(), 3);
        // 游標在結尾（插入點）。
        assert_eq!(snapshot.cursor, Cursor::new(3, 0));
        // 候選不在快照裡；要由 candidates() 按需取。
        let candidates = engine.candidates(
            UnitRange::new(0, 3),
            &context,
            &crate::candidate::LearningHint::none(),
        );
        assert!(!candidates.is_empty());
    }

    // ── Phase 4 P4：音節群組（groups）────────────────────────────────

    use crate::composition::Owner;
    use crate::lang::Lang;
    use crate::session::units::{DisplayUnit, DisplayUnitMeta};

    /// 一個組字狀態的 DisplayUnit；`reading` 是音節或單一符號。
    fn unit(surface: &str, reading: Option<&str>) -> DisplayUnit {
        DisplayUnit {
            surface: surface.to_string(),
            keys: surface.to_string(),
            reading: reading.map(str::to_string),
            lang: Lang::Zh,
            owner: Owner::Auto,
            meta: DisplayUnitMeta::Zh,
        }
    }

    /// `我ㄋㄧˇ`：已轉的音節 1 個 unit，未轉的音節逐符號 3 個 unit、同一群組。
    #[test]
    fn groups_split_converted_and_unconverted_syllables() {
        let units = vec![
            unit("我", Some("ㄨㄛˇ")),
            unit("ㄋ", Some("ㄋ")),
            unit("ㄧ", Some("ㄧ")),
            unit("ˇ", Some("ˇ")),
        ];
        let syllables = vec![
            Syllable::parse("ㄨㄛˇ").unwrap(),
            Syllable::parse("ㄋㄧˇ").unwrap(),
        ];
        let groups = zh_syllable_groups(&units, &syllables).expect("要能推出群組");
        assert_eq!(
            groups.iter().map(|g| (g.start, g.end)).collect::<Vec<_>>(),
            vec![(0, 1), (1, 4)],
            "已轉音節 1 unit；未轉音節 3 個符號同屬一個群組"
        );
    }

    /// 全部已轉換：一個音節一個 unit、一個群組。
    #[test]
    fn groups_one_per_converted_syllable() {
        let units = vec![unit("我", Some("ㄨㄛˇ")), unit("你", Some("ㄋㄧˇ"))];
        let syllables = vec![
            Syllable::parse("ㄨㄛˇ").unwrap(),
            Syllable::parse("ㄋㄧˇ").unwrap(),
        ];
        let groups = zh_syllable_groups(&units, &syllables).expect("要能推出群組");
        assert_eq!(
            groups.iter().map(|g| (g.start, g.end)).collect::<Vec<_>>(),
            vec![(0, 1), (1, 2)]
        );
    }

    /// 全部未轉換：每個符號一個 unit，整句一個群組... 不，一個音節一個群組。
    #[test]
    fn groups_per_syllable_not_per_symbol() {
        let units = vec![
            unit("ㄋ", Some("ㄋ")),
            unit("ㄧ", Some("ㄧ")),
            unit("ˇ", Some("ˇ")),
            unit("ㄉ", Some("ㄉ")),
            unit("ㄚ", Some("ㄚ")),
            unit("ˋ", Some("ˋ")),
        ];
        let syllables = vec![
            Syllable::parse("ㄋㄧˇ").unwrap(),
            Syllable::parse("ㄉㄚˋ").unwrap(),
        ];
        let groups = zh_syllable_groups(&units, &syllables).expect("要能推出群組");
        assert_eq!(
            groups.iter().map(|g| (g.start, g.end)).collect::<Vec<_>>(),
            vec![(0, 3), (3, 6)],
            "兩個未轉音節各是一個群組，不切在符號中間"
        );
    }

    /// reading 缺漏（Rebuilt／Unknown unit）時不猜，回 `None`。
    #[test]
    fn groups_reject_units_without_reading() {
        let units = vec![unit("我", Some("ㄨㄛˇ")), unit("?", None)];
        let syllables = vec![
            Syllable::parse("ㄨㄛˇ").unwrap(),
            Syllable::parse("ㄋㄧˇ").unwrap(),
        ];
        assert!(zh_syllable_groups(&units, &syllables).is_none());
    }

    /// unit 比音節多出不屬於任何音節的尾巴時回 `None`（group 必須覆蓋全部）。
    #[test]
    fn groups_reject_leftover_units() {
        let units = vec![unit("我", Some("ㄨㄛˇ")), unit("你", Some("ㄋㄧˇ"))];
        let syllables = vec![Syllable::parse("ㄨㄛˇ").unwrap()];
        assert!(zh_syllable_groups(&units, &syllables).is_none());
    }
}
