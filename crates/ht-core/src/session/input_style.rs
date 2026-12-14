//! 輸入風格與鍵位：全形、標點寬度、Shift 組合、選字鍵與閒置按鍵。
//!
//! 對照上游 Go：
//! - `core/session/input_style.go`：風格按鍵（`styleKey`）、全形切換、微軟反引號
//!   前導、Shift＋字母。
//! - `core/session/shift_symbol.go`：Shift＋符號打半形。
//! - `core/session/selection_keys.go`：選字鍵、每頁項數與每排欄數。
//! - `core/session/idle_keys.go`：外殼用的閒置按鍵清單。
//! - `core/session/keypolicy.go`：注音按鍵語意表。
//!
//! 風格規則放在 [`InputStyle`]，由 [`SessionConfig::style`] 帶進工作階段；全形與
//! 反引號前導是工作階段狀態，不是存檔設定。規則版本為 0 代表沿用舊行為，
//! [`Session::style_key`] 完全不介入。

use super::*;
use crate::engine::LanguageEngine;
use crate::inputstyle::Rules;
use crate::zh::keyboard::{Keyboard, LayoutKind};
use crate::zh::syllable::{class_of, Class, TONE1};

/// 美式鍵盤要按 Shift 才打得出的符號。
///
/// 外殼送來的是按鍵實際產生的字元，核心不必另外知道 Shift 有沒有按著。
const SHIFTED_SYMBOLS: &str = "~!@#$%^&*()_+{}|:\"<>?";

/// `SpaceSelects` 舊設定已停用：空白鍵只插入空格，候選改由 ↓ 開啟。
///
/// `InputStyle::preset` 與 `ht-engine` 套用設定時都會呼叫；只記一次 warning。
pub fn warn_space_selects_ignored() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        log::warn!("space_selects 已停用：空白鍵只插入空格，候選改由 ↓ 開啟");
    });
}

/// 一次輸入風格設定的集合。
///
/// 上游把 `inputstyle.Rules` 與幾個舊設定分開放在 `Session` 上；這裡把同一組
/// 東西收成一個值，`Rules::default()`（版本 0）代表完全不改變既有鍵位。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputStyle {
    /// 版本化的輸入風格規則。
    pub rules: Rules,
    /// 候選選字鍵；空字串或不合用的值退回預設的 `1234567890`。
    pub selection_keys: String,
    /// Shift＋符號打半形。
    pub shift_symbol_halfwidth: bool,
    /// 中英混打是否開啟；只影響閒置按鍵與風格判斷。
    pub mixed_input: bool,
    /// Emoji 捷徑；`"equals"` 時等號開表情選單。
    pub emoji_shortcut: String,
    /// 空白鍵是否只插入空白、不開候選（對照 `!SpaceSelects`）。
    pub space_inserts_space: bool,
}

impl InputStyle {
    /// 依 `crate::inputstyle` 的預設代號建立風格。
    ///
    /// 代號不存在時回傳 `None`；不認得的平台沿用 Linux 預設。
    pub fn preset(id: &str) -> Option<Self> {
        let preset = crate::inputstyle::get(id)?;
        if preset.behavior.space_selects {
            warn_space_selects_ignored();
        }
        Some(Self {
            rules: preset.rules,
            selection_keys: preset.behavior.selection_keys,
            shift_symbol_halfwidth: false,
            mixed_input: preset.behavior.mixed_input,
            emoji_shortcut: preset.behavior.emoji_shortcut,
            space_inserts_space: true,
        })
    }

    /// 風格規則是否有作用；版本 0 代表沿用舊行為。
    pub fn active(&self) -> bool {
        self.rules.version != 0
    }
}

/// 注音按鍵語意表的一個動作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// 不處理，交回一般路徑。
    None,
    /// 插入字元。
    Insert,
    /// 轉換成候選（空白）。
    Convert,
    /// 送出組字結果。
    Commit,
    /// 補全。
    Complete,
    /// 取消組字。
    Cancel,
}

/// 注音 profile 的按鍵語意。
///
/// 對照上游 `ZhuyinKeyPolicy.Handle`：只描述語意，實際狀態仍由
/// [`Session::press`] 的既有路徑處理。`Convert`、`NonConvert`、假名與全半形
/// 切換鍵不在本埠的 [`KeyCode`] 內，因此對應的 `ActionNone` 分支不列出。
pub fn zhuyin_key_action(key: &Key, composing: bool, candidates: bool) -> KeyAction {
    match key.code {
        KeyCode::Space => {
            if composing || candidates {
                KeyAction::Convert
            } else {
                KeyAction::Insert
            }
        }
        KeyCode::Enter => {
            if composing || candidates {
                KeyAction::Commit
            } else {
                KeyAction::None
            }
        }
        KeyCode::Tab => {
            if composing || candidates {
                KeyAction::Complete
            } else {
                KeyAction::None
            }
        }
        KeyCode::Escape => {
            if composing || candidates {
                KeyAction::Cancel
            } else {
                KeyAction::None
            }
        }
        KeyCode::Char(ch) if single_printable(ch) => KeyAction::Insert,
        _ => KeyAction::None,
    }
}

/// 一個可列印字元。
fn single_printable(ch: char) -> bool {
    !ch.is_control()
}

/// 全形英數：空白換全形空白，`!`–`~` 移到 U+FF01–FF5E，其餘原樣。
fn full_width_ascii(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch == ' ' {
                '\u{3000}'
            } else if ('!'..='~').contains(&ch) {
                char::from_u32(ch as u32 + 0xFEE0).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect()
}

/// 全形標點的半形版本。
///
/// 全形英數區換回 ASCII，「。」換成 `.`；沒有對應半形 ASCII 的（`『』……——`）
/// 退回鍵帽字元 `key`。
fn halfwidth_punct(punct: &str, key: char) -> String {
    if punct == "。" {
        return ".".to_string();
    }
    let mut chars = punct.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
            return char::from_u32(ch as u32 - 0xFEE0)
                .map(|half| half.to_string())
                .unwrap_or_else(|| key.to_string());
        }
    }
    key.to_string()
}

/// 微軟參考風格直接打半形原字元的鍵。
fn microsoft_raw_punctuation(key: char) -> bool {
    matches!(key, '\\' | '\'' | '"' | '<' | '>' | '?')
}

/// 沒在組字、注音模式時輸入法會處理的可見 ASCII 按鍵（0x21–0x7e，不含空白）。
///
/// 對照上游 `IdleKeys`：注音鍵、標點、反引號符號選單、等號 Emoji 選單，以及
/// 沒開混打時的聲調鍵；中英混打時照混打規則。外殼據此決定哪些鍵要先送核心。
pub fn idle_keys(keyboard: Keyboard, mixed_input: bool, emoji_shortcut: &str) -> String {
    let mixed = mixed_input && keyboard.kind() == LayoutKind::Standard;
    let equals_phonetic = keyboard.symbol('=').is_some();
    let mut out = String::new();
    for code in 0x21u32..=0x7e {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let symbol = keyboard.symbol(ch);
        let punct = keyboard.punct(ch).is_some();
        let keep = ch == '`'
            || punct
            || (ch == '=' && emoji_shortcut == "equals" && !equals_phonetic)
            || mixed
            || symbol.is_some_and(|sym| class_of(sym) != Class::Tone || sym != TONE1);
        if keep {
            out.push(ch);
        }
    }
    out
}

/// 全形（Shift＋空白切的字寬）時輸入法會處理的可見 ASCII 按鍵。
///
/// 對照上游 `FullWidthIdleKeys`：全形時不是注音鍵也不是標點的鍵，以及大寫字母，
/// 都先送核心；注音鍵與標點照半形規則。
pub fn full_width_idle_keys(keyboard: Keyboard, mixed_input: bool, emoji_shortcut: &str) -> String {
    let idle = idle_keys(keyboard, mixed_input, emoji_shortcut);
    let mut out = String::new();
    for code in 0x21u32..=0x7e {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        let phonetic = keyboard.symbol(ch).is_some();
        let punct = keyboard.punct(ch).is_some();
        if ch.is_ascii_uppercase() || (!phonetic && !punct) || idle.contains(ch) {
            out.push(ch);
        }
    }
    out
}

/// 設定「Shift＋符號打半形」開啟時，會改打半形、沒在組字時交還應用程式的按鍵。
///
/// 對照上游 `HalfwidthShiftKeys`：半形就是鍵帽字元的那些；外殼從
/// [`idle_keys`] 拿掉它們，才不會吃掉之後又沒處理。
pub fn halfwidth_shift_keys(keyboard: Keyboard) -> String {
    let mut out = String::new();
    for ch in SHIFTED_SYMBOLS.chars() {
        if let Some(punct) = keyboard.punct(ch) {
            if halfwidth_punct(punct, ch) == ch.to_string() {
                out.push(ch);
            }
        }
    }
    out
}

impl Session {
    /// 沒有組字、候選窗或選單時，Shift＋符號要直接送出的半形字元。
    ///
    /// R24：`"`、`!`、`@` 這類鍵帽本來就是半形符號，閒置時按 Shift 不該
    /// 先進組字區；直接交給應用程式，等同「立即送出一個半形字元」。
    pub(super) fn shift_symbol_direct(key: &Key) -> Option<char> {
        if !key.shift || key.ctrl || key.alt {
            return None;
        }
        let KeyCode::Char(code) = key.code else {
            return None;
        };
        let ch = key.text.unwrap_or(code);
        if ch.is_ascii_alphabetic() || !SHIFTED_SYMBOLS.contains(ch) {
            return None;
        }
        Some(ch)
    }

    /// 目前是否在注音組字中。
    ///
    /// 混打與英文模式的「組字」由各自的路徑判斷，這裡只描述注音狀態。
    pub(super) fn composing(&self) -> bool {
        self.in_zh_lane() && (!self.zh.pending().is_empty() || !self.syllables.is_empty())
    }

    /// 候選一頁幾項。
    ///
    /// 版面由 [`Session::candidate_layout`] 決定：預設十列單欄，按 `←`／`→`
    /// 展開成四欄後一頁容量變成四十項。`InputStyle` 的
    /// `candidate_page_size` 只保留給舊設定檔讀取，不再參與分頁。
    pub fn page_size(&self) -> usize {
        self.candidate_layout().page_size()
    }

    /// 目前候選窗的版面。
    ///
    /// 欄數只有直向單欄與橫向四欄兩種；`candidate_expanded` 是唯一狀態，
    /// 其他語言不再各自決定欄數。
    pub fn candidate_layout(&self) -> crate::candidate_layout::CandidateLayout {
        let columns = if self.candidate_expanded {
            crate::candidate_layout::EXPANDED_COLUMNS
        } else {
            crate::candidate_layout::VERTICAL_COLUMNS
        };
        crate::candidate_layout::CandidateLayout::new(
            crate::candidate_layout::DEFAULT_ROWS,
            columns,
        )
    }

    /// 目前使用的選字鍵。
    ///
    /// 對照上游 `selectionKeys`：每個鍵是不重複的可見 ASCII（不含大寫），
    /// 長度要符合預設十列。舊設定可能是 10 個鍵，第一個字元起取一頁；不合用
    /// 時退回預設的 `1234567890`。橫向四欄只影響顯示容量，不改變按鍵表。
    pub fn selection_keys(&self) -> String {
        let page = crate::output::CANDIDATE_PAGE_SIZE;
        let configured: Vec<char> = self.style.selection_keys.chars().collect();
        let usable_len = configured.len() == page || configured.len() == page + 1;
        if !usable_len {
            return default_selection_keys(page);
        }
        for (index, ch) in configured.iter().enumerate() {
            if *ch <= ' ' || *ch > '~' || ch.is_ascii_uppercase() {
                return default_selection_keys(page);
            }
            if configured[..index].contains(ch) {
                return default_selection_keys(page);
            }
        }
        configured.into_iter().take(page).collect()
    }

    /// 多排候選每排最多幾項。
    ///
    /// 對照上游 `selectionKeyColumns`：`1234qweras` 依鍵盤三排分成 4 欄，其餘
    /// 維持 5 欄。判斷看原始設定字串；`selection_keys()` 會依頁面大小截斷，
    /// 不能拿截斷後的字串比對。
    pub fn selection_key_columns(&self) -> usize {
        if self.style.selection_keys == "1234qweras" {
            4
        } else {
            5
        }
    }

    /// 按鍵選的是這一頁的第幾項（0 起算）；不是選字鍵時回傳 `None`。
    ///
    /// 選字鍵優先；數字 1–0 不論設定都照位置選字，只顯示數字的外殼也能用。
    pub(super) fn selection_index(&self, ch: char) -> Option<usize> {
        if let Some(index) = self.selection_keys().chars().position(|key| key == ch) {
            return Some(index);
        }
        if let Some(digit) = ch.to_digit(10) {
            let index = (digit as usize + 9) % 10;
            if index < self.page_size() {
                return Some(index);
            }
        }
        None
    }

    /// 目前是否為全形。
    pub fn full_width(&self) -> bool {
        self.full_width
    }

    /// 全形英數轉換；依標點風格換引號與括號。
    ///
    /// 對照上游 `fullWidthText`：微軟風格的 `'` 是 `’`；新酷音風格的
    /// `" ' [ ]` 換成 `” ’ 〔 〕`，其餘照全形英數表。
    fn full_width_text(&self, text: &str) -> String {
        if let Some(ch) = text.chars().next() {
            if text.chars().count() == 1 {
                match self.style.rules.punctuation.as_str() {
                    "microsoft" if ch == '\'' => return "’".to_string(),
                    "chewing" => {
                        let mapped = match ch {
                            '"' => Some("”"),
                            '\'' => Some("’"),
                            '[' => Some("〔"),
                            ']' => Some("〕"),
                            _ => None,
                        };
                        if let Some(mapped) = mapped {
                            return mapped.to_string();
                        }
                    }
                    _ => {}
                }
            }
        }
        full_width_ascii(text)
    }

    /// 把字面文字插進目前組字結果；先用掉混打待定英文，維持顯示順序。
    fn insert_style_literal(&mut self, text: &str) {
        // ST-3：非 zh 組字（ja lane）不走 ascii/zh literal 路徑清掉組字，
        // 字面接在尾巴，ja 組字原樣保留。
        if self.in_ja_lane() {
            self.literal_tail.push_str(text);
            return;
        }
        self.ascii.flush();
        self.push_literal(text);
    }

    /// 移除反引號前導留在組字區的標記。
    pub(super) fn clear_prefix_mark(&mut self) {
        if self.literal.ends_with('`') {
            self.literal.pop();
            return;
        }
        let typed = self.ascii.typed().to_string();
        if let Some(stripped) = typed.strip_suffix('`') {
            let stripped = stripped.to_string();
            self.ascii.replay(&stripped, &self.lexicon);
            self.literal_spans.clear();
        }
    }

    /// 前導控制引擎是否要這一鍵。
    ///
    /// 只有反引號或前導序列已經開始時才問；一般 `u`／`b` 仍屬注音／英數，
    /// 不會誤入前導。
    pub(super) fn prefix_engine_claims(&self, key: &Key) -> bool {
        if key.ctrl {
            return false;
        }
        if !self.engines.prefix().is_active() && key.code != KeyCode::Char('`') {
            return false;
        }
        let context = self.input_context();
        self.engines.prefix().interest(key, &context) == Interest::Claim
    }

    /// 把一鍵交給前導引擎；回傳是否已處理。
    ///
    /// `Release` 代表這一鍵不屬於前導（例如 `,`），狀態已清乾淨，呼叫端
    /// 要讓既有標點前導或一般路徑接手。
    pub(super) fn press_prefix_engine(&mut self, key: &Key) -> bool {
        let context = self.input_context();
        let before_raw = self.engines.prefix().raw();
        let mark_len = usize::from(self.prefix_mark_literal);
        let effect = self.engines.prefix_mut().press(key, &context);
        let active_after = self.engines.prefix().is_active();
        let after_raw = self.engines.prefix().raw();
        // 引擎不再持有的顯示字元數；單退一位與整段取消都依前後 raw 的差額
        // 計算，不能拿 effect 的 raw_len 直接扣 mark_len。
        let consumed = |raw: &str, active: bool| {
            let before = before_raw.chars().count().saturating_sub(mark_len);
            let after = if active {
                raw.chars().count().saturating_sub(mark_len)
            } else {
                0
            };
            before.saturating_sub(after)
        };
        let handled = match effect {
            PrefixEffect::Start => {
                self.prefix_mark_literal = false;
                self.start_symbol_prefix();
                true
            }
            PrefixEffect::Display(ch) => {
                self.append_prefix_text(&ch.to_string());
                self.mark_prefix_literal();
                self.rebuild();
                true
            }
            PrefixEffect::Replace { from, to } => {
                debug_assert!(
                    before_raw.ends_with(from),
                    "前導替換要從 {from:?} 開始：{before_raw:?}"
                );
                // 標點只換掉反引號；detached 的反引號已在一般組字，不計入。
                let count = consumed(&after_raw, active_after);
                self.remove_prefix_text(count);
                self.append_prefix_text(&to.to_string());
                true
            }
            PrefixEffect::ReplaceRaw { raw_len, text } => {
                // 完成時替換整段碼位；detached 的反引號已在一般組字，不計入。
                let raw_len = raw_len.saturating_sub(mark_len);
                self.replace_prefix_text(raw_len, &text);
                self.rebuild();
                true
            }
            PrefixEffect::Variants(variants) => {
                let count = consumed(&after_raw, active_after);
                self.remove_prefix_text(count);
                let default = variants.first().copied().unwrap_or("");
                self.open_prefix_variants(default, variants);
                true
            }
            PrefixEffect::Remove { .. } => {
                let count = consumed(&after_raw, active_after);
                self.remove_prefix_text(count);
                self.mark_prefix_literal();
                self.rebuild();
                true
            }
            PrefixEffect::Keep => {
                self.mark_prefix_literal();
                self.rebuild();
                true
            }
            PrefixEffect::Release => false,
        };
        if !active_after {
            self.prefix_mark_literal = false;
        }
        handled
    }

    /// 從組字尾端移除 `count` 個顯示字元。
    fn remove_prefix_text(&mut self, count: usize) {
        if !self.literal_tail.is_empty() {
            let keep = self.literal_tail.chars().count().saturating_sub(count);
            self.literal_tail = self.literal_tail.chars().take(keep).collect();
            return;
        }
        let typed = self.ascii.typed().to_string();
        let keep = typed.chars().count().saturating_sub(count);
        let next: String = typed.chars().take(keep).collect();
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans.clear();
    }

    /// 用 `text` 取代組字尾端 `count` 個顯示字元。
    fn replace_prefix_text(&mut self, count: usize, text: &str) {
        if !self.literal_tail.is_empty() {
            let keep = self.literal_tail.chars().count().saturating_sub(count);
            let mut next: String = self.literal_tail.chars().take(keep).collect();
            next.push_str(text);
            self.literal_tail = next;
            return;
        }
        let typed = self.ascii.typed().to_string();
        let keep = typed.chars().count().saturating_sub(count);
        let mut next: String = typed.chars().take(keep).collect();
        next.push_str(text);
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans.clear();
        // 解出來的 ASCII 字元不能被下一次重建重新解讀成注音或かな。
        self.ascii.force_literal();
    }

    /// 把目前前導原文標成字面，避免 `u`／`b`／十六進位被混打管線重讀成
    /// 注音或羅馬字。
    fn mark_prefix_literal(&mut self) {
        if !self.literal_tail.is_empty() {
            return;
        }
        let raw_len = self.engines.prefix().raw().chars().count();
        if raw_len == 0 {
            return;
        }
        let typed = self.ascii.typed();
        let total = typed.chars().count();
        let start_chars = total.saturating_sub(raw_len);
        let start = typed
            .char_indices()
            .nth(start_chars)
            .map(|(byte, _)| byte)
            .unwrap_or(typed.len());
        let end = typed.len();
        if let Some(last) = self.literal_spans.last_mut() {
            if last.end == start && last.reading.is_none() {
                last.end = end;
                return;
            }
        }
        self.literal_spans.push(LiteralSpan::new(start, end));
    }

    /// 開始反引號前導；中文組字要先交回混打管線，符號才會落在同一條流上。
    pub(super) fn start_symbol_prefix(&mut self) {
        // 已有的字面尾巴要先併回一般組字，前導 raw 才會接在它後面；
        // 直接 seed 到 ascii 會讓反引號跑到 literal_tail 前面（`A` → `` `A ``）。
        if !self.literal_tail.is_empty() {
            self.absorb_literal_tail();
        }
        self.close_candidate_ui();
        self.edit = None;
        if self.in_zh_lane() {
            self.flush_zh_lane_for_mixed();
            self.ascii.seed_literal("`");
            self.cursor_rune = Self::MIXED_CURSOR_END;
            self.rebuild();
        } else if self.in_ja_lane() {
            self.literal_tail.push('`');
        } else {
            self.ascii.seed_literal("`");
            self.cursor_rune = Self::MIXED_CURSOR_END;
            self.rebuild();
        }
    }

    /// 把前導打出的全形字接進按鍵流。
    fn append_prefix_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.literal_tail.is_empty() {
            self.ascii.seed_literal(text);
            self.cursor_rune = Self::MIXED_CURSOR_END;
            self.rebuild();
        } else {
            self.literal_tail.push_str(text);
        }
    }

    /// 前導表的多變體鍵：先插入預設值，再開候選窗列出其他變體。
    ///
    /// 游標停在插入的符號右側；此時方向鍵仍可離開，按 ← 回到符號前再 ↓
    /// 就會重新打開同一組候選。
    fn open_prefix_variants(&mut self, default: &str, variants: &'static [&'static str]) {
        self.append_prefix_text(default);
        let text = self.composed_text();
        let runes = text.chars().count();
        if runes == 0 {
            return;
        }
        self.set_mixed_rune(runes - 1);
        let Some(target) = self.mixed_target_at_cursor() else {
            self.set_mixed_rune(runes);
            return;
        };
        let mut candidates = Vec::new();
        let mut choices = Vec::new();
        // 變體取代的是游標所在的符號 unit；`span`/`start` 用 target 的 unit 範圍。
        let unit_start = self.unit_index_at_rune(target.rune_start);
        let unit_end = self
            .unit_index_at_rune(target.rune_start + target.rune_len)
            .max(unit_start);
        let unit_span = unit_end - unit_start;
        for surface in variants {
            candidates.push(
                Candidate::new(
                    (*surface).to_string(),
                    (*surface).to_string(),
                    0,
                    CandidateSource::Literal,
                )
                // 字面／標點候選歸英數（literal）的學習 namespace。
                .with_span(unit_span)
                .with_start(unit_start)
                .with_language(crate::candidate::LanguageId::En),
            );
            choices.push(Some(CandidateAction {
                insert: (*surface).to_string(),
                leftover: String::new(),
                force_literal: false,
                cursor: ChoiceCursor::AfterInsert,
                syllable_edit: None,
                skip_when_current_literal: true,
                ..CandidateAction::default()
            }));
        }
        self.candidates = candidates;
        self.mixed_choices = choices;
        self.mixed_target = Some(target);
        self.clear_candidate_highlight();
        self.candidate_window = true;
        // 開窗一律從單欄、非選取模式開始。
        self.candidate_expanded = false;
        self.navigating = false;
        // 游標在符號右側。
        self.set_mixed_rune(runes);
    }

    /// 風格要求的立即送出：先清空組字，下一次 [`Session::commit`] 取走。
    pub(super) fn commit_style_text(&mut self, text: String) {
        let text = self.finalize(text);
        self.clear_composition();
        if !text.is_empty() {
            self.stage_pending_commit(text, false);
        }
    }

    /// 全形時的一般字元：不是注音鍵也不是標點的可見 ASCII 換成全形。
    fn full_width_char(&mut self, ch: char) -> bool {
        if !('\u{21}'..='\u{7e}').contains(&ch) {
            return false;
        }
        let keyboard = self.zh.keyboard();
        if keyboard.symbol(ch).is_some() || keyboard.punct(ch).is_some() {
            return false;
        }
        let wide = self.full_width_text(&ch.to_string());
        if self.composing() {
            self.insert_style_literal(&wide);
        } else {
            self.commit_style_text(wide);
        }
        true
    }

    /// Shift＋符號打半形的條件。
    fn halfwidth_shift_active(&self, ch: char) -> bool {
        self.style.shift_symbol_halfwidth
            && !self.full_width
            && SHIFTED_SYMBOLS.contains(ch)
            && !(self.style.rules.punctuation == "microsoft" && microsoft_raw_punctuation(ch))
            && self.zh.keyboard().punct(ch).is_some()
    }

    /// Shift＋空白：依風格切換字寬、翻頁、插入空白或開候選。
    fn style_shift_space(&mut self) {
        match self.style.rules.shift_space.as_str() {
            "fullwidth" => self.full_width = !self.full_width,
            "space" => {
                if self.candidate_window && !self.candidates.is_empty() {
                    let size = self.page_size();
                    let pages = self.candidates.len().div_ceil(size).max(1);
                    let page = self.highlighted / size;
                    self.highlighted = ((page + 1) % pages) * size;
                } else if !self.composing() {
                    self.commit_style_text(" ".to_string());
                } else {
                    self.insert_style_literal(" ");
                }
            }
            "single" if self.composing() => {
                self.candidate_window = true;
                self.clear_candidate_highlight();
            }
            _ => {}
        }
    }

    /// 風格按鍵；回傳是否已處理。
    ///
    /// [`Session::press`] 在一般按鍵路徑之前呼叫。風格版本為 0 時直接回
    /// `false`，一行行為都不改。
    pub(super) fn style_key(&mut self, key: &Key) -> bool {
        if !self.style.active() {
            return false;
        }
        if key.code == KeyCode::Space && key.shift {
            self.style_shift_space();
            return true;
        }
        // 微軟風格的半形原字元在候選窗開啟時交由候選處理。
        if self.candidate_window {
            return false;
        }
        if self.full_width && key.code == KeyCode::Space && self.in_zh_lane() {
            let wide = "\u{3000}".to_string();
            if self.composing() {
                self.insert_style_literal(&wide);
            } else {
                self.commit_style_text(wide);
            }
            return true;
        }
        let ch = match key.code {
            KeyCode::Char(ch) => key.text.unwrap_or(ch),
            _ => return false,
        };
        // 微軟風格：半形原字元。
        if self.style.rules.punctuation == "microsoft" && microsoft_raw_punctuation(ch) {
            if self.full_width {
                let wide = self.full_width_text(&ch.to_string());
                self.insert_style_literal(&wide);
                return true;
            }
            if !self.composing() {
                // 上游把閒置的半形原字元交還應用程式；本埠直接送出同一個字元。
                self.commit_style_text(ch.to_string());
                return true;
            }
            // 未完成的注音被半形原字元取消；已轉換的字保留原本順序。
            if !self.zh.pending().is_empty() {
                self.zh.reset();
                self.zh_pending_keys.clear();
                self.zh_pending_caps.clear();
                if !self.composing() {
                    self.commit_style_text(ch.to_string());
                    return true;
                }
            }
            self.insert_style_literal(&ch.to_string());
            return true;
        }
        // Shift＋符號打半形。
        if self.halfwidth_shift_active(ch) {
            let punct = self.zh.keyboard().punct(ch).unwrap_or("");
            let half = halfwidth_punct(punct, ch);
            if self.composing() {
                self.insert_style_literal(&half);
            } else {
                // 上游把「半形就是鍵帽字元」的鍵交還應用程式；本埠沒有 handled
                // 旗標，改成直接送出同一個字元，效果等於應用程式收到它。
                self.commit_style_text(half);
            }
            return true;
        }
        // Shift＋字母；沒有 Shift 的大寫是舊外殼的 Caps Lock 編碼，已在
        // `Session::press` 當成字面處理，不套 `shift_letter`。帶 `caps` 旗標的
        // 按鍵仍在這條路徑，但最後大小寫由 `caps XOR shift` 決定。
        if key.shift && ch.is_ascii_uppercase() {
            let out_ch = if key.caps {
                ch.to_ascii_lowercase()
            } else {
                ch
            };
            match self.style.rules.shift_letter.as_str() {
                "commit" => {
                    let text = format!("{}{}", self.composed_text(), out_ch);
                    self.commit_style_text(text);
                    return true;
                }
                "lower" => {
                    let mut text = ch.to_ascii_lowercase().to_string();
                    if self.full_width {
                        text = self.full_width_text(&text);
                    }
                    if self.composing() {
                        // 與 inline 一樣接在整段最後，不能插到未完成的注音前面。
                        self.append_shift_literal(&text);
                    } else {
                        self.commit_style_text(text);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if self.full_width && self.full_width_char(ch) {
            return true;
        }
        // 標準與新酷音風格的 `\` 一律打全形。
        if matches!(
            self.style.rules.punctuation.as_str(),
            "standard" | "chewing"
        ) && ch == '\\'
        {
            self.insert_style_literal("＼");
            return true;
        }
        false
    }
}

/// 預設選字鍵的前 `page` 個字元。
fn default_selection_keys(page: usize) -> String {
    "1234567890".chars().take(page).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::LexEntry;
    use crate::zh::keyboard::Keyboard;
    use crate::zh::syllable::parse_reading;

    fn lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading, cost) in [
            ("我", "ㄨㄛˇ", 0),
            ("台", "ㄊㄞˊ", 0),
            ("想", "ㄒㄧㄤˇ", 0),
            ("吃", "ㄔ", 0),
            ("景", "ㄐㄧㄥˇ", 0),
            // 同音詞成本要高於「景」，否則解碼器會用字面順序挑到「井」。
            ("井", "ㄐㄧㄥˇ", 10),
            ("風", "ㄈㄥ", 0),
        ] {
            lex.push(LexEntry::new(surface, reading, cost, 0));
        }
        lex
    }

    fn style_session(id: &str) -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.style = InputStyle::preset(id).expect("預設存在");
        Session::new(config)
    }

    fn plain_session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        Session::new(config)
    }

    /// 反引號後才插入 literal 的前導狀態。
    fn detached_prefix_session() -> Session {
        let mut session = plain_session();
        session.press(Key::char('`', false));
        session.literal("A");
        session
    }

    fn type_syllable(session: &mut Session, reading: &str) {
        let keyboard = Keyboard::standard();
        for syllable in parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節有按鍵");
            for ch in keys.chars() {
                session.press(Key::char(ch, false));
            }
        }
    }

    fn type_keys(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }

    fn enter(session: &mut Session) -> String {
        session.press(Key::new(KeyCode::Enter, None, false));
        session.commit()
    }

    fn many_session(selection_keys: &str) -> Session {
        let mut lex = InMemoryLexicon::new();
        for (index, surface) in "是事市試式世室士視示適勢誓釋".chars().enumerate() {
            lex.push(LexEntry::new(
                surface.to_string(),
                "ㄕˋ",
                index as i32 * 10,
                0,
            ));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.max_candidates = 20;
        config.style = InputStyle {
            selection_keys: selection_keys.to_string(),
            ..InputStyle::default()
        };
        Session::new(config)
    }

    /// 對照 `TestOriginalStylePreservesLegacySequences`：內建風格只處理明確差異，
    /// 一般組字序列與零規則逐鍵相同。
    #[test]
    fn test_original_style_preserves_legacy_sequences() {
        for keys in ["ji3< ", "wu/3", "`=", "ru/3"] {
            let mut styled = style_session(crate::inputstyle::BUILTIN_ID);
            let mut zero = plain_session();
            for ch in keys.chars() {
                let key = Key::char(ch, false);
                let a = styled.press(key);
                let b = zero.press(key);
                assert_eq!(a.preedit, b.preedit, "內建風格在 {ch:?} 改變了組字");
                assert_eq!(
                    a.candidates.len(),
                    b.candidates.len(),
                    "內建風格在 {ch:?} 改變候選"
                );
            }
        }
    }

    /// 全形是工作階段狀態，混合組字中的英數字也吃全形。
    ///
    /// 英文模式已移到外殼；核心只剩混打，因此等價測試改成在組字中打入
    /// 全形英數字，確認它接在同一段組字後面。
    #[test]
    fn test_microsoft_width_is_state_and_includes_english() {
        let mut s = style_session("microsoft");
        s.press(Key::new(KeyCode::Space, None, true));
        assert!(s.full_width(), "Shift＋空白切全形");
        type_syllable(&mut s, "ㄨㄛˇ");
        for (key, want) in [('@', "我＠"), ('#', "我＠＃")] {
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, want, "{key:?}");
        }
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(enter(&mut s), "我＠＃\u{3000}", "全形空白也留在組字裡");
        s.press(Key::new(KeyCode::Space, None, true));
        assert!(!s.full_width(), "再按一次切回半形");
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::new(KeyCode::Space, None, true));
        assert_eq!(snap.preedit, "我", "切字寬不動組字");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我");
    }

    /// 對照 `TestMicrosoftPrefixAndInlineUp`：反引號前導，下一個標點打全形。
    #[test]
    fn test_microsoft_prefix_inserts_fullwidth_punctuation() {
        let mut s = style_session("microsoft");
        let snap = s.press(Key::char('`', false));
        assert_eq!(snap.preedit, "`", "前導本身顯示在組字區");
        let snap = s.press(Key::char(',', false));
        assert_eq!(snap.preedit, "，");
        assert_eq!(enter(&mut s), "，");
    }

    /// 對照 `TestMicrosoftPrefixCancellationPreservesComposition`：Esc 只取消前導，
    /// Enter 保留畫面中的反引號。
    #[test]
    fn test_microsoft_prefix_cancellation_preserves_composition() {
        let mut s = style_session("microsoft");
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::char('`', false));
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "我", "Esc 只取消前導");

        s.press(Key::char('`', false));
        assert_eq!(enter(&mut s), "我`", "Enter 保留反引號");

        // 前導只作用一次：送出行為後 `,` 回到字面標點。
        let snap = s.press(Key::char(',', false));
        assert_eq!(snap.preedit, ",", "前導用完就消失");
    }

    /// 對照 `TestMicrosoftObservedRawAndPrefixPunctuation` 的前導表。
    #[test]
    fn test_microsoft_observed_prefix_punctuation() {
        for (key, prefix) in [
            ('\\', "＼"),
            ('\'', "、"),
            ('"', "＂"),
            ('<', "＜"),
            ('>', "＞"),
            ('?', "？"),
        ] {
            let mut s = style_session("microsoft");
            s.press(Key::char('`', false));
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, prefix, "{key:?} 的前導");
        }
    }

    /// 微軟與標準風格共用同一組前導表；style 只影響前導以外的按鍵。
    ///
    /// 這裡逐鍵比對 preedit、游標、候選窗狀態與候選字面，任何一張表分岔都會
    /// 讓其中一個 style 的結果不同。
    #[test]
    fn test_prefix_tables_are_equivalent_across_styles() {
        let cases = [
            ",", ".", "'", "\"", "<", ">", "?", "\\", ";", ":", "!", "(", ")", "/", "=", "~", "@",
            "#", "$", "%", "^", "&", "*", "_", "{", "}", "|", "+", "0", "1", "5", "[", "]", "-",
            "`", "q", "u4e00 ", "ba440 ",
        ];
        for text in cases {
            let mut keys = vec![Key::char('`', false)];
            keys.extend(text.chars().map(|ch| Key::char(ch, false)));
            let mut microsoft = style_session("microsoft");
            let mut standard = style_session("mcbopomofo");
            for key in keys {
                let last_microsoft = microsoft.press(key);
                let last_standard = standard.press(key);
                assert_eq!(
                    last_microsoft.preedit, last_standard.preedit,
                    "`{text} 的組字不一致"
                );
                assert_eq!(
                    last_microsoft.cursor_rune, last_standard.cursor_rune,
                    "`{text} 的游標不一致"
                );
                assert_eq!(
                    last_microsoft.navigating, last_standard.navigating,
                    "`{text} 的候選窗狀態不一致"
                );
                let microsoft_surfaces: Vec<&str> = last_microsoft
                    .candidates
                    .iter()
                    .map(|candidate| candidate.surface.as_str())
                    .collect();
                let standard_surfaces: Vec<&str> = last_standard
                    .candidates
                    .iter()
                    .map(|candidate| candidate.surface.as_str())
                    .collect();
                assert_eq!(
                    microsoft_surfaces, standard_surfaces,
                    "`{text} 的候選字面不一致"
                );
            }
        }
    }

    /// 反引號後接數字、字母與標點：數字查前導表，字母照字面留下，
    /// 標點查前導表。微軟與標準風格都要一致。
    #[test]
    fn test_backtick_followed_by_digit_letter_and_punctuation() {
        for preset in ["microsoft", "mcbopomofo"] {
            let mut s = style_session(preset);
            s.press(Key::char('`', false));
            let snap = s.press(Key::char('7', false));
            assert_eq!(snap.preedit, "７", "{preset} `7");

            let mut s = style_session(preset);
            s.press(Key::char('`', false));
            let snap = s.press(Key::char('q', false));
            assert_eq!(snap.preedit, "`q", "{preset} `q 要留下反引號");

            let mut s = style_session(preset);
            s.press(Key::char('`', false));
            let snap = s.press(Key::char(';', false));
            assert_eq!(snap.preedit, "；", "{preset} `;");
        }
    }

    /// Shift 符號在前導中走前導表，不受半形 Shift 規則影響。
    #[test]
    fn test_backtick_shift_symbols_use_the_prefix_table() {
        for preset in ["microsoft", "mcbopomofo"] {
            for (key, want) in [
                ('!', "！"),
                ('<', "＜"),
                ('>', "＞"),
                ('?', "？"),
                ('"', "＂"),
                ('~', "～"),
            ] {
                let mut s = style_session(preset);
                s.press(Key::char('`', false));
                let snap = s.press(Key::char(key, true));
                assert_eq!(snap.preedit, want, "{preset} `{key}（Shift）");
            }
        }
    }

    /// 反引號一律由 `PrefixEngine` 先接走；`Session` 後段的
    /// `else if key.code == Char('`')` 因此永遠到不了（本次重構刪除）。
    #[test]
    fn test_backtick_is_always_taken_by_the_prefix_engine() {
        for preset in ["microsoft", "mcbopomofo"] {
            let mut s = style_session(preset);
            let key = Key::char('`', false);
            assert!(s.prefix_engine_claims(&key), "{preset} 引擎要 Claim 反引號");
            assert!(s.press_prefix_engine(&key), "{preset} 引擎直接處理反引號");
            assert!(
                s.engines.prefix().is_active(),
                "{preset} 反引號後引擎要在前導狀態"
            );

            // 前導中的第二個反引號仍由引擎處理成 ‵；Session 的啟動分支
            // 不會被求值。
            assert!(s.prefix_engine_claims(&key));
            let snap = s.press(key);
            assert_eq!(snap.preedit, "‵", "{preset} 雙反引號");
        }
    }

    /// 對照 `TestMicrosoftRawPunctuationInComposition`：半形原字元取消未完成的
    /// 注音；已完成的字照舊留在組字區。
    #[test]
    fn test_microsoft_raw_punctuation_in_composition() {
        for raw in ['\\', '\'', '<'] {
            let mut s = style_session("microsoft");
            type_keys(&mut s, "su");
            let snap = s.press(Key::char(raw, false));
            assert_eq!(snap.preedit, "", "未完成注音被 {raw:?} 取消");
            assert_eq!(s.commit(), raw.to_string(), "取消後直接送出 {raw:?}");

            type_syllable(&mut s, "ㄨㄛˇ");
            let snap = s.press(Key::char(raw, false));
            assert_eq!(snap.preedit, format!("我{raw}"), "完成的字留在組字區");
            let snap = s.press(Key::new(KeyCode::Escape, None, false));
            assert_eq!(snap.preedit, "", "Esc 清掉組字");
        }
    }

    /// Shift＋字母依 `shift_letter` 設定分流：`commit` 立即送出、`lower` 打
    /// 小寫字面、`inline` 打大寫字面。新字面路徑不得蓋掉既有設定。
    #[test]
    fn test_shift_letter_modes_on_composing_shift_a() {
        for (mode, preedit, committed) in [
            ("inline", "我A", "我A"),
            ("lower", "我a", "我a"),
            ("commit", "", "我A"),
        ] {
            // 兩種外殼編碼：text 已是大寫，或內建風格的小寫 text＋Shift。
            for text in ['A', 'a'] {
                let mut config = SessionConfig::new(Mode::Mixed);
                config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
                let mut style =
                    InputStyle::preset(crate::inputstyle::BUILTIN_ID).expect("預設存在");
                style.rules.shift_letter = mode.to_string();
                config.style = style;
                let mut s = Session::new(config);
                type_syllable(&mut s, "ㄨㄛˇ");

                let snap = s.press(Key::new(KeyCode::Char('a'), Some(text), true));
                assert_eq!(snap.preedit, preedit, "shift_letter={mode} text={text:?}");
                assert_eq!(
                    snap.cursor_rune,
                    snap.preedit.chars().count(),
                    "shift_letter={mode} text={text:?}：游標要跟 preedit 一致"
                );
                if preedit.is_empty() {
                    assert_eq!(s.commit(), committed, "shift_letter={mode} text={text:?}");
                } else {
                    s.press(Key::new(KeyCode::Enter, None, false));
                    assert_eq!(s.commit(), committed, "shift_letter={mode} text={text:?}");
                }
            }
        }
    }

    /// `w96j0` 留下未完成的 `ㄨㄢ`，Shift+A 在三種 `shift_letter` 模式與兩種
    /// 外殼編碼下都要一致：inline／lower 接在組字後面，commit 立即送出。
    #[test]
    fn test_shift_letter_matrix_on_w96j0_shift_a() {
        // 兩種外殼編碼：text 已是大寫，或內建風格的小寫鍵碼加 Shift。
        let encodings = [
            ("text=A", Key::new(KeyCode::Char('A'), Some('A'), true)),
            (
                "text=a+shift",
                Key::new(KeyCode::Char('a'), Some('a'), true),
            ),
        ];
        for (mode, preedit, committed) in [
            ("inline", "台ㄨㄢA", "台ㄨㄢA"),
            ("lower", "台ㄨㄢa", "台ㄨㄢa"),
            ("commit", "", "台ㄨㄢA"),
        ] {
            for (encoding, key) in encodings {
                let mut config = SessionConfig::new(Mode::Mixed);
                config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
                let mut style =
                    InputStyle::preset(crate::inputstyle::BUILTIN_ID).expect("預設存在");
                style.rules.shift_letter = mode.to_string();
                config.style = style;
                let mut s = Session::new(config);
                type_keys(&mut s, "w96j0");

                let snap = s.press(key);
                assert_eq!(snap.preedit, preedit, "shift_letter={mode} {encoding}");
                assert_eq!(
                    snap.cursor_rune,
                    snap.preedit.chars().count(),
                    "shift_letter={mode} {encoding}：游標要跟 preedit 一致"
                );
                if preedit.is_empty() {
                    assert_eq!(s.commit(), committed, "shift_letter={mode} {encoding}");
                } else {
                    s.press(Key::new(KeyCode::Enter, None, false));
                    assert_eq!(s.commit(), committed, "shift_letter={mode} {encoding}");
                }
            }
        }
    }

    /// 對照 `TestStyleLiteralPreservesMixedRunAndShiftCommit` 的 Shift 送出。
    #[test]
    fn test_shift_letter_commit_appends_to_composition() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.style = InputStyle::preset("mcbopomofo").expect("預設存在");
        let mut s = Session::new(config);
        type_keys(&mut s, "hello");
        assert_eq!(s.snapshot().preedit, "hello", "混打的待定英文");
        let snap = s.press(Key::char('A', true));
        assert_eq!(snap.preedit, "", "送出後不留組字");
        assert_eq!(s.commit(), "helloA");
    }

    /// `shift_letter` 只管 Shift＋字母；Caps Lock 的大寫一律字面，不轉小寫。
    #[test]
    fn test_caps_uppercase_ignores_shift_letter() {
        let style = || {
            let mut style = InputStyle::preset("mcbopomofo").expect("預設存在");
            style.rules.shift_letter = "lower".to_string();
            style
        };
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.style = style();
        let mut caps = Session::new(config);
        type_syllable(&mut caps, "ㄨㄛˇ");
        let snap = caps.press(Key::char('A', false));
        assert_eq!(snap.preedit, "我A", "Caps Lock 不套 shift_letter=lower");

        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.style = style();
        let mut shift = Session::new(config);
        type_syllable(&mut shift, "ㄨㄛˇ");
        let snap = shift.press(Key::char('A', true));
        assert_eq!(snap.preedit, "我a", "Shift＋字母仍照 shift_letter=lower");
    }

    /// Caps Lock 的大寫接在未完成的注音後面（`w96j0` + `A` → `台ㄨㄢA`），
    /// 不進注音狀態機，也不套 `shift_letter=lower`。
    #[test]
    fn test_caps_uppercase_after_pending_zhuyin_keeps_literal() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        let mut style = InputStyle::preset(crate::inputstyle::BUILTIN_ID).expect("預設存在");
        style.rules.shift_letter = "lower".to_string();
        config.style = style;
        let mut s = Session::new(config);
        type_keys(&mut s, "w96j0");

        let snap = s.press(Key::char('A', false));
        assert_eq!(
            snap.preedit, "台ㄨㄢA",
            "Caps Lock 大寫要接在未完成的注音後面"
        );
        // 游標要在字面之後：Backspace 刪掉 A，再打一次才會回到原位。
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "台ㄨㄢ", "Backspace 要刪掉尾端字面 A");
        let snap = s.press(Key::char('A', false));
        assert_eq!(snap.preedit, "台ㄨㄢA", "字面 A 接回注音尾巴");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台ㄨㄢA");
    }

    /// 對照 `TestMcBopomofoCycleAndShiftSpace` 的空白與全形標點。
    #[test]
    fn test_mcbopomofo_space_and_backslash() {
        let mut s = style_session("mcbopomofo");
        type_syllable(&mut s, "ㄐㄧㄥˇ");
        let snap = s.press(Key::new(KeyCode::Space, None, true));
        assert_eq!(snap.preedit, "景 ");
        assert!(!s.full_width(), "mcbopomofo 的 Shift＋空白不切字寬");

        let snap = s.press(Key::char('\\', false));
        assert_eq!(snap.preedit, "景 ＼");
        assert_eq!(enter(&mut s), "景 ＼");
    }

    /// 對照 `TestChewingWidthAndHorizontalNavigation` 的全形表。
    ///
    /// 英文模式已移除；等價測試在混合組字中打同一個鍵，確認新酷音的全形
    /// 對照表仍套用到字面。
    #[test]
    fn test_chewing_english_width_table() {
        let mut s = style_session("chewing");
        s.press(Key::new(KeyCode::Space, None, true));
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::char('@', false));
        assert_eq!(snap.preedit, "我＠", "新酷音的全形表");
        assert_eq!(enter(&mut s), "我＠");
    }

    /// 一般標點與 Shift 符號照字面；「Shift 符號打半形」不再改變結果。
    #[test]
    fn test_shift_symbol_halfwidth_off_keeps_fullwidth() {
        let mut s = plain_session();
        let snap = s.press(Key::char('<', false));
        assert_eq!(snap.preedit, "<");
    }

    /// 對照 `TestShiftSymbolHalfwidthTypesTheKey`：開啟後 Shift 符號打半形，
    /// 組字中插在目前結果後面。
    #[test]
    fn test_shift_symbol_halfwidth_types_the_key() {
        for (key, half) in [
            ('<', ","),
            ('>', "."),
            ('?', "?"),
            (':', ":"),
            ('"', ";"),
            ('!', "!"),
            ('~', "~"),
            ('{', "{"),
            ('}', "}"),
            ('(', "("),
            (')', ")"),
            ('&', "&"),
            ('^', "^"),
            ('_', "_"),
        ] {
            let mut s = style_session(crate::inputstyle::BUILTIN_ID);
            s.style.shift_symbol_halfwidth = true;
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, "", "沒在組字時 {key:?} 直接送出");
            assert_eq!(s.commit(), half, "沒在組字時 {key:?}");

            type_syllable(&mut s, "ㄨㄛˇ");
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, format!("我{half}"), "組字中 {key:?}");
            type_syllable(&mut s, "ㄒㄧㄤˇ");
            assert_eq!(enter(&mut s), format!("我{half}想"), "{key:?} 之後繼續打字");
        }
    }

    /// 未按 Shift 的 `[ ] ' \` 也照字面；全形改由反引號前導打。
    #[test]
    fn test_shift_symbol_halfwidth_unshifted_keys_stay_fullwidth() {
        for key in ['[', ']', '\'', '\\'] {
            let mut s = style_session(crate::inputstyle::BUILTIN_ID);
            s.style.shift_symbol_halfwidth = true;
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, key.to_string(), "{key:?} 照字面");
        }
    }

    /// 微軟風格的半形原字元鍵不受「Shift 符號打半形」影響。
    #[test]
    fn test_shift_symbol_halfwidth_keeps_microsoft_raw_keys() {
        for key in ['<', '>', '"', '?', '\\', '\''] {
            let mut off = style_session("microsoft");
            let mut on = style_session("microsoft");
            on.style.shift_symbol_halfwidth = true;
            for s in [&mut off, &mut on] {
                type_syllable(s, "ㄨㄛˇ");
                s.press(Key::char(key, false));
            }
            assert_eq!(off.snapshot().preedit, on.snapshot().preedit, "{key:?}");
        }
    }

    /// 對照 `TestShiftSymbolHalfwidthIdleKeysMatchSession` 的靜態清單部分。
    #[test]
    fn test_halfwidth_shift_keys_lists_keys_that_are_already_halfwidth() {
        let listed = halfwidth_shift_keys(Keyboard::standard());
        for key in SHIFTED_SYMBOLS.chars() {
            let half = Keyboard::standard()
                .punct(key)
                .map(|punct| halfwidth_punct(punct, key));
            assert_eq!(
                listed.contains(key),
                half.as_deref() == Some(key.to_string().as_str()),
                "{key:?} 的清單判斷"
            );
        }
        assert!(
            !listed.contains(
                ['[', ']', '\'', ',', '.', ';', '\\', '@', '#', '<', '>', '"'].as_slice()
            ),
            "未按 Shift 或本來就半形的鍵不算：{listed:?}"
        );
    }

    /// 對照 `TestSelectionKeysDefaultLabelsDigits`：不合用的設定退回 1–9。
    #[test]
    fn test_selection_keys_default_to_digits() {
        for keys in [
            "",
            "1234567890",
            "abc",
            "1234qwera",
            "1123qweras",
            "1234QWERAS",
            "ㄅ234qweras",
        ] {
            let mut s = many_session(keys);
            type_syllable(&mut s, "ㄕˋ");
            s.press(Key::new(KeyCode::Down, None, false));
            let candidates = s.candidates().to_vec();
            s.press(Key::char('9', false));
            assert_eq!(
                s.commit(),
                candidates[8].surface,
                "SelectionKeys={keys:?} 的 9"
            );
        }
    }

    /// 對照 `TestSelectionKeysLettersSelectByPosition`：字母按位置選字。
    ///
    /// 頁面固定 9 項，10 鍵設定只取前 9 個；第 10 個鍵不再選字。
    #[test]
    fn test_selection_keys_letters_select_by_position() {
        for (keys, pressed, index) in [
            ("1234qweras", 'q', 4),
            ("1234qweras", 'w', 5),
            ("1234qweras", '1', 0),
            ("asdfghjkl;", 'a', 0),
            ("asdfghjkl;", 'l', 8),
            ("1234qweras", '5', 4),
            ("1234567890", '9', 8),
            ("asdfghjkl;", '1', 0),
        ] {
            let mut s = many_session(keys);
            type_syllable(&mut s, "ㄕˋ");
            s.press(Key::new(KeyCode::Down, None, false));
            let candidates = s.candidates().to_vec();
            s.press(Key::char(pressed, false));
            assert_eq!(
                s.commit(),
                candidates[index].surface,
                "{keys} 按 {pressed:?} 選第 {} 項",
                index + 1
            );
        }
    }

    /// 對照 `TestSelectionKeysOnlyApplyWhileCandidatesOpen`：候選沒開時字母是注音鍵。
    #[test]
    fn test_selection_keys_only_apply_while_candidates_open() {
        let mut s = many_session("asdfghjkl;");
        let snap = s.press(Key::char('a', false));
        assert_eq!(snap.preedit, "ㄇ");
        let snap = s.press(Key::char(';', false));
        assert_eq!(snap.preedit, "ㄇㄤ");
    }

    /// 對照 `TestSelectionKeysInEmojiPalette`：選單也用同一組選字鍵。
    #[test]
    fn test_selection_keys_in_emoji_palette() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.style = InputStyle {
            selection_keys: "1234qweras".to_string(),
            ..InputStyle::default()
        };
        let mut s = Session::new(config);
        let snap = s.open_emoji("emoji");
        let want = snap.candidates[4].surface.clone();
        s.press(Key::char('q', false));
        assert_eq!(s.commit(), want);
    }

    /// 頁面大小固定 10，與風格設定無關；`page(1)` 跳到第 10 項。
    #[test]
    fn test_candidate_page_size_can_be_ten() {
        let mut s = many_session("");
        assert_eq!(s.page_size(), 10, "預設風格也是 10");
        s.style = InputStyle::preset("mcbopomofo").expect("預設存在");
        assert_eq!(s.page_size(), 10, "風格設定不再改變頁面大小");
        type_syllable(&mut s, "ㄕˋ");
        s.page(1);
        assert_eq!(s.highlighted(), 10);
    }

    /// 選字鍵每排欄數。
    #[test]
    fn test_selection_key_columns() {
        let mut s = many_session("1234qweras");
        assert_eq!(s.selection_key_columns(), 4);
        s.style.selection_keys = "1234567890".to_string();
        assert_eq!(s.selection_key_columns(), 5);
    }

    /// 十列頁面上 `0` 是第 10 項的選字鍵。
    #[test]
    fn test_page_size_ten_digit_zero_selects_tenth() {
        let mut s = many_session("");
        s.style = InputStyle::preset("mcbopomofo").expect("預設存在");
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        let want = s.candidates()[9].surface.clone();
        s.press(Key::char('0', false));
        assert_eq!(s.commit(), want, "0 選第 10 項");
    }

    /// 閒置按鍵：注音鍵、標點與反引號都在清單內；@ 不在。
    #[test]
    fn test_idle_keys_lists_phonetic_and_punctuation() {
        let idle = idle_keys(Keyboard::standard(), false, "equals");
        for key in ['1', 'a', ' ', '<', '`', '=', '3'] {
            if key == ' ' {
                assert!(!idle.contains(key), "空白不在清單");
                continue;
            }
            assert!(idle.contains(key), "{key:?} 應在閒置清單");
        }
        assert!(!idle.contains('@'), "@ 交還應用程式");
        assert!(!idle.contains('A'), "Shift＋字母交還應用程式");
    }

    /// 全形閒置按鍵多收不是注音鍵也不是標點的字元與大寫字母。
    #[test]
    fn test_full_width_idle_keys_adds_plain_ascii() {
        let keyboard = Keyboard::standard();
        let idle = idle_keys(keyboard, false, "equals");
        let wide = full_width_idle_keys(keyboard, false, "equals");
        for key in ['@', '#', 'A', '1', '`'] {
            assert!(wide.contains(key), "{key:?} 全形時先送核心");
        }
        for key in idle.chars() {
            assert!(wide.contains(key), "{key:?} 半形清單是子集");
        }
        assert!(!wide.contains(' '), "空白不在清單");
    }

    /// 混打開啟時標準排列的可見 ASCII 全都在閒置清單。
    #[test]
    fn test_idle_keys_mixed_includes_every_visible_ascii() {
        let idle = idle_keys(Keyboard::standard(), true, "off");
        for code in 0x21u32..=0x7e {
            let ch = char::from_u32(code).expect("ASCII");
            assert!(idle.contains(ch), "混打時 {ch:?} 應由核心處理");
        }
        let without_equals = idle_keys(Keyboard::standard(), false, "off");
        assert!(!without_equals.contains('='), "關掉捷徑時 = 交還應用程式");
    }

    /// 對照 `ZhuyinKeyPolicy.Handle` 的語意表。
    #[test]
    fn test_zhuyin_key_policy() {
        let space = Key::new(KeyCode::Space, None, false);
        assert_eq!(zhuyin_key_action(&space, false, false), KeyAction::Insert);
        assert_eq!(zhuyin_key_action(&space, true, false), KeyAction::Convert);
        assert_eq!(zhuyin_key_action(&space, false, true), KeyAction::Convert);

        let enter = Key::new(KeyCode::Enter, None, false);
        assert_eq!(zhuyin_key_action(&enter, false, false), KeyAction::None);
        assert_eq!(zhuyin_key_action(&enter, true, false), KeyAction::Commit);

        let tab = Key::new(KeyCode::Tab, None, false);
        assert_eq!(zhuyin_key_action(&tab, true, false), KeyAction::Complete);

        let escape = Key::new(KeyCode::Escape, None, false);
        assert_eq!(zhuyin_key_action(&escape, false, true), KeyAction::Cancel);

        let letter = Key::char('a', false);
        assert_eq!(zhuyin_key_action(&letter, true, false), KeyAction::Insert);

        let backspace = Key::new(KeyCode::Backspace, None, false);
        assert_eq!(zhuyin_key_action(&backspace, true, false), KeyAction::None);
    }

    /// 全形英數對照表。
    #[test]
    fn test_full_width_ascii_table() {
        assert_eq!(full_width_ascii("a1 "), "ａ１\u{3000}");
        assert_eq!(full_width_ascii("中"), "中");
    }

    /// 半形標點對照表。
    #[test]
    fn test_halfwidth_punct_table() {
        assert_eq!(halfwidth_punct("，", '<'), ",");
        assert_eq!(halfwidth_punct("。", '>'), ".");
        assert_eq!(halfwidth_punct("？", '?'), "?");
        assert_eq!(halfwidth_punct("『", '{'), "{");
        assert_eq!(halfwidth_punct("……", '^'), "^");
    }

    /// 一般標點與 Shift 符號照字面插入，不轉全形、不開選單。
    #[test]
    fn test_mixed_punctuation_is_literal() {
        for key in ",.';/\\\"!?:()[]{}<>=~".chars() {
            let mut s = plain_session();
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, key.to_string(), "{key:?} 照字面");
            assert!(!snap.navigating, "{key:?} 不開候選");
        }
        for key in "~!@#$%^&*()_+{}|:\"<>?".chars() {
            let mut s = plain_session();
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, key.to_string(), "Shift 符號 {key:?}");
        }
    }

    /// 反引號前導的完整單一表。
    #[test]
    fn test_backtick_prefix_single_table() {
        for (key, want) in [
            (',', "，"),
            ('.', "。"),
            ('\'', "、"),
            (';', "；"),
            (':', "："),
            ('?', "？"),
            ('!', "！"),
            ('(', "（"),
            (')', "）"),
            ('/', "／"),
            ('\\', "＼"),
            ('=', "＝"),
            ('~', "～"),
            ('"', "＂"),
            ('@', "＠"),
            ('#', "＃"),
            ('$', "＄"),
            ('%', "％"),
            ('^', "︿"),
            ('&', "＆"),
            ('*', "＊"),
            ('_', "＿"),
            ('{', "｛"),
            ('}', "｝"),
            ('|', "｜"),
            ('+', "＋"),
            ('0', "０"),
            ('5', "５"),
        ] {
            let mut s = plain_session();
            s.press(Key::char('`', false));
            let snap = s.press(Key::char(key, false));
            assert_eq!(snap.preedit, want, "`{key}");
        }
    }

    /// 多變體鍵先插入預設值，游標停在符號右側；候選窗列出其他變體。
    #[test]
    fn test_backtick_prefix_multivariant_default_and_switch() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('[', false));
        assert_eq!(snap.preedit, "［", "先插入預設值");
        assert_eq!(snap.cursor_rune, 1, "游標在符號右側");
        assert!(!snap.navigating, "先顯示候選，不強制進入選取模式");
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(
            surfaces,
            ["［", "「", "『", "【", "〔", "︹", "︻", "﹁", "﹃", "﹝"],
            "[ 的變體要完整對齊微軟注音"
        );

        // ← 回到符號前，再按兩下 ↓ 選第二個變體。
        let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(left.cursor_rune, 0);
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "「", "↓ 換到下一個變體再 Enter");
        assert!(!snap.navigating);
    }

    /// `]` 的變體清單也完整對齊微軟注音。
    #[test]
    fn test_backtick_prefix_variants_for_right_bracket() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        let snap = s.press(Key::char(']', false));
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(
            surfaces,
            ["］", "」", "』", "】", "〕", "︺", "︼", "﹂", "﹄", "﹞"]
        );
    }

    /// 選過第二個變體後，游標回去再 ↓ 仍能重新打開整組候選。
    #[test]
    fn test_backtick_prefix_reopens_variants_after_switch() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char('[', false));
        // 選「」：← 回到符號前，↓ 開窗，再一次 ↓ 到第二項。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "「");
        assert_eq!(snap.cursor_rune, 1, "選完游標在符號右側");

        // ← 回去再 ↓：整組 `[` 變體都要重新出現，目前變體排最前面。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(
            surfaces,
            ["「", "［", "『", "【", "〔", "︹", "︻", "﹁", "﹃", "﹝"],
            "重開時目前變體排最前面，其餘照原順序"
        );
    }

    /// 連按兩下反引號是 ‵。
    #[test]
    fn test_double_backtick_is_reversed_prime() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('`', false));
        assert_eq!(snap.preedit, "‵");
    }

    /// 非表內鍵：反引號照字面留下，按鍵照常處理。
    #[test]
    fn test_backtick_prefix_non_table_falls_through() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('q', false));
        assert_eq!(snap.preedit, "`q", "反引號與按鍵都留在字面");
    }

    /// 連續兩段前導符號：組字與提交都要保留兩段。
    #[test]
    fn test_two_prefix_symbols_commit_both() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('[', false));
        assert_eq!(snap.preedit, "；［");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "", "變體窗只是列著現值，Enter 要直接送出");
        assert_eq!(s.commit(), "；［");
    }

    /// 前導變體窗選了不同字時仍是兩段式：第一次套用、第二次送出。
    #[test]
    fn test_enter_still_two_stage_when_selecting_variant() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char('[', false));
        // 往下移到「「」；高亮項不再是目前字面，所以 Enter 要先套用。
        s.press(Key::new(KeyCode::Down, None, false));
        let first = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(first.preedit, "「", "第一次 Enter 只套用變體");
        assert!(s.pending_commit.is_none(), "第一次 Enter 不送出");

        let second = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(second.preedit, "", "第二次 Enter 才清空組字");
        assert_eq!(s.commit(), "「");
    }

    /// 連續三段前導符號；包含多變體鍵。
    #[test]
    fn test_three_prefix_symbols_commit_all() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        s.press(Key::char('`', false));
        s.press(Key::char('[', false));
        s.press(Key::char('`', false));
        let snap = s.press(Key::char(']', false));
        assert_eq!(snap.preedit, "；［］");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "", "三段字面也要一次送出");
        assert_eq!(s.commit(), "；［］");
    }

    /// 注音音節之後的連續前導符號：套用變體時不能蓋掉整段字面。
    #[test]
    fn test_prefix_symbol_then_zh_syllable() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.preedit(), "；我", "前導符號與注音字都在");
        // 注音片段會切開字面；再累積兩段前導符號，才會落進同一個字面 run。
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('[', false));
        assert_eq!(snap.preedit, "；我；［", "注音字與兩段前導符號都在");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "；我；「", "只把游標所在的符號換成變體");
        assert_eq!(s.commit(), "；我；「");
    }

    /// 英文之後的連續前導符號：套用變體時不能蓋掉整段字面。
    #[test]
    fn test_prefix_symbol_then_english() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        type_keys(&mut s, "hello");
        assert_eq!(s.preedit(), "；hello", "前導符號與英文都在");
        // 英文片段會切開字面；再累積兩段前導符號，才會落進同一個字面 run。
        s.press(Key::char('`', false));
        s.press(Key::char(';', false));
        s.press(Key::char('`', false));
        let snap = s.press(Key::char('[', false));
        assert_eq!(snap.preedit, "；hello；［", "英文與兩段前導符號都在");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "；hello；「", "只把游標所在的符號換成變體");
        assert_eq!(s.commit(), "；hello；「");
    }

    /// Esc 取消前導，不留字。
    #[test]
    fn test_backtick_prefix_escape_cancels() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(snap.preedit, "");
    }

    /// `u` 前導：Unicode 碼位在空白後才插入一個字。
    #[test]
    fn test_prefix_u_inserts_unicode_scalar() {
        let mut s = plain_session();
        type_keys(&mut s, "`u4e00 ");
        assert_eq!(s.preedit(), "一", "空白完成後才插入");
        assert_eq!(enter(&mut s), "一");

        let mut s = plain_session();
        type_keys(&mut s, "`u4E2D ");
        assert_eq!(s.preedit(), "中", "大小寫 hex 都可");

        let mut s = plain_session();
        type_keys(&mut s, "`u1f600 ");
        assert_eq!(s.preedit(), "😀", "BMP 以外的 scalar 也可");
    }

    /// `b` 前導：Big5 碼位走共用的跨平台查表。
    #[test]
    fn test_prefix_b_inserts_big5_char() {
        let mut s = plain_session();
        type_keys(&mut s, "`ba440 ");
        assert_eq!(s.preedit(), "一");
        assert_eq!(enter(&mut s), "一");

        let mut s = plain_session();
        type_keys(&mut s, "`ba4a4 ");
        assert_eq!(s.preedit(), "中");

        let mut s = plain_session();
        type_keys(&mut s, "`ba441 ");
        assert_eq!(s.preedit(), "乙");
    }

    /// 錯誤碼位不插入，反引號與鍵照字面留下，之後仍能繼續打字。
    #[test]
    fn test_prefix_invalid_code_keeps_raw_literal() {
        for (input, raw) in [
            ("`uzzzz ", "`uzzzz"),
            ("`u110000 ", "`u110000"),
            ("`bd800 ", "`bd800"),
            ("`bzzzz ", "`bzzzz"),
            ("`b123 ", "`b123"),
        ] {
            let mut s = plain_session();
            type_keys(&mut s, input);
            assert_eq!(s.preedit(), raw, "{input:?} 應回到字面");
            type_keys(&mut s, "x");
            assert!(
                s.preedit().starts_with(raw),
                "{input:?} 出錯後不可卡住：{:?}",
                s.preedit()
            );
        }
    }

    /// Esc 取消整個前導，不留反引號或碼位。
    #[test]
    fn test_prefix_code_escape_cancels() {
        let mut s = plain_session();
        type_keys(&mut s, "`u4e0");
        s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(s.preedit(), "");
    }

    /// Backspace 先退碼位字元；退完再退就取消前導。
    #[test]
    fn test_prefix_code_backspace_edits_digits() {
        let mut s = plain_session();
        type_keys(&mut s, "`u4e00");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`u4e0");
        type_keys(&mut s, "0 ");
        assert_eq!(s.preedit(), "一", "補回碼位後空白仍可完成");

        let mut s = plain_session();
        type_keys(&mut s, "`u4e");
        s.press(Key::new(KeyCode::Backspace, None, false));
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`u", "碼位退完只剩前導");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "", "再退一次取消前導");
    }

    /// 字面尾巴（`Session::literal`／Shift 字面）後面接前導時，raw 一定接在
    /// 既有文字之後，不能吃掉或重排前面的字。
    #[test]
    fn test_prefix_after_literal_tail_keeps_previous_text() {
        let mut s = plain_session();
        s.literal("A");
        type_keys(&mut s, "`u4e00 ");
        assert_eq!(s.preedit(), "A一", "成功只加一個字，前面的 A 要留著");

        let mut s = plain_session();
        s.literal("A");
        type_keys(&mut s, "`u4e00");
        s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(s.preedit(), "A", "Esc 只取消前導，A 要留著");

        let mut s = plain_session();
        s.literal("A");
        type_keys(&mut s, "`uzz ");
        assert_eq!(s.preedit(), "A`uzz", "錯誤 raw 要接在 A 後面");

        let mut s = plain_session();
        s.literal("A");
        type_keys(&mut s, "`u4e00");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "A`u4e0", "Backspace 只退碼位，不動 A");
    }

    /// 反引號之後才加入的 literal 要保持「反引號在前、literal 在後」的順序。
    #[test]
    fn test_literal_after_backtick_keeps_order() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.literal("A");
        assert_eq!(s.preedit(), "`A", "反引號在前，literal 接在後面");
    }

    /// 前導開始後才收到的 literal：反引號與 literal 保留，碼位只接在後面。
    #[test]
    fn test_literal_after_backtick_then_code() {
        let mut s = detached_prefix_session();
        type_keys(&mut s, "u4e00 ");
        assert_eq!(s.preedit(), "`A一", "成功只插入碼位，A 要留著");
        assert_eq!(enter(&mut s), "`A一");

        let mut s = detached_prefix_session();
        type_keys(&mut s, "uzz ");
        assert_eq!(s.preedit(), "`Auzz", "錯誤 raw 接在 A 後面，不拆開前文");
    }

    /// detached 狀態的 Backspace 必須同時退引擎與畫面，不能只退引擎。
    #[test]
    fn test_literal_after_backtick_backspace_keeps_engine_in_sync() {
        let mut s = detached_prefix_session();
        type_keys(&mut s, "u4e00");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`Au4e0", "只退一個碼位，A 不動");
        type_keys(&mut s, "0 ");
        assert_eq!(s.preedit(), "`A一", "補回碼位後空白仍能完成");
        assert_eq!(enter(&mut s), "`A一");
    }

    /// detached 狀態的其餘 Backspace／Esc 邊界。
    #[test]
    fn test_literal_after_backtick_backspace_and_escape_edges() {
        // 只打了 kind 就退：刪掉 u，前導結束，A 留著。
        let mut s = detached_prefix_session();
        type_keys(&mut s, "u");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`A");

        // AwaitKind 的 Backspace：反引號已是一般字面，取消前導狀態但不動畫面。
        let mut s = detached_prefix_session();
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`A");

        // Invalid 的 Backspace 逐字編輯 raw。
        let mut s = detached_prefix_session();
        type_keys(&mut s, "uzz");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`Auz");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "`A", "raw 剩 u 時再退取消碼位");

        // Esc 只取消碼位，反引號與 A 留著。
        let mut s = detached_prefix_session();
        type_keys(&mut s, "u4e00");
        s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(s.preedit(), "`A");
    }

    /// 既有反引號標點前導完全不受碼位前導影響。
    #[test]
    fn test_prefix_punctuation_still_uses_existing_tables() {
        let mut s = plain_session();
        s.press(Key::char('`', false));
        s.press(Key::char(',', false));
        assert_eq!(s.preedit(), "，");
        s.press(Key::char('`', false));
        s.press(Key::char('[', false));
        assert_eq!(s.preedit(), "，［");

        let mut s = plain_session();
        s.literal("A");
        s.press(Key::char('`', false));
        s.press(Key::char(',', false));
        assert_eq!(s.preedit(), "A，", "既有字面後接標點前導仍是 A，");
    }
}
