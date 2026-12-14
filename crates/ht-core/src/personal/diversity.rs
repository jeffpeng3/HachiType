//! 前文多樣性索引（對照 `core/personal/diversity.go`）。

use std::collections::BTreeMap;

use super::{cut_pair, Model, Store};

/// 每個前文「後接詞多樣性」的整數累加索引。
#[derive(Debug, Clone, Default)]
pub struct DiversityIndex {
    /// 對應的 store 位址；換 store 就失效。
    store: Option<*const Store>,
    /// 詞對筆數。
    bi: usize,
    /// 總量。
    total: f64,
    /// 當時使用的被動權重。
    unit: f64,
    /// 前文 → 1e9 單位的多樣性。
    by_left: Option<BTreeMap<String, i64>>,
}

const SCALE: f64 = 1e9;

impl Model {
    fn diversity_units(&self, value: f64) -> i64 {
        if value <= 0.0 || value.is_nan() {
            return 0;
        }
        (self.params.w_passive.min(value) * SCALE).round() as i64
    }

    /// 先驗等效樣本數。
    pub fn kappa(&self, left: &str) -> f64 {
        let mut k = self.params.kappa_bi;
        if self.params.type_prior > 0.0 {
            k = k.max(self.params.type_prior * self.diversity(left));
        }
        k
    }

    fn index_valid(index: &DiversityIndex, store: &Store, unit: f64) -> bool {
        index.by_left.is_some()
            && index.store == Some(store as *const Store)
            && index.bi == store.bi.len()
            && index.total == store.total
            && index.unit == unit
    }

    pub(super) fn diversity_valid(&self) -> bool {
        Self::index_valid(&self.diversity.borrow(), &self.store, self.params.w_passive)
    }

    /// 前文多樣性。
    ///
    /// PERF-4①：舊版 `&self` 查詢重建整份索引後丟棄（「假快取」），每次
    /// `kappa()` 都 O(bi) 全掃。現在索引放在 `RefCell` 裡，第一次查詢
    /// 建好存回，之後 O(log n)；失效條件（store 位址／bi 筆數／total／
    /// w_passive）不變，`change_bi` 增量更新照舊。
    pub fn diversity(&self, left: &str) -> f64 {
        if !self.diversity_valid() {
            let by_left = self.rebuild_diversity();
            *self.diversity.borrow_mut() = DiversityIndex {
                store: Some(&self.store as *const Store),
                bi: self.store.bi.len(),
                total: self.store.total,
                unit: self.params.w_passive,
                by_left: Some(by_left),
            };
        }
        self.diversity
            .borrow()
            .by_left
            .as_ref()
            .and_then(|map| map.get(left).copied())
            .unwrap_or(0) as f64
            / SCALE
    }

    fn rebuild_diversity(&self) -> BTreeMap<String, i64> {
        let mut by_left = BTreeMap::new();
        for (key, value) in &self.store.bi {
            let (left, _) = cut_pair(key);
            *by_left.entry(left.to_string()).or_insert(0) += self.diversity_units(*value);
        }
        by_left
    }

    pub(super) fn change_bi(&mut self, left: &str, before: f64, after: f64) {
        if !self.diversity_valid() {
            return;
        }
        let delta = self.diversity_units(after) - self.diversity_units(before);
        let mut index = self.diversity.borrow_mut();
        if let Some(by_left) = index.by_left.as_mut() {
            *by_left.entry(left.to_string()).or_insert(0) += delta;
        }
        index.bi = self.store.bi.len();
        index.total = self.store.total;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personal::{NoLexicon, NoLm};

    fn model() -> Model {
        Model::new(Box::new(NoLexicon), Box::new(NoLm))
    }

    #[test]
    fn frequent_left_word_keeps_unseen_continuations() {
        let mut m = model();
        for _ in 0..100 {
            m.observe("的", "詞", 0.25);
        }
        assert!(m.kappa("的") >= 1.0);
        assert_eq!(m.kappa("少見"), 1.0);
    }

    /// PERF-4 量測（合成資料）：舊版每次查詢 O(bi) 重建，新版第一次建索引後
    /// O(log n)。
    ///
    /// 量的是**執行緒 CPU time**（共用 helper `ht_testdata::cpu`），不是
    /// wall-clock：平行 nextest 或其他程序搶 CPU 時 wall-clock 會被排程拉長。
    /// 預算只在 release 斷言，debug 仍會跑完並印出量測值。
    #[test]
    fn perf_bench_diversity_cached_query() {
        let mut m = model();
        for i in 0..2000 {
            m.observe(&format!("左{}", i % 100), &format!("詞{i}"), 0.25);
        }
        let start = ht_testdata::cpu::now();
        let mut acc = 0.0;
        for _ in 0..10_000 {
            acc += m.diversity("左1");
        }
        let elapsed = ht_testdata::cpu::elapsed(&start);
        eprintln!("diversity 10k queries：CPU {elapsed:?} acc={acc}");
        #[cfg(not(debug_assertions))]
        assert!(
            elapsed < std::time::Duration::from_millis(20),
            "10k 次 diversity 查詢 CPU {elapsed:?} 超過 20ms：應走 O(log n) 快取索引，不是每次 O(bi) 重建"
        );
    }

    #[test]
    fn diversity_index_is_cached_after_first_query() {
        // PERF-4① 計數證據：第一次查詢建索引存回，第二次不再重建
        // （索引有效且內容不變）；舊版查詢後索引永遠是空的。
        let mut m = model();
        for i in 0..50 {
            m.observe("前", &format!("詞{i}"), 0.25);
        }
        assert!(!m.diversity_valid(), "查詢前索引未建");
        let first = m.diversity("前");
        assert!(m.diversity_valid(), "查詢後索引應存回（真快取）");
        assert_eq!(m.diversity("前"), first);
        assert!(m.diversity_valid());
    }

    #[test]
    fn diversity_increments_with_observations() {
        let mut m = model();
        m.observe("前", "甲", 0.25);
        m.change_bi("前", 0.0, 0.25);
        assert!((m.diversity("前") - 0.25).abs() < 1e-9);
        m.observe("前", "乙", 0.25);
        m.change_bi("前", 0.25, 0.5);
        assert!((m.diversity("前") - 0.5).abs() < 1e-9);
    }
}
