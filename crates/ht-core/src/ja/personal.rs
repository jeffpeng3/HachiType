//! 日文個人學習：記住使用者選過的文節、它當時的讀音與左文節。
//!
//! 學習資料寫進共用的個人資料檔 [`crate::personal::PersonalStore`]，以
//! [`LanguageId::Ja`] 命名空間區分，和注音學習共用同一份 store：
//!
//! - 鍵值是 [`reading::key`] 加上左文節正規化後的內容；換了前文就不會套用。
//! - 只調整排序，不改變讀音對應；加成有上限，不會壓過差距明顯的統計首選，
//!   也不動來源不是轉換的候選（記号、かな表記等明確候選類型）。
//! - 反悔、忘記與重置都由共用 store 的語言命名空間處理。
//!
//! 舊版獨立檔只存在於設計文件，沒有寫入者，也從未被寫出；因此不需要
//! 遷移函式。

use crate::ja::decode::{JaCandidate, JaCandidateSource, JaClause, JaResult};
use crate::reading::{self, Sequence, Unit};

/// 參與左文正規化的前文長度上限。只取靠近組字區的尾巴，
/// 文件再長也不會讓同一個前文的鍵跟著變長。
const MAX_CONTEXT_CHARS: usize = 24;

/// 學習成本尺度：`JaEntry` 的成本是 Mozc 原始整數，分數是除以 1000 的尺度。
const COST_SCALE: f64 = 1_000.0;

/// 學習加成的預設值。
///
/// 取 log2 讓第二次以後遞減，上限刻意不大：統計成本差距超過上限的候選，
/// 學習不該翻盤。
pub const DEFAULT_BOOST: f64 = 0.75;

/// 單一文節的學習加成上限。
pub const DEFAULT_MAX_BOOST: f64 = 2.0;

/// 正規化左文節：移除空白、英文字母轉小寫，只留最後
/// [`MAX_CONTEXT_CHARS`] 個字元。
///
/// 換前文時鍵一定不同，相同前文的空白差異不會拆成兩筆。
pub fn normalize_left(left: &str) -> String {
    let mut out: String = left
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let chars: Vec<char> = out.chars().collect();
    if chars.len() > MAX_CONTEXT_CHARS {
        out = chars[chars.len() - MAX_CONTEXT_CHARS..].iter().collect();
    }
    out
}

/// 把一段かな讀音拆成讀音單位序列。
pub fn reading_units(reading: &str) -> Sequence {
    reading
        .chars()
        .map(|ch| Unit::new(ch.to_string()))
        .collect()
}

/// 明確的候選類型（記号等）不加成、也不因學習被換到別的類型前面。
///
/// 對齊 Go `boostable`：只有轉換來源（`convert`／`personal`）可以重排。
fn boostable(cand: &JaCandidate) -> bool {
    matches!(cand.source, JaCandidateSource::Convert)
}

fn clause_reading(clause: &JaClause) -> Sequence {
    if !clause.reading.is_empty() {
        return reading_units(&clause.reading);
    }
    let mut seq = Sequence::new();
    for seg in &clause.segments {
        seq.extend(reading_units(&seg.reading));
    }
    seq
}

/// 讀音是否全為平假名（長音符與踊り字視為かな）。
fn hiragana_reading(seq: &[Unit]) -> bool {
    !seq.is_empty()
        && seq.iter().all(|unit| {
            unit.as_str().chars().all(|ch| {
                matches!(ch, 'ー' | 'ゝ' | 'ゞ')
                    || ('\u{3041}'..='\u{3096}').contains(&ch)
                    || ('\u{309d}'..='\u{309f}').contains(&ch)
            })
        })
}

/// 詞面是否全為片假名（全角、半角、長音符與踊り字）。
fn katakana_surface(surface: &str) -> bool {
    let mut seen = false;
    for ch in surface.chars() {
        match ch {
            'ー' | 'ゝ' | 'ゞ' => {}
            '\u{30a1}'..='\u{30fa}' | '\u{30fd}'..='\u{30ff}' | '\u{ff66}'..='\u{ff9d}' => {
                seen = true;
            }
            _ => return false,
        }
    }
    seen
}

/// 共用 personal store 的日文學習視圖。
///
/// 日文學習與注音學習寫在同一份 [`crate::personal::Store`]，以
/// [`crate::personal::LanguageId::Ja`] 命名空間區分；這個視圖只讀該命名空間，
/// 加成公式與尺度沿用前身 `core/ja/personal`：
///
/// `bonus = min(boost × log2(1 + 次數), max_boost)`
///
/// 同讀音、同左文、同詞面的紀錄給完整加成；只有同讀音、同詞面但左文不同的
/// 紀錄給 [`UNIFIED_GLOBAL_FACTOR`] 倍的加成。後者讓「同一句再打一次」在
/// 新的前文下仍然看得到學習結果，但單次學習不會壓過成本差距明顯的首選。
#[derive(Debug, Clone, Copy)]
pub struct UnifiedLearning<'a> {
    /// 共用的個人資料。
    pub store: &'a crate::personal::PersonalStore,
    /// 每次學習的加成；0 使用 [`DEFAULT_BOOST`]。
    pub boost: f64,
    /// 單一文節的加成上限；0 使用 [`DEFAULT_MAX_BOOST`]。
    pub max_boost: f64,
}

impl<'a> UnifiedLearning<'a> {
    /// 以預設加成建立視圖。
    pub fn new(store: &'a crate::personal::PersonalStore) -> Self {
        Self {
            store,
            boost: 0.0,
            max_boost: 0.0,
        }
    }

    fn boost_value(&self) -> f64 {
        if self.boost > 0.0 {
            self.boost
        } else {
            DEFAULT_BOOST
        }
    }

    fn max_boost_value(&self) -> f64 {
        if self.max_boost > 0.0 {
            self.max_boost
        } else {
            DEFAULT_MAX_BOOST
        }
    }

    fn bonus(&self, count: u32) -> f64 {
        if count == 0 {
            return 0.0;
        }
        let bonus = self.boost_value() * (1.0 + f64::from(count)).log2();
        bonus.min(self.max_boost_value())
    }

    /// 某個文節在指定前文下的學習加成。
    ///
    /// 平假名讀音配片假名詞面（`わた` → `ワタ`）不給加成。使用者可能是
    /// 手動切過一次片假名，但這不該變成之後每一次 `wata` 的預設；片假名
    /// 仍留在候選裡，只是不能靠學習壓過平假名首選。其他詞面照原本加成；
    /// 外來語的統計排序不受這條規則影響。
    pub fn clause_bonus(&self, clause: &JaClause, left: &str) -> f64 {
        let seq = clause_reading(clause);
        if seq.is_empty() || clause.surface.is_empty() {
            return 0.0;
        }
        if hiragana_reading(&seq) && katakana_surface(&clause.surface) {
            return 0.0;
        }
        let reading = reading::key(&seq);
        let context = self.store.language_context_count(
            crate::personal::LanguageId::Ja,
            &normalize_left(left),
            &clause.surface,
        );
        let reading_count = self.store.language_reading_count(
            crate::personal::LanguageId::Ja,
            &reading,
            &clause.surface,
        );
        // 同前文的次數不會超過同讀音的次數；取較小值是這一組（讀音、前文、
        // 詞面）的聯合次數上界。
        let exact = self.bonus(context.min(reading_count));
        let global = self.bonus(reading_count) * UNIFIED_GLOBAL_FACTOR;
        exact.max(global)
    }

    /// 整串文節的學習加成；前文逐節串接，與學習時一致。
    pub fn score(&self, clauses: &[JaClause], left: &str) -> f64 {
        let mut total = 0.0;
        let mut left = left.to_string();
        for clause in clauses {
            total += self.clause_bonus(clause, &left);
            if !clause.surface.is_empty() {
                left = clause.surface.clone();
            }
        }
        total
    }

    /// 這個語言是否還沒有任何學習紀錄。
    pub fn is_empty(&self) -> bool {
        self.store
            .language_selections(crate::personal::LanguageId::Ja)
            == 0
    }

    /// 依學習加成重排 N-best；同分維持原始分數與詞面順序。
    pub fn rank_results(&self, results: &mut [JaResult], left: &str) {
        if self.is_empty() {
            return;
        }
        // PERF-4②：分數每項只算一次（舊版比較器每次比較重算兩邊的
        // clause_bonus，O(n log n) 次查表）；排序鍵與 tie-break 不變。
        let scores: Vec<f64> = results
            .iter()
            .map(|result| result.score + self.score(&result.clauses, left))
            .collect();
        let mut order: Vec<usize> = (0..results.len()).collect();
        order.sort_by(|&a, &b| {
            scores[b]
                .total_cmp(&scores[a])
                .then_with(|| results[b].score.total_cmp(&results[a].score))
                .then_with(|| results[a].surface().cmp(&results[b].surface()))
        });
        // 依 order 原地重排（cycle following，避免 clone 整份結果）。
        let mut done = vec![false; results.len()];
        for start in 0..results.len() {
            if done[start] || order[start] == start {
                done[start] = true;
                continue;
            }
            let mut cycle = Vec::new();
            let mut at = start;
            while !done[at] {
                done[at] = true;
                cycle.push(at);
                at = order[at];
            }
            for pair in cycle.windows(2) {
                results.swap(pair[0], pair[1]);
            }
        }
    }

    /// 依學習加成重排候選；只調整轉換來源的候選。
    pub fn rank_candidates(&self, candidates: &mut [JaCandidate], left: &str) {
        if self.is_empty() {
            return;
        }
        let mut ranked: Vec<(JaCandidate, f64)> = candidates
            .iter()
            .cloned()
            .map(|cand| {
                let mut score = -f64::from(cand.cost) / COST_SCALE;
                if boostable(&cand) && !cand.reading.is_empty() && !cand.surface.is_empty() {
                    let clause = JaClause {
                        reading: cand.reading.clone(),
                        surface: cand.surface.clone(),
                        segments: Vec::new(),
                        cost: cand.cost,
                    };
                    score += self.score(std::slice::from_ref(&clause), left);
                }
                (cand, score)
            })
            .collect();
        ranked.sort_by(|(a, score_a), (b, score_b)| {
            score_b
                .total_cmp(score_a)
                .then_with(|| a.cost.cmp(&b.cost))
                .then_with(|| a.surface.cmp(&b.surface))
        });
        for (slot, (cand, _)) in candidates.iter_mut().zip(ranked) {
            *slot = cand;
        }
    }
}

/// 沒有同前文紀錄時，同讀音學習的加成折減。
pub const UNIFIED_GLOBAL_FACTOR: f64 = 0.5;

/// 被動接受首選的證據權重。
pub const UNIFIED_PASSIVE_WEIGHT: u32 = 1;

/// 明確手選（含非首選）的證據權重。
///
/// 選了非首選比照前身的手選來源，給兩倍證據，讓下一次優先反映這個選擇。
pub const UNIFIED_MANUAL_WEIGHT: u32 = 2;

/// 把一次提交的文節轉成 `learn::writer` 的命名空間操作（**不寫入**）。
///
/// 第一個文節的前文是 `left`，其餘用前一個文節的詞面；讀音以
/// [`reading::key`] 的空白分隔形式儲存，和注音共用同一個鍵的形狀。操作數
/// 就是實際記下的文節數（舊 `learn_unified` 的回傳值）；呼叫端用
/// [`crate::learn::writer::commit`] 一次提交。
pub fn unified_ops(
    clauses: &[JaClause],
    left: &str,
    weight: u32,
    at: i64,
) -> Vec<crate::learn::writer::LearnOp> {
    let mut left = left.to_string();
    let mut ops = Vec::new();
    for clause in clauses {
        let seq = clause_reading(clause);
        if seq.is_empty() || clause.surface.is_empty() {
            continue;
        }
        ops.push(crate::learn::writer::LearnOp::Namespace {
            language: crate::personal::LanguageId::Ja,
            surface: clause.surface.clone(),
            reading: reading::key(&seq),
            left: normalize_left(&left),
            weight,
            at,
            short: false,
        });
        left = clause.surface.clone();
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::writer;
    use crate::personal::{LanguageId, PersonalStore};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("ht-ja-personal-{tag}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path).expect("建立測試資料夾");
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // ---- 共用 personal store 的日文學習 ----

    #[test]
    fn test_normalize_left() {
        assert_eq!(normalize_left(" 今日　は "), "今日は");
        assert_eq!(normalize_left("ABC"), "abc");
        let long = "あ".repeat(100);
        assert_eq!(normalize_left(&long), "あ".repeat(MAX_CONTEXT_CHARS));
    }

    fn clause(reading: &str, surface: &str, cost: i32) -> JaClause {
        JaClause {
            reading: reading.to_string(),
            surface: surface.to_string(),
            segments: Vec::new(),
            cost,
        }
    }

    #[test]
    fn test_unified_learning_records_into_shared_store() {
        let mut store = PersonalStore::new();
        let clauses = [clause("きょう", "京", 1_400)];
        let ops = unified_ops(&clauses, "", UNIFIED_MANUAL_WEIGHT, 10);
        assert_eq!(ops.len(), 1);
        writer::commit(&mut store, &ops);
        assert_eq!(
            store.language_reading_count(LanguageId::Ja, "き ょ う", "京"),
            2
        );
        assert_eq!(store.language_context_count(LanguageId::Ja, "", "京"), 0);
        assert_eq!(store.language_selections(LanguageId::Ja), 2);
        // 注音命名空間不受影響。
        assert_eq!(store.language_selections(LanguageId::Zh), 0);

        let learning = UnifiedLearning::new(&store);
        let bonus = learning.clause_bonus(&clauses[0], "");
        assert!((bonus - 0.75 * 3.0_f64.log2() * UNIFIED_GLOBAL_FACTOR).abs() < 1e-9);
    }

    #[test]
    fn test_unified_bonus_is_capped_like_go() {
        let mut store = PersonalStore::new();
        let clauses = [clause("きょう", "京", 1_400)];
        for _ in 0..40 {
            let ops = unified_ops(&clauses, "京", 1, 10);
            writer::commit(&mut store, &ops);
        }
        let learning = UnifiedLearning::new(&store);
        assert_eq!(learning.clause_bonus(&clauses[0], "京"), DEFAULT_MAX_BOOST);
    }

    #[test]
    fn test_unified_learning_does_not_override_clear_statistical_winner() {
        let mut store = PersonalStore::new();
        let winner = clause("きょう", "今日", 1_000);
        let picked = clause("きょう", "きょう", 3_000);
        let ops = unified_ops(std::slice::from_ref(&picked), "", UNIFIED_MANUAL_WEIGHT, 10);
        writer::commit(&mut store, &ops);
        let learning = UnifiedLearning::new(&store);
        let mut results = vec![
            JaResult {
                clauses: vec![winner],
                cost: 1.0,
                score: -1.0,
            },
            JaResult {
                clauses: vec![picked],
                cost: 3.0,
                score: -3.0,
            },
        ];
        learning.rank_results(&mut results, "");
        assert_eq!(results[0].surface(), "今日");
    }

    /// 學過的片假名詞面不能變成平假名讀音的預設。
    #[test]
    fn test_unified_katakana_preference_does_not_override_hiragana_default() {
        let mut store = PersonalStore::new();
        let plain = clause("わた", "わた", 577);
        let kata = clause("わた", "ワタ", 1_851);
        for _ in 0..40 {
            let ops = unified_ops(std::slice::from_ref(&kata), "", UNIFIED_MANUAL_WEIGHT, 10);
            writer::commit(&mut store, &ops);
        }
        let learning = UnifiedLearning::new(&store);
        assert_eq!(
            learning.clause_bonus(&kata, ""),
            0.0,
            "平假名讀音的片假名詞面不得套用學習加成"
        );

        let mut results = vec![
            JaResult {
                clauses: vec![plain],
                cost: 0.577,
                score: -0.577,
            },
            JaResult {
                clauses: vec![kata],
                cost: 1.851,
                score: -1.851,
            },
        ];
        learning.rank_results(&mut results, "");
        assert_eq!(results[0].surface(), "わた", "預設仍是平假名");
    }

    #[test]
    fn test_unified_undo_restores_ranking() {
        let mut store = PersonalStore::new();
        let clauses = [clause("きょう", "京", 1_400)];
        let ops = unified_ops(&clauses, "", UNIFIED_MANUAL_WEIGHT, 10);
        writer::commit(&mut store, &ops);
        assert_eq!(store.language_selections(LanguageId::Ja), 2);
        assert!(writer::undo(&mut store));
        assert_eq!(store.language_selections(LanguageId::Ja), 0);
        assert!(!store.languages.contains_key("ja"));
        assert!(!writer::undo(&mut store));
    }

    #[test]
    fn test_unified_store_round_trips_json() {
        let dir = TempDir::new("unified-json");
        let path = dir.join("personal.json");
        let mut store = PersonalStore::new();
        let ops = unified_ops(
            &[clause("きょう", "京", 1_400)],
            "",
            UNIFIED_MANUAL_WEIGHT,
            1_760_000_000,
        );
        writer::commit(&mut store, &ops);
        store.save(&path).expect("寫出個人資料");
        let loaded = PersonalStore::load(&path).expect("讀回個人資料");
        assert_eq!(
            loaded.language_reading_count(LanguageId::Ja, "き ょ う", "京"),
            2
        );
        assert_eq!(loaded.language_surface_count(LanguageId::Ja, "京"), 2);
    }
}
