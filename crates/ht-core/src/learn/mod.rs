//! 學習引擎：把散在 core 各處的學習收成一個元件。
//!
//! 這個模組產生 [`LearningHint`]，讓引擎把學習結果折進成本。P8a 起
//! [`crate::session::Session`] 在每次重建候選前用 hint 的 `rank` 排序；P8b 把
//! `prepare` 改成**借用**呼叫端自己的 `PersonalStore`（不再 clone），並把
//! `refresh_hint` 的 boost 填上真實 keys／left。P2 再把「借用」變成唯一入口：
//! 引擎**不再持有任何 `PersonalStore`**，整個 session 只有 `Session::personal`
//! 一份可寫資料。
//!
//! * [`LearningEngine::prepare`]：Session 走這條，直接讀 `&Store`；
//! * [`LearningEngine::observe`]：維持 P7 的暫時證據／正式紀錄語意，呼叫端把
//!   自己的 `&mut Store` 借進來，**Session 這一包仍不呼叫它**；Session 的學習
//!   寫入一律走 [`writer`]（P3 的單一寫入 API）；
//! * 引擎讀 hint 的 `rank` 與 `boost_lift`（P8c）：排序鍵是
//!   `(rank.group, cost - rank.lift - boost_lift)`。空 store 兩者都是 0，順序
//!   與 P8a 逐位元相同；有學習紀錄時 boost 開始影響同群組內的順序；
//! * `CrossLanguage` 暫時留在 [`crate::personal`]。
//!
//! 所以 production 行為零變化：`candidate_golden` 與 `bench` 的結果
//! 都與接線前相同。
//!
//! # 組成
//!
//! ```text
//! mod.rs     LearningEngine（對外介面；只有快取、暫時證據與 journal）
//! store.rs   PersonalStore 的查詢 façade 與 tombstone 自由函式（不換格式）
//! writer.rs  學習的單一寫入 API：一批有序 LearnOp，一次提交（P3）
//! hint.rs    prepare()：產生 LearningHint
//! events.rs  observe()／rollback()
//! cache.rs   revision-based LRU
//! ```
//!
//! # 資料怎麼記
//!
//! 只記被選的 surface 與它自己的 reading；前文與其他音節只是 context。
//! namespace 用該 surface 的語言，所以記憶不會跨語言命中：`prepare(Zh, ..)`
//! 只看 `zh` 的命名空間。
//!
//! # 事件
//!
//! 一個選字事件只有一個 `seq`：`Applied` 與它的 `Committed` 共用同一個，
//! `Undone { seq }` 回滾 `seq`（含）之後的紀錄。暫時證據最多一筆（同一時間
//! 只有一個套用中的候選）；正式紀錄的反悔上限是
//! [`events::JOURNAL_CAPACITY`]＝[`crate::personal::MAX_LANGUAGE_NOTE_UNDO`]，
//! 超出上限時 [`ObserveOutcome`] 會回報「有幾筆回不到」，不會靜默殘留。
//!
//! # 單位
//!
//! hint 的 boost 是**毫成本**，與 [`crate::personal::Store::rank_key`] 的 lift
//! 同一個尺度（[`crate::personal::HIT_LIFT`]、上限
//! [`crate::personal::LIFT_CAP`]）。接線時 `cost - boost` 就是排序成本。
//!
//! # revision
//!
//! 引擎沒有自己的 revision：hint 的 `revision` 欄位與 [`cache::CacheKey`] 都
//! 直接用 [`PersonalStore::revision`]（所有學習寫入都會遞增它）。這樣「資料
//! 變了」與「快取要失效」只有一個真相，不需要兩套修訂號。

pub mod cache;
pub mod events;
pub mod hint;
pub mod store;
pub mod writer;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::candidate::{LanguageId, LearnEvent, LearningHint};
use crate::personal::PersonalStore;

use cache::{CacheKey, HintCache};
use events::{Journal, Pending, PendingRecord};

pub use crate::engine::{LangScript, Provenance, Unit};

/// 一次 commit 的學習權重。
///
/// 一次送出算一次選取，與 [`crate::personal::Store::note_language`] 的預設權重相同。
pub const COMMIT_WEIGHT: u32 = 1;

/// `prepare()` 的防禦性計時門檻（僅供診斷計數）。
///
/// 正常輸入的 `prepare` 是數百微秒級；這個門檻只標記病態情況（例如 store 被
/// 異常放大）。**超時不丟結果**：[`LearningEngine::timed_prepare`] 先跑完
/// `hint::prepare` 才量 elapsed，超過只把 [`LearningEngine::prepare_timeouts`]
/// 加一，永遠回傳算出的 hint。
///
/// 舊行為超時回 [`LearningHint::none()`]，等於把整份學習偏好抹掉：忙碌機器
/// （CI、多 agent 同時跑）上 `Session::new` 的唯一一次 `prepare` 被排執行緒拖
/// 過 5ms 就整批失效，`learning_golden` 因而偽失敗（泥的 lift 消失、候選順序
/// 翻轉）。回傳算出的 hint 永遠不劣於 `none()`。不要把它當成防卡鍵。
pub const PREPARE_BUDGET: Duration = Duration::from_millis(5);

/// `observe()` 的結果。
///
/// `Applied`／`Committed` 沒有要回報的事，兩個數字都是 0；`Undone` 會說清楚
/// 這次回滾了幾筆、還有幾筆已經超出 journal 上限而回不到。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObserveOutcome {
    /// 這次 `Undone` 實際還原的紀錄數。
    pub undone: u32,
    /// 這次 `Undone` 想回滾、但已經被 journal 上限擠掉的紀錄數。
    ///
    /// 大於 0 就是只回滾了一部分；呼叫端不能當成「全退了」。
    pub lost: u32,
}

impl ObserveOutcome {
    /// 這次回滾是否完整（沒有回不到的紀錄）。
    pub fn is_complete(self) -> bool {
        self.lost == 0
    }
}

/// 學習引擎。
///
/// **不持有 [`PersonalStore`]**（P2）：引擎只有自己的快取、暫時證據與反悔
/// 紀錄；資料一律由呼叫端借進來（[`LearningEngine::prepare`] 的 `&PersonalStore`
/// 與 [`LearningEngine::observe`] 的 `&mut PersonalStore`）。整個 session 因此
/// 只有一份可寫資料（`Session::personal`），不會出現「hint 看到新資料、寫入
/// 落在舊資料」或「merge 加兩次」。
///
/// 引擎也不另外記 revision：快取 key 直接用 [`PersonalStore::revision`]。
#[derive(Debug, Clone, Default)]
pub struct LearningEngine {
    pending: Pending,
    journal: Journal,
    cache: HintCache,
    /// 因超過 [`PREPARE_BUDGET`] 而丟棄的 hint 次數（防禦性上限）。
    prepare_timeouts: u64,
    /// `prepare()` 被呼叫的次數；只給測試證明「紀錄沒變就不 prepare」。
    #[cfg(test)]
    prepare_calls: usize,
    /// 測試注入的慢 store 延遲；正式路徑沒有這個欄位。
    #[cfg(test)]
    prepare_delay: Option<Duration>,
    /// 測試可覆寫的預算；`None` 用 [`PREPARE_BUDGET`]。
    #[cfg(test)]
    prepare_budget: Option<Duration>,
}

impl LearningEngine {
    /// 建立引擎；不收任何個人資料。
    pub fn new() -> Self {
        Self::default()
    }

    /// 這次呼叫 `prepare` 適用的時間上限。
    fn prepare_budget(&self) -> Duration {
        #[cfg(test)]
        {
            self.prepare_budget.unwrap_or(PREPARE_BUDGET)
        }
        #[cfg(not(test))]
        {
            PREPARE_BUDGET
        }
    }

    /// 跑一次 `hint::prepare`；超過預算只計數，**不丟結果**。
    ///
    /// 計時順序是「先跑完、再量」：計時只供診斷（[`LearningEngine::prepare_timeouts`]），
    /// 不影響回傳值。舊行為超時回 `none()`，會把整份學習偏好抹掉——忙碌機器上
    /// 唯一一次 `prepare` 被排執行緒拖過預算就整批失效。現在永遠回傳算出的
    /// hint：有學習一定不劣於沒有學習，且 `none()` 與算出的 hint 不再混用。
    fn timed_prepare(
        &mut self,
        store: &PersonalStore,
        language: LanguageId,
        keys: &str,
        left: &str,
        revision: u64,
    ) -> LearningHint {
        #[cfg(test)]
        let test_delay = self.prepare_delay;
        let started = Instant::now();
        let hint = hint::prepare(
            store,
            self.pending.records(),
            language,
            keys,
            left,
            revision,
        );
        // 測試注入的慢 store 算在預算內。
        #[cfg(test)]
        if let Some(delay) = test_delay {
            std::thread::sleep(delay);
        }
        let elapsed = started.elapsed();
        if elapsed > self.prepare_budget() {
            // 只計數供診斷，**不丟結果**：hint 已經算完（成本已付），丟掉是純
            // 損失。舊行為超時回 `none()`，等於把整份學習偏好抹掉——忙碌機器
            // （CI、多 agent 同時跑）上 `Session::new` 的唯一一次 `prepare` 被排
            // 執行緒拖過 5ms 就整批失效，`learning_golden` 因而偽失敗。回傳算出
            // 的 hint 永遠不劣於 `none()`（有學習一定勝過沒有學習）。
            self.prepare_timeouts = self.prepare_timeouts.saturating_add(1);
        }
        hint
    }

    /// 每鍵一次：借一份個人資料，給語言、按鍵緩衝、左文（已送出的 `committed`
    /// 文字），回這次要用的 hint。
    ///
    /// 結果是純快取：同一個 key 連跑兩次、或關掉快取走
    /// [`LearningEngine::prepare_uncached`]，逐欄相同。快取 key 的 revision 用
    /// [`PersonalStore::revision`]（所有學習寫入都會遞增它），所以資料一變舊
    /// entry 自然不命中，不需要另外清快取。
    ///
    /// `left` 是已送出的左文文字；尾端用 [`hint::text_tail`] 算，與寫入端存鍵
    /// 時同一個函式。組字中的 units 不是左文，不要拿它的尾巴當 `left`。
    pub fn prepare(
        &mut self,
        store: &PersonalStore,
        language: LanguageId,
        keys: &str,
        left: &str,
    ) -> Arc<LearningHint> {
        #[cfg(test)]
        {
            self.prepare_calls += 1;
        }
        let tail = hint::text_tail(language, left);
        let revision = store.revision();
        let key = CacheKey::new(language, keys, tail, revision);
        if let Some(hit) = self.cache.get(&key) {
            return hit;
        }
        let hint = Arc::new(self.timed_prepare(store, language, keys, left, revision));
        self.cache.insert(key, Arc::clone(&hint));
        hint
    }

    /// 不經過快取的 `prepare()`；測試用來證明快取是純快取。
    pub fn prepare_uncached(
        &mut self,
        store: &PersonalStore,
        language: LanguageId,
        keys: &str,
        left: &str,
    ) -> Arc<LearningHint> {
        Arc::new(self.timed_prepare(store, language, keys, left, store.revision()))
    }

    /// keys／left 變了、學習資料沒變：只重折 boost，不重建 rank 表。
    ///
    /// [`prepare`](Self::prepare) 的 rank 表來自整份 store（大店鋪是每次
    /// 按鍵都跑不起來的成本），所以 [`Session`](crate::session::Session) 用
    /// revision 守著它；但 boost 只看 keys／left 與語言表，按鍵就會變。這條
    /// 路徑拿既有 hint 的 rank／blocked／lane_bias（同一個 revision 都還有效），
    /// 用 [`hint::populate_boost`] **先清掉舊 boost 再重折**：Session 每鍵都
    /// 呼叫這裡，不清的話上一鍵的 Surface／Reading 鍵會跨按鍵累積。
    ///
    /// `left` 是已送出的左文文字（[`hint::text_tail`] 算尾端，與寫入端同一個
    /// 函式）。同一組 `(store, pending, language, keys, left)` 與
    /// [`prepare_uncached`] 的結果逐欄相同——**與起始 hint 有沒有 boost 無關**
    /// （兩種起點都有測試）。回傳值不是快取內容；呼叫端自己決定要不要存。
    pub fn refresh_boost(
        &self,
        hint: &LearningHint,
        store: &PersonalStore,
        language: LanguageId,
        keys: &str,
        left: &str,
    ) -> LearningHint {
        let mut next = hint.clone();
        hint::populate_boost(
            &mut next,
            store,
            self.pending.records(),
            language,
            keys,
            left,
        );
        next
    }

    /// apply 後的暫時證據；commit 才升級；undo 回滾。
    ///
    /// 寫入落在呼叫端借進來的 [`PersonalStore`]：引擎自己不持有第二份資料。
    /// 回傳 [`ObserveOutcome`]：`Undone` 只回滾了一部分時（journal 上限）會帶
    /// 著 `lost`，呼叫端要讓使用者知道，不能當成全部還原。
    pub fn observe(&mut self, store: &mut PersonalStore, event: LearnEvent) -> ObserveOutcome {
        match event {
            LearnEvent::Applied {
                seq,
                language,
                reading,
                left,
                span,
                surface,
            } => {
                // `Applied` 不寫個人資料（design Q1）：revision 由 store 自己
                // 記，寫入才遞增；這裡只放暫時證據。
                self.pending.drop_before(seq);
                self.pending.put(PendingRecord {
                    seq,
                    language,
                    surface,
                    reading,
                    left,
                    span,
                });
                ObserveOutcome::default()
            }
            LearnEvent::Committed {
                seq,
                language,
                reading,
                left,
                span: _,
                surface,
            } => {
                self.pending.drop_before(seq);
                self.pending.take(seq);
                if language != LanguageId::Und && !surface.is_empty() {
                    // 只記這個 surface 與它自己的 reading；left 只是 context，
                    // 用與 prepare 相同的尾端正規化。revision 由 store 的寫入
                    // 自己遞增（`note_language_weighted` 會 touch）。
                    let tail = hint::text_tail(language, &left);
                    store.note_language_weighted(
                        language,
                        &reading,
                        &surface,
                        &tail,
                        COMMIT_WEIGHT,
                        0,
                    );
                    self.journal.record(seq, 1);
                }
                ObserveOutcome::default()
            }
            LearnEvent::Undone { seq } => {
                // `seq` 之後（含自己）的套用都撤銷；暫時證據最多一筆，直接清。
                // 還原的 revision 由 store 的 `undo_language_note` 自己遞增。
                self.pending.clear();
                let (undone, lost) = self.journal.rollback_from(seq, store);
                ObserveOutcome { undone, lost }
            }
        }
    }

    /// 在某個語言標記「不要」這個詞面（寫進借進來的 store）。
    ///
    /// 寫進該語言自己的 tombstone 表；舊版全域 `tombstones` 不動（它仍然只
    /// 在 production 的忘記路徑寫入）。
    pub fn block(&mut self, store: &mut PersonalStore, language: LanguageId, surface: &str) {
        store::block(store, language, surface);
    }

    /// 解除某個語言的「不要」；回傳是否真的有這筆。
    pub fn unblock(
        &mut self,
        store: &mut PersonalStore,
        language: LanguageId,
        surface: &str,
    ) -> bool {
        store::unblock(store, language, surface)
    }

    /// 目前的暫時證據筆數（0 或 1）。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// 目前有幾筆正式紀錄可以回滾。
    pub fn journal_len(&self) -> usize {
        self.journal.len()
    }

    /// 快取目前幾筆。
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// 目前的暫時證據（測試用；同一時間最多一筆）。
    #[cfg(test)]
    pub(crate) fn pending_records(&self) -> &[PendingRecord] {
        self.pending.records()
    }

    /// `prepare()` 被呼叫的次數（測試用）。
    #[cfg(test)]
    pub(crate) fn prepare_calls(&self) -> usize {
        self.prepare_calls
    }

    /// 因超過 [`PREPARE_BUDGET`] 而丟棄的 hint 次數。
    pub fn prepare_timeouts(&self) -> u64 {
        self.prepare_timeouts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candidate::{BoostKey, BoostKind};

    fn committed(
        seq: u64,
        language: LanguageId,
        reading: &str,
        left: &str,
        surface: &str,
    ) -> LearnEvent {
        LearnEvent::Committed {
            seq,
            language,
            reading: reading.to_string(),
            left: left.to_string(),
            span: 1,
            surface: surface.to_string(),
        }
    }

    fn applied(
        seq: u64,
        language: LanguageId,
        reading: &str,
        left: &str,
        surface: &str,
    ) -> LearnEvent {
        LearnEvent::Applied {
            seq,
            language,
            reading: reading.to_string(),
            left: left.to_string(),
            span: 1,
            surface: surface.to_string(),
        }
    }

    /// 驗收 1：固定 store → 同一 key 連跑兩次，逐欄相同。
    #[test]
    fn prepare_is_deterministic_for_the_same_key() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        let left = "去";
        let first = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        let second = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(*first, *second);
        assert_eq!(
            *first,
            *engine.prepare_uncached(&store, LanguageId::Zh, "wo3", left)
        );
        assert_eq!(first.revision, store.revision());
        assert_eq!(first.surface("我"), hint::BOOST_UNIT);
        assert_eq!(first.context("去"), hint::BOOST_UNIT);
    }

    /// 超時不丟結果：慢的 store 超過預算照樣回傳已算出的 hint（學習偏好不得
    /// 靜默消失），只把計數加一供診斷；正常速度路徑不受影響。
    ///
    /// 這是 v0.4.5 CI `learning_golden` 偽失敗的回歸測試：舊行為超時回
    /// `none()`，忙碌機器上 `Session::new` 的唯一一次 `prepare` 被排執行緒拖過
    /// 5ms 就整批遺失學習，泥的 lift 消失、候選順序翻轉。注入延遲強迫超時，
    /// 斷言 hint 仍是算出的那份（非 `none()`、boost 還在）。
    #[test]
    fn slow_prepare_still_returns_the_computed_hint() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        // 注入 20ms 的慢 store；預設預算是 5ms，必定命中超時分支。
        engine.prepare_delay = Some(Duration::from_millis(20));
        let hint = engine.prepare(&store, LanguageId::Zh, "wo3", "去");
        // 超時也不得回 none()：學習結果必須保留（成本已付，丟掉是純損失）。
        assert_ne!(
            *hint,
            LearningHint::none(),
            "超時不得回 none()，學習偏好不可靜默遺失"
        );
        assert_eq!(hint.surface("我"), hint::BOOST_UNIT, "超時仍要有詞面 boost");
        assert_eq!(hint.context("去"), hint::BOOST_UNIT, "超時仍要有左文 boost");
        assert_eq!(engine.prepare_timeouts(), 1, "超時仍要計數（診斷用）");

        // 同一份資料、不注入延遲：正常路徑照常產生 boost，不會被誤擋。
        let mut fast_store = PersonalStore::new();
        let mut fast = LearningEngine::new();
        fast.observe(
            &mut fast_store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        let fast_hint = fast.prepare(&fast_store, LanguageId::Zh, "wo3", "去");
        assert_eq!(fast_hint.surface("我"), hint::BOOST_UNIT);
        assert_eq!(fast_hint.context("去"), hint::BOOST_UNIT);
        assert_eq!(fast.prepare_timeouts(), 0, "正常速度不該計數");
    }

    /// 驗收 2：LRU 命中與關掉快取結果相同，淘汰之後也一樣。
    #[test]
    fn cache_hit_matches_uncached_path() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        let left = "去";
        let miss = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        let hit = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(engine.cache_len(), 1);
        assert_eq!(
            *hit,
            *engine.prepare_uncached(&store, LanguageId::Zh, "wo3", left)
        );
        assert_eq!(*miss, *hit);

        // 塞滿快取、逼掉這一筆，再算一次仍然相同。
        for index in 0..(cache::CACHE_CAPACITY + 8) {
            engine.prepare(&store, LanguageId::Zh, &format!("su{index}"), left);
        }
        assert_eq!(engine.cache_len(), cache::CACHE_CAPACITY);
        let evicted = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(*evicted, *hit, "淘汰後重算的結果必須與命中時相同");
    }

    /// 驗收 3：Committed 之後 store 的 revision +1，同一 key 拿到新 hint。
    #[test]
    fn commit_bumps_revision_and_changes_the_hint() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        let left = "去";
        let before = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(before.context("去"), 0);
        assert_eq!(store.revision(), 0);

        let outcome = engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        assert_eq!(outcome, ObserveOutcome::default());
        assert_eq!(store.revision(), 1, "commit 讓 revision +1");

        let after = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(after.revision, 1);
        assert_ne!(*after, *before, "同一個 key 要拿到新 hint");
        assert_eq!(after.surface("我"), hint::BOOST_UNIT);
        assert_eq!(after.context("去"), hint::BOOST_UNIT);
    }

    /// 驗收 4：Undone 回滾該 seq 之後的紀錄。
    #[test]
    fn undone_rolls_back_records_from_seq() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        engine.observe(
            &mut store,
            committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"),
        );
        let left = "去";
        let both = engine.prepare(&store, LanguageId::Zh, "su3", left);
        assert_eq!(both.surface("你"), hint::BOOST_UNIT);
        assert_eq!(both.surface("我"), hint::BOOST_UNIT);
        assert_eq!(engine.journal_len(), 2);

        let outcome = engine.observe(&mut store, LearnEvent::Undone { seq: 2 });
        assert_eq!(outcome, ObserveOutcome { undone: 1, lost: 0 });
        assert!(outcome.is_complete());
        assert_eq!(engine.journal_len(), 1);
        let one = engine.prepare(&store, LanguageId::Zh, "su3", left);
        assert_eq!(one.surface("你"), 0, "seq 2 之後的紀錄要回滾");
        assert_eq!(one.surface("我"), hint::BOOST_UNIT, "seq 1 要留著");
        assert_eq!(store.language_surface_count(LanguageId::Zh, "你"), 0);
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 1);

        engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
        assert_eq!(engine.journal_len(), 0);
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 0);
        assert!(store.languages.is_empty(), "回滾後不留空命名空間");
    }

    /// 回滾是「該 seq 之後」：一次 undo 蓋掉兩筆。
    #[test]
    fn undone_from_earlier_seq_rolls_back_everything_after_it() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        engine.observe(
            &mut store,
            committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"),
        );
        let outcome = engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome, ObserveOutcome { undone: 2, lost: 0 });
        assert_eq!(engine.journal_len(), 0);
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 0);
        assert_eq!(store.language_surface_count(LanguageId::Zh, "你"), 0);
        // 沒有東西可回滾時 store 的 revision 不動。
        let revision = store.revision();
        let outcome = engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome, ObserveOutcome::default());
        assert_eq!(store.revision(), revision);
    }

    /// 驗收 3（fix）：40 次 Committed 之後 Undone{1} 只能回滾 32 筆，要說實話。
    #[test]
    fn deep_undo_reports_what_it_could_not_roll_back() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        for seq in 1..=40u64 {
            engine.observe(
                &mut store,
                committed(seq, LanguageId::Zh, "ㄨㄛˇ", "去", &format!("詞{seq}")),
            );
        }
        assert_eq!(engine.journal_len(), events::JOURNAL_CAPACITY);
        let outcome = engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome.undone, 32, "只能回滾 32 筆");
        assert_eq!(outcome.lost, 8, "前 8 筆已經超出上限");
        assert!(!outcome.is_complete(), "不能假裝全退了");
        assert_eq!(engine.journal_len(), 0, "journal 已經清空");
        assert_eq!(
            store.language_surface_count(LanguageId::Zh, "詞9"),
            0,
            "留在 journal 的 32 筆要真的還原"
        );
        assert_eq!(
            store.language_surface_count(LanguageId::Zh, "詞1"),
            1,
            "超出上限的那 8 筆還在個人資料裡"
        );
    }

    /// 驗收 5：跨語言不命中。
    #[test]
    fn memory_does_not_cross_languages() {
        let mut zh_store = PersonalStore::new();
        let mut zh = LearningEngine::new();
        zh.observe(
            &mut zh_store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        let ja_store = PersonalStore::new();
        let mut ja = LearningEngine::new();

        let left = "去";
        let zh_hint = zh.prepare(&ja_store, LanguageId::Ja, "watasi", left);
        let ja_hint = ja.prepare(&ja_store, LanguageId::Ja, "watasi", left);
        assert_eq!(zh_hint.surface("我"), 0, "zh 的紀錄不得進 ja 的 hint");
        assert_eq!(zh_hint.context("去"), 0);
        assert_eq!(zh_hint.reading("ㄨㄛˇ"), 0);
        assert_eq!(zh_hint.surface("我"), ja_hint.surface("我"));
        assert_eq!(zh_hint.lane_bias, ja_hint.lane_bias, "ja 的 lane_bias 不變");
        assert_eq!(zh_hint.depth, ja_hint.depth);

        // 反過來：ja 的紀錄也不影響 zh。
        zh.observe(
            &mut zh_store,
            committed(2, LanguageId::Ja, "わたし", "去", "私"),
        );
        let zh_hint = zh.prepare(&zh_store, LanguageId::Zh, "wo3", left);
        assert_eq!(zh_hint.surface("私"), 0);
        assert_eq!(zh_hint.surface("我"), hint::BOOST_UNIT);
    }

    /// Applied 只是暫時證據：不寫個人資料，commit 才升級。
    #[test]
    fn applied_is_provisional_until_committed() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        let left = "去";
        engine.observe(&mut store, applied(7, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        assert_eq!(engine.pending_len(), 1);
        assert!(store.languages.is_empty(), "Applied 不寫個人資料");
        assert_eq!(store.revision(), 0, "Applied 不寫 store，revision 不動");
        let hint = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(hint.surface("我"), events::PENDING_BOOST);

        engine.observe(
            &mut store,
            committed(7, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        assert_eq!(engine.pending_len(), 0, "commit 之後沒有暫時證據");
        let hint = engine.prepare(&store, LanguageId::Zh, "wo3", left);
        assert_eq!(hint.surface("我"), hint::BOOST_UNIT, "升級成正式 boost");
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 1);
    }

    /// 驗收 2（fix）：Applied 與它的 Committed 共用 seq，只留一筆正式紀錄。
    #[test]
    fn applied_and_committed_share_one_seq() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(&mut store, applied(5, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(
            &mut store,
            committed(5, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        assert_eq!(engine.pending_len(), 0);
        assert_eq!(engine.journal_len(), 1, "一個 selection 只有一筆紀錄");
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 1);
        assert_eq!(
            store.languages["zh"].surfaces.len(),
            1,
            "同一個 seq 不會記成兩筆"
        );
    }

    /// 驗收 1（fix）：pending 最多一筆，任何事件都先丟掉更舊的。
    #[test]
    fn pending_keeps_only_the_newest_selection() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(&mut store, applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(&mut store, applied(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        assert_eq!(engine.pending_len(), 1);
        assert_eq!(engine.pending_records()[0].surface, "你");

        // Applied{1} 之後兩個 Committed，再 Undone{2}：pending 不會殘留。
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(&mut store, applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(
            &mut store,
            committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"),
        );
        engine.observe(&mut store, committed(3, LanguageId::Zh, "ㄊㄚ", "去", "他"));
        engine.observe(&mut store, LearnEvent::Undone { seq: 2 });
        assert_eq!(engine.pending_len(), 0);

        // 100 個不同 seq 的 Applied：pending 永遠一筆。
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        for seq in 1..=100u64 {
            engine.observe(
                &mut store,
                applied(seq, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
            );
            assert_eq!(engine.pending_len(), 1);
        }
        assert_eq!(engine.pending_records()[0].seq, 100);
    }

    /// Undone 也清掉還沒 commit 的暫時證據。
    #[test]
    fn undone_drops_pending_evidence() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(&mut store, applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(&mut store, applied(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        engine.observe(&mut store, LearnEvent::Undone { seq: 2 });
        assert_eq!(engine.pending_len(), 0);
        engine.observe(&mut store, applied(3, LanguageId::Zh, "ㄊㄚ", "去", "他"));
        engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
        assert_eq!(engine.pending_len(), 0);
        let hint = engine.prepare(&store, LanguageId::Zh, "wo3", "去");
        assert_eq!(hint.surface("我"), 0);
        assert_eq!(hint.surface("他"), 0);
    }

    /// 驗收 4（fix）：tombstone 分語言，legacy 全域只讀。
    #[test]
    fn tombstones_are_per_language_with_legacy_global() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.block(&mut store, LanguageId::Zh, "不要我");
        let zh = engine.prepare(&store, LanguageId::Zh, "ji3", "");
        let ja = engine.prepare(&store, LanguageId::Ja, "watasi", "");
        let key = BoostKey::new(BoostKind::Surface, "不要我");
        assert!(zh.is_blocked(LanguageId::Zh, &key), "zh 標記擋 zh");
        assert!(!ja.is_blocked(LanguageId::Ja, &key), "zh 標記不擋 ja");
        assert!(engine.unblock(&mut store, LanguageId::Zh, "不要我"));
        assert!(!engine.unblock(&mut store, LanguageId::Zh, "不要我"));

        // legacy 全域 tombstone：直接塞進舊欄位，讀取時兩個語言都擋。
        store.tombstones.insert("壞".to_string());
        store.touch();
        let legacy = BoostKey::new(BoostKind::Surface, "壞");
        assert!(engine
            .prepare(&store, LanguageId::Zh, "ji3", "")
            .is_blocked(LanguageId::Zh, &legacy));
        assert!(engine
            .prepare(&store, LanguageId::Ja, "watasi", "")
            .is_blocked(LanguageId::Ja, &legacy));
        assert!(store.language_tombstones.is_empty(), "新寫入不碰舊欄位");
    }

    /// P2：外部 store 的寫入（revision 遞增）讓快取不會回舊答案。
    #[test]
    fn external_store_writes_invalidate_the_cache() {
        let mut store = PersonalStore::new();
        let mut engine = LearningEngine::new();
        engine.observe(
            &mut store,
            committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"),
        );
        let before = engine.prepare(&store, LanguageId::Zh, "wo3", "去");
        assert_eq!(before.surface("我"), hint::BOOST_UNIT);
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 3, 0);
        let after = engine.prepare(&store, LanguageId::Zh, "wo3", "去");
        assert_eq!(
            after.surface("我"),
            hint::BOOST_LIFT_CAP,
            "四次命中頂到 ranker 的上限"
        );
        assert_eq!(
            *after,
            *engine.prepare_uncached(&store, LanguageId::Zh, "wo3", "去")
        );
    }

    /// P2：引擎不持有 store；同一份資料、同一個 key，快取路徑、非快取路徑與
    /// 第二個引擎都必須逐欄相同（拿掉自有 store 不能改變 hint）。
    #[test]
    fn prepare_is_the_only_path_and_matches_uncached() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        store.note_manual("你", "ㄋㄧˇ", 1);
        let left = "去";

        let mut engine = LearningEngine::new();
        let cached = engine.prepare(&store, LanguageId::Zh, "ji3", left);
        assert_eq!(
            *cached,
            *engine.prepare_uncached(&store, LanguageId::Zh, "ji3", left)
        );
        assert_eq!(cached.revision, store.revision());

        let mut other = LearningEngine::new();
        assert_eq!(
            *other.prepare(&store, LanguageId::Zh, "ji3", left),
            *cached,
            "同一份資料、不同引擎也要逐欄相同"
        );
    }

    /// P2：`prepare` 拿真實 keys／left 會填 boost，但 `rank` 與空緩衝完全相同
    /// （引擎只讀 rank，排序不變）。
    #[test]
    fn prepare_fills_boost_without_changing_rank() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);

        let mut empty = LearningEngine::new();
        let no_keys = empty.prepare(&store, LanguageId::Zh, "", "");
        let mut real = LearningEngine::new();
        let with_keys = real.prepare(&store, LanguageId::Zh, "ji3", "去");

        assert_eq!(no_keys.surface("我"), 0, "空緩衝不填 boost");
        assert!(with_keys.surface("我") > 0, "真實按鍵緩衝命中詞面 boost");
        assert!(with_keys.context("去") > 0, "真實左文命中 context boost");
        assert_eq!(
            with_keys.rank("我", "ㄨㄛˇ"),
            no_keys.rank("我", "ㄨㄛˇ"),
            "rank 與 keys／left 無關，排序不變"
        );
    }

    /// P8c：`refresh_boost` 與 `prepare` 對同一組輸入逐欄相同。
    ///
    /// refresh 路徑只是不重建 rank 表（重用同一個 revision 的舊 hint），
    /// 結果不能有任何差異；Session 的 keys／left 守門靠這條等價性。
    #[test]
    fn refresh_boost_matches_prepare() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        let left = "去";

        let mut fresh = LearningEngine::new();
        let prepared = fresh.prepare(&store, LanguageId::Zh, "ji3", left);

        // 舊 hint：空緩衝、空左文（`Session::new` 的形狀）；再 refresh 成真實輸入。
        let mut stale_engine = LearningEngine::new();
        let stale = stale_engine.prepare(&store, LanguageId::Zh, "", "");
        let refresh_engine = LearningEngine::new();
        let refreshed = refresh_engine.refresh_boost(&stale, &store, LanguageId::Zh, "ji3", left);

        assert_eq!(refreshed, *prepared, "refresh_boost 與 prepare 逐欄相同");
        assert_eq!(refreshed.tail, "去");
        assert_eq!(refreshed.surface("我"), prepared.surface("我"));
        assert_eq!(
            refreshed.boost_lift("我", "ㄨㄛˇ"),
            prepared.boost_lift("我", "ㄨㄛˇ")
        );
    }

    /// P8c 修正：起始 hint **已帶 boost** 時，`refresh_boost` 仍要與 `prepare`
    /// 逐欄相同——舊的 Surface／Reading 鍵必須清掉，不能跨按鍵累積。
    ///
    /// Session 每鍵都用上一鍵的 hint 呼叫 `refresh_boost`；不清舊鍵的話，
    /// `su3` 折進來的 `泥`／`ㄋㄧˇ` 會跟著退格後的 `su` 一直留到下一次
    /// 學習寫入（revision bump）為止。上面的等價測試起始 hint 沒有 boost，
    /// 測不到這件事；這支補起來。
    #[test]
    fn refresh_boost_clears_stale_boosts() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄋㄧˇ", "泥", "", 2, 0);
        let left = "去";

        let mut engine = LearningEngine::new();
        // 上一鍵的 hint：緩衝 "su3" 命中 ㄋㄧˇ，泥有 surface＋reading boost。
        let with_boost = engine.prepare(&store, LanguageId::Zh, "su3", left);
        assert!(with_boost.surface("泥") > 0, "su3 應該折進泥的 boost");
        assert!(with_boost.reading("ㄋㄧˇ") > 0);

        // 退格成 "su"：緩衝解不出完整的 ㄋㄧˇ，完整 prepare 沒有泥的 boost。
        let fresh = engine.prepare_uncached(&store, LanguageId::Zh, "su", left);
        assert_eq!(fresh.surface("泥"), 0, "su 緩衝不得命中泥");
        assert_eq!(fresh.boost_lift("泥", "ㄋㄧˇ"), 0);

        // 拿已帶 boost 的舊 hint 去 refresh：結果必須與完整 prepare 相同。
        let refreshed = engine.refresh_boost(&with_boost, &store, LanguageId::Zh, "su", left);
        assert_eq!(
            refreshed.surface("泥"),
            0,
            "舊 hint 的泥 boost 不得殘留到 su"
        );
        assert_eq!(refreshed.boost_lift("泥", "ㄋㄧˇ"), 0);
        assert_eq!(
            refreshed, *fresh,
            "起點帶 boost 時 refresh_boost 仍要與 prepare 逐欄相同"
        );
    }

    /// P2：`Store::forget_in` 只寫該語言的 tombstone；zh forget 之後 ja 的
    /// hint 不受影響，legacy 全域 tombstone 仍讀得到（擋所有語言）。
    #[test]
    fn forget_in_is_per_language_and_legacy_still_read() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Ja, "い", "井", "", 1, 0);
        store.note_language_weighted(LanguageId::Zh, "ㄐㄧㄥˇ", "井", "", 1, 0);
        assert!(store.forget_in(LanguageId::Zh, "井"));
        assert!(
            store.tombstones.is_empty(),
            "新 forget 不寫 legacy 全域 tombstone"
        );
        assert!(store
            .language_tombstones
            .get("zh")
            .is_some_and(|words| words.contains("井")));

        let key = BoostKey::new(BoostKind::Surface, "井");
        let mut engine = LearningEngine::new();
        let zh = engine.prepare(&store, LanguageId::Zh, "", "");
        let ja = engine.prepare(&store, LanguageId::Ja, "", "");
        assert!(zh.is_blocked(LanguageId::Zh, &key), "zh forget 擋 zh");
        assert!(!ja.is_blocked(LanguageId::Ja, &key), "zh forget 不擋 ja");

        // legacy 全域 tombstone 仍是既有資料：讀取時擋所有語言。
        store.tombstones.insert("壞".to_string());
        store.touch();
        let legacy = engine.prepare(&store, LanguageId::Ja, "", "");
        assert!(
            legacy.is_blocked(LanguageId::Ja, &BoostKey::new(BoostKind::Surface, "壞")),
            "legacy 全域 tombstone 照舊擋 ja"
        );
    }

    /// 不改個人資料格式：能讀既有 `personal.json`，引擎唯讀、存回去也不多欄位。
    #[test]
    fn personal_store_format_is_untouched() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        let path = std::env::temp_dir()
            .join(format!("ht-learn-engine-{}-format", std::process::id()))
            .join("personal.json");
        store.save(&path).expect("存檔");
        let loaded = PersonalStore::load(&path).expect("讀回");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();

        let before = serde_json::to_value(&loaded).expect("序列化");
        let mut engine = LearningEngine::new();
        let hint = engine.prepare(&loaded, LanguageId::Zh, "wo3", "去");
        assert_eq!(hint.surface("我"), hint::BOOST_LIFT_CAP);
        // 引擎沒有另外的存檔欄位，也不能改寫借進來的資料；`revision` 是
        // personal 自己的欄位（hint 守衛用），不是學習引擎額外寫進去的格式。
        let after = serde_json::to_value(&loaded).expect("序列化");
        assert_eq!(after, before, "prepare 是唯讀，不得改動任何欄位");
        assert!(before.get("learn").is_none());
        assert!(
            before
                .get("revision")
                .and_then(|value| value.as_u64())
                .is_some(),
            "revision 是 personal 欄位，round-trip 要保留"
        );
        let mut before_fields = before.clone();
        before_fields
            .as_object_mut()
            .expect("物件")
            .remove("revision");
        let mut loaded_fields = serde_json::to_value(&loaded).expect("序列化");
        loaded_fields
            .as_object_mut()
            .expect("物件")
            .remove("revision");
        assert_eq!(
            before_fields, loaded_fields,
            "除了新增的 revision 外不得改動任何既有欄位"
        );
    }
}
