//! 顯示 unit 的 provenance。
//!
//! 最小單位是「一次輸入 token」，不是單一顯示字元：一般假名、拗音
//! （きょ）、促音組（っか）與詞典詞（今日）各自是一個 [`DisplayUnit`]，
//! 一個 unit 可以佔 1..n 個顯示字元。注音未完成的每個符號本身就是一個
//! unit。`units.surface` 串接起來必須等於 `preedit`。
//!
//! `keys` 是產生這個 unit 的原始按鍵（唯一真相）。`reading` 只是解碼與
//! 刪除時用得到的衍生資料，不是可獨立修改的狀態。

use crate::composition::{CompSegment, Owner};
use crate::ja::input::RomajiInput;
use crate::key::Key;
use crate::lang::Lang;
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::{class_of, Class, TONE1, UNTONED_MARK};

use super::Session;

/// 顯示字元的來源種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayUnitMeta {
    /// 注音按鍵切出來的漢字或注音字面。
    Zh,
    /// 注音符號本身（未轉換的 ㄨ、ㄛ、ˇ）。
    Zhuyin,
    /// かな。
    Kana,
    /// 漢字（注音或日文轉換結果）。
    Han,
    /// 英數、標點與其他字面。
    #[default]
    Literal,
    /// 反推不出按鍵流的顯示字：`keys` 留空。
    ///
    /// 這是唯一允許沒有 raw keys 的來源；候選、重播與刪除都不得把它當成
    /// 實際按過的鍵。
    Rebuilt,
    /// 無法判定來源；`keys` 等於字面本身。
    Unknown,
}

/// 一次輸入 token 的來源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayUnit {
    /// 這個 unit 的顯示字面（1..n 個字元）。
    pub surface: String,
    /// 產生這個 unit 的原始按鍵（唯一真相）。
    pub keys: String,
    /// 衍生讀音；字面沒有讀音時為 `None`。
    pub reading: Option<String>,
    /// 語言。
    pub lang: Lang,
    /// 所有權。
    pub owner: Owner,
    /// 來源種類。
    pub meta: DisplayUnitMeta,
}

impl DisplayUnit {
    fn new(
        surface: impl Into<String>,
        keys: impl Into<String>,
        reading: Option<String>,
        lang: Lang,
        owner: Owner,
        meta: DisplayUnitMeta,
    ) -> Self {
        Self {
            surface: surface.into(),
            keys: keys.into(),
            reading,
            lang,
            owner,
            meta,
        }
    }
}

/// 固定下來的 provenance：units 與平行的按鍵範圍。
pub(crate) type UnitSnapshot = (Vec<DisplayUnit>, Vec<(usize, usize)>);

/// 注音候選套用的階段狀態。
///
/// 兩個階段共用同一個欄位，同一時間只有一份「套用中」的真相：
///
/// - [`Self::Pending`]：候選剛選完、還沒寫進顯示的待套用快照。只活一次
///   `rebuild`；重建時按鍵流仍相同才套用，否則丟掉、維持原本畫面。
/// - [`Self::Applied`]：已寫進顯示的字面，供 provenance 與重建當快取。
///
/// `Pending` 帶著先前的已套用快照，是因為兩者的失效點不同：待套用快照沒
/// 命中時，原本的已套用快照要原樣留著，不能因為一次未命中的套用而消失。
#[derive(Debug, Clone)]
pub(crate) enum UnitOverride {
    Pending {
        pin: UnitSnapshot,
        applied: Option<UnitSnapshot>,
    },
    Applied(UnitSnapshot),
}

impl UnitOverride {
    /// 目前的已套用快照；待套用階段回傳它帶著的舊快照。
    pub(crate) fn applied(&self) -> Option<&UnitSnapshot> {
        match self {
            Self::Applied(snapshot) => Some(snapshot),
            Self::Pending { applied, .. } => applied.as_ref(),
        }
    }

    /// 待套用快照；只在 `Pending` 階段有值。
    fn pending(&self) -> Option<&UnitSnapshot> {
        match self {
            Self::Pending { pin, .. } => Some(pin),
            Self::Applied(_) => None,
        }
    }
}

/// 建立 unit 時暫存的顯示位置與按鍵範圍。
struct Built {
    rune: usize,
    unit: DisplayUnit,
    /// `AsciiInput::typed()` 的位元組範圍；沒有對應按鍵時是 `(0, 0)`。
    typed: (usize, usize),
}

impl Session {
    /// 重新計算顯示字元 provenance。
    pub(super) fn sync_units(&mut self) {
        if let Some((units, spans)) = self.applied_unit_override().cloned() {
            let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
            if joined == self.composed_text() {
                self.units = units;
                self.unit_spans = spans;
                return;
            }
            // 逐字変換關閉時快照是唯一真相：尾巴多了未完成的羅馬字或注音
            // 也要保留，讓下一次 rebuild 用 units + tail 推導。live 開著時
            // 仍照舊清掉，交給控制器重解，片段分類才不會變。
            if self.live.is_some() {
                self.clear_applied_unit_override();
            }
        }
        let (units, spans) = self.compute_units();
        let refresh = self.live.is_none()
            && self.in_ja_lane()
            && self.pending.is_empty()
            && units
                .iter()
                .any(|unit| unit.owner == crate::composition::Owner::User);
        self.units = units;
        self.unit_spans = spans;
        if refresh {
            // 尾巴沒有未完成按鍵時，快照直接跟到最新 units。下一次重建
            // 才能用完整字面（`わたしか`）而不是只蓋回舊前綴（`わたし`）。
            self.unit_override = Some(UnitOverride::Applied((
                self.units.clone(),
                self.unit_spans.clone(),
            )));
        }
        #[cfg(test)]
        {
            let joined: String = self
                .units
                .iter()
                .map(|unit| unit.surface.as_str())
                .collect();
            debug_assert_eq!(
                joined,
                self.composed_text(),
                "units.surface 串接必須等於 preedit"
            );
        }
    }

    /// 把混打 lane 內手選的注音字面疊回 provenance。
    ///
    /// 手選的字面留在按鍵流裡（`typed` 是「泥」不是 `su3`），一般重建只會
    /// 把它當字面，`keys` 等於字面、`reading` 是空。`picked_zh` 記了同一段
    /// 位元組的原始注音鍵與讀音；這裡只在 unit 範圍仍完整對上字面時換回
    /// Zh／Han，對不上就讓一般字面路徑處理，不猜。
    fn apply_picked_zh(&self, units: &mut Vec<DisplayUnit>, spans: &mut Vec<(usize, usize)>) {
        if self.picked_zh.is_empty() || self.in_zh_lane() || self.in_ja_lane() {
            return;
        }
        let typed = self.ascii.typed();
        for picked in &self.picked_zh {
            if !picked.matches(typed) {
                continue;
            }
            let Some(first) = spans
                .iter()
                .position(|&(start, end)| start < end && start < picked.end && picked.start < end)
            else {
                continue;
            };
            let mut last = first;
            while let Some(&(start, end)) = spans.get(last + 1) {
                if start < picked.end && picked.start < end {
                    last += 1;
                } else {
                    break;
                }
            }
            if spans[first].0 < picked.start || spans[last].1 > picked.end {
                continue;
            }
            let covered: String = units[first..=last]
                .iter()
                .map(|unit| unit.surface.as_str())
                .collect();
            if covered != picked.surface {
                continue;
            }
            let chars: Vec<char> = picked.surface.chars().collect();
            let readings: Vec<&str> = picked.reading.split_whitespace().collect();
            let parts = if chars.len() == readings.len() {
                split_zh_keys(&picked.keys, &picked.keys, chars.len())
            } else {
                Vec::new()
            };
            let mut replacement = Vec::with_capacity(chars.len());
            let mut replacement_spans = Vec::with_capacity(chars.len());
            let mut byte = picked.start;
            if parts.len() == chars.len() {
                for (index, ch) in chars.iter().enumerate() {
                    let next = byte + ch.len_utf8();
                    replacement.push(DisplayUnit::new(
                        ch.to_string(),
                        parts[index].clone(),
                        Some(readings[index].to_string()),
                        Lang::Zh,
                        Owner::User,
                        if crate::zh::han::is_han(*ch) {
                            DisplayUnitMeta::Han
                        } else {
                            DisplayUnitMeta::Zh
                        },
                    ));
                    replacement_spans.push((byte, next));
                    byte = next;
                }
            } else {
                replacement.push(DisplayUnit::new(
                    picked.surface.clone(),
                    picked.keys.clone(),
                    (!picked.reading.is_empty()).then(|| picked.reading.clone()),
                    Lang::Zh,
                    Owner::User,
                    if chars.iter().all(|ch| crate::zh::han::is_han(*ch)) {
                        DisplayUnitMeta::Han
                    } else {
                        DisplayUnitMeta::Zh
                    },
                ));
                replacement_spans.push((picked.start, picked.end));
            }
            units.splice(first..=last, replacement);
            spans.splice(first..=last, replacement_spans);
        }
    }

    /// 已完成音節的 unit 不變時，只把未完成注音接回尾端。
    pub(super) fn append_pending_units(&mut self, completed: usize) {
        self.units.truncate(completed);
        self.unit_spans.truncate(completed);
        let mut at = self.unit_spans.last().map_or(0, |&(_, end)| end);
        if !self.pending.is_empty() {
            for item in self.pending_units() {
                let len = item.unit.keys.len();
                self.unit_spans.push((at, at + len));
                self.units.push(item.unit);
                at += len;
            }
        }
    }

    /// 目前的顯示字元 provenance。
    pub fn units(&self) -> &[DisplayUnit] {
        &self.units
    }

    /// rune 位置落在第幾個 unit；結尾或超出時回傳 unit 數。
    ///
    /// 游標與候選都以 unit 為索引；一個 unit 可以佔多個 rune
    /// （きょ、っか、今日），所以不能拿 rune 直接當 unit index。
    pub(super) fn unit_index_at_rune(&self, rune: usize) -> usize {
        let mut at = 0usize;
        for (index, unit) in self.units.iter().enumerate() {
            let width = unit.surface.chars().count();
            if rune < at + width {
                return index;
            }
            at += width;
        }
        self.units.len()
    }

    /// 第 `index` 個 unit 在顯示字串的 rune 起點。
    pub(super) fn unit_start_rune(&self, index: usize) -> usize {
        self.units
            .iter()
            .take(index)
            .map(|unit| unit.surface.chars().count())
            .sum()
    }

    /// 第 `index` 個 unit 的 rune 範圍（起點與長度）。
    pub(super) fn unit_rune_span(&self, index: usize) -> Option<(usize, usize)> {
        let unit = self.units.get(index)?;
        Some((self.unit_start_rune(index), unit.surface.chars().count()))
    }

    /// 直接把一個 unit 的顯示字面換掉，保留它的原始按鍵。
    ///
    /// 這是候選套用的最後一步：組字管線已經把畫面改成新字面，這裡只把
    /// provenance 固定成「新 surface、原本 keys」，之後重建不會把按鍵
    /// 退回成別的解析。
    pub(super) fn convert_unit(
        &mut self,
        index: usize,
        surface: impl Into<String>,
        keys: impl Into<String>,
        lang: Lang,
        meta: DisplayUnitMeta,
    ) {
        let mut units = self.units.clone();
        let Some(unit) = units.get_mut(index) else {
            return;
        };
        unit.surface = surface.into();
        unit.keys = keys.into();
        unit.reading = None;
        unit.lang = lang;
        unit.meta = meta;
        let spans = key_spans(&units);
        self.set_unit_override(units, spans);
    }

    pub(super) fn compute_units(&self) -> (Vec<DisplayUnit>, Vec<(usize, usize)>) {
        let text = self.composed_text();
        let (units, spans) = self.compute_units_raw(&text);
        (units, spans)
    }

    fn compute_units_raw(&self, text: &str) -> (Vec<DisplayUnit>, Vec<(usize, usize)>) {
        if let Some((units, spans)) = self.applied_unit_override() {
            let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
            if joined == text {
                return (units.clone(), spans.clone());
            }
        }
        let expected: Vec<char> = text.chars().collect();
        if expected.is_empty() {
            return (Vec::new(), Vec::new());
        }
        // 純 ASCII 畫面就是字面本身；長 run 不必每次重跑切分規劃。
        if expected.iter().all(|ch| ch.is_ascii()) {
            let typed = self.ascii.typed();
            let same = typed == text;
            let mut byte = 0usize;
            let mut units = Vec::with_capacity(expected.len());
            let mut spans = Vec::with_capacity(expected.len());
            for ch in &expected {
                units.push(DisplayUnit {
                    surface: ch.to_string(),
                    keys: ch.to_string(),
                    reading: None,
                    lang: Lang::En,
                    owner: Owner::Auto,
                    meta: DisplayUnitMeta::Literal,
                });
                if same && text.is_char_boundary(byte) {
                    spans.push((byte, byte + ch.len_utf8()));
                } else {
                    spans.push((0, 0));
                }
                byte += ch.len_utf8();
            }
            return (units, spans);
        }
        let built = self.build_units();
        let mut units = Vec::new();
        let mut spans = Vec::new();
        let mut at = 0usize;
        let mut ok = true;
        // `Built.rune` 只負責排序；字面插入點的起點可能被上游算成
        // 音節格而不是 rune，但輸出順序仍等於畫面。一個 unit 可以是
        // 多個顯示字元（きょ、っか、今日），所以用整段 surface 驗證，
        // 不再要求一個 unit 等於一個 rune。
        for item in built {
            if item.rune != at {
                ok = false;
                break;
            }
            let width = item.unit.surface.chars().count();
            if width == 0 || at + width > expected.len() {
                ok = false;
                break;
            }
            let want: String = expected[at..at + width].iter().collect();
            if item.unit.surface != want {
                ok = false;
                break;
            }
            units.push(item.unit);
            spans.push(item.typed);
            at += width;
        }
        if !ok || at != expected.len() {
            return fallback_units(&expected);
        }
        self.apply_picked_zh(&mut units, &mut spans);
        (units, spans)
    }

    fn build_units(&self) -> Vec<Built> {
        let base = self.displayed_base().to_string();
        let base_units = self.base_units(&base);
        let literal_at = rune_offset_ascii(&base, self.literal_offset);
        let mut built = base_units;
        if !self.literal.is_empty() {
            let items = self
                .literal
                .chars()
                .enumerate()
                .map(|(offset, ch)| Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::Mixed,
                        Owner::User,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                })
                .collect();
            built = insert_built(built, literal_at, items);
        }
        // 未完成的注音插在游標所在的音節格；與 `composed_text` 同一條規則。
        if !self.pending.is_empty() {
            let display = self.insert_literal(&base);
            let at = if self.in_zh_lane() && self.zh_cell() < self.syllables.len() {
                self.cell_byte(&display, self.zh_cell())
                    .map(|byte| rune_offset_ascii(&display, byte))
                    .unwrap_or(display.chars().count())
            } else {
                display.chars().count()
            };
            let items = self.pending_units();
            built = insert_built(built, at, items);
        }
        if !self.literal_tail.is_empty() {
            let at = built
                .iter()
                .map(|item| item.rune)
                .max()
                .map_or(0, |last| last + 1);
            let items = self
                .literal_tail
                .chars()
                .enumerate()
                .map(|(offset, ch)| Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::En,
                        Owner::User,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                })
                .collect();
            built = insert_built(built, at, items);
        }
        built
    }

    /// `base`（尚未插入 literal、pending、literal_tail）的逐字 provenance。
    fn base_units(&self, base: &str) -> Vec<Built> {
        let mut out = Vec::new();
        let spans = if self.in_zh_lane() || self.in_ja_lane() {
            Vec::new()
        } else {
            self.mixed_typed_spans()
        };
        let typed = self.ascii.typed();
        let comp = self.composition.segments();
        // `composition` 的 span 是「base + literal + pending」的 rune 座標；
        // `base` 不含字面，字面之後的片段要扣回字面寬度。字面本身的片段
        // 由 `build_units` 另外插入，這裡跳過才不會算兩次。
        let literal_at = rune_offset_ascii(base, self.literal_offset);
        let literal_width = self.literal.chars().count();
        let literal_span = literal_at..literal_at + literal_width;
        let mut ja_unit_at = 0usize;
        let mut zh_unit_at = 0usize;
        for (index, segment) in comp.iter().enumerate() {
            if literal_width > 0 && segment.span == literal_span {
                continue;
            }
            let (span_start, span_end) =
                if literal_width > 0 && segment.span.start >= literal_span.end {
                    (
                        segment.span.start - literal_width,
                        segment.span.end - literal_width,
                    )
                } else {
                    (segment.span.start, segment.span.end)
                };
            let surface = rune_slice(base, span_start, span_end);
            if surface.is_empty() {
                continue;
            }
            let typed_span = spans.get(index).copied().unwrap_or((0, 0));
            let raw = typed
                .get(typed_span.0..typed_span.1)
                .filter(|_| typed_span.0 < typed_span.1)
                .unwrap_or_default();
            let raw = if raw.is_empty() && self.in_zh_lane() {
                // 純注音 lane 沒有 `AsciiInput::typed()`；已完成的音節要拿
                // 實際按鍵（`ij3`），不能回頭用正規順序還原。
                let end = zh_unit_at.saturating_add(segment.units);
                self.zh_syllable_keys
                    .get(zh_unit_at..end)
                    .map(|items| items.concat())
                    .unwrap_or_default()
            } else if raw.is_empty() && self.in_ja_lane() {
                // 讀音單位對到羅馬字：一個漢字可能吃掉多個かな（私 → わたし），
                // 不能用顯示 rune span 切 raw_units。
                let end = ja_unit_at.saturating_add(segment.units);
                self.romaji
                    .raw_units()
                    .get(ja_unit_at..end)
                    .map(|items| items.concat())
                    .unwrap_or_default()
            } else {
                raw.to_string()
            };
            // 片段自己帶的 keys 是最後保險：只有原本推導拿不到 ASCII
            // 按鍵時才用它拆 unit；`raw` 仍保留原本的 typed 切片，span 才
            // 不會從 byte 位移變成按鍵位移。
            let split_raw = if (raw.is_empty() || !raw.is_ascii())
                && !segment.keys.is_empty()
                && segment.keys.is_ascii()
            {
                segment.keys.clone()
            } else {
                raw.clone()
            };
            if segment.is_ja() {
                ja_unit_at = ja_unit_at.saturating_add(segment.units);
            }
            if segment.is_zh() {
                zh_unit_at = zh_unit_at.saturating_add(segment.units);
            }
            let units = split_segment_units(&surface, segment, &split_raw);
            // かな與漢字的 unit 比顯示 rune 寬：keys 串接等於 raw 時直接依
            // keys 長度切按鍵範圍。用顯示字元比例切會把 `ko-bi-` 的
            // `ー` 算成 `4..6`，刪到下一個 unit 就切在 UTF-8 中間。
            let keys_join: String = units.iter().map(|unit| unit.keys.as_str()).collect();
            let exact_keys = !raw.is_empty() && keys_join == raw;
            let mut key_at = typed_span.0;
            let mut rune = span_start;
            let mut offset = 0usize;
            for unit in units {
                let width = unit.surface.chars().count().max(1);
                let typed = if exact_keys {
                    let start = key_at;
                    key_at += unit.keys.len();
                    (start, key_at)
                } else {
                    unit_span(typed_span, &surface, offset, typed)
                };
                out.push(Built { rune, typed, unit });
                rune += width;
                offset += width;
            }
        }
        // 沒有 composition 片段時（例如直接字面），逐字補齊。
        let covered: usize = out
            .iter()
            .map(|item| item.unit.surface.chars().count())
            .sum();
        if covered != base.chars().count() {
            out.clear();
            for (rune, ch) in base.chars().enumerate() {
                out.push(Built {
                    rune,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::Mixed,
                        Owner::Auto,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                });
            }
        }
        // 日文 token 可能跨 composition 片段（`kka` 的 っ 與 か 是兩個
        // segment）；在 provenance 層把同一個音節的相鄰單位合併。這只看
        // 字元種類，不看 lane 或文節。
        let mut out = merge_ja_tokens(out);
        // 日文與純注音 lane 沒有可用的 `AsciiInput::typed()`；span 改成
        // 按鍵流（unit keys）的位元組範圍，候選套用才有正確的 provenance
        // 座標。混打 lane 仍用 `AsciiInput::typed()` 的實際位置。
        if self.in_ja_lane() || self.in_zh_lane() {
            let mut at = 0usize;
            let mut rune = 0usize;
            for item in &mut out {
                item.rune = rune;
                rune += item.unit.surface.chars().count();
                let len = item.unit.keys.len();
                item.typed = (at, at + len);
                at += len;
            }
        }
        out
    }

    /// 刪一個日文 unit（可能涵蓋多個顯示字元），只移除這個 unit 的按鍵。
    ///
    /// 日文 lane 用羅馬字單位刪；混打 lane 用 `AsciiInput::typed()` 的
    /// unit span。重播若把剩下的按鍵退成待定前綴（`k`），改用畫面字面固定，
    /// 但保留原本記下的 keys（`き` 仍是 `k`）。
    pub(super) fn delete_ja_unit_visible(&mut self, index: usize) -> bool {
        self.sync_units();
        let units = self.units.clone();
        let spans = self.unit_spans.clone();
        let Some(unit) = units.get(index) else {
            return false;
        };
        if unit.lang != Lang::Ja
            || matches!(
                unit.meta,
                DisplayUnitMeta::Literal | DisplayUnitMeta::Unknown
            )
        {
            return false;
        }
        let Some((start_rune, width)) = self.unit_rune_span(index) else {
            return false;
        };
        let end_rune = start_rune + width;
        let expected: String = self
            .composed_text()
            .chars()
            .enumerate()
            .filter(|(at, _)| *at < start_rune || *at >= end_rune)
            .map(|(_, ch)| ch)
            .collect();
        let desired: Vec<DisplayUnit> = units
            .iter()
            .enumerate()
            .filter(|(at, _)| *at != index)
            .map(|(_, unit)| unit.clone())
            .collect();

        if self.in_ja_lane() {
            let Some((start, count)) = self.ja_units_at_unit(index) else {
                return false;
            };
            // ST-4：先驗證刪除範圍存在才 mutate（delete_units 失敗不留半套狀態）。
            if count == 0 || start >= self.romaji.units().len() {
                return false;
            }
            if !self.romaji.delete_units(start, count) {
                return false;
            }
            self.ja_delete_surface = (!expected.is_empty()).then(|| expected.clone());
            self.ja_run_keys = self.romaji.raw_keys();
            if let Some(live) = self.live.as_mut() {
                live.invalidate_for_edit();
            }
            self.leave_empty_japanese_run();
            // 刪除後的 units 就是新的真相：先固定下來再重建，live 快取
            // 關閉時才不會從原始讀音把整段重解（`わたしか` → `は確か`）。
            let spans = key_spans(&desired);
            self.set_unit_override(desired, spans);
            self.rebuild();
            if self.composed_text() != expected {
                return false;
            }
            return true;
        }

        let (start, end) = spans.get(index).copied().unwrap_or((0, 0));
        let typed = self.ascii.typed().to_string();
        // ST-4：先完整驗證 span（起訖邊界）才 mutate。
        if start >= end
            || end > typed.len()
            || !typed.is_char_boundary(start)
            || !typed.is_char_boundary(end)
        {
            return false;
        }
        let literal_spans = self.mixed_literal_spans_after(start, end);
        let mut next = String::with_capacity(typed.len().saturating_sub(end - start));
        next.push_str(&typed[..start]);
        next.push_str(&typed[end..]);
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans = literal_spans;
        self.rebuild();
        if self.composed_text() != expected {
            self.ascii.replay(&expected, &self.lexicon);
            self.rebuild();
        }
        let spans = key_spans(&desired);
        self.set_unit_override(desired, spans);
        true
    }

    fn set_unit_override(&mut self, units: Vec<DisplayUnit>, spans: Vec<(usize, usize)>) {
        self.adopt_ja_override_units(&units);
        self.unit_override = Some(UnitOverride::Applied((units, spans)));
    }

    /// 目前的已套用顯示快照。
    pub(super) fn applied_unit_override(&self) -> Option<&UnitSnapshot> {
        self.unit_override.as_ref().and_then(UnitOverride::applied)
    }

    /// 目前的待套用顯示快照。
    pub(crate) fn pending_unit_override(&self) -> Option<&UnitSnapshot> {
        self.unit_override.as_ref().and_then(UnitOverride::pending)
    }

    /// 記下待套用快照；先前的已套用快照一起帶著，未命中時原樣還原。
    pub(super) fn set_pending_unit_override(
        &mut self,
        units: Vec<DisplayUnit>,
        spans: Vec<(usize, usize)>,
    ) {
        let applied = self.unit_override.take().and_then(|state| match state {
            UnitOverride::Applied(snapshot) => Some(snapshot),
            UnitOverride::Pending { applied, .. } => applied,
        });
        self.unit_override = Some(UnitOverride::Pending {
            pin: (units, spans),
            applied,
        });
    }

    /// 只丟掉已套用快照，待套用快照保留。
    ///
    /// 舊 `unit_override = None` 的語意：候選套用後失效只影響已寫進顯示的
    /// 字面，不能順手丟掉還沒套用的快照。
    pub(super) fn clear_applied_unit_override(&mut self) {
        match self.unit_override.take() {
            Some(UnitOverride::Pending { pin, .. }) => {
                self.unit_override = Some(UnitOverride::Pending { pin, applied: None });
            }
            Some(UnitOverride::Applied(_)) | None => {}
        }
    }

    /// 只丟掉待套用快照，已套用快照還原。
    ///
    /// 舊 `unit_pin = None` 的語意：離開注音 lane 或音節清空時，待套用快照
    /// 不能再套用，但已寫進顯示的選字要留著。
    ///
    /// 計算在 [`clear_pending_unit_override`]
    /// （[`crate::engine::zh_candidates`]，與引擎共用同一份）。
    pub(crate) fn clear_pending_unit_override(&mut self) {
        crate::engine::zh_candidates::clear_pending_unit_override(&mut self.unit_override)
    }

    /// 刪一個只剩顯示 provenance 的字面 unit（`わtaし` 的 t／a）。
    ///
    /// 按鍵流已經清空時沒有 keys 可以重播；直接從畫面的 base 拿掉這一個
    /// 顯示字元，其餘 unit 原樣保留。回傳是否真的刪掉。
    pub(super) fn delete_literal_unit_visible(&mut self, index: usize) -> bool {
        self.sync_units();
        let Some(unit) = self.units.get(index).cloned() else {
            return false;
        };
        if unit.meta != DisplayUnitMeta::Literal || !unit.surface.is_ascii() {
            return false;
        }
        if !self.literal_tail.is_empty() || !self.pending.is_empty() {
            return false;
        }
        let Some((start_rune, width)) = self.unit_rune_span(index) else {
            return false;
        };
        let base = self.composed_text();
        let mut chars: Vec<char> = base.chars().collect();
        if start_rune + width > chars.len() {
            return false;
        }
        chars.drain(start_rune..start_rune + width);
        let next: String = chars.into_iter().collect();
        if let Some(live) = self.live.as_mut() {
            live.invalidate_for_edit();
        }
        // 已經沒有可重播的按鍵流：把剩下的字面接成 literal tail，之後的
        // 重建（游標移動、下一次按鍵）才不會拿舊讀音（わたし）重新轉換。
        self.literal_tail = next;
        self.base.clear();
        self.clear_applied_unit_override();
        self.ja_run = false;
        self.ja_run_keys.clear();
        self.romaji.reset();
        self.rebuild();
        self.sync_units();
        true
    }

    /// 用一整組 unit 取代目前的 provenance；顯示文字不變時生效。
    pub(super) fn override_units(&mut self, units: Vec<DisplayUnit>) {
        let spans = key_spans(&units);
        self.set_unit_override(units, spans);
    }

    fn pending_units(&self) -> Vec<Built> {
        let symbols: Vec<char> = self.pending.chars().collect();
        // 畫面是正規順序，按鍵流是實際按下順序；用類別對回各自的鍵
        // （`ky` → `ㄗ`：`y`、`ㄜ`：`k`）。
        let by_class = class_key_map(&self.zh_pending_keys);
        symbols
            .into_iter()
            .enumerate()
            .map(|(offset, symbol)| {
                let class = class_of(symbol);
                let key = match class {
                    Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                        [class as usize - 1]
                        .map(|key| key.to_string())
                        .unwrap_or_else(|| symbol.to_string()),
                    Class::None => symbol.to_string(),
                };
                Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        symbol.to_string(),
                        key,
                        Some(symbol.to_string()),
                        Lang::Zh,
                        Owner::Auto,
                        DisplayUnitMeta::Zhuyin,
                    ),
                    typed: (0, 0),
                }
            })
            .collect()
    }
}

pub(super) fn key_spans(units: &[DisplayUnit]) -> Vec<(usize, usize)> {
    let mut at = 0usize;
    units
        .iter()
        .map(|unit| {
            let start = at;
            at += unit.keys.len();
            (start, at)
        })
        .collect()
}

fn fallback_units(chars: &[char]) -> (Vec<DisplayUnit>, Vec<(usize, usize)>) {
    let units = chars
        .iter()
        .map(|ch| DisplayUnit {
            surface: ch.to_string(),
            keys: ch.to_string(),
            reading: None,
            lang: Lang::Mixed,
            owner: Owner::Auto,
            meta: DisplayUnitMeta::Unknown,
        })
        .collect();
    (units, vec![(0, 0); chars.len()])
}

fn insert_built(mut built: Vec<Built>, at: usize, items: Vec<Built>) -> Vec<Built> {
    if items.is_empty() {
        return built;
    }
    // 插入寬度是顯示字元數，不是 unit 數；一個 unit 可能佔多個 rune。
    let width: usize = items
        .iter()
        .map(|item| item.unit.surface.chars().count())
        .sum();
    for item in &mut built {
        if item.rune >= at {
            item.rune += width;
        }
    }
    built.extend(items.into_iter().map(|mut item| {
        item.rune += at;
        item
    }));
    // 插入點在片段中間時，append 的項目 rune 會比既有項目小；排序才保證
    // `compute_units` 逐 index 對 surface 時看到畫面順序。
    built.sort_by_key(|item| item.rune);
    built
}

fn rune_offset_ascii(text: &str, byte: usize) -> usize {
    let mut at = byte.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    text[..at].chars().count()
}

fn rune_slice(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn unit_span(span: (usize, usize), surface: &str, offset: usize, typed: &str) -> (usize, usize) {
    if span.0 >= span.1 || span.1 > typed.len() {
        return (0, 0);
    }
    let chars = surface.chars().count().max(1);
    // 字面一鍵一字時直接按 UTF-8 邊界切，注音字面不會切在 byte 中間。
    let mut end = span.1;
    if !typed.is_char_boundary(end) || typed[span.0..end].chars().count() != chars {
        if typed[span.0..].starts_with(surface) {
            end = span.0 + surface.len();
        } else {
            while end < typed.len() && !typed.is_char_boundary(end) {
                end += 1;
            }
        }
    }
    let slice = &typed[span.0..end];
    if slice.chars().count() == chars {
        let boundaries: Vec<usize> = slice
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(slice.len()))
            .collect();
        let start = span.0 + boundaries[offset.min(chars)];
        let end = span.0 + boundaries[(offset + 1).min(chars)];
        return (start, end.max(start));
    }
    let start = span.0 + offset * (span.1 - span.0) / chars;
    let end = span.0 + (offset + 1) * (span.1 - span.0) / chars;
    (start, end.max(start))
}

fn split_segment_units(surface: &str, segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    let chars: Vec<char> = surface.chars().collect();
    // 直接選回注音字面時，管線可能把它記成 Literal；畫面全是注音符號
    // 仍要保留 j／i／3 的按鍵 provenance。
    let units = if !chars.is_empty() && chars.iter().all(|ch| class_of(*ch) != Class::None) {
        split_zh_units(&chars, segment, raw)
    } else if chars.iter().all(|ch| is_kana_surface(*ch)) {
        // 混打 lane 沒有 decoder 時，`ko-` 這種かな＋長音會被判成字面。
        // 畫面只要全是かな（含長音符），來源就是日文；按鍵照羅馬字還原，
        // 不要因為 segment 語言標成 Literal 就丟掉 `ko`／`-`。
        split_ja_units(&chars, segment, raw)
    } else if segment.is_zh() {
        split_zh_units(&chars, segment, raw)
    } else if segment.is_ja() {
        split_ja_units(&chars, segment, raw)
    } else {
        chars
            .iter()
            .map(|ch| literal_unit(*ch, segment.owner))
            .collect()
    };
    // fallback 只套在對不上的這一個 segment；其他 segment 的 provenance
    // 原樣保留。`compute_units` 只在整個結構壞掉時才退成整段字面。
    let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
    if joined != surface {
        // 這一段的 provenance 對不上：只讓這一段失去來源（Unknown），
        // 不能退成 Literal 假裝 keys = surface。
        return chars
            .iter()
            .map(|ch| unknown_unit(*ch, segment.owner))
            .collect();
    }
    units
}

fn unknown_unit(ch: char, owner: Owner) -> DisplayUnit {
    DisplayUnit::new(
        ch.to_string(),
        ch.to_string(),
        None,
        Lang::Mixed,
        owner,
        DisplayUnitMeta::Unknown,
    )
}

/// 沒有原始按鍵流的顯示字；`keys` 留空，不假裝是使用者按過的鍵。
fn rebuilt_unit(ch: char, owner: Owner) -> DisplayUnit {
    DisplayUnit::new(
        ch.to_string(),
        String::new(),
        None,
        Lang::Mixed,
        owner,
        DisplayUnitMeta::Rebuilt,
    )
}

fn literal_unit(ch: char, owner: Owner) -> DisplayUnit {
    DisplayUnit::new(
        ch.to_string(),
        ch.to_string(),
        None,
        Lang::Mixed,
        owner,
        DisplayUnitMeta::Literal,
    )
}

fn split_zh_units(chars: &[char], segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    let readings: Vec<&str> = segment.reading.split_whitespace().collect();
    // 片段真的拿不到按鍵流時不反推：整段標 Rebuilt，keys 留空，讓呼叫端
    // 知道這不是使用者按過的鍵。
    if raw.is_empty() || !raw.is_ascii() {
        return chars
            .iter()
            .map(|ch| rebuilt_unit(*ch, segment.owner))
            .collect();
    }
    let keys = raw.to_string();
    // 未轉換的注音符號：每個符號記住自己的按鍵（`ㄨㄛˇ` → `ㄨ:j`、
    // `ㄛ:i`、`ˇ:3`）。畫面是正規順序，不能拿按鍵流逐位硬對。
    if !chars.is_empty() && chars.iter().all(|ch| class_of(*ch) != Class::None) {
        if let Some(units) = split_zhuyin_units(chars, &readings, raw, &keys, segment) {
            return units;
        }
    }
    // 一個音節一個字（`我` → `ij3`）。
    if readings.len() == chars.len() && !readings.is_empty() {
        let key_parts = split_zh_keys(raw, &keys, chars.len());
        if key_parts.len() != chars.len() {
            return chars
                .iter()
                .map(|ch| rebuilt_unit(*ch, segment.owner))
                .collect();
        }
        return chars
            .iter()
            .enumerate()
            .map(|(index, ch)| {
                let reading = readings[index];
                let keys = key_parts[index].clone();
                let meta = if crate::zh::han::is_han(*ch) {
                    DisplayUnitMeta::Han
                } else {
                    DisplayUnitMeta::Zh
                };
                DisplayUnit::new(
                    ch.to_string(),
                    keys,
                    Some(reading.to_string()),
                    Lang::Zh,
                    segment.owner,
                    meta,
                )
            })
            .collect();
    }
    if chars.len() == 1 {
        let ch = chars[0];
        let reading = (!segment.reading.is_empty()).then(|| segment.reading.clone());
        return vec![DisplayUnit::new(
            ch.to_string(),
            keys,
            reading,
            Lang::Zh,
            segment.owner,
            if crate::zh::han::is_han(ch) {
                DisplayUnitMeta::Han
            } else {
                DisplayUnitMeta::Zh
            },
        )];
    }
    // 一個音節解出多個顯示字元（`台灣/ㄊㄞˊ`）：把音節的顯示符號與按鍵
    // 由左往右分給各字元。每個字元都拿到自己那一段可刪除、可當 target 的
    // keys；分不出來時才退回字面，不讓 display 與 keys 脫節。
    if readings.len() == 1 && chars.len() > 1 {
        let display: Vec<char> = zh_reading_display(readings[0]).chars().collect();
        if display.len() >= chars.len() {
            let mut bounds: Vec<usize> = (0..=chars.len())
                .map(|index| (index * display.len()).div_ceil(chars.len()))
                .collect();
            bounds[chars.len()] = display.len();
            let by_class = class_key_map(&keys);
            let mut out = Vec::with_capacity(chars.len());
            for (index, ch) in chars.iter().enumerate() {
                let start = bounds[index];
                let end = bounds[index + 1].max(start + 1).min(display.len());
                let symbols = &display[start..end];
                let part_reading: String = symbols.iter().collect();
                let mut part_keys = String::new();
                for symbol in symbols {
                    let class = class_of(*symbol);
                    let key = match class {
                        Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                            [class as usize - 1]
                            .map(|key| key.to_string())
                            .unwrap_or_else(|| symbol.to_string()),
                        Class::None => symbol.to_string(),
                    };
                    part_keys.push_str(&key);
                }
                out.push(DisplayUnit::new(
                    ch.to_string(),
                    part_keys,
                    Some(part_reading),
                    Lang::Zh,
                    segment.owner,
                    if crate::zh::han::is_han(*ch) {
                        DisplayUnitMeta::Han
                    } else {
                        DisplayUnitMeta::Zh
                    },
                ));
            }
            return out;
        }
    }
    // 混合片段：未轉換的注音符號與已轉換的漢字在同一個解碼片段（`20030704`
    // → `ㄉㄢ俺ㄢ˙案`，部分音節成詞、部分留注音符號），字數對不上音節數。
    // 逐讀音對齊：每個音節的畫面是它自己的顯示符號（未轉換）或一個漢字
    // （已轉換），按鍵用 `split_zh_keys` 逐音節切。對齊才不會退成 Unknown。
    if let Some(units) = split_mixed_zh_units(chars, &readings, raw, &keys, segment) {
        return units;
    }
    // 對齊不了但讀音與按鍵都拿得到：用整個片段的讀音與按鍵當一個 unit
    // 保住 provenance（候選窗看得到同讀音候選與「原始輸入」），不假裝
    // 逐字按鍵。讀音或按鍵拿不到時才退成 Unknown。
    if !segment.reading.is_empty() && !raw.is_empty() && raw.is_ascii() {
        let surface: String = chars.iter().collect();
        return vec![DisplayUnit::new(
            surface,
            raw.to_string(),
            Some(segment.reading.clone()),
            Lang::Zh,
            segment.owner,
            DisplayUnitMeta::Zh,
        )];
    }
    // 對不上單位數：這一段失去 provenance（Unknown），不假裝 keys = surface。
    chars
        .iter()
        .map(|ch| unknown_unit(*ch, segment.owner))
        .collect()
}

/// 混合片段逐讀音對齊：每個音節的畫面是它自己的顯示符號（未轉換）或一個
/// 漢字（已轉換）。按鍵用 [`split_zh_keys`] 逐音節切；對不齊回傳 `None`
/// 讓呼叫端走原本的保守路徑。
fn split_mixed_zh_units(
    chars: &[char],
    readings: &[&str],
    raw: &str,
    keys: &str,
    segment: &CompSegment,
) -> Option<Vec<DisplayUnit>> {
    if readings.is_empty() || readings.len() == chars.len() {
        return None;
    }
    let key_parts = split_zh_keys(raw, keys, readings.len());
    if key_parts.len() != readings.len() {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    for (index, reading) in readings.iter().enumerate() {
        let display: Vec<char> = zh_reading_display(reading).chars().collect();
        if !display.is_empty() && chars[at..].starts_with(&display) {
            let symbols: String = display.iter().collect();
            out.extend(zh_symbol_units(&symbols, &key_parts[index], segment.owner));
            at += display.len();
        } else if at < chars.len() && crate::zh::han::is_han(chars[at]) {
            let ch = chars[at];
            out.push(DisplayUnit::new(
                ch.to_string(),
                key_parts[index].clone(),
                Some(reading.to_string()),
                Lang::Zh,
                segment.owner,
                DisplayUnitMeta::Han,
            ));
            at += 1;
        } else {
            return None;
        }
    }
    (at == chars.len()).then_some(out)
}

/// 全注音字面的逐符號 provenance。
///
/// 每個音節先用自己的按鍵片段建立「類別 → 實際按鍵」對照，再把畫面符號
/// 對回自己的鍵；畫面對不上讀音時回傳 `None` 讓呼叫端走原本的保守路徑。
fn split_zhuyin_units(
    chars: &[char],
    readings: &[&str],
    raw: &str,
    keys: &str,
    segment: &CompSegment,
) -> Option<Vec<DisplayUnit>> {
    let displays: Vec<String> = if readings.is_empty() {
        vec![chars.iter().collect()]
    } else {
        readings
            .iter()
            .map(|reading| zh_reading_display(reading))
            .collect()
    };
    if !displays
        .iter()
        .flat_map(|display| display.chars())
        .eq(chars.iter().copied())
    {
        return None;
    }
    let key_parts: Vec<String> = if displays.len() == 1 {
        vec![keys.to_string()]
    } else if !raw.is_empty() {
        // 用實際按鍵的音節切點對回顯示符號：一個按鍵流音節可能被讀音
        // 切成多段（`ni3` → `ㄙ`＋`ㄛˇ`），但符號串接一定對得上。
        let keyboard = Keyboard::standard();
        let chunks = zh_key_chunks(raw);
        let mut parts: Vec<String> = Vec::new();
        let mut index = 0usize;
        for chunk in &chunks {
            let chunk_symbols: String = chunk
                .chars()
                .filter_map(|key| keyboard.symbol(key))
                .filter(|symbol| *symbol != TONE1 && *symbol != UNTONED_MARK)
                .collect();
            let by_class = class_key_map(chunk);
            let mut consumed = String::new();
            let mut chunk_displays: Vec<&String> = Vec::new();
            let mut chunk_parts: Vec<String> = Vec::new();
            let mut matched = false;
            while index < displays.len() {
                let display = &displays[index];
                consumed.push_str(display);
                index += 1;
                chunk_displays.push(display);
                let part: String = display
                    .chars()
                    .map(|symbol| {
                        let class = class_of(symbol);
                        match class {
                            Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                                [class as usize - 1]
                                .map(|key| key.to_string())
                                .unwrap_or_else(|| symbol.to_string()),
                            Class::None => symbol.to_string(),
                        }
                    })
                    .collect();
                chunk_parts.push(part);
                if consumed == chunk_symbols {
                    matched = true;
                    break;
                }
                if !chunk_symbols.starts_with(&consumed) {
                    return None;
                }
            }
            if !matched {
                return None;
            }
            // 同一類別重複的按鍵（`hao3` 的 h／a 都是聲母）用類別對照
            // 會把前面的鍵吃掉；按鍵數與符號數相同時照原順序一鍵一符號，
            // 才是真正的原始按鍵流。
            let joined: String = chunk_parts.concat();
            let symbols: usize = chunk_displays
                .iter()
                .map(|display| display.chars().count())
                .sum();
            if joined != *chunk && symbols == chunk.chars().count() {
                let mut keys = chunk.chars();
                chunk_parts = chunk_displays
                    .iter()
                    .map(|display| display.chars().map(|_| keys.next().unwrap()).collect())
                    .collect();
            }
            parts.extend(chunk_parts);
        }
        if index != displays.len() {
            return None;
        }
        parts
    } else {
        return None;
    };
    let mut out = Vec::new();
    for (display, part) in displays.iter().zip(key_parts) {
        out.extend(zh_symbol_units(display, &part, segment.owner));
    }
    Some(out)
}

/// 一個注音音節的顯示符號，去掉不顯示的內部記號。
pub(crate) fn zh_reading_display(reading: &str) -> String {
    reading
        .chars()
        .filter(|ch| *ch != TONE1 && *ch != UNTONED_MARK)
        .collect()
}

/// 逐符號建立 provenance：符號的類別決定它該拿哪一顆實際按鍵。
fn zh_symbol_units(display: &str, keys: &str, owner: Owner) -> Vec<DisplayUnit> {
    let by_class = class_key_map(keys);
    display
        .chars()
        .map(|ch| {
            let class = class_of(ch);
            let key = match class {
                Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                    [class as usize - 1]
                    .map(|key| key.to_string())
                    .unwrap_or_else(|| ch.to_string()),
                Class::None => ch.to_string(),
            };
            DisplayUnit::new(
                ch.to_string(),
                key,
                Some(ch.to_string()),
                Lang::Zh,
                owner,
                DisplayUnitMeta::Zhuyin,
            )
        })
        .collect()
}

/// 按鍵流中每個類別最後一次按下的鍵。
///
/// 組音器同類別後按的取代先按的，所以只有最後一顆是畫面上那個符號的來源。
fn class_key_map(keys: &str) -> [Option<char>; 4] {
    let keyboard = Keyboard::standard();
    let mut map = [None; 4];
    for key in keys.chars() {
        let Some(symbol) = keyboard.symbol(key) else {
            continue;
        };
        let class = class_of(symbol);
        if class != Class::None {
            map[class as usize - 1] = Some(key);
        }
    }
    map
}

pub(super) fn split_zh_keys(raw: &str, keys: &str, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if !raw.is_empty() {
        // 音節以聲調鍵結束；同一個音節內符號可以照任意順序打（`ij3`），
        // 所以不能用「類別倒退」當切點，只能看聲調。
        let chunks = zh_key_chunks(raw);
        if chunks.len() == count {
            return chunks;
        }
        let spans = zh_key_spans(raw);
        if spans.len() == count {
            return spans
                .into_iter()
                .map(|(start, end)| raw[start..end].to_string())
                .collect();
        }
    }
    let key_chars: Vec<char> = keys.chars().collect();
    if key_chars.len() == count {
        return key_chars.into_iter().map(|ch| ch.to_string()).collect();
    }
    Vec::new()
}

/// 把按鍵流切成音節：每個聲調鍵都結束一個音節。
pub(super) fn zh_key_chunks(raw: &str) -> Vec<String> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    let mut start = 0usize;
    for (index, ch) in raw.char_indices() {
        let next = index + ch.len_utf8();
        let is_tone = keyboard
            .symbol(ch)
            .is_some_and(|symbol| class_of(symbol) == Class::Tone);
        if is_tone {
            out.push(raw[start..next].to_string());
            start = next;
        }
    }
    if start < raw.len() {
        out.push(raw[start..].to_string());
    }
    out
}

fn zh_key_spans(raw: &str) -> Vec<(usize, usize)> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut last = Class::None;
    for (index, ch) in raw.char_indices() {
        let next = index + ch.len_utf8();
        let Some(symbol) = keyboard.symbol(ch) else {
            if start < index {
                out.push((start, index));
            }
            start = next;
            last = Class::None;
            continue;
        };
        let class = class_of(symbol);
        if class == Class::Tone {
            out.push((start, next));
            start = next;
            last = Class::None;
            continue;
        }
        if class <= last && start < index {
            out.push((start, index));
            start = index;
        }
        last = class;
    }
    if start < raw.len() {
        out.push((start, raw.len()));
    }
    out
}

/// 合併同一個日文音節的相鄰單位。
///
/// 促音（っ）與後面的假名、以及和前一個假名分開的小書きかな（ゃ、ょ）
/// 都屬於同一個音節；一般假名不合併，所以 `わた` 仍是わ、た。
fn merge_ja_tokens(items: Vec<Built>) -> Vec<Built> {
    let mut out: Vec<Built> = Vec::with_capacity(items.len());
    for item in items {
        let merge = out.last().is_some_and(|last| {
            ja_kana_unit(last)
                && ja_kana_unit(&item)
                && (last.unit.surface.chars().last().is_some_and(is_sokuon)
                    || item
                        .unit
                        .surface
                        .chars()
                        .next()
                        .is_some_and(|ch| is_small_kana(ch) && !is_sokuon(ch)))
        });
        if merge {
            if let Some(last) = out.last_mut() {
                last.unit.surface.push_str(&item.unit.surface);
                last.unit.keys.push_str(&item.unit.keys);
                // ST-4：typed span 一併延伸到被合併 token 的尾端。
                if item.typed.1 > last.typed.1 {
                    last.typed.1 = item.typed.1;
                }
                match (&mut last.unit.reading, item.unit.reading) {
                    (Some(reading), Some(next)) => reading.push_str(&next),
                    (slot @ None, next) => *slot = next,
                    _ => {}
                }
            }
        } else {
            out.push(item);
        }
    }
    out
}

fn ja_kana_unit(item: &Built) -> bool {
    item.unit.lang == Lang::Ja
        && item.unit.meta == DisplayUnitMeta::Kana
        && item.unit.surface.chars().all(is_kana_surface)
}

fn split_ja_units(chars: &[char], segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    // 混打 lane 的かな segment 可能沒有 reading（`ko-` 被判成字面）；畫面
    // 就是讀音，用畫面補上，才不會讓整段退回字面。
    let reading: Vec<char> = if segment.reading.is_empty() {
        chars.to_vec()
    } else {
        segment.reading.chars().collect()
    };
    // 讀音單位數與讀音長度對不上，代表這個片段本身壞了；只讓它失去
    // provenance，不拿錯誤的單位數去分按鍵。
    if !segment.reading.is_empty() && segment.units != 0 && reading.len() != segment.units {
        return chars
            .iter()
            .map(|ch| unknown_unit(*ch, segment.owner))
            .collect();
    }
    let raw_parts = ja_raw_parts(raw, reading.len());
    // 把畫面切成漢字／かな／其他三種連續區段。漢字區段是一個詞典詞
    // （私、今日、東京）；かな區段再依音節切（拗音、促音組）。
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let kind = ja_char_kind(chars[at]);
        let mut end = at + 1;
        while end < chars.len() && ja_char_kind(chars[end]) == kind {
            end += 1;
        }
        let read_start = match kind {
            JaCharKind::Han => ja_read_start_before(chars, &reading, at),
            _ => ja_read_pos(chars, &reading, at).unwrap_or(0),
        };
        let read_end = match kind {
            JaCharKind::Han => ja_read_end_after(chars, &reading, end),
            _ => ja_read_pos(chars, &reading, end.saturating_sub(1))
                .map(|pos| pos + 1)
                .unwrap_or(reading.len()),
        };
        match kind {
            JaCharKind::Han => {
                let surface: String = chars[at..end].iter().collect();
                let keys = raw_parts
                    .as_ref()
                    .and_then(|parts| parts.get(read_start..read_end))
                    .map(|parts| parts.concat())
                    .filter(|keys| !keys.is_empty())
                    .unwrap_or_else(|| surface.clone());
                let reading: String = reading
                    .get(read_start..read_end)
                    .map(|part| part.iter().collect())
                    .unwrap_or_default();
                out.push(DisplayUnit::new(
                    surface,
                    keys,
                    (!reading.is_empty()).then_some(reading),
                    Lang::Ja,
                    segment.owner,
                    DisplayUnitMeta::Han,
                ));
            }
            JaCharKind::Kana => {
                let groups = kana_token_groups(&chars[at..end]);
                let whole_segment = at == 0 && end == chars.len();
                for (start, stop) in groups {
                    let surface: String = chars[at + start..at + stop].iter().collect();
                    let keys = raw_parts
                        .as_ref()
                        .and_then(|parts| parts.get(read_start + start..read_start + stop))
                        .map(|parts| parts.concat())
                        .filter(|keys| !keys.is_empty())
                        .unwrap_or_else(|| {
                            // 促音 segment 的 raw 是尚未完成的 `k`，不能被
                            // RomajiInput 解析成完整音節；單一 segment 時
                            // 直接用它當 keys。
                            if whole_segment && !raw.is_empty() {
                                raw.to_string()
                            } else {
                                surface.clone()
                            }
                        });
                    let reading: String = reading
                        .get(read_start + start..read_start + stop)
                        .map(|part| part.iter().collect())
                        .unwrap_or_else(|| surface.clone());
                    out.push(DisplayUnit::new(
                        surface,
                        keys,
                        Some(reading),
                        Lang::Ja,
                        segment.owner,
                        DisplayUnitMeta::Kana,
                    ));
                }
            }
            JaCharKind::Other => {
                for ch in &chars[at..end] {
                    out.push(DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::Ja,
                        segment.owner,
                        DisplayUnitMeta::Kana,
                    ));
                }
            }
        }
        at = end;
    }
    out
}

/// 日文片段內的三種字元種類；只有漢字會整段合成一個詞典 unit。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JaCharKind {
    Han,
    Kana,
    Other,
}

fn ja_char_kind(ch: char) -> JaCharKind {
    if crate::zh::han::is_han(ch) {
        JaCharKind::Han
    } else if is_kana_surface(ch) {
        JaCharKind::Kana
    } else {
        JaCharKind::Other
    }
}

/// 畫面第 `index` 個かな字元對應的讀音位置。
fn ja_read_pos(chars: &[char], reading: &[char], index: usize) -> Option<usize> {
    let mut cursor = 0usize;
    for (at, ch) in chars.iter().enumerate() {
        if ja_char_kind(*ch) != JaCharKind::Kana {
            continue;
        }
        let pos = cursor
            + reading[cursor..]
                .iter()
                .position(|symbol| kana_eq(*symbol, *ch))?;
        if at == index {
            return Some(pos);
        }
        cursor = pos + 1;
    }
    None
}

/// 第 `index` 個字元之前最後一個かな之後的讀音位置；沒有かな時是 0。
fn ja_read_start_before(chars: &[char], reading: &[char], index: usize) -> usize {
    let mut cursor = 0usize;
    for ch in chars.iter().take(index) {
        if ja_char_kind(*ch) != JaCharKind::Kana {
            continue;
        }
        if let Some(pos) = reading[cursor..]
            .iter()
            .position(|symbol| kana_eq(*symbol, *ch))
        {
            cursor += pos + 1;
        }
    }
    cursor.min(reading.len())
}

/// 第 `index` 個字元之後第一個かな的讀音位置；沒有時是讀音長度。
fn ja_read_end_after(chars: &[char], reading: &[char], index: usize) -> usize {
    let mut cursor = 0usize;
    for (at, ch) in chars.iter().enumerate() {
        if ja_char_kind(*ch) != JaCharKind::Kana {
            continue;
        }
        let Some(pos) = reading[cursor..]
            .iter()
            .position(|symbol| kana_eq(*symbol, *ch))
        else {
            break;
        };
        let pos = cursor + pos;
        if at >= index {
            return pos;
        }
        cursor = pos + 1;
    }
    reading.len()
}

fn kana_eq(left: char, right: char) -> bool {
    left == right || hiragana(left) == hiragana(right)
}

/// 片假名轉平假名，用來比對畫面與讀音；其他字元原樣回傳。
fn hiragana(ch: char) -> char {
    if ('\u{30a1}'..='\u{30f6}').contains(&ch) {
        char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
    } else {
        ch
    }
}

/// 羅馬字按鍵依讀音單位切好的片段；對不上時回 `None`。
fn ja_raw_parts(raw: &str, count: usize) -> Option<Vec<String>> {
    if raw.is_empty() || count == 0 {
        return None;
    }
    let mut input = RomajiInput::new();
    for ch in raw.chars() {
        if input.press(Key::char(ch, false)) == crate::ja::input::RomajiEvent::Rejected {
            return None;
        }
    }
    if !input.pending().is_empty() || input.units().len() != count {
        return None;
    }
    Some(input.raw_units().to_vec())
}

/// 一個日文片段內的音節邊界（rune 索引，半開區間）。
///
/// 只有三種合併：拗音的小書きかな併回前一個音節、促音併到下一個音節、
/// 其餘一個假名一個 unit。詞典詞另外由 [`split_ja_units`] 整段處理。
fn kana_token_groups(chars: &[char]) -> Vec<(usize, usize)> {
    let mut groups = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let start = at;
        if is_sokuon(chars[at]) && at + 1 < chars.len() {
            // 促音＋後面的假名（含拗音）是一個音節：っか、っきょ。
            at += 2;
            while at < chars.len() && is_small_kana(chars[at]) && !is_sokuon(chars[at]) {
                at += 1;
            }
        } else {
            at += 1;
            while at < chars.len() && is_small_kana(chars[at]) && !is_sokuon(chars[at]) {
                at += 1;
            }
        }
        groups.push((start, at));
    }
    groups
}

pub(super) fn is_sokuon(ch: char) -> bool {
    matches!(ch, 'っ' | 'ッ' | 'ｯ')
}

fn is_kana(ch: char) -> bool {
    matches!(ch,
        '\u{3041}'..='\u{3096}'
        | '\u{309d}'..='\u{309f}'
        | '\u{30a1}'..='\u{30fa}'
        | '\u{30fd}'..='\u{30ff}'
        | '\u{ff66}'..='\u{ff9d}'
    )
}

/// 可以直接視為日文讀音的顯示字元：かな與長音符。
pub(super) fn is_kana_surface(ch: char) -> bool {
    is_kana(ch) || ch == 'ー' || ch == 'ｰ'
}

/// 小書きかな（`ゃ`、`ょ`、`っ` 等）；不能當顯示字元讀音的起點。
pub(super) fn is_small_kana(ch: char) -> bool {
    matches!(
        ch,
        'ぁ' | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ゎ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | 'ヮ'
            | 'ｧ'
            | 'ｨ'
            | 'ｩ'
            | 'ｪ'
            | 'ｫ'
            | 'ｯ'
            | 'ｬ'
            | 'ｭ'
            | 'ｮ'
            | 'ヵ'
            | 'ヶ'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::{Key, KeyCode};
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::session::SessionConfig;
    use crate::Mode;
    use std::sync::Arc;

    fn typed(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            session.press(key);
        }
    }

    fn assert_invariant(session: &Session, label: &str) {
        let joined: String = session
            .units()
            .iter()
            .map(|unit| unit.surface.as_str())
            .collect();
        assert_eq!(joined, session.preedit(), "{label}: units 串接 != preedit");
        assert!(
            session.units().len() <= session.preedit().chars().count(),
            "{label}: unit 數不能超過顯示字元數"
        );
    }

    fn zh_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        Session::new(config)
    }

    #[test]
    fn units_invariant_holds_for_every_lane() {
        let mut s = zh_session();
        typed(&mut s, "ji3");
        assert_invariant(&s, "注音轉換");
        assert_eq!(s.units()[0].surface, "我");
        assert_eq!(s.units()[0].keys, "ji3");

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "ji3");
        assert_invariant(&s, "未轉換注音");
        let keys: Vec<&str> = s.units().iter().map(|unit| unit.keys.as_str()).collect();
        assert_eq!(keys, ["j", "i", "3"]);

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "watashi");
        assert_invariant(&s, "日文");
        let keys: Vec<&str> = s.units().iter().map(|unit| unit.keys.as_str()).collect();
        assert_eq!(keys, ["wa", "ta", "shi"]);

        let mut s = zh_session();
        typed(&mut s, "ji3hello");
        assert_invariant(&s, "混打");
        let has_literal = s
            .units()
            .iter()
            .any(|unit| unit.meta == DisplayUnitMeta::Literal);
        assert!(has_literal, "英文字面要有 Literal unit");

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "abc;def");
        assert_invariant(&s, "字面");
        assert!(s
            .units()
            .iter()
            .all(|unit| unit.meta == DisplayUnitMeta::Literal));

        let mut s = zh_session();
        typed(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "ㄨㄛˇ")
            .expect("注音字面候選");
        s.choose_candidate(index);
        assert_invariant(&s, "候選套用");
        assert_eq!(s.preedit(), "ㄨㄛˇ");
    }

    #[test]
    fn kana_token_groups_follow_syllables() {
        let group = |text: &str| {
            let chars: Vec<char> = text.chars().collect();
            kana_token_groups(&chars)
                .into_iter()
                .map(|(start, end)| chars[start..end].iter().collect::<String>())
                .collect::<Vec<_>>()
        };
        assert_eq!(group("きょ"), ["きょ"], "拗音是一個音節");
        assert_eq!(group("っか"), ["っか"], "促音＋後面的假名是一個音節");
        assert_eq!(group("っきょ"), ["っきょ"], "促音＋拗音是一個音節");
        assert_eq!(group("きょう"), ["きょ", "う"], "長音不合併");
        assert_eq!(group("わた"), ["わ", "た"], "一般假名不合併");
        assert_eq!(group("ワタ"), ["ワ", "タ"], "一般假名不合併");
    }

    #[test]
    fn zh_key_spans_split_syllables() {
        assert_eq!(zh_key_spans("ji3"), [(0, 3)]);
        assert_eq!(zh_key_spans("su3ji3"), [(0, 3), (3, 6)]);
    }

    /// 從 golden 注音 baseline 載入真實詞庫。
    fn real_zh_session() -> Option<Session> {
        let path = ht_testdata::golden_path("golden/zh/data/lexicon.tsv")?;
        let text = std::fs::read_to_string(path).expect("讀取注音詞庫");
        let mut lex = InMemoryLexicon::new();
        for line in text.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            let Some(surface) = fields.next() else {
                continue;
            };
            let Some(reading) = fields.next() else {
                continue;
            };
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        Some(Session::new(config))
    }

    fn real_ja_session() -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        config.ja_only = true;
        Some(Session::new(config))
    }

    fn keys_of(session: &Session) -> Vec<String> {
        session
            .units()
            .iter()
            .map(|unit| unit.keys.clone())
            .collect()
    }

    fn surfaces_of(session: &Session) -> Vec<String> {
        session
            .units()
            .iter()
            .map(|unit| unit.surface.clone())
            .collect()
    }

    #[test]
    fn pending_keys_follow_each_displayed_symbol_real_data() {
        let Some(mut s) = real_zh_session() else {
            ht_testdata::report_missing("缺少測試資料：build-zh-bigram");
            return;
        };
        typed(&mut s, "ky");
        assert_eq!(s.preedit(), "ㄗㄜ");
        assert_eq!(surfaces_of(&s), ["ㄗ", "ㄜ"]);
        assert_eq!(
            keys_of(&s),
            ["y", "k"],
            "keys 要跟著各自符號：ㄗ 是 y、ㄜ 是 k"
        );

        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "ㄗ", "Backspace 要刪最右邊的 ㄜ");
        assert_eq!(keys_of(&s), ["y"], "剩下的 ㄗ 仍記 y");
        assert_invariant(&s, "ky backspace");
    }

    #[test]
    fn han_unit_keeps_typed_key_order_real_data() {
        let Some(mut s) = real_zh_session() else {
            ht_testdata::report_missing("缺少測試資料：build-zh-bigram");
            return;
        };
        typed(&mut s, "ij3");
        assert_eq!(s.preedit(), "我");
        assert_eq!(keys_of(&s), ["ij3"], "我 的 keys 是實際順序 ij3");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(
            s.candidates()
                .iter()
                .any(|candidate| candidate.surface == "ij3"),
            "候選的原始輸入要用目標 unit 的 keys：{:?}",
            s.candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect::<Vec<_>>()
        );

        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "su3");
        assert_eq!(s.preedit(), "你");
        assert_eq!(keys_of(&s), ["su3"]);

        // 一聲用空白完成時，按鍵流包含空白（與正規按鍵一致）。
        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "su");
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.preedit(), "ㄋㄧ");
        assert_eq!(
            keys_of(&s),
            ["s", "u"],
            "一聲不顯示符號；空白只完成音節，不佔 unit"
        );

        // 一聲轉成漢字時，按鍵仍包含完成音節的空白。
        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "gj");
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.preedit(), "書");
        assert_eq!(keys_of(&s), ["gj "], "一聲的空白要留在實際按鍵裡");
    }

    #[test]
    fn zhuyin_literal_units_use_symbol_own_key_real_data() {
        let Some(mut s) = real_zh_session() else {
            ht_testdata::report_missing("缺少測試資料：build-zh-bigram");
            return;
        };
        typed(&mut s, "ij3");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "ㄨㄛˇ")
            .expect("注音字面候選");
        s.choose_candidate(index);
        assert_eq!(s.preedit(), "ㄨㄛˇ");
        assert_eq!(surfaces_of(&s), ["ㄨ", "ㄛ", "ˇ"]);
        assert_eq!(
            keys_of(&s),
            ["j", "i", "3"],
            "畫面是正規順序，keys 要跟著符號而不是輸入索引"
        );
        assert_invariant(&s, "注音字面");
    }

    #[test]
    fn duplicate_class_keys_are_pruned_real_data() {
        // 同類別的新鍵取代舊鍵：`kka` 的兩個 k 都是韻母，畫面只有 ㄇㄜ。
        // 混打會把 `kka` 判成日文，所以注音路徑直接驗證逐符號 provenance。
        let segment = CompSegment::new(0..2, "ㄇㄜ".to_string(), 1, Lang::Zh, Owner::Auto);
        let units = split_zh_units(&['ㄇ', 'ㄜ'], &segment, "kka");
        assert_eq!(
            units
                .iter()
                .map(|unit| unit.keys.as_str())
                .collect::<Vec<_>>(),
            ["a", "k"]
        );
    }

    /// 混合片段：部分音節成漢字、部分留注音符號（`20030704` → `ㄉㄢ俺ㄢ˙案`）。
    /// 逐讀音對齊：每個音節的畫面是它自己的顯示符號或一個漢字，按鍵逐音節切。
    #[test]
    fn mixed_han_zhuyin_units_keep_keys_and_reading() {
        let segment = CompSegment::new(0..6, "ㄉㄢ ㄢˇ ㄢ˙ ㄢˋ", 4, Lang::Zh, Owner::Auto)
            .with_keys("20030704");
        let units = split_zh_units(&['ㄉ', 'ㄢ', '俺', 'ㄢ', '˙', '案'], &segment, "20030704");
        let keys: Vec<&str> = units.iter().map(|unit| unit.keys.as_str()).collect();
        let readings: Vec<Option<&str>> =
            units.iter().map(|unit| unit.reading.as_deref()).collect();
        let metas: Vec<DisplayUnitMeta> = units.iter().map(|unit| unit.meta).collect();
        assert_eq!(keys, ["2", "0", "03", "0", "7", "04"]);
        assert_eq!(
            readings,
            [
                Some("ㄉ"),
                Some("ㄢ"),
                Some("ㄢˇ"),
                Some("ㄢ"),
                Some("˙"),
                Some("ㄢˋ")
            ]
        );
        assert_eq!(
            metas,
            [
                DisplayUnitMeta::Zhuyin,
                DisplayUnitMeta::Zhuyin,
                DisplayUnitMeta::Han,
                DisplayUnitMeta::Zhuyin,
                DisplayUnitMeta::Zhuyin,
                DisplayUnitMeta::Han,
            ]
        );
        assert!(units.iter().all(|unit| unit.lang == Lang::Zh));
    }

    #[test]
    fn japanese_sokuon_units_keep_real_keys_real_data() {
        let Some(mut s) = real_ja_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        typed(&mut s, "kka");
        assert_eq!(s.preedit(), "っか");
        assert_eq!(surfaces_of(&s), ["っか"], "促音＋後面的假名是一個 unit");
        assert_eq!(keys_of(&s), ["kka"], "整個音節帶完整羅馬字按鍵");
    }

    /// 促音在混打 lane 也是同一個音節 unit：`kka` → `っか:kka`。
    #[test]
    fn mixed_sokuon_units_use_romaji_units() {
        for (input, surface) in [("kka", "っか"), ("tta", "った"), ("sshi", "っし")] {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            typed(&mut s, input);
            assert_eq!(surfaces_of(&s), [surface], "{input}");
            assert_eq!(keys_of(&s), [input], "{input}");
            assert_invariant(&s, input);
        }
    }

    /// `ko-` 在混打 lane 仍是日文：`こ:ko`、`ー:-`，不因沒有 decoder 退成字面。
    #[test]
    fn mixed_long_vowel_keeps_japanese_provenance() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "ko-");
        assert_eq!(s.preedit(), "こー");
        assert_eq!(surfaces_of(&s), ["こ", "ー"]);
        assert_eq!(keys_of(&s), ["ko", "-"]);
        assert!(s.units().iter().all(|unit| unit.lang == Lang::Ja));
    }

    /// 詞典詞是一個 unit：`今日/きょう` → `今日:kyou`。
    #[test]
    fn japanese_multi_han_word_is_one_unit_real_data() {
        let Some(mut s) = real_ja_session() else {
            ht_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        typed(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.preedit(), "今日");
        assert_eq!(surfaces_of(&s), ["今日"], "詞典詞整段是一個 unit");
        assert_eq!(keys_of(&s), ["kyou"], "keys 是產生整個詞的羅馬字");
    }

    /// `kyou` 沒有詞典詞時是 `きょ`＋`う` 兩個音節 unit；刪掉 `う` 後
    /// 剩下的 `きょ` 仍記 `kyo`。
    #[test]
    fn deleting_kana_unit_keeps_remaining_keys() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "kyou");
        assert_eq!(surfaces_of(&s), ["きょ", "う"]);
        assert_eq!(keys_of(&s), ["kyo", "u"]);
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "きょ");
        assert_eq!(keys_of(&s), ["kyo"]);
        assert_invariant(&s, "刪かな unit");
    }

    /// 一音節多字：`台灣/ㄊㄞˊ` 的 `台`、`灣` 各有自己的 keys。
    #[test]
    fn zh_multi_char_syllable_units_are_addressable() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台灣", "ㄊㄞˊ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        let mut s = Session::new(config);
        typed(&mut s, "w96");
        assert_eq!(s.preedit(), "台灣");
        assert_eq!(surfaces_of(&s), ["台", "灣"]);
        assert!(
            s.units().iter().all(|unit| !unit.keys.is_empty()),
            "每個字元都要有 keys：{:?}",
            keys_of(&s)
        );
        assert_eq!(keys_of(&s), ["w9", "6"], "音節符號由左往右分配");
    }

    /// 壞掉的 segment 只退自己，不動其他 segment 的 provenance。
    #[test]
    fn bad_segment_falls_back_without_touching_neighbors() {
        let good = CompSegment::new(0..1, "我".to_string(), 1, Lang::Zh, Owner::Auto);
        let bad = CompSegment::new(1..3, "今日".to_string(), 9, Lang::Ja, Owner::Auto);
        let good_units = split_segment_units("我", &good, "ji3");
        let bad_units = split_segment_units("今日", &bad, "kyou");
        assert_eq!(good_units[0].keys, "ji3");
        assert_eq!(
            bad_units.iter().map(|unit| unit.meta).collect::<Vec<_>>(),
            [DisplayUnitMeta::Unknown, DisplayUnitMeta::Unknown],
            "對不上的 segment 只失去 provenance"
        );
    }
}
