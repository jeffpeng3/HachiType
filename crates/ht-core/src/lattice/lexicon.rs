//! 詞典查詢介面與記憶體實作。
//!
//! 實際二進位詞典的讀取由 `w1-data-zh` 負責；這裡只定 trait 與測試用的
//! [`InMemoryLexicon`]。讀音一律是「音節以單一空格分隔」的字串，例如
//! `"ㄊㄞˊ ㄅㄟˇ"`。
//!
//! 對照前身 `core/lexicon`：`Source.Exact` 對應 [`Lexicon::lookup`]，
//! `Source.Prefixed` 對應 [`Lexicon::prefix`]，`Source.LongestWord` 對應
//! [`Lexicon::longest_word_units`]。TSV 與二進位格式的讀取不在本 task。

use std::collections::HashMap;

/// 未知詞邊使用的詞性標籤。
///
/// ST-6 量測結論：原本與 BOS 同為 `u16::MAX`，未知邊之後的邊被誤判成
/// 句首、連接成本歸零，排序因此偏袒「未知＋任意詞」路徑。改保留
/// `MAX - 1` 與 BOS 分開；連接成本表查不到時回傳保底值（照常計費）。
pub const UNKNOWN_POS: u16 = u16::MAX - 1;

/// 一筆詞條：（詞面, 讀音）與成本。
///
/// 讀音長度不要求等於詞面長度，但注音資料仍是一字一音節。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexEntry {
    /// 輸出詞面。
    pub surface: String,
    /// 讀音，音節以單一空格分隔。
    pub reading: String,
    /// 單詞成本，越小越優先。
    pub cost: i32,
    /// 詞性標籤，供連接成本查表。
    pub pos: u16,
}

impl LexEntry {
    /// 建立詞條。
    pub fn new(
        surface: impl Into<String>,
        reading: impl Into<String>,
        cost: i32,
        pos: u16,
    ) -> Self {
        Self {
            surface: surface.into(),
            reading: reading.into(),
            cost,
            pos,
        }
    }

    /// 這筆詞條的讀音音節數。
    pub fn units(&self) -> usize {
        unit_count(&self.reading)
    }
}

/// 依讀音查詞條的來源。
///
/// 實作只描述「有哪些詞條」，不決定路徑；成本換算與排序由
/// [`crate::lattice`] 與 [`crate::score`] 負責。
pub trait Lexicon {
    /// 回傳讀音完全相等的詞條；查無資料時回傳空切片。
    fn lookup(&self, reading: &str) -> &[LexEntry];

    /// 回傳讀音以 `reading` 開頭的詞條，包含完全相等者。
    ///
    /// 前綴以音節為界：`"ㄊㄞˊ"` 不會匹配 `"ㄊㄞˊˇ"`。`reading` 是空字串時
    /// 回傳全部詞條。
    fn prefix(&self, reading: &str) -> Vec<&LexEntry>;

    /// 回傳最長詞條的音節數；0 表示實作不知道（由呼叫端套用預設上限）。
    fn longest_word_units(&self) -> usize {
        0
    }

    /// 同一個詞面所有讀音中最低的詞條成本。
    ///
    /// 建詞格時用來懲罰「不是該字最低成本」的單字讀音。實作不知道詞面索引
    /// 時回傳 `None`，呼叫端就不加懲罰。
    fn cheapest_reading_cost(&self, _surface: &str) -> Option<i32> {
        None
    }

    /// 詞面在詞典裡的讀音；同一詞面多個讀音時取成本最低的一筆。
    ///
    /// 候選窗要顯示候選字自己的讀音，例如模糊音的「遭」是 `ㄗㄠˋ`，不是
    /// 使用者原本打的 `ㄓㄠˋ`。實作沒有詞面索引時回 `None`，呼叫端才退回
    /// 輸入讀音。
    fn surface_reading(&self, _surface: &str) -> Option<&str> {
        None
    }
}

/// `Arc<T>` 也是 `Lexicon`：讓呼叫端可以傳 `&self.lexicon`，不必到處寫 `&*`。
///
/// 詞典在實機上是 40～55MB，共用一份才有意義；這一層只做轉發，不多一次配置。
impl<T: Lexicon + ?Sized> Lexicon for std::sync::Arc<T> {
    fn lookup(&self, reading: &str) -> &[LexEntry] {
        (**self).lookup(reading)
    }

    fn prefix(&self, reading: &str) -> Vec<&LexEntry> {
        (**self).prefix(reading)
    }

    fn longest_word_units(&self) -> usize {
        (**self).longest_word_units()
    }

    fn cheapest_reading_cost(&self, surface: &str) -> Option<i32> {
        (**self).cheapest_reading_cost(surface)
    }

    fn surface_reading(&self, surface: &str) -> Option<&str> {
        (**self).surface_reading(surface)
    }
}

/// 音節以單一空格分隔的讀音音節數。
///
/// 空字串與只有空白的讀音算 0 個音節。
pub fn unit_count(reading: &str) -> usize {
    reading.split_whitespace().count()
}

/// 把音節串成詞典查詢用的讀音鍵。
pub(crate) fn join_units(units: &[impl AsRef<str>]) -> String {
    let mut out = String::new();
    for (i, unit) in units.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(unit.as_ref());
    }
    out
}

/// 判斷 `full` 是否以 `prefix` 開頭，且切在音節邊界上。
fn is_unit_prefix(prefix: &str, full: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    match full.strip_prefix(prefix) {
        // 完全相等也是合法前綴。
        Some(rest) => rest.is_empty() || rest.starts_with(' '),
        None => false,
    }
}

/// 讀音的第一個音節。
fn first_unit(reading: &str) -> &str {
    reading.split(' ').next().unwrap_or(reading)
}

/// 測試與小型情境用的記憶體詞典。
///
/// 保留加入順序，讓 [`Lexicon::prefix`] 的結果可重現。同一讀音可以有多筆
/// 詞條；同一組（詞面、讀音、成本、詞性）加入兩次會保留兩筆，除重由
/// [`crate::lattice::Lattice::build`] 負責。
#[derive(Debug, Clone, Default)]
pub struct InMemoryLexicon {
    exact: HashMap<String, Vec<LexEntry>>,
    all: Vec<LexEntry>,
    /// 第一個音節到詞條索引；[`Lexicon::prefix`] 只看同一首音節的詞條。
    by_first_unit: HashMap<String, Vec<usize>>,
    /// 詞面到詞條索引；[`Lexicon::cheapest_reading_cost`] 只用這個索引。
    by_surface: HashMap<String, Vec<usize>>,
    longest: usize,
}

impl InMemoryLexicon {
    /// 建立空詞典。
    pub fn new() -> Self {
        Self::default()
    }

    /// 加入一筆詞條。
    pub fn push(&mut self, entry: LexEntry) {
        self.longest = self.longest.max(entry.units());
        self.exact
            .entry(entry.reading.clone())
            .or_default()
            .push(entry.clone());
        self.by_first_unit
            .entry(first_unit(&entry.reading).to_string())
            .or_default()
            .push(self.all.len());
        self.by_surface
            .entry(entry.surface.clone())
            .or_default()
            .push(self.all.len());
        self.all.push(entry);
    }

    /// 依序加入多筆詞條。
    pub fn extend<I: IntoIterator<Item = LexEntry>>(&mut self, entries: I) {
        for entry in entries {
            self.push(entry);
        }
    }

    /// 詞條總數。
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// 是否沒有任何詞條。
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// 全部詞條，依加入順序。
    pub fn entries(&self) -> &[LexEntry] {
        &self.all
    }
}

impl Lexicon for InMemoryLexicon {
    fn lookup(&self, reading: &str) -> &[LexEntry] {
        self.exact.get(reading).map(Vec::as_slice).unwrap_or(&[])
    }

    fn prefix(&self, reading: &str) -> Vec<&LexEntry> {
        if reading.is_empty() {
            return self.all.iter().collect();
        }
        // 前綴以音節為界；首音節不同就不可能匹配，不必掃全部詞條。
        self.by_first_unit
            .get(first_unit(reading))
            .map(|indices| {
                indices
                    .iter()
                    .map(|index| &self.all[*index])
                    .filter(|e| is_unit_prefix(reading, &e.reading))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn longest_word_units(&self) -> usize {
        self.longest
    }

    fn cheapest_reading_cost(&self, surface: &str) -> Option<i32> {
        self.by_surface
            .get(surface)
            .and_then(|indices| indices.iter().map(|&index| self.all[index].cost).min())
    }

    fn surface_reading(&self, surface: &str) -> Option<&str> {
        self.by_surface.get(surface).and_then(|indices| {
            indices
                .iter()
                .map(|&index| &self.all[index])
                .min_by_key(|entry| entry.cost)
                .map(|entry| entry.reading.as_str())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(surface: &str, reading: &str, cost: i32) -> LexEntry {
        LexEntry::new(surface, reading, cost, 1)
    }

    #[test]
    fn prefix_index_matches_linear_unit_prefix_scan() {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading) in [
            ("台", "ㄊㄞˊ"),
            ("台北", "ㄊㄞˊ ㄅㄟˇ"),
            ("颱", "ㄊㄞˊ"),
            ("他", "ㄊㄚ"),
            ("天", "ㄊㄧㄢ"),
        ] {
            lex.push(entry(surface, reading, 0));
        }
        let got: Vec<&str> = lex
            .prefix("ㄊㄞˊ")
            .iter()
            .map(|entry| entry.surface.as_str())
            .collect();
        assert_eq!(got, ["台", "台北", "颱"]);
        assert!(lex.prefix("ㄊㄞ").is_empty(), "前綴以音節為界");
        let all: Vec<&str> = lex
            .prefix("")
            .iter()
            .map(|entry| entry.surface.as_str())
            .collect();
        assert_eq!(all, ["台", "台北", "颱", "他", "天"]);
    }

    #[test]
    fn lookup_returns_exact_reading_only() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("丼", "ㄉㄨㄥˋ", 10));
        lex.push(entry("丼", "ㄐㄧㄥˇ", 20));
        lex.push(entry("應該", "ㄧㄣ ㄍㄞ", 30));

        let got = lex.lookup("ㄉㄨㄥˋ");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].surface, "丼");
        assert_eq!(got[0].cost, 10);

        assert!(lex.lookup("ㄍㄞ").is_empty());
        assert!(lex.lookup("ㄧ").is_empty());
        assert_eq!(lex.lookup("ㄧㄣ ㄍㄞ")[0].surface, "應該");
    }

    #[test]
    fn multiple_surfaces_keep_insertion_order() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("是", "ㄕˋ", 1));
        lex.push(entry("事", "ㄕˋ", 2));
        lex.push(entry("市", "ㄕˋ", 3));

        let surfaces: Vec<&str> = lex
            .lookup("ㄕˋ")
            .iter()
            .map(|e| e.surface.as_str())
            .collect();
        assert_eq!(surfaces, ["是", "事", "市"]);
    }

    #[test]
    fn prefix_stops_at_syllable_boundary() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("應該", "ㄧㄣ ㄍㄞ", 1));
        lex.push(entry("音", "ㄧㄣ", 2));

        let got: Vec<&str> = lex
            .prefix("ㄧㄣ")
            .iter()
            .map(|e| e.surface.as_str())
            .collect();
        assert_eq!(got, ["應該", "音"]);

        // 「ㄧㄣ ㄍ」不是合法音節前綴，不能匹配「ㄧㄣ ㄍㄞ」。
        assert!(lex.prefix("ㄧㄣ ㄍ").is_empty());
        // 讀音不相同的音節也不能匹配。
        assert!(lex.prefix("ㄧ").is_empty());
    }

    #[test]
    fn prefix_includes_exact_and_longer_entries() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("台北市", "ㄊㄞˊ ㄅㄟˇ ㄕˋ", 3));
        lex.push(entry("台", "ㄊㄞˊ", 1));
        lex.push(entry("台北", "ㄊㄞˊ ㄅㄟˇ", 2));
        lex.push(entry("北", "ㄅㄟˇ", 4));

        let got: Vec<&str> = lex
            .prefix("ㄊㄞˊ")
            .iter()
            .map(|e| e.surface.as_str())
            .collect();
        assert_eq!(got, ["台北市", "台", "台北"]);

        let got: Vec<&str> = lex
            .prefix("ㄊㄞˊ ㄅㄟˇ")
            .iter()
            .map(|e| e.surface.as_str())
            .collect();
        assert_eq!(got, ["台北市", "台北"]);
    }

    #[test]
    fn empty_prefix_returns_everything() {
        let mut lex = InMemoryLexicon::new();
        assert!(lex.prefix("").is_empty());
        lex.push(entry("台", "ㄊㄞˊ", 1));
        lex.push(entry("北", "ㄅㄟˇ", 2));
        assert_eq!(lex.prefix("").len(), 2);
    }

    #[test]
    fn longest_word_units_tracks_the_longest_entry() {
        let mut lex = InMemoryLexicon::new();
        assert_eq!(lex.longest_word_units(), 0);

        lex.push(entry("阿姆斯特朗", "ㄚ ㄇㄨˇ ㄙ ㄊㄜˋ ㄌㄤˇ", 1));
        lex.push(entry("喔", "ㄛ", 1));
        assert_eq!(lex.longest_word_units(), 5);

        let reading = "ㄚ ㄇㄨˇ ㄙ ㄊㄜˋ ㄌㄤˇ ㄏㄨㄟˊ ㄒㄩㄢˊ ㄐㄧㄚ ㄙㄨˋ ㄆㄣ ㄑㄧˋ ㄕˋ ㄚ ㄇㄨˇ ㄙ ㄊㄜˋ ㄌㄤˇ ㄆㄠˋ";
        lex.push(entry("阿姆斯特朗回旋加速噴氣式阿姆斯特朗炮", reading, 1));
        assert_eq!(lex.longest_word_units(), 18);
    }

    #[test]
    fn entries_and_len_keep_every_added_entry() {
        let mut lex = InMemoryLexicon::new();
        assert!(lex.is_empty());
        lex.push(entry("台", "ㄊㄞˊ", 1));
        lex.extend([entry("北", "ㄅㄟˇ", 2), entry("台北", "ㄊㄞˊ ㄅㄟˇ", 3)]);
        assert_eq!(lex.len(), 3);
        assert_eq!(lex.entries()[2].surface, "台北");
        assert!(!lex.is_empty());
    }

    #[test]
    fn unit_count_ignores_extra_whitespace() {
        assert_eq!(unit_count(""), 0);
        assert_eq!(unit_count("  "), 0);
        assert_eq!(unit_count("ㄊㄞˊ"), 1);
        assert_eq!(unit_count("ㄊㄞˊ  ㄅㄟˇ"), 2);
    }

    #[test]
    fn cheapest_reading_cost_uses_all_readings_of_surface() {
        let mut lex = InMemoryLexicon::new();
        lex.push(entry("日", "ㄇㄧˋ", 20));
        lex.push(entry("日", "ㄖˋ", 10));
        lex.push(entry("日", "ㄖˋ", 15));
        lex.push(entry("密", "ㄇㄧˋ", 5));

        assert_eq!(lex.cheapest_reading_cost("日"), Some(10));
        assert_eq!(lex.cheapest_reading_cost("密"), Some(5));
        assert_eq!(lex.cheapest_reading_cost("不存在"), None);
    }

    #[test]
    fn entry_units_counts_reading_syllables() {
        let e = LexEntry::new("台北", "ㄊㄞˊ ㄅㄟˇ", 3, 7);
        assert_eq!(e.units(), 2);
        assert_eq!(e.pos, 7);
        assert_eq!(e.surface, "台北");
        assert_eq!(e.cost, 3);
    }

    #[test]
    fn unknown_pos_is_reserved_max() {
        // ST-6：UNKNOWN 與 BOS sentinel 必須不同，否則未知邊後連接成本歸零。
        assert_eq!(UNKNOWN_POS, u16::MAX - 1);
        assert_ne!(UNKNOWN_POS, crate::score::BOS_POS);
    }
}
