//! 候選清單的共用組裝器。
//!
//! 注音、日文與混打三個 lane 的 rebuild 都只提供三樣東西：
//!
//! 1. 原始 hypotheses：lane 已用 nbest／個人學習／rerank 排好的 [`Candidate`]。
//! 2. lane 專屬 extras：注音模糊音、英文拼字建議等。
//! 3. 顯示字。
//!
//! 排序完之後的「插入 extras → 顯示字排第一 → 截斷 → 產生候選與
//! [`CandidateAction`] 的平行清單」都在這裡做一次。排序本身留在 lane 的
//! rank hook：三種 hypotheses 的型別與學習資料不同，但交給 builder 時都已經
//! 是 [`Candidate`] 的順序，builder 不再重排，名額與順序因此與改動前相同。
//! 全域去重不在這裡做；尾端與 `[1]` 相同的重複由注音 builder 依規則移除。

use std::collections::HashSet;

use crate::candidate::Candidate;

use super::CandidateAction;

/// 字面去重時要比對的形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceMatch {
    /// 完全相同的字串（注音、日文）。
    Exact,
    /// ASCII 大小寫不敏感（混打的英文候選）。
    AsciiLower,
}

impl SurfaceMatch {
    fn key(self, surface: &str) -> String {
        match self {
            Self::Exact => surface.to_string(),
            Self::AsciiLower => surface.to_lowercase(),
        }
    }
}

/// 候選清單的組裝設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AssemblyOptions {
    /// 顯示字是否要移到第一項。混打的一般候選維持原本順序，不啟用。
    pub(crate) display_first: bool,
}

impl Default for AssemblyOptions {
    fn default() -> Self {
        Self {
            display_first: true,
        }
    }
}

/// 組裝完成的候選與平行動作。
pub(crate) struct AssembledCandidates {
    /// 候選，順序即顯示順序。
    pub(crate) candidates: Vec<Candidate>,
    /// 與 [`Self::candidates`] 平行的套用動作；`None` 代表沿用既有路徑。
    pub(crate) actions: Vec<Option<CandidateAction>>,
}

impl AssembledCandidates {
    /// 只要候選清單時使用。
    pub(crate) fn into_candidates(self) -> Vec<Candidate> {
        self.candidates
    }

    /// 收斂成 [`CandidateState`]（PERF-1 第一步）。
    #[allow(dead_code)] // 同 CandidateState：搬移完成前只有測試使用。
    pub(crate) fn into_state(self, highlighted: usize) -> CandidateState {
        let mut state = CandidateState {
            candidates: self.candidates,
            actions: self.actions,
            highlighted,
            window_open: false,
            expanded: false,
            navigating: false,
            spans: None,
        };
        state.clamp_highlighted();
        state
    }
}

/// 候選平行陣列的收斂型別（PERF-1 分批第一步）。
///
/// `Session` 目前把 `candidates`／`mixed_choices`／`highlighted`／
/// `candidate_window`／`candidate_expanded`／`navigating`／
/// `candidate_spans` 散成平行欄位（231 處存取，與 A 區 session 修改
/// 高度重疊），一次搬完的衝突成本太高。先在這裡定型別與唯一
/// clear／clamp 入口並用測試鎖不變量；`Session` 欄位搬移留待 A 區
/// 合併後逐檔換成 `self.cand.*`。不變量：
/// - `actions.len() == candidates.len()`（或 actions 為空＝全走既有路徑）
/// - `spans` 若有值，長度等於 candidates
/// - `highlighted < candidates.len()`，空清單時為 0
#[derive(Debug, Default)]
#[allow(dead_code)] // PERF-1 分批：型別與不變量先行，Session 欄位搬移待 A 區合併後。
pub(crate) struct CandidateState {
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) actions: Vec<Option<CandidateAction>>,
    pub(crate) highlighted: usize,
    pub(crate) window_open: bool,
    pub(crate) expanded: bool,
    pub(crate) navigating: bool,
    pub(crate) spans: Option<Vec<Option<(usize, usize)>>>,
}

#[allow(dead_code)] // PERF-1 分批：搬移完成前只有測試使用。
impl CandidateState {
    /// 唯一清除入口：平行陣列與旗標一起歸零，不留半套狀態。
    pub(crate) fn clear(&mut self) {
        self.candidates.clear();
        self.actions.clear();
        self.highlighted = 0;
        self.window_open = false;
        self.expanded = false;
        self.navigating = false;
        self.spans = None;
    }

    /// 唯一 clamp 入口：highlighted 永遠落在清單內（空清單＝0）。
    pub(crate) fn clamp_highlighted(&mut self) {
        self.highlighted = self
            .highlighted
            .min(self.candidates.len().saturating_sub(1));
        if self.candidates.is_empty() {
            self.highlighted = 0;
        }
    }

    /// 不變量檢查（測試與 debug 斷言用）。
    pub(crate) fn invariants_hold(&self) -> bool {
        (self.actions.is_empty() || self.actions.len() == self.candidates.len())
            && self
                .spans
                .as_ref()
                .is_none_or(|spans| spans.len() == self.candidates.len())
            && (self.candidates.is_empty() && self.highlighted == 0
                || self.highlighted < self.candidates.len())
    }
}

struct CandidateEntry {
    candidate: Candidate,
    action: Option<CandidateAction>,
}

/// 一份還在組裝中的候選清單。
pub(crate) struct CandidateSet {
    display: String,
    limit: usize,
    matching: SurfaceMatch,
    /// PERF-4⑦：HashSet 查 O(1)（舊版 Vec 線性掃，組裝 O(n²)）。
    seen: HashSet<String>,
    entries: Vec<CandidateEntry>,
}

impl CandidateSet {
    /// 建立空清單；`display` 是最後要排到第一的顯示字。
    pub(crate) fn new(display: impl Into<String>, limit: usize, matching: SurfaceMatch) -> Self {
        Self {
            display: display.into(),
            limit,
            matching,
            seen: HashSet::new(),
            entries: Vec::new(),
        }
    }

    /// 以 lane 已排好序的 hypotheses 建立清單。
    pub(crate) fn from_hypotheses(
        display: impl Into<String>,
        limit: usize,
        matching: SurfaceMatch,
        hypotheses: impl IntoIterator<Item = Candidate>,
    ) -> Self {
        let mut set = Self::new(display, limit, matching);
        for candidate in hypotheses {
            set.push(candidate);
        }
        set
    }

    /// 第一項的字面；空清單回傳 `None`。
    pub(crate) fn first_surface(&self) -> Option<&str> {
        self.entries
            .first()
            .map(|entry| entry.candidate.surface.as_str())
    }

    /// 這個字面是否已在清單裡。
    pub(crate) fn contains(&self, surface: &str) -> bool {
        let key = self.matching.key(surface);
        self.seen.contains(&key)
    }

    /// 直接加入一項，不檢查重複。
    pub(crate) fn push(&mut self, candidate: Candidate) {
        self.seen.insert(self.matching.key(&candidate.surface));
        self.entries.push(CandidateEntry {
            candidate,
            action: None,
        });
    }

    /// 加入一項並附上平行動作。
    pub(crate) fn push_with_action(
        &mut self,
        candidate: Candidate,
        action: Option<CandidateAction>,
    ) {
        self.seen.insert(self.matching.key(&candidate.surface));
        self.entries.push(CandidateEntry { candidate, action });
    }

    /// 字面尚未出現時才加入；回傳是否加入。
    pub(crate) fn push_unique(&mut self, candidate: Candidate) -> bool {
        if self.contains(&candidate.surface) {
            return false;
        }
        self.push(candidate);
        true
    }

    /// 把 extras 插在 `anchor` 之前；只略過已經存在的字面。
    ///
    /// 注音模糊音用這條路徑：插在字面讀音候選前面。這裡不做整份去重，
    /// 既有清單裡的重複（例如中間位置）保持原樣；尾端重複由呼叫端依
    /// `[1]` 規則另外處理。回傳實際插入的候選數。
    pub(crate) fn insert_before_unique(
        &mut self,
        anchor: &str,
        extras: impl IntoIterator<Item = Candidate>,
    ) -> usize {
        let mut seen: HashSet<String> = HashSet::new();
        let extras: Vec<Candidate> = extras
            .into_iter()
            .filter(|candidate| {
                if self.contains(&candidate.surface) {
                    return false;
                }
                let key = self.matching.key(&candidate.surface);
                if seen.contains(&key) {
                    return false;
                }
                seen.insert(key);
                true
            })
            .collect();
        if extras.is_empty() {
            return 0;
        }
        let at = self
            .entries
            .iter()
            .position(|entry| entry.candidate.surface == anchor)
            .unwrap_or(self.entries.len());
        let inserted = extras.len();
        for (offset, candidate) in extras.into_iter().enumerate() {
            let index = (at + offset).min(self.entries.len());
            self.seen.insert(self.matching.key(&candidate.surface));
            self.entries.insert(
                index,
                CandidateEntry {
                    candidate,
                    action: None,
                },
            );
        }
        inserted
    }

    /// 尾端追加 extras，跳過已存在的字面；回傳實際加入的候選數。
    pub(crate) fn append_unique(&mut self, extras: impl IntoIterator<Item = Candidate>) -> usize {
        let mut added = 0;
        for candidate in extras {
            if self.push_unique(candidate) {
                added += 1;
            }
        }
        added
    }

    /// 只保留前 `limit` 項；截斷發生在尾端，不改變前面的順序。
    pub(crate) fn truncate(&mut self) {
        if self.entries.len() > self.limit {
            self.entries.truncate(self.limit);
            self.seen = self
                .entries
                .iter()
                .map(|entry| self.matching.key(&entry.candidate.surface))
                .collect();
        }
    }

    /// 把顯示字移到第一項；找不到或已經是第一項時不動作。
    pub(crate) fn show_first(&mut self) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.candidate.surface == self.display)
        else {
            return false;
        };
        if index == 0 {
            return false;
        }
        let display = self.entries.remove(index);
        self.entries.insert(0, display);
        true
    }

    /// 收尾：顯示字排第一、再截斷，最後拆成候選與平行動作。
    ///
    /// 先 `show_first()` 再 `truncate()`：目前值一定留在清單內，截斷只砍
    /// 尾端，不會因為重排而把顯示字砍掉。這裡不做全域去重。
    pub(crate) fn assemble(mut self, options: AssemblyOptions) -> AssembledCandidates {
        if options.display_first {
            self.show_first();
        }
        self.truncate();
        let mut candidates = Vec::with_capacity(self.entries.len());
        let mut actions = Vec::with_capacity(self.entries.len());
        for entry in self.entries {
            candidates.push(entry.candidate);
            actions.push(entry.action);
        }
        AssembledCandidates {
            candidates,
            actions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candidate::CandidateSource;

    fn candidate(surface: &str) -> Candidate {
        Candidate::new(surface, "讀音", 0, CandidateSource::Lexicon)
    }

    /// 三個 lane 的共同契約：同樣的 hypotheses 與 extras，不論由哪個 lane
    /// 的設定組裝，順序、截斷與顯示字位置都一致。
    #[test]
    fn candidate_state_clear_and_clamp_are_single_entry() {
        // PERF-1 不變量鎖：clear 後平行陣列與旗標全歸零；clamp 後
        // highlighted 落在清單內。
        let mut set = CandidateSet::new("", 10, SurfaceMatch::Exact);
        set.push(candidate("甲"));
        set.push_with_action(candidate("乙"), None);
        let mut state = set
            .assemble(AssemblyOptions {
                display_first: false,
            })
            .into_state(99);
        assert_eq!(state.highlighted, 1, "clamp 到最後一項");
        assert!(state.invariants_hold());
        state.window_open = true;
        state.navigating = true;
        state.clear();
        assert!(state.candidates.is_empty() && state.actions.is_empty());
        assert_eq!(state.highlighted, 0);
        assert!(!state.window_open && !state.navigating && state.spans.is_none());
        assert!(state.invariants_hold());
    }

    #[test]
    fn test_three_lanes_share_candidate_set_contract() {
        #[derive(Clone, Copy)]
        enum Lane {
            Zh,
            Ja,
            Mixed,
        }

        fn assemble(lane: Lane) -> Vec<String> {
            let hypotheses = ["顯示字", "甲", "乙", "丙", "丁"]
                .into_iter()
                .map(candidate)
                .collect::<Vec<_>>();
            let extras = [candidate("模糊"), candidate("建議")];
            let matching = match lane {
                Lane::Zh | Lane::Ja => SurfaceMatch::Exact,
                Lane::Mixed => SurfaceMatch::AsciiLower,
            };
            let mut set = CandidateSet::from_hypotheses("顯示字", 4, matching, hypotheses);
            set.insert_before_unique("顯示字", extras);
            set.append_unique([candidate("尾巴")]);
            let assembled = set.assemble(AssemblyOptions {
                display_first: true,
            });
            assembled
                .candidates
                .into_iter()
                .map(|candidate| candidate.surface)
                .collect()
        }

        let zh = assemble(Lane::Zh);
        assert_eq!(zh, assemble(Lane::Ja), "注音與日文的共同契約");
        assert_eq!(zh, assemble(Lane::Mixed), "混打的共同契約");
        assert_eq!(zh.len(), 4, "三個 lane 都在同一個名額截斷");
        assert_eq!(
            zh.first().map(String::as_str),
            Some("顯示字"),
            "顯示字排第一"
        );
    }

    #[test]
    fn test_fuzzy_extras_stay_before_literal_without_global_dedupe() {
        let mut set = CandidateSet::from_hypotheses(
            "字面",
            10,
            SurfaceMatch::Exact,
            [candidate("字面"), candidate("甲")],
        );
        let inserted = set.insert_before_unique("字面", [candidate("近音"), candidate("甲")]);
        let assembled = set.assemble(AssemblyOptions {
            display_first: false,
        });
        let surfaces: Vec<&str> = assembled
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(inserted, 1);
        assert_eq!(
            surfaces,
            ["近音", "字面", "甲"],
            "模糊音插在字面前；已有的字面不重複插入"
        );
    }

    #[test]
    fn test_actions_stay_parallel_after_truncate_without_dedupe() {
        let mut set = CandidateSet::new("", 3, SurfaceMatch::Exact);
        for surface in ["甲", "乙", "甲", "丙"] {
            set.push_with_action(
                candidate(surface),
                Some(CandidateAction {
                    insert: surface.to_string(),
                    ..CandidateAction::default()
                }),
            );
        }
        let assembled = set.assemble(AssemblyOptions {
            display_first: false,
        });
        // 中間重複保留；只在尾端截斷。動作與候選仍逐一對齊。
        assert_eq!(assembled.candidates.len(), 3);
        assert_eq!(assembled.actions.len(), 3, "動作與候選逐一對齊");
        for (candidate, action) in assembled.candidates.iter().zip(&assembled.actions) {
            assert_eq!(
                Some(candidate.surface.as_str()),
                action.as_ref().map(|action| action.insert.as_str())
            );
        }
    }

    /// 顯示字在 limit 之後時，先 `show_first()` 再截斷，顯示字一定留下。
    #[test]
    fn test_show_first_runs_before_truncate() {
        let set = CandidateSet::from_hypotheses(
            "顯示字",
            2,
            SurfaceMatch::Exact,
            [candidate("甲"), candidate("乙"), candidate("顯示字")],
        );
        let assembled = set.assemble(AssemblyOptions::default());
        let surfaces: Vec<&str> = assembled
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(surfaces, ["顯示字", "甲"], "顯示字先排第一再截斷");
    }

    #[test]
    fn test_show_first_leaves_order_when_display_missing() {
        let set = CandidateSet::from_hypotheses(
            "缺席",
            10,
            SurfaceMatch::Exact,
            [candidate("甲"), candidate("乙")],
        );
        let assembled = set.assemble(AssemblyOptions::default());
        let surfaces: Vec<&str> = assembled
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(surfaces, ["甲", "乙"]);
    }
}
