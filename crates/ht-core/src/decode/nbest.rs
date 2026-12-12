//! N-best 解碼：保留每個前詞的多條路徑，產生不同的完整文字。
//!
//! 與產品解碼器共用成本語意（成本、段數、穩定鍵），
//! 另外支援鎖定與尾端前綴。Go 的 beam 近似搜尋在成本模型下不需要。
//!
//! 路徑以共享的前驅節點保存：延伸時只新增一個節點，不複製整條路徑；排序用
//! 預先算好的指紋，只有需要與舊行為逐位一致的地方才重建完整穩定鍵。

use std::collections::BTreeMap;

use super::repeat::repeat_penalty;
use super::{
    allowed, fingerprint_after, first_chars, locked_in, path_less_stable, put_best, readings_key,
    Decoder, Lattice, Locks, PathState, Seg, BOS, ROOT_FINGERPRINT,
};
use crate::candidate::CandidateSource;

/// 完整顯示字串及其最低成本路徑。
///
/// 同字串的不同分詞只保留成本最低者。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hypothesis {
    /// 完整顯示字串。
    pub text: String,
    /// 整條路徑的成本，越小越優先。
    pub cost: i32,
    /// 這條路徑的片段。
    pub segments: Vec<Seg>,
    /// 套用了非詞疊字的成本懲罰。
    pub non_word_repeat: bool,
    /// 尾端是只打了一個音節的長詞開頭，而顯示的字不是這個音節自己的邊。
    pub weak_prefix: bool,
}

/// 每個前詞狀態最少保留幾條中間路徑。
///
/// 最終只輸出 `k` 條不同顯示字串；中間層同一個前詞狀態的第二條以後幾乎不可能
/// 贏過其他前詞的最佳路徑，卻會在每一層被複製、排序。至少留 2 條，讓「同一
/// 詞面、不同分詞」仍有機會用較低的成本勝出。最後一層例外，必須留滿 `k` 條，
/// 因為那裡每一條都會成為一個完整候選。
const CONTEXT_PATHS: usize = 2;

/// 中間層最多保留幾條路徑；有 bigram 的深層要求用這個值。
///
/// 固定留 [`CONTEXT_PATHS`] 條只保證第一名正確：同一個前詞狀態的第 3 條以後
/// 分詞在中間層就被丟掉，後面接上任何字都不會再回到 n-best，`k` 再大也補不
/// 回來（實測 `--top 200` 的 oracle 與 `--top 32` 完全相同）。有 bigram 的
/// 深層要求改用 8 條；上限由延遲預算決定（`zh_long_latency` 的每鍵
/// p95 < 30ms）。沒有 bigram 的解碼器不放大：那裡成本是可加的分詞成本，多留
/// 路徑只是白花時間（`tone7` 的每鍵 50ms 預算）。
const CONTEXT_PATHS_DEEP: usize = 8;

/// 兩頁以內的候選視為淺層要求，維持原本的 [`CONTEXT_PATHS`] 條。
///
/// 淺層與深層用不同的保留數，是為了讓同一份深層候選在 `--top 32` 與
/// `--top 200` 下排序一致；`k` 只要超過這個門檻、且解碼器有 bigram，就一律用
/// [`CONTEXT_PATHS_DEEP`]。
const CONTEXT_PATHS_SHALLOW_LIMIT: usize = 24;

/// 要求 `k` 條候選時，中間層每個前詞狀態保留幾條路徑。
///
/// `deep` 是 [`Decoder::deep_nbest`]：只有接上 bigram 的解碼器才放大保留數，
/// 沒有 LM 時維持原本的 `k.min(CONTEXT_PATHS)`（`k = 1` 只留 1 條）。
fn context_paths(k: usize, deep: bool) -> usize {
    let shallow = k.min(CONTEXT_PATHS);
    if deep && k >= CONTEXT_PATHS_SHALLOW_LIMIT {
        CONTEXT_PATHS_DEEP
    } else {
        shallow
    }
}

/// 空路徑的虛擬根節點。
const ROOT_NODE: u32 = 0;

/// 共享路徑節點：每個節點只保存這一步與父節點。
struct Node {
    parent: u32,
    seg: Seg,
    /// 這一步的詞性。
    last: u16,
    /// 到這個節點為止的段數。
    len: usize,
    cost: i32,
    capped: bool,
    fingerprint: u64,
}

/// 路徑節點池；索引就是路徑身分。
#[derive(Default)]
struct Arena {
    nodes: Vec<Node>,
}

impl Arena {
    fn new() -> Self {
        let root = Node {
            parent: ROOT_NODE,
            seg: Seg::new("", 0, 0),
            last: BOS,
            len: 0,
            cost: 0,
            capped: false,
            fingerprint: ROOT_FINGERPRINT,
        };
        Self { nodes: vec![root] }
    }

    /// 接上一段片段，回傳新路徑。
    fn push(&mut self, parent: u32, seg: Seg, last: u16, cost: i32, capped: bool) -> u32 {
        let previous = &self.nodes[parent as usize];
        let len = previous.len + 1;
        let fingerprint = fingerprint_after(previous.fingerprint, &seg);
        self.nodes.push(Node {
            parent,
            seg,
            last,
            len,
            cost,
            capped,
            fingerprint,
        });
        (self.nodes.len() - 1) as u32
    }

    fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    fn prev_word(&self, id: u32) -> Option<&str> {
        (id != ROOT_NODE).then(|| self.node(id).seg.word.as_str())
    }

    /// 成本、段數、指紋；插入熱路徑只比這個。
    fn less(&self, a: u32, b: u32) -> std::cmp::Ordering {
        let (a, b) = (self.node(a), self.node(b));
        (a.cost, a.len, a.fingerprint).cmp(&(b.cost, b.len, b.fingerprint))
    }

    /// 與舊 `PathState::key` 相同的完整穩定鍵，只在需要逐位一致時建立。
    fn key(&self, id: u32) -> String {
        let node = self.node(id);
        let mut parts = Vec::with_capacity(node.len);
        let mut current = id;
        while current != ROOT_NODE {
            let node = self.node(current);
            parts.push(node.seg.key());
            current = node.parent;
        }
        parts.reverse();
        parts.join("\x1f")
    }

    /// 成本、段數、穩定鍵；排序結果與舊版一致。
    fn less_stable(&self, a: u32, b: u32) -> std::cmp::Ordering {
        let (na, nb) = (self.node(a), self.node(b));
        (na.cost, na.len)
            .cmp(&(nb.cost, nb.len))
            .then_with(|| self.key(a).cmp(&self.key(b)))
    }

    /// 把路徑還原成片段。
    fn segments(&self, id: u32) -> Vec<Seg> {
        let node = self.node(id);
        let mut out = Vec::with_capacity(node.len);
        let mut current = id;
        while current != ROOT_NODE {
            let node = self.node(current);
            out.push(node.seg.clone());
            current = node.parent;
        }
        out.reverse();
        out
    }

    /// 兩條路徑是否是同一個分詞；指紋先篩，只有相同時才建穩定鍵。
    fn same_path(&self, a: u32, b: u32) -> bool {
        a == b
            || (self.node(a).fingerprint == self.node(b).fingerprint && self.key(a) == self.key(b))
    }
}

/// 搜尋統計。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchStats {
    /// 評分過的延伸數。
    pub scored_extensions: usize,
    /// 保留的前綴路徑數。
    pub retained_prefixes: usize,
    /// 被剪掉的上下文數；成本模型沒有 beam，固定 0。
    pub pruned_contexts: usize,
}

/// 目標稽核：以已知文字限制路徑，只用於錯誤分層。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditTarget {
    /// 可由詞（含單字）組成。
    pub surface_segmentable: bool,
    /// 讀音可達（含未裁切的詞庫前綴）。
    pub reading_reachable: bool,
    /// 在現有詞格上的最佳路徑。
    pub best: Option<Hypothesis>,
}

impl Decoder<'_> {
    /// `beam` 限制下這個位置要展開的狀態鍵。
    ///
    /// 有 bigram 時用 `beam`；沒有 bigram（`beam = 0`）時仍以最終候選數 `k`
    /// 為上限。完全不剪枝會讓同音字極多的讀音把整條 beam 展開，而展開超過
    /// `k` 個前詞狀態本來就不可能全部進到輸出。
    ///
    /// `frontier_lb`／`frontier_tail` 的準則與量測結論見
    /// `docs/port/decoder.md`「frontier 剪枝準則」。
    fn frontier_keys<'a>(
        &self,
        lat: &Lattice,
        pos: usize,
        level: &BTreeMap<(&'a str, u16), Vec<u32>>,
        arena: &Arena,
        k: usize,
    ) -> Vec<(&'a str, u16)> {
        let beam = if self.beam == 0 { k.max(1) } else { self.beam };
        if level.len() <= beam {
            return level.keys().cloned().collect();
        }
        // `frontier_lb`：剩餘音節的下方估計。同一個位置的邊集與剩餘音節數
        // 相同，這個常數對所有鍵一樣，不改變排序（實測逐位元組相同）。
        // 平分時沿用與預設相同的穩定鍵排序，確認是真正的 no-op。
        let lb = if self.frontier_lb {
            self.min_syllable_cost(lat)
                .saturating_mul(i32::try_from(lat.len().saturating_sub(pos)).unwrap_or(i32::MAX))
        } else {
            0
        };
        let mut scored: Vec<(&(&str, u16), &Vec<u32>)> = level.iter().collect();
        scored.sort_by(|a, b| {
            let (na, nb) = (arena.node(a.1[0]), arena.node(b.1[0]));
            (na.cost.saturating_add(lb), na.len)
                .cmp(&(nb.cost.saturating_add(lb), nb.len))
                .then_with(|| arena.key(a.1[0]).cmp(&arena.key(b.1[0])))
        });
        let primary: Vec<(&'a str, u16)> = scored[..beam].iter().map(|(key, _)| **key).collect();
        if self.frontier_tail == 0 {
            return primary;
        }
        let scan = (self.frontier_tail * 4).min(scored.len() - beam);
        let mut rated: Vec<(f64, usize, &'a str, u16)> = Vec::new();
        for (i, (key, paths)) in scored[beam..beam + scan].iter().enumerate() {
            let prev = arena.prev_word(paths[0]);
            let mut potential = f64::MIN;
            for edge in lat.edges_from(pos) {
                let p = self.scorer.bigram_potential(prev, &edge.surface);
                if p > potential {
                    potential = p;
                }
            }
            rated.push((potential, i, key.0, key.1));
        }
        rated.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        let mut out = primary;
        out.extend(
            rated
                .into_iter()
                .take(self.frontier_tail)
                .map(|(_, _, surface, pos)| (surface, pos)),
        );
        out
    }

    /// N-best 解碼。
    pub fn nbest(
        &self,
        lat: &Lattice,
        locks: &Locks,
        prefix: bool,
        k: usize,
    ) -> (Vec<Hypothesis>, SearchStats) {
        let mut stats = SearchStats::default();
        if k == 0 || lat.is_empty() {
            return (Vec::new(), stats);
        }
        let n = lat.len();
        let keep = context_paths(k, self.deep_nbest);
        let mut arena = Arena::new();
        let mut states: Vec<BTreeMap<(&str, u16), Vec<u32>>> = vec![BTreeMap::new(); n + 1];
        states[0].insert(("", BOS), vec![ROOT_NODE]);
        for pos in 0..n {
            let level = states[pos].clone();
            if level.is_empty() {
                continue;
            }
            for key in self.frontier_keys(lat, pos, &level, &arena, k) {
                let paths = &level[&key];
                for edge in lat.edges_from(pos) {
                    if !allowed(locks, edge.start, edge.end, &edge.surface) {
                        continue;
                    }
                    for &path in paths {
                        stats.scored_extensions += 1;
                        let cost = arena.node(path).cost;
                        let last = arena.node(path).last;
                        let mut step = self.scorer.edge_cost(arena.prev_word(path), last, edge);
                        let penalty = repeat_penalty(
                            self.lex,
                            lat,
                            (path != ROOT_NODE).then(|| &arena.node(path).seg),
                            edge,
                        );
                        if let Some(p) = penalty {
                            step = step.saturating_add(p);
                        }
                        let seg = Seg::from_edge(edge);
                        let next = arena.push(
                            path,
                            seg,
                            edge.pos,
                            cost.saturating_add(step),
                            arena.node(path).capped || penalty.is_some(),
                        );
                        // 最後一層的所有路徑都會成為完整候選，必須留滿 `k` 條；
                        // 中間層同一前詞只要留幾條，避免同音字把 beam 撐爆。
                        let limit = if edge.end == n { k } else { keep };
                        insert_top(
                            &arena,
                            states[edge.end]
                                .entry((edge.surface.as_str(), edge.pos))
                                .or_default(),
                            next,
                            limit,
                        );
                    }
                }
            }
        }
        let mut result: Vec<Hypothesis> = Vec::new();
        for paths in states[n].values() {
            for &path in paths {
                offer_hypothesis(&mut result, hypothesis_of(&arena, path, false), k);
            }
        }
        if prefix {
            let top_b = self.top_b();
            let own = self.tail_chars(lat);
            for (at, state) in states.iter().enumerate().take(n) {
                if locked_in(locks, at, n) || state.is_empty() {
                    continue;
                }
                let k_left = n - at;
                let mut level: Vec<u32> = state.values().flatten().copied().collect();
                level.sort_by(|a, b| arena.less_stable(*a, *b));
                level.truncate(top_b);
                let mut group: BTreeMap<String, u32> = BTreeMap::new();
                for entry in self.tail_entries(lat, at, k_left) {
                    let display = first_chars(&entry.surface, k_left);
                    for &st in &level {
                        stats.scored_extensions += 1;
                        let cost = arena.node(st).cost.saturating_add(self.scorer.arc_cost(
                            arena.prev_word(st),
                            arena.node(st).last,
                            self.ctx.word_cost(entry.cost, entry.units()),
                            entry.pos,
                            &entry.surface,
                            CandidateSource::Lexicon,
                        ));
                        let seg = Seg::partial(display.clone(), at, n);
                        let cand = arena.push(st, seg, entry.pos, cost, arena.node(st).capped);
                        match group.get(&display) {
                            Some(&old) if !arena.less_stable(cand, old).is_lt() => {}
                            _ => {
                                group.insert(display.clone(), cand);
                            }
                        }
                    }
                }
                for (display, path) in group {
                    let weak = weak_prefix(&own, at, n, &display);
                    offer_hypothesis(&mut result, hypothesis_of(&arena, path, weak), k);
                }
            }
        }
        for level in &states {
            for paths in level.values() {
                stats.retained_prefixes += paths.len();
            }
        }
        // 選字模型只重排首選；沒有安裝模型或不符合模型契約時保持統計順序。
        crate::zh::select::rerank_nbest(&mut result, lat.readings());
        (result, stats)
    }

    /// 以已知文字限制路徑，只用於錯誤分層。
    pub fn audit_target(
        &self,
        lat: &Lattice,
        locks: &Locks,
        prefix: bool,
        text: &str,
    ) -> AuditTarget {
        let n = lat.len();
        let runes: Vec<char> = text.chars().collect();
        let mut out = AuditTarget::default();
        if runes.len() != n || n == 0 {
            return out;
        }
        let mut surface = vec![false; n + 1];
        surface[0] = true;
        for at in 0..n {
            if !surface[at] {
                continue;
            }
            for end in (at + 1)..=n {
                let word: String = runes[at..end].iter().collect();
                if lat
                    .edges_from(at)
                    .iter()
                    .any(|e| e.end == end && e.surface == word)
                {
                    surface[end] = true;
                }
            }
        }
        out.surface_segmentable = surface[n];

        let reading = readings_key(lat.readings());
        let exact: Vec<&crate::lattice::LexEntry> = self
            .lex
            .lookup(&reading)
            .iter()
            .filter(|e| e.surface.chars().take(n).eq(runes.iter().copied()))
            .collect();
        out.reading_reachable = !exact.is_empty()
            || self
                .lex
                .prefix(&reading)
                .iter()
                .any(|e| e.units() > n && e.surface.chars().take(n).eq(runes.iter().copied()));

        let mut states: Vec<BTreeMap<(String, u16), PathState>> = vec![BTreeMap::new(); n + 1];
        states[0].insert((String::new(), BOS), PathState::root());
        for at in 0..n {
            let level = states[at].clone();
            if level.is_empty() {
                continue;
            }
            for edge in lat.edges_from(at) {
                let word: String = runes[at..edge.end].iter().collect();
                if edge.surface != word || !allowed(locks, edge.start, edge.end, &edge.surface) {
                    continue;
                }
                for path in level.values() {
                    let next = path.extend(
                        edge.pos,
                        path.cost.saturating_add(self.step_cost(path, edge)),
                        Seg::from_edge(edge),
                        path.capped,
                    );
                    put_best(&mut states[edge.end], next);
                }
            }
        }
        let _ = prefix;
        let mut best: Option<PathState> = None;
        for p in states[n].values() {
            if best.as_ref().is_none_or(|b| path_less_stable(p, b).is_lt()) {
                best = Some(p.clone());
            }
        }
        out.best = best.map(|p| hypothesis_of_path(&p, false));
        out
    }

    /// 最後一個位置自己有的字面，供弱前綴判斷。
    fn tail_chars(&self, lat: &Lattice) -> Vec<String> {
        let n = lat.len();
        if n == 0 {
            return Vec::new();
        }
        lat.edges_from(n - 1)
            .iter()
            .filter(|e| e.end == n)
            .map(|e| e.surface.clone())
            .collect()
    }
}

fn weak_prefix(own: &[String], at: usize, n: usize, display: &str) -> bool {
    n - at == 1 && !own.is_empty() && !own.iter().any(|w| w == display)
}

fn hypothesis_of(arena: &Arena, path: u32, weak: bool) -> Hypothesis {
    let segments = arena.segments(path);
    let node = arena.node(path);
    Hypothesis {
        text: segments.iter().map(|s| s.word.as_str()).collect(),
        cost: node.cost,
        segments,
        non_word_repeat: node.capped,
        weak_prefix: weak,
    }
}

fn hypothesis_of_path(p: &PathState, weak: bool) -> Hypothesis {
    let segments = p.segments();
    Hypothesis {
        text: segments.iter().map(|s| s.word.as_str()).collect(),
        cost: p.cost,
        segments,
        non_word_repeat: p.capped,
        weak_prefix: weak,
    }
}

/// 依成本保留前 k 個不同文字。
fn offer_hypothesis(rows: &mut Vec<Hypothesis>, h: Hypothesis, k: usize) {
    if let Some(i) = rows.iter().position(|old| old.text == h.text) {
        if rows[i].cost <= h.cost {
            return;
        }
        rows.remove(i);
    }
    let i = rows.partition_point(|r| (r.cost, r.segments.len()) <= (h.cost, h.segments.len()));
    if i >= k {
        return;
    }
    rows.insert(i, h);
    rows.truncate(k);
}

/// 插入前 k 條路徑；相同分詞只保留成本較低者。
fn insert_top(arena: &Arena, list: &mut Vec<u32>, path: u32, k: usize) {
    if let Some(i) = list.iter().position(|p| arena.same_path(*p, path)) {
        if arena.node(path).cost < arena.node(list[i]).cost {
            list[i] = path;
            list.sort_by(|a, b| arena.less(*a, *b));
        }
        return;
    }
    list.push(path);
    list.sort_by(|a, b| arena.less(*a, *b));
    list.truncate(k);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Lock;
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::score::{ConnectionMatrix, ScoreContext};

    fn entry(surface: &str, reading: &str, cost: i32) -> LexEntry {
        LexEntry::new(surface, reading, cost, 1)
    }

    fn ctx() -> ScoreContext {
        ScoreContext {
            length_bonus: 0,
            unknown_cost: 100,
            connection: ConnectionMatrix::with_fallback(0),
            ..Default::default()
        }
    }

    #[test]
    fn nbest_dedupes_same_text_and_orders_by_cost() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("甲", "ㄐㄧㄚˇ", 5));
        lex.push(entry("假", "ㄐㄧㄚˇ", 6));
        lex.push(entry("乙", "ㄧˇ", 5));
        lex.push(entry("甲乙", "ㄐㄧㄚˇ ㄧˇ", 9));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄐㄧㄚˇ", "ㄧˇ"], &lex, &ctx).expect("建立詞格");
        let d = Decoder::new(&lex, &ctx);
        let (rows, _) = d.nbest(&lat, &Locks::new(), false, 8);
        assert_eq!(rows[0].text, "甲乙");
        assert_eq!(rows[0].cost, 9, "長度折扣已關閉");
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert!(texts.contains(&"假乙"));
        assert_eq!(texts.iter().filter(|t| **t == "甲乙").count(), 1);
    }

    #[test]
    fn nbest_respects_locks() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("甲", "ㄚ", 1));
        lex.push(entry("乙", "ㄚ", 2));
        lex.push(entry("丙", "ㄅ", 1));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄅ"], &lex, &ctx).expect("建立詞格");
        let d = Decoder::new(&lex, &ctx);
        let mut locks = Locks::new();
        locks.insert(
            0,
            Lock {
                word: "乙".to_string(),
                len: 1,
                ..Default::default()
            },
        );
        let (rows, _) = d.nbest(&lat, &locks, false, 8);
        assert_eq!(rows[0].text, "乙丙");
    }

    #[test]
    fn nbest_lists_are_nested_and_empty_input_is_empty() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("甲", "ㄚ", 1));
        lex.push(entry("乙", "ㄚ", 2));
        lex.push(entry("丙", "ㄚ", 3));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ"; 3], &lex, &ctx).expect("建立詞格");
        let d = Decoder::new(&lex, &ctx);
        let (full, _) = d.nbest(&lat, &Locks::new(), true, 16);
        assert!(!full.is_empty());
        let (best, _) = d.nbest(&lat, &Locks::new(), true, 1);
        assert_eq!(best[0], full[0]);
        for _ in 0..5 {
            assert_eq!(
                d.nbest(&lat, &Locks::new(), true, 4).0,
                d.nbest(&lat, &Locks::new(), true, 4).0
            );
        }
        assert!(d.nbest(&lat, &Locks::new(), true, 0).0.is_empty());
    }

    #[test]
    fn prefix_extension_is_flagged_as_partial() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("沒", "ㄇㄟˊ", 5));
        lex.push(entry("沒有", "ㄇㄟˊ ㄧㄡˇ", 2));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄇㄟˊ"], &lex, &ctx).expect("建立詞格");
        let d = Decoder::new(&lex, &ctx);
        let (rows, _) = d.nbest(&lat, &Locks::new(), true, 8);
        assert!(rows.iter().any(|r| r.segments.last().unwrap().partial));
    }

    #[test]
    fn audit_target_separates_surface_and_reading_reachability() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("甲乙", "ㄚ ㄅ", 5));
        lex.push(entry("丙丁", "ㄚ ㄅ", 6));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄅ"], &lex, &ctx).expect("建立詞格");
        let d = Decoder::new(&lex, &ctx);
        let a = d.audit_target(&lat, &Locks::new(), false, "丙丁");
        assert!(a.surface_segmentable);
        assert!(a.best.is_some());

        let b = d.audit_target(&lat, &Locks::new(), false, "未知");
        assert!(!b.surface_segmentable);
        assert!(b.best.is_none());
    }

    /// 測試用的 bigram 模型：所有詞共用同一個 unigram。
    struct FakeLm {
        pairs: Vec<((&'static str, &'static str), f64)>,
    }

    impl FakeLm {
        fn uni(&self) -> f64 {
            0.001
        }
    }

    impl crate::score::BigramLm for FakeLm {
        fn uni(&self, _word: &str) -> f64 {
            self.uni()
        }

        fn bi(&self, left: &str, word: &str) -> f64 {
            self.pairs
                .iter()
                .find(|((l, w), _)| *l == left && *w == word)
                .map(|(_, p)| *p)
                .unwrap_or(0.0)
        }

        fn bigram_count(&self) -> usize {
            self.pairs.len()
        }
    }

    #[test]
    fn nbest_uses_bigram_context_of_previous_word() {
        // 改寫前身 TestCandidatesUseRightContextAndRespectOtherLocks 的語境：
        // 「再見」是常用組合，「在見」不是；沒有 bigram 時兩者同分。
        let mut lex = InMemoryLexicon::new();
        let uni_cost = crate::score::probability_cost(0.001);
        for (w, r) in [
            ("在", "ㄗㄞˋ"),
            ("再", "ㄗㄞˋ"),
            ("見", "ㄐㄧㄢˋ"),
            ("間", "ㄐㄧㄢˋ"),
        ] {
            lex.push(LexEntry::new(w, r, uni_cost, 1));
        }
        // 未知詞邊只用來補缺字；成本拉高，讓四條詞典路徑互相競爭。
        let ctx = ScoreContext {
            unknown_cost: uni_cost * 10,
            ..ctx()
        };
        let lat = Lattice::build(&["ㄗㄞˋ", "ㄐㄧㄢˋ"], &lex, &ctx).expect("建立詞格");

        let plain = Decoder::new(&lex, &ctx);
        let (rows, _) = plain.nbest(&lat, &Locks::new(), false, 4);
        assert_eq!(rows[0].text, "再見", "同分時依穩定鍵排序");
        assert_eq!(rows[0].cost, uni_cost * 2);

        let lm = FakeLm {
            pairs: vec![
                (("<s>", "再"), 0.8),
                (("<s>", "在"), 0.4),
                (("再", "見"), 0.9),
                (("在", "見"), 0.001),
                (("在", "間"), 0.5),
                (("再", "間"), 0.001),
            ],
        };
        let scorer = crate::score::LmScorer::new(&ctx, &lm);
        let with_lm = Decoder::new(&lex, &ctx).with_scorer(&scorer);
        let (rows, _) = with_lm.nbest(&lat, &Locks::new(), false, 4);
        assert_eq!(rows[0].text, "再見");
        // P = 0.7·0.9 + 0.3·0.001 與 P = 0.7·0.8 + 0.3·0.001 的內插成本。
        let p_seeing = 0.7 * 0.9 + 0.3 * 0.001;
        let p_start = 0.7 * 0.8 + 0.3 * 0.001;
        let expected =
            crate::score::probability_cost(p_start) + crate::score::probability_cost(p_seeing);
        assert_eq!(rows[0].cost, expected);
        assert!(rows[0].cost < uni_cost * 2, "常用組合要被抬升");
        let zaijian = rows
            .iter()
            .find(|row| row.text == "在見")
            .expect("在見 仍在清單");
        let p_zaijian_start = 0.7 * 0.4 + 0.3 * 0.001;
        let p_zaijian_see = 0.7 * 0.001 + 0.3 * 0.001;
        assert_eq!(
            zaijian.cost,
            crate::score::probability_cost(p_zaijian_start)
                + crate::score::probability_cost(p_zaijian_see)
        );
        assert!(zaijian.cost > rows[0].cost);
    }

    #[test]
    fn nbest_without_beam_still_keeps_k_rows() {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛"]
            .iter()
            .enumerate()
        {
            lex.push(entry(surface, "ㄚ", index as i32));
        }
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄚ"], &lex, &ctx).expect("建立詞格");
        // beam 預設 0；前詞狀態仍要以 k 為上限，不能把整個 beam 展開。
        let d = Decoder::new(&lex, &ctx);
        let (rows, _) = d.nbest(&lat, &Locks::new(), false, 6);
        assert_eq!(rows.len(), 6);
        let texts: std::collections::HashSet<&str> =
            rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(texts.len(), 6, "每一列都是不同顯示字串");
    }

    #[test]
    fn nbest_many_homophones_returns_distinct_texts_in_cost_order() {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"]
            .iter()
            .enumerate()
        {
            lex.push(entry(surface, "ㄕˋ", index as i32));
        }
        let ctx = ctx();
        let lat = Lattice::build(&["ㄕˋ", "ㄕˋ"], &lex, &ctx).expect("建立詞格");
        let (rows, _) = Decoder::new(&lex, &ctx).nbest(&lat, &Locks::new(), false, 8);
        assert_eq!(rows.len(), 8);
        // 疊字「甲甲」不是詞庫詞，會被非詞疊字懲罰，成本低的一條是「甲乙」。
        assert_eq!(rows[0].text, "甲乙");
        assert!(rows.windows(2).all(|pair| {
            (pair[0].cost, pair[0].segments.len()) <= (pair[1].cost, pair[1].segments.len())
        }));
        let texts: std::collections::HashSet<&str> =
            rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(texts.len(), rows.len(), "同一個顯示字串只留成本最低的一條");
    }

    #[test]
    fn beam_limits_expanded_contexts_only_when_set() {
        let mut lex = InMemoryLexicon::new();
        for (w, r) in [("甲", "ㄚ"), ("乙", "ㄚ"), ("丙", "ㄅ")] {
            lex.push(entry(w, r, 0));
        }
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄅ"], &lex, &ctx).expect("建立詞格");
        let mut d = Decoder::new(&lex, &ctx);
        let (full, _) = d.nbest(&lat, &Locks::new(), false, 2);
        assert_eq!(full.len(), 2);
        d.beam = 1;
        let (limited, stats) = d.nbest(&lat, &Locks::new(), false, 2);
        assert_eq!(limited.len(), 2);
        // 起點一條路徑 × 3 條邊，加上 beam 留下的 1 個狀態 × 2 條邊。
        assert_eq!(stats.scored_extensions, 5, "只展開一個前詞狀態");
        // beam 只影響展開的狀態數，最佳路徑仍是成本最低的一條。
        assert_eq!(limited[0], full[0]);
    }

    #[test]
    fn nbest_keeps_third_segmentation_of_same_context_when_depth_is_large() {
        // 同一個前詞狀態（庚）前面有三條同音詞路徑。只留 2 條中間路徑時，第三
        // 條「己庚」在中間層就被丟掉，最後一層再留滿 `k` 條也補不回來；深層要
        // 求（k ≥ 24）改用 8 條，第三條才進得了 n-best。
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("丁", "ㄚ", 1));
        lex.push(entry("戊", "ㄚ", 2));
        lex.push(entry("己", "ㄚ", 3));
        lex.push(entry("庚", "ㄅ", 10));
        lex.push(entry("辛", "ㄘ", 1));
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄅ", "ㄘ"], &lex, &ctx).expect("建立詞格");
        let mut deep = Decoder::new(&lex, &ctx);
        deep.deep_nbest = true;
        let (rows, _) = deep.nbest(&lat, &Locks::new(), false, 24);
        let texts: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        assert!(
            texts.contains(&"己庚辛"),
            "同一個前詞的第三條分詞也要進 n-best：{texts:?}"
        );
        // 淺層要求（一頁以內）仍走原本的 2 條，第三條不會出現。
        let mut shallow = Decoder::new(&lex, &ctx);
        shallow.deep_nbest = true;
        let (shallow, _) = shallow.nbest(&lat, &Locks::new(), false, 8);
        let shallow: Vec<&str> = shallow.iter().map(|row| row.text.as_str()).collect();
        assert!(
            !shallow.contains(&"己庚辛"),
            "淺層要求維持原本的中間層保留數：{shallow:?}"
        );
    }

    #[test]
    fn context_paths_keeps_single_output_and_no_lm_shallow() {
        // k = 1（顯示字面）只能留 1 條，不然每鍵白做一倍的中間路徑。
        assert_eq!(context_paths(1, true), 1, "k = 1 只留 1 條");
        assert_eq!(context_paths(1, false), 1, "k = 1 只留 1 條");
        assert_eq!(context_paths(2, true), 2);
        assert_eq!(context_paths(23, true), 2);
        assert_eq!(context_paths(24, true), CONTEXT_PATHS_DEEP);
        assert_eq!(context_paths(200, true), CONTEXT_PATHS_DEEP);
        // 沒有 LM 時成本是可加的分詞成本，多留路徑只是白花時間。
        assert_eq!(context_paths(200, false), 2, "沒有 LM 時維持 2 條");
    }

    #[test]
    fn with_scorer_enables_deep_nbest_and_plain_decoder_stays_shallow() {
        // 接線測試：`with_scorer` 要打開 `deep_nbest`，否則深層候選的行為會
        // 悄悄退回 base（oracle@200 1086），而一般單元測試看不出來。
        //
        // 同一個前詞狀態（庚）前面有三條同音詞路徑，第 3 條「己庚辛」只有在
        // 中間層留 3 條以上時才回得到 n-best。bigram 給三個起詞不同的機率，
        // 讓「己」確定是第 3 條，不靠穩定鍵的巧合。
        let mut lex = InMemoryLexicon::new();
        for (w, r, cost) in [
            ("丁", "ㄚ", 1),
            ("戊", "ㄚ", 2),
            ("己", "ㄚ", 3),
            ("庚", "ㄅ", 10),
            ("辛", "ㄘ", 1),
        ] {
            lex.push(entry(w, r, cost));
        }
        let ctx = ctx();
        let lat = Lattice::build(&["ㄚ", "ㄅ", "ㄘ"], &lex, &ctx).expect("建立詞格");

        // 沒有 scorer：與 base 相同，中間層留 2 條，第 3 條分詞不出現。
        let plain = Decoder::new(&lex, &ctx);
        assert!(!plain.deep_nbest, "Decoder::new 預設不放大中間層");
        let (plain_rows, _) = plain.nbest(&lat, &Locks::new(), false, 200);
        let plain_texts: Vec<&str> = plain_rows.iter().map(|row| row.text.as_str()).collect();
        assert!(
            !plain_texts.contains(&"己庚辛"),
            "沒有 scorer 時維持 2 條路徑：{plain_texts:?}"
        );

        // 接上 bigram 評分器：k=200 要打開 deep_nbest，第 3 條分詞要出現。
        let lm = FakeLm {
            pairs: vec![
                (("<s>", "丁"), 0.9),
                (("<s>", "戊"), 0.8),
                (("<s>", "己"), 0.7),
                (("庚", "辛"), 0.9),
            ],
        };
        let scorer = crate::score::LmScorer::new(&ctx, &lm);
        let with_lm = Decoder::new(&lex, &ctx).with_scorer(&scorer);
        let (rows, _) = with_lm.nbest(&lat, &Locks::new(), false, 200);
        let texts: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        assert!(
            texts.contains(&"己庚辛"),
            "有 bigram 的深層要求要留到第 3 條分詞：{texts:?}"
        );
        assert!(with_lm.deep_nbest, "with_scorer 要打開 deep_nbest");
    }
}
