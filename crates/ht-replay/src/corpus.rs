//! corpus：文字 → 按鍵 → `ht-replay` fixture ＋非首選紀錄。
//!
//! 把一段文字（網頁抽出的可見文字或純文字檔）依換行／標點切成 segment，
//! 再把每個 segment 轉成使用者按鍵：中文用資料根的 zh lexicon 查注音、日文
//! 用 mozc 字典查讀音轉羅馬字、ASCII／英文直接打 ASCII 字元、全形標點用
//! 引擎的反引號前導。每個 segment 都實際跑引擎（`crate::driver::Driver`＋
//! `crate::transport::Backend`，不重做引擎決策）：
//!
//! - 候選清單第一項就是目標字面 → `first_choice: true`，直接 Enter 送出；
//! - 目標字面在候選第 `index` 項（`index > 0`）→ 記下 `selected_index`／
//!   `candidate_count`／候選摘要，並在 fixture 加一個 `select` step；
//! - 候選窗找不到目標字面 → 這個 segment 失敗，不產生 fixture（不假通過）。
//!
//! 轉換規則全部重用既有程式：注音鍵位 [`ht_core::zh::keyboard::Keyboard`]、
//! 日文羅馬字 [`ht_core::ja::input::RomajiInput`] 與前導引擎都由引擎自己
//! 決定；這裡只負責把字／詞的讀音換成按鍵、開一條真引擎連線、觀察與記錄。
//! 全形標點不另外抄一份對照表：直接拿引擎試「反引號＋哪個鍵會產生這個字」，
//! 試出來的結果在整次產生流程內快取（所以與引擎當下的鍵位一定一致）。
//!
//! 完整用法、讀音來源、標點策略與限制見 `docs/port/corpus.md`。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use ht_core::ja::input::{default_romaji_table, RomajiInput};
use ht_core::key::Key;
use ht_core::zh::is_han;
use ht_core::zh::keyboard::Keyboard;
use ht_core::zh::syllable::Syllable;
use ht_proto::HostEvent;
use serde::{Deserialize, Serialize};

use crate::driver::{Driver, Observation};
use crate::fixture::{DriverMode, Expect, Fixture, FixtureSettings, Source, Step};
use crate::token::{parse_action, Action};
use crate::transport::{Backend, EngineSession};

/// 詞庫最長匹配一次看幾個字（中文詞與日文詞共用）。
pub const MAX_WORD_CHARS: usize = 8;

/// 一筆 segment：原文字、在全文中的位置（字元索引）、行號。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    /// 第幾段（0 起算）。
    pub index: usize,
    /// 來源文字第幾行（1 起算）。
    pub line: usize,
    /// 在全文中的起始字元索引（含）。
    pub start: usize,
    /// 在全文中的結束字元索引（不含）。
    pub end: usize,
    /// 切段後（去掉頭尾空白）的文字。
    pub text: String,
}

/// 切段規則：遇到哪些字後面切、遇到哪些字前面切。
///
/// 預設是句末／逗號／頓號／分號／冒號／收尾括號與引號後面切，開頭括號與
/// 引號前面切——所以 `「今天，天氣」` 會切成 `「今天，` 與 `天氣」`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitRules {
    /// 這個集合裡的字屬於前一段（在它後面切）。
    pub split_after: String,
    /// 這個集合裡的字屬於後一段（在它前面切）。
    pub split_before: String,
    /// 一段最多幾個字；`0` 表示不切。
    pub max_chars: usize,
}

impl Default for SplitRules {
    fn default() -> Self {
        Self {
            split_after: "。．！？!?.,，、；;：:）)］]｝}」』】〕》〉”’".to_string(),
            split_before: "（(［[｛{「『【〔《〈“‘".to_string(),
            max_chars: 0,
        }
    }
}

/// 把全文切成 segment。換行一定切段；空白的段落直接略過；每段頭尾空白去掉。
pub fn segment_text(text: &str, rules: &SplitRules) -> Vec<Segment> {
    let chars: Vec<char> = text.chars().collect();
    let after: HashSet<char> = rules.split_after.chars().collect();
    let before: HashSet<char> = rules.split_before.chars().collect();
    let mut segments = Vec::new();
    let mut line = 1usize;
    let mut start = 0usize;
    let push = |segments: &mut Vec<Segment>, start: usize, end: usize, line: usize| {
        let slice = &chars[start..end];
        let mut lead = 0usize;
        while lead < slice.len() && slice[lead].is_whitespace() {
            lead += 1;
        }
        let mut tail = slice.len();
        while tail > lead && slice[tail - 1].is_whitespace() {
            tail -= 1;
        }
        if lead >= tail {
            return;
        }
        let text: String = slice[lead..tail].iter().collect();
        let index = segments.len();
        segments.push(Segment {
            index,
            line,
            start: start + lead,
            end: start + tail,
            text,
        });
    };
    let mut at = 0usize;
    while at < chars.len() {
        let ch = chars[at];
        if ch == '\n' || ch == '\r' {
            push(&mut segments, start, at, line);
            if ch == '\r' && chars.get(at + 1) == Some(&'\n') {
                // `\r\n` 算一次換行。
                at += 1;
            }
            line += 1;
            start = at + 1;
        } else if before.contains(&ch) {
            push(&mut segments, start, at, line);
            start = at;
        } else if after.contains(&ch) {
            push(&mut segments, start, at + 1, line);
            start = at + 1;
        }
        if rules.max_chars > 0 && at + 1 - start >= rules.max_chars {
            push(&mut segments, start, at + 1, line);
            start = at + 1;
        }
        at += 1;
    }
    push(&mut segments, start, chars.len(), line);
    segments
}

/// 読み出し元：中文 lexicon（`lexicon/chars.tsv`、`lexicon/words.tsv`）與
/// 日文 mozc 字典（`mozc-*/dictionary*.txt`）。
///
/// 只載入文字裡真的可能出現的詞面（全文所有長度 ≤ [`MAX_WORD_CHARS`] 的
/// 子字串），所以大檔也只掃一次、記憶體只放需要的條目。
#[derive(Debug, Clone, Default)]
pub struct Readings {
    /// 中文單字 → 讀音（注音音節，空白分隔多音節；可能多個讀音）。
    pub zh_chars: HashMap<String, Vec<String>>,
    /// 中文詞 → 讀音。
    pub zh_words: HashMap<String, Vec<String>>,
    /// 日文詞面 → 平假名讀音（依 mozc cost 排序）。
    pub ja: HashMap<String, Vec<String>>,
    /// 資料載入時的提醒（例如找不到 mozc 字典目錄）。
    pub warnings: Vec<String>,
}

/// 文字裡所有長度 1..=MAX_WORD_CHARS 的子字串（當作詞庫查詢的過濾條件）。
fn wanted_surfaces(text: &str) -> HashSet<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = HashSet::new();
    for i in 0..chars.len() {
        let mut surface = String::new();
        for len in 1..=MAX_WORD_CHARS {
            if i + len > chars.len() {
                break;
            }
            surface.push(chars[i + len - 1]);
            if !surface.chars().any(char::is_whitespace) {
                out.insert(surface.clone());
            }
        }
    }
    out
}

fn push_reading(map: &mut HashMap<String, Vec<String>>, surface: &str, reading: &str) {
    let entry = map.entry(surface.to_string()).or_default();
    if !entry.iter().any(|existing| existing == reading) {
        entry.push(reading.to_string());
    }
}

/// 解析 lexicon 的 TSV（`#` 開頭是註解；前兩欄是詞面、讀音）。
fn load_zh_tsv(
    path: &Path,
    wanted: &HashSet<String>,
    into: &mut HashMap<String, Vec<String>>,
) -> Result<(), String> {
    let file = File::open(path).map_err(|err| format!("讀不到 {}：{err}", path.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|err| format!("讀 {} 失敗：{err}", path.display()))?;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(surface), Some(reading)) = (fields.next(), fields.next()) else {
            continue;
        };
        if wanted.contains(surface) {
            push_reading(into, surface, reading);
        }
    }
    Ok(())
}

/// 片假名轉平假名（`ー` 與範圍外的字原樣保留）。
fn katakana_to_hiragana(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ('\u{30A1}'..='\u{30F6}').contains(&ch) {
                char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect()
}

/// かな（平假名、片假名轉過來的平假名、`ー`）才算可用的讀音。
pub fn is_kana(ch: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&ch)
        || ('\u{30A1}'..='\u{30FA}').contains(&ch)
        || ch == '\u{30FC}'
}

/// 找資料根裡的 mozc 字典目錄（`mozc-*`，含有 `dictionary00.txt`）。
fn find_mozc_dir(data_root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(data_root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("mozc-"))
                && path.join("dictionary00.txt").is_file()
        })
        .collect();
    dirs.sort();
    dirs.into_iter().next()
}

/// 掃 mozc 的 `dictionary*.txt`：只收 wanted 裡的詞面，讀音轉平假名。
fn load_ja_mozc(
    dir: &Path,
    wanted: &HashSet<String>,
    into: &mut HashMap<String, Vec<(i32, String)>>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|err| format!("讀不到 {}：{err}", dir.display()))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("dictionary") && name.ends_with(".txt"))
        })
        .collect();
    files.sort();
    for path in files {
        let file = File::open(&path).map_err(|err| format!("讀不到 {}：{err}", path.display()))?;
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|err| format!("讀 {} 失敗：{err}", path.display()))?;
            let mut fields = line.split('\t');
            let (Some(reading), Some(_lid), Some(_rid), Some(cost), Some(surface)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                continue;
            };
            if !wanted.contains(surface) {
                continue;
            }
            let Ok(cost) = cost.parse::<i32>() else {
                continue;
            };
            let reading = katakana_to_hiragana(reading);
            if reading.is_empty() || !reading.chars().all(|ch| is_kana(ch) || ch == 'ー') {
                continue;
            }
            into.entry(surface.to_string())
                .or_default()
                .push((cost, reading));
        }
    }
    Ok(())
}

impl Readings {
    /// 從資料根載入文字需要的讀音。缺 lexicon 是錯誤；缺 mozc 字典只留 warning
    ///（日文段落會被標成找不到讀音）。
    pub fn load(data_root: &Path, text: &str) -> Result<Self, String> {
        let wanted = wanted_surfaces(text);
        let mut readings = Self::default();
        let chars_tsv = data_root.join("lexicon").join("chars.tsv");
        let words_tsv = data_root.join("lexicon").join("words.tsv");
        if !chars_tsv.is_file() || !words_tsv.is_file() {
            return Err(format!(
                "資料根缺少中文 lexicon：{} 或 {}（資料根 {}）",
                chars_tsv.display(),
                words_tsv.display(),
                data_root.display()
            ));
        }
        load_zh_tsv(&chars_tsv, &wanted, &mut readings.zh_chars)?;
        load_zh_tsv(&words_tsv, &wanted, &mut readings.zh_words)?;
        match find_mozc_dir(data_root) {
            Some(dir) => {
                let mut ja: HashMap<String, Vec<(i32, String)>> = HashMap::new();
                load_ja_mozc(&dir, &wanted, &mut ja)?;
                for (surface, mut entries) in ja {
                    entries.sort();
                    entries.dedup_by(|a, b| a.1 == b.1);
                    readings.ja.insert(
                        surface,
                        entries.into_iter().map(|(_, reading)| reading).collect(),
                    );
                }
            }
            None => readings.warnings.push(format!(
                "找不到 mozc 字典目錄（mozc-*/dictionary*.txt）於 {}；日文讀音不可用",
                data_root.display()
            )),
        }
        Ok(readings)
    }

    /// 一個中文詞／字的所有讀音（詞優先，再單字）。
    pub fn zh_readings(&self, surface: &str) -> Vec<String> {
        if let Some(list) = self.zh_words.get(surface) {
            return list.clone();
        }
        self.zh_chars.get(surface).cloned().unwrap_or_default()
    }

    /// 中文詞庫裡最長匹配的長度（0 表示沒有）。
    fn longest_zh(&self, chars: &[char]) -> usize {
        let limit = chars.len().min(MAX_WORD_CHARS);
        for len in (1..=limit).rev() {
            let surface: String = chars[..len].iter().collect();
            if self.zh_words.contains_key(&surface)
                || (len == 1 && self.zh_chars.contains_key(&surface))
            {
                return len;
            }
        }
        0
    }

    /// 日文詞庫裡最長匹配的長度（0 表示沒有）。
    fn longest_ja(&self, chars: &[char]) -> usize {
        let limit = chars.len().min(MAX_WORD_CHARS);
        for len in (1..=limit).rev() {
            let surface: String = chars[..len].iter().collect();
            if self.ja.contains_key(&surface) {
                return len;
            }
        }
        0
    }
}

/// 一個要送進引擎的輸入單位（詞、字或標點）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// 種類。
    pub kind: ChunkKind,
    /// 目標字面（送完按鍵後虛擬文件要出現的文字）。
    pub target: String,
}

/// 輸入單位的語言種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkKind {
    /// 中文：lexicon 讀音 → 注音鍵。
    Zh,
    /// 日文：mozc 讀音 → かな → 羅馬字鍵。
    Ja,
    /// 英文／ASCII：切到英文模式直接打 ASCII 字元。
    Ascii,
    /// 標點（非 ASCII 標點：全形標點等）。
    Punct,
    /// 空白（夾在 CJK 之間的空白）。
    Space,
    /// 其他非 ASCII 字元（全形英數、表情符號…）。
    Other,
}

impl ChunkKind {
    /// 報表用的名稱。
    pub fn name(self) -> &'static str {
        match self {
            ChunkKind::Zh => "zh",
            ChunkKind::Ja => "ja",
            ChunkKind::Ascii => "ascii",
            ChunkKind::Punct => "punct",
            ChunkKind::Space => "space",
            ChunkKind::Other => "other",
        }
    }
}

fn is_ascii_printable(ch: char) -> bool {
    (' '..='~').contains(&ch)
}

/// 把一個 segment 切成輸入單位：連續漢字用詞庫最長匹配（有かな的段落走
/// 日文）、かな連續段、ASCII 連續段（含空白與 ASCII 標點）、CJK 之間的
/// 空白、其餘單字元標點。
pub fn plan_chunks(text: &str, readings: &Readings) -> Vec<Chunk> {
    let chars: Vec<char> = text.chars().collect();
    let has_kana = chars.iter().any(|ch| is_kana(*ch));
    let mut chunks = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let ch = chars[at];
        if ch == ' ' {
            let mut end = at;
            while end < chars.len() && chars[end] == ' ' {
                end += 1;
            }
            chunks.push(Chunk {
                kind: ChunkKind::Space,
                target: chars[at..end].iter().collect(),
            });
            at = end;
            continue;
        }
        if is_ascii_printable(ch) {
            let mut end = at;
            while end < chars.len() && is_ascii_printable(chars[end]) {
                end += 1;
            }
            chunks.push(Chunk {
                kind: ChunkKind::Ascii,
                target: chars[at..end].iter().collect(),
            });
            at = end;
            continue;
        }
        if is_kana(ch) {
            let mut end = at;
            while end < chars.len() && (is_kana(chars[end]) || chars[end] == 'ー') {
                end += 1;
            }
            chunks.push(Chunk {
                kind: ChunkKind::Ja,
                target: chars[at..end].iter().collect(),
            });
            at = end;
            continue;
        }
        if is_han(ch) {
            let zh_len = readings.longest_zh(&chars[at..]);
            let ja_len = readings.longest_ja(&chars[at..]);
            let (kind, len) = if has_kana {
                if ja_len > 0 && ja_len >= zh_len {
                    (ChunkKind::Ja, ja_len)
                } else if zh_len > 0 {
                    // 詞庫詞比日文詞典的匹配更長時，讓得住的中文詞庫詞贏；
                    // 常見日文漢字詞都在 mozc，不會走這裡。
                    (ChunkKind::Zh, zh_len)
                } else {
                    (ChunkKind::Ja, 1)
                }
            } else if zh_len > 0 {
                (ChunkKind::Zh, zh_len)
            } else if ja_len > 0 {
                (ChunkKind::Ja, ja_len)
            } else {
                (ChunkKind::Zh, 1)
            };
            chunks.push(Chunk {
                kind,
                target: chars[at..at + len].iter().collect(),
            });
            at += len;
            continue;
        }
        let kind = if ch.is_alphanumeric() {
            ChunkKind::Other
        } else {
            ChunkKind::Punct
        };
        chunks.push(Chunk {
            kind,
            target: ch.to_string(),
        });
        at += 1;
    }
    chunks
}

/// 注音讀音（例：`ㄨㄛˇ`）轉按鍵 token（例：`j`、`i`、`3`）。
///
/// 鍵位來自 [`ht_core::zh::keyboard::Keyboard`]（與引擎同一份），空白鍵寫成
/// `Space`。讀音可以含多個空白分隔的音節。
pub fn zhuyin_tokens(reading: &str) -> Result<Vec<String>, String> {
    let keyboard = Keyboard::standard();
    let mut tokens = Vec::new();
    let mut syllables = 0usize;
    for syllable in reading.split_whitespace() {
        let syl = Syllable::from_raw(syllable.to_string());
        let keys = keyboard
            .keys(&syl)
            .map_err(|err| format!("讀音 {reading:?} 的 {syllable:?} 轉不成注音鍵：{err}"))?;
        for ch in keys.chars() {
            tokens.push(crate::token::KeyToken::token_for_char(ch));
        }
        syllables += 1;
    }
    if syllables == 0 {
        return Err(format!("讀音 {reading:?} 是空的"));
    }
    Ok(tokens)
}

/// かな → 羅馬字對照（由 [`default_romaji_table`] 反推，不另寫一份）。
///
/// 回傳 かな字串 → 候選羅馬字（依偏好排序：不加 `x`／`l` 前綴、Hepburn
/// 常見拼法優先）。`ん` 與 `っ` 不在表裡，另外處理。
fn kana_romaji_table() -> HashMap<String, Vec<String>> {
    let canonical = [
        "shi", "chi", "tsu", "fu", "ji", "sha", "shu", "sho", "cha", "chu", "cho", "ja", "ju",
        "jo", "wo",
    ];
    let mut table: HashMap<String, Vec<(i32, String)>> = HashMap::new();
    for (romaji, kana) in default_romaji_table().entries() {
        // 排除小書きかな（x／l 前綴）以外的別表記也一起收；全部當候選。
        let rank = if kana.chars().any(|ch| {
            matches!(
                ch,
                'ぁ'..='ぉ' | 'ゃ' | 'ゅ' | 'ょ' | 'っ' | 'ゎ' | 'ゕ' | 'ゖ'
            )
        }) {
            2
        } else if canonical.contains(&romaji) {
            0
        } else if romaji.starts_with('x') || romaji.starts_with('l') {
            3
        } else if romaji.starts_with('c') && !romaji.starts_with("ch") {
            // `co`／`ca` 這類 c 別表記排在 `ko`／`ka` 後面。
            2
        } else {
            1
        };
        table
            .entry(kana.to_string())
            .or_default()
            .push((rank, romaji.to_string()));
    }
    table
        .into_iter()
        .map(|(kana, mut entries)| {
            entries.sort();
            entries.dedup_by(|a, b| a.1 == b.1);
            (
                kana,
                entries.into_iter().map(|(_, romaji)| romaji).collect(),
            )
        })
        .collect()
}

/// 一個 かな字串的候選羅馬字按鍵序列（每組是單一最佳拼法；`っ` 會試
/// 促音重疊與 `xtu`，`ん` 會試 `nn` 與 `n'`）。
fn kana_romaji_alternatives(kana: &str, table: &HashMap<String, Vec<String>>) -> Vec<String> {
    // 對照表是平假名；片假名先轉平假名（`ー` 不變）。
    let kana = katakana_to_hiragana(kana);
    let chars: Vec<char> = kana.chars().collect();
    // 每個位置的一組候選（位置 → 羅馬字選項，已展開小數量）。
    let mut options: Vec<Vec<String>> = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let ch = chars[at];
        if ch == 'ん' {
            // ん 的拼法：下一個かな的羅馬字開頭決定偏好，再由
            // `romaji_spells` 驗證真的打得出來（錯的會被濾掉）。
            let mut opts = Vec::new();
            match chars.get(at + 1) {
                None => {
                    opts.push("nn".to_string());
                    opts.push("n'".to_string());
                    opts.push("n".to_string());
                }
                Some(_) => {
                    let rest: String = chars[at + 1..].iter().collect();
                    let lead = next_romaji_options(&rest, table)
                        .first()
                        .and_then(|(romaji, _)| romaji.chars().next())
                        .unwrap_or(' ');
                    if "aiueoy".contains(lead) {
                        opts.push("n'".to_string());
                        opts.push("nn".to_string());
                        opts.push("n".to_string());
                    } else if lead == 'n' {
                        opts.push("nn".to_string());
                        opts.push("n'".to_string());
                        opts.push("n".to_string());
                    } else {
                        opts.push("n".to_string());
                        opts.push("nn".to_string());
                        opts.push("n'".to_string());
                    }
                }
            }
            options.push(opts);
            at += 1;
            continue;
        }
        if ch == 'っ' {
            // 下一個字若接得出か行等，用促音重疊；另外保留 xtu。
            let mut opts = Vec::new();
            if at + 1 < chars.len() {
                // 試以最長匹配找下一個かな的羅馬字。
                let rest: String = chars[at + 1..].iter().collect();
                for (romaji, _) in next_romaji_options(&rest, table) {
                    let first = romaji.chars().next().unwrap_or(' ');
                    if first.is_ascii_alphabetic() && !"aiueon".contains(first) {
                        opts.push(format!("{first}{first}"));
                        break;
                    }
                }
            }
            opts.push("xtu".to_string());
            opts.push("ltsu".to_string());
            options.push(opts);
            at += 1;
            continue;
        }
        // 最長匹配（かな表最多 2 個字元，保守試到 3）。
        let mut matched: Option<(usize, Vec<String>)> = None;
        for len in (1..=3.min(chars.len() - at)).rev() {
            let key: String = chars[at..at + len].iter().collect();
            if let Some(list) = table.get(&key) {
                matched = Some((len, list.clone()));
                break;
            }
        }
        match matched {
            Some((len, list)) => {
                options.push(list);
                at += len;
            }
            None => return Vec::new(),
        }
    }
    // 展開組合，上限 64 組避免爆炸。
    let mut out: Vec<String> = vec![String::new()];
    for opts in options {
        let mut next = Vec::new();
        for prefix in &out {
            for opt in &opts {
                if next.len() >= 64 {
                    break;
                }
                next.push(format!("{prefix}{opt}"));
            }
        }
        out = next;
    }
    out
}

/// 下一個位置開始的羅馬字選項（只有第一個かな，促音重疊用）。
fn next_romaji_options(rest: &str, table: &HashMap<String, Vec<String>>) -> Vec<(String, usize)> {
    let chars: Vec<char> = rest.chars().collect();
    for len in (1..=3.min(chars.len())).rev() {
        let key: String = chars[..len].iter().collect();
        if let Some(list) = table.get(&key) {
            return list.iter().map(|romaji| (romaji.clone(), len)).collect();
        }
    }
    Vec::new()
}

/// 用 [`RomajiInput`] 驗證一組羅馬字按鍵確實打出這個かな序列。
///
/// 這是唯一的正確性來源：引擎的羅馬字狀態機說對才算，不靠這裡的猜測。
pub fn romaji_spells(kana: &str, keys: &str) -> bool {
    let mut input = RomajiInput::new();
    for ch in keys.chars() {
        input.press(Key::char(ch, false));
    }
    input.flush();
    if !input.pending().is_empty() {
        return false;
    }
    let units: String = input
        .units()
        .iter()
        .map(|unit| unit.as_str())
        .collect::<Vec<_>>()
        .join("");
    units == katakana_to_hiragana(kana)
}

/// かな → 可以通過 [`romaji_spells`] 驗證的羅馬字按鍵（所有候選，依偏好排序）。
///
/// 回傳多組候選拼法；呼叫端可以依序拿去向引擎試（有些拼法在混打下會被
/// 當成注音，換另一組可能就落到日文 lane）。
pub fn kana_romaji_candidates(kana: &str) -> Vec<String> {
    let table = kana_romaji_table();
    kana_romaji_alternatives(kana, &table)
        .into_iter()
        .filter(|keys| romaji_spells(kana, keys))
        .collect()
}

/// 把羅馬字字串轉成按鍵 token。
pub fn romaji_tokens(keys: &str) -> Vec<String> {
    keys.chars()
        .map(crate::token::KeyToken::token_for_char)
        .collect()
}

/// 日文讀音找不到讀音或送鍵後引擎不給目標時的做法。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JaFallback {
    /// 預設：改用引擎的反引號 Unicode 前導（`` `u<hex>Space``）逐字插入目標；
    /// 報告會明確標示哪些詞用了這個退路。
    #[default]
    Unicode,
    /// 不退回：讀音轉不出來就讓那個 segment 失敗（嚴格模式）。
    Fail,
}

/// 產生器設定。
#[derive(Debug, Clone, Default)]
pub struct CorpusOptions {
    /// 切段規則。
    pub split: SplitRules,
    /// 是否寫 `expect_document`（原 segment 文字）。`false` 時仍記錄 observed。
    pub expect_document: bool,
    /// 日文退路。
    pub ja_fallback: JaFallback,
}

impl CorpusOptions {
    /// 預設：寫 `expect_document`、日文退路用 Unicode 前導。
    pub fn new() -> Self {
        Self {
            split: SplitRules::default(),
            expect_document: true,
            ja_fallback: JaFallback::default(),
        }
    }
}

/// 文字來源（寫進 fixture 的 `source` 與報告）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CorpusSource {
    /// 名稱（fixture 檔名前綴 `<name>-<n>.json`）。
    pub name: String,
    /// 來源網址（`--url`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 來源檔名或路徑（`--text-file`／`--html-file`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 取得日期（`YYYY-MM-DD`；沒給就不寫）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved: Option<String>,
}

/// 一個輸入單位的報告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkReport {
    /// 種類（`zh`／`ja`／`ascii`／`punct`／`space`／`other`）。
    pub kind: String,
    /// 目標字面。
    pub target: String,
    /// 實際用的方法：`zhuyin`、`romaji`、`ascii`、`prefix`（單一全形標點）、
    /// `prefix-variant`（前導候選，通常是非首選）、`unicode`（反引號 Unicode
    /// 前導逐字插入）、`literal`（空白）。
    pub method: String,
    /// 用的讀音（注音或かな）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
    /// 送出的按鍵 token（含最後的 Enter／select）。
    pub keys: Vec<String>,
    /// 目標字面是不是候選第一項；沒有候選可選時省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_choice: Option<bool>,
    /// 選了的候選索引（非首選時）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<usize>,
    /// 候選窗長度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_count: Option<usize>,
    /// 當時候選清單（引擎回傳的候選窗）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// 補充說明（例如讀音退回、第一個讀音失敗的原因）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// 一個 segment 的報告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentReport {
    /// 第幾段（0 起算）。
    pub index: usize,
    /// 來源行號（1 起算）。
    pub line: usize,
    /// 全文起始字元索引。
    pub start: usize,
    /// 全文結束字元索引（不含）。
    pub end: usize,
    /// segment 文字（已去掉頭尾空白）。
    pub text: String,
    /// `ok` 或 `failed`。
    pub status: String,
    /// 寫出的 fixture 檔路徑（產不出來時省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<String>,
    /// 每個輸入單位的結果。
    #[serde(default)]
    pub chunks: Vec<ChunkReport>,
    /// 失敗原因（`status == "failed"` 時）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

/// 整份文字的報告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusReport {
    /// 來源。
    pub source: CorpusSource,
    /// 全文長度（字元）。
    pub chars: usize,
    /// segment 總數。
    pub segments: usize,
    /// 成功產生 fixture 的段數。
    pub ok: usize,
    /// 失敗的段數。
    pub failed: usize,
    /// 資料載入提醒（缺字典等）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 每段的結果。
    pub entries: Vec<SegmentReport>,
}

impl CorpusReport {
    /// 非首選的輸入單位（給品質改善用的清單）。
    pub fn non_first_choice(&self) -> Vec<(&SegmentReport, &ChunkReport)> {
        let mut out = Vec::new();
        for segment in &self.entries {
            for chunk in &segment.chunks {
                if chunk.first_choice == Some(false) || chunk.selected_index.is_some_and(|i| i > 0)
                {
                    out.push((segment, chunk));
                }
            }
        }
        out
    }

    /// 人類可讀的報表。
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "corpus：{}——{} 字、{} 段（ok {}／failed {}）\n",
            self.source.name, self.chars, self.segments, self.ok, self.failed
        ));
        for warning in &self.warnings {
            out.push_str(&format!("  warning：{warning}\n"));
        }
        for segment in &self.entries {
            out.push_str(&format!(
                "  [{}] segment {}（行 {}，字元 {}..{}）{:?}\n",
                segment.status,
                segment.index,
                segment.line,
                segment.start,
                segment.end,
                segment.text
            ));
            if let Some(path) = &segment.fixture {
                out.push_str(&format!("      fixture：{path}\n"));
            }
            for chunk in &segment.chunks {
                let mut line =
                    format!("      {} {:?} → {}", chunk.kind, chunk.target, chunk.method);
                if let Some(reading) = &chunk.reading {
                    line.push_str(&format!("（{reading}）"));
                }
                if let Some(first) = chunk.first_choice {
                    if first {
                        line.push_str(" first_choice=true");
                    } else {
                        line.push_str(" first_choice=false");
                    }
                }
                if let Some(index) = chunk.selected_index {
                    line.push_str(&format!(
                        " selected_index={index} candidate_count={}",
                        chunk.candidate_count.unwrap_or(0)
                    ));
                    line.push_str(&format!(" candidates={:?}", chunk.candidates));
                }
                out.push_str(&line);
                out.push('\n');
                for note in &chunk.notes {
                    out.push_str(&format!("        note：{note}\n"));
                }
            }
            for failure in &segment.failures {
                out.push_str(&format!("      FAIL：{failure}\n"));
            }
        }
        let non_first = self.non_first_choice();
        out.push_str(&format!("非首選（{} 筆）\n", non_first.len()));
        for (segment, chunk) in &non_first {
            out.push_str(&format!(
                "  segment {} {} {:?}：index={} candidates={:?}\n",
                segment.index,
                chunk.kind,
                chunk.target,
                chunk.selected_index.unwrap_or(0),
                chunk.candidates
            ));
        }
        out
    }
}

/// 引擎前導（`` `u<hex>Space``）插入一個字元的按鍵 token。
fn unicode_prefix_tokens(ch: char) -> Vec<String> {
    let mut tokens = vec!["`".to_string(), "u".to_string()];
    for digit in format!("{:x}", ch as u32).chars() {
        tokens.push(digit.to_string());
    }
    tokens.push("Space".to_string());
    tokens
}

/// 候選清單一小段摘要（最多 8 項，報表與錯誤訊息用）。
fn summarize(candidates: &[String]) -> String {
    if candidates.len() <= 8 {
        return format!("{candidates:?}");
    }
    let head = candidates[..8].join(", ");
    format!("[{head}, …共 {} 項]", candidates.len())
}

/// 前導標點試出來的方案（整次產生流程快取）。
#[derive(Debug, Clone)]
struct PunctPlan {
    /// 反引號之後的鍵（`prefix` 只有一個 key；`variant` 是 key 加 select）。
    keys: Vec<String>,
    /// 目標在候選清單的索引（`None`＝前導直接插入、沒有候選）。
    index: Option<usize>,
    /// 候選清單長度與摘要。
    candidate_count: Option<usize>,
    candidates: Vec<String>,
}

/// 一個 segment 的引擎書寫器：累積 fixture steps、已送出的文件與報告。
struct SegmentWriter<'a> {
    driver: Driver,
    steps: Vec<Step>,
    doc: String,
    chunks: Vec<ChunkReport>,
    readings: &'a Readings,
    options: &'a CorpusOptions,
    punct_plans: &'a mut HashMap<char, PunctPlan>,
    ka_table: &'a HashMap<String, Vec<String>>,
}

impl<'a> SegmentWriter<'a> {
    fn apply(&mut self, action: &Action) -> Result<Observation, String> {
        let run = self.driver.apply(action)?;
        Ok(run.observation)
    }

    fn apply_token(&mut self, token: &str) -> Result<Observation, String> {
        let action = parse_action(token).map_err(|err| format!("token {token:?}：{err}"))?;
        self.apply(&action)
    }

    fn step_key(key: &str, note: Option<String>, expect: Expect) -> Step {
        Step {
            key: Some(key.to_string()),
            note,
            expect,
            ..Step::default()
        }
    }

    fn step_event(event: HostEvent, note: Option<String>, expect: Expect) -> Step {
        Step {
            event: Some(event),
            note,
            expect,
            ..Step::default()
        }
    }

    fn step_select(index: usize, note: Option<String>, expect: Expect) -> Step {
        Step {
            select: Some(index),
            note,
            expect,
            ..Step::default()
        }
    }

    /// 送一個沒有要記進 fixture 的動作（試錯／重置用）。
    fn probe(&mut self, action: &Action) -> Result<Observation, String> {
        let run = self.driver.apply(action)?;
        Ok(run.observation)
    }

    /// 清掉組字狀態（試錯失敗後回到乾淨狀態）。
    fn reset_composition(&mut self) -> Result<(), String> {
        for _ in 0..4 {
            let obs = self.driver.observation();
            if !obs.composing && !obs.navigating && obs.candidates.is_empty() {
                break;
            }
            self.probe(&Action::Key(
                crate::token::KeyToken::parse("Escape").expect("Escape token"),
            ))?;
        }
        let obs = self.driver.observation();
        if obs.composing {
            return Err(format!("重置組字失敗：preedit={:?}", obs.preedit));
        }
        Ok(())
    }

    /// 送 Enter 送出目前組字，並確認文件多了 `target`。
    fn commit_enter(
        &mut self,
        target: &str,
        record: &mut Vec<Step>,
        note: Option<String>,
    ) -> Result<(), String> {
        let expect = Expect {
            committed: Some(target.to_string()),
            ..Expect::default()
        };
        let obs = self.apply_token("Enter")?;
        record.push(Self::step_key("Enter", note, expect));
        let committed = obs.committed.clone().unwrap_or_default();
        if committed != target {
            return Err(format!(
                "Enter 送出的文字是 {committed:?}，目標是 {target:?}（preedit {:?}）",
                obs.preedit
            ));
        }
        let want = format!("{}{}", self.doc, target);
        if obs.document != want {
            return Err(format!("送出後文件是 {:?}，預期 {:?}", obs.document, want));
        }
        self.doc = want;
        Ok(())
    }

    /// 點選候選第 `index` 項，必要時再 Enter 送出；回傳（selection 紀錄、是否非首選）。
    fn select_candidate(
        &mut self,
        index: usize,
        target: &str,
        record: &mut Vec<Step>,
        note: Option<String>,
    ) -> Result<(crate::driver::Selection, bool), String> {
        let obs = self.apply_token(&format!("select:{index}"))?;
        let selection = obs
            .selection
            .clone()
            .ok_or_else(|| format!("select:{index} 沒有記下 selection"))?;
        let non_first = index > 0 || selection.first_choice.as_deref() != Some(target);
        let mut expect = Expect {
            selected_index: Some(selection.index),
            selected: selection.selected.clone(),
            ..Expect::default()
        };
        if let Some(first) = &selection.first_choice {
            expect.first_choice = Some(first.clone());
        }
        record.push(Self::step_select(index, note, expect));
        if selection.selected.as_deref() != Some(target) {
            return Err(format!(
                "select:{index} 選到 {:?}，目標是 {target:?}",
                selection.selected
            ));
        }
        if obs.committed.as_deref() == Some(target) {
            let want = format!("{}{}", self.doc, target);
            if obs.document != want {
                return Err(format!("選取後文件是 {:?}，預期 {:?}", obs.document, want));
            }
            self.doc = want;
        } else {
            // 前導候選／navigating 模式：選取只套用，還要 Enter 送出。
            self.commit_enter(target, record, None)?;
        }
        Ok((selection, non_first))
    }

    /// 中文輸入單位：lexicon 讀音 → 注音鍵 → 看候選 → Enter／select。
    fn write_zh(&mut self, target: &str) -> Result<ChunkReport, String> {
        let readings = self.readings.zh_readings(target);
        if readings.is_empty() {
            return Err(format!(
                "找不到「{target}」的中文讀音（lexicon/chars.tsv、lexicon/words.tsv）"
            ));
        }
        let mut failures = Vec::new();
        for reading in readings {
            let tokens = match zhuyin_tokens(&reading) {
                Ok(tokens) => tokens,
                Err(err) => {
                    failures.push(err);
                    continue;
                }
            };
            let mut record = Vec::new();
            let mut last: Option<Observation> = None;
            let mut apply_err = None;
            for (position, token) in tokens.iter().enumerate() {
                let note = if position == 0 {
                    Some(format!("zh「{target}」讀音 {reading}"))
                } else {
                    None
                };
                match self.apply_token(token) {
                    Ok(obs) => {
                        record.push(Self::step_key(token, note, Expect::default()));
                        last = Some(obs);
                    }
                    Err(err) => {
                        apply_err = Some(err);
                        break;
                    }
                }
            }
            let Some(obs) = last else {
                self.reset_composition()?;
                failures.push(format!("讀音 {reading}：{}", apply_err.unwrap_or_default()));
                continue;
            };
            let index = match obs.candidates.iter().position(|c| c == target) {
                Some(index) => Some(index),
                // 詞面不在候選窗，但組字顯示（preedit）已經就是目標，例如
                // 「你好」：候選窗只列最後一個音節，Enter 送出的是整段 preedit。
                None if obs.preedit == target => None,
                None => {
                    let detail = format!(
                        "讀音 {reading} 打完候選窗沒有「{target}」、preedit 也不是目標（候選 {}、preedit {:?}）",
                        summarize(&obs.candidates),
                        obs.preedit
                    );
                    self.reset_composition()?;
                    failures.push(detail);
                    continue;
                }
            };
            let candidate_count = obs.candidates.len();
            let candidates = obs.candidates.clone();
            let mut keys: Vec<String> = tokens.clone();
            let (first_choice, selected_index) = match index {
                Some(0) => {
                    self.commit_enter(target, &mut record, Some("首選：Enter 送出".to_string()))?;
                    keys.push("Enter".to_string());
                    (Some(true), None)
                }
                Some(index) => {
                    let (selection, _) = self.select_candidate(
                        index,
                        target,
                        &mut record,
                        Some(format!("非首選：選第 {index} 項")),
                    )?;
                    keys.push(format!("select:{index}"));
                    if !record
                        .last()
                        .is_some_and(|step| step.key.as_deref() == Some("Enter"))
                    {
                        keys.push("Enter".to_string());
                    }
                    (Some(false), Some(selection.index))
                }
                None => {
                    // preedit 即目標：Enter 直接送出整段組字（不經候選項）。
                    self.commit_enter(
                        target,
                        &mut record,
                        Some("preedit 即目標：Enter 送出".to_string()),
                    )?;
                    keys.push("Enter".to_string());
                    (None, None)
                }
            };
            self.steps.append(&mut record);
            return Ok(ChunkReport {
                kind: ChunkKind::Zh.name().to_string(),
                target: target.to_string(),
                method: "zhuyin".to_string(),
                reading: Some(reading),
                keys,
                first_choice,
                selected_index,
                candidate_count: Some(candidate_count),
                candidates,
                notes: failures,
            });
        }
        Err(format!(
            "中文「{target}」讀音送進引擎後找不到候選：{}",
            failures.join("；")
        ))
    }

    /// 日文輸入單位：mozc 讀音 → かな → 羅馬字 → 看候選／preedit → Enter／select。
    fn write_ja(&mut self, target: &str) -> Result<ChunkReport, String> {
        let readings = self.readings.ja.get(target).cloned().unwrap_or_default();
        let mut failures = Vec::new();
        if readings.is_empty() {
            failures.push(format!("mozc 字典沒有「{target}」的讀音"));
        }
        for reading in readings {
            let alternatives = kana_romaji_alternatives(&reading, self.ka_table);
            for keys_text in alternatives.into_iter().take(6) {
                if !romaji_spells(&reading, &keys_text) {
                    continue;
                }
                let tokens = romaji_tokens(&keys_text);
                let mut record = Vec::new();
                let mut last: Option<Observation> = None;
                let mut apply_err = None;
                for (position, token) in tokens.iter().enumerate() {
                    let note = if position == 0 {
                        Some(format!("ja「{target}」讀音 {reading}（{keys_text}）"))
                    } else {
                        None
                    };
                    match self.apply_token(token) {
                        Ok(obs) => {
                            record.push(Self::step_key(token, note, Expect::default()));
                            last = Some(obs);
                        }
                        Err(err) => {
                            apply_err = Some(err);
                            break;
                        }
                    }
                }
                let Some(obs) = last else {
                    self.reset_composition()?;
                    failures.push(format!(
                        "讀音 {reading}（{keys_text}）：{}",
                        apply_err.unwrap_or_default()
                    ));
                    continue;
                };
                let index = obs.candidates.iter().position(|c| c == target);
                let literal_preedit = obs.preedit == target;
                if index.is_none() && !literal_preedit {
                    let detail = format!(
                        "讀音 {reading}（{keys_text}）打完 preedit {:?}、候選 {}，沒有「{target}」",
                        obs.preedit,
                        summarize(&obs.candidates)
                    );
                    self.reset_composition()?;
                    failures.push(detail);
                    continue;
                }
                let candidate_count = obs.candidates.len();
                let candidates = obs.candidates.clone();
                let mut used_keys: Vec<String> = tokens.clone();
                let (first_choice, selected_index) = match index {
                    Some(0) => {
                        self.commit_enter(
                            target,
                            &mut record,
                            Some("首選：Enter 送出".to_string()),
                        )?;
                        used_keys.push("Enter".to_string());
                        (Some(true), None)
                    }
                    Some(index) => {
                        let (selection, _) = self.select_candidate(
                            index,
                            target,
                            &mut record,
                            Some(format!("非首選：選第 {index} 項")),
                        )?;
                        used_keys.push(format!("select:{index}"));
                        if !record
                            .last()
                            .is_some_and(|step| step.key.as_deref() == Some("Enter"))
                        {
                            used_keys.push("Enter".to_string());
                        }
                        (Some(false), Some(selection.index))
                    }
                    None => {
                        // preedit 直接就是目標（かな顯示）：Enter 送出，不經候選項。
                        self.commit_enter(
                            target,
                            &mut record,
                            Some("preedit 即目標：Enter 送出".to_string()),
                        )?;
                        used_keys.push("Enter".to_string());
                        (None, None)
                    }
                };
                self.steps.append(&mut record);
                return Ok(ChunkReport {
                    kind: ChunkKind::Ja.name().to_string(),
                    target: target.to_string(),
                    method: "romaji".to_string(),
                    reading: Some(reading),
                    keys: used_keys,
                    first_choice,
                    selected_index,
                    candidate_count: Some(candidate_count),
                    candidates,
                    notes: failures,
                });
            }
        }
        match self.options.ja_fallback {
            JaFallback::Unicode => {
                let mut report = self.write_unicode(target, Vec::new())?;
                report.kind = ChunkKind::Ja.name().to_string();
                report.notes.insert(
                    0,
                    format!(
                        "讀音鍵沒有讓引擎產出目標（{}）；改用反引號 Unicode 前導逐字插入",
                        failures.join("；")
                    ),
                );
                Ok(report)
            }
            JaFallback::Fail => Err(format!(
                "日文「{target}」用讀音送鍵後引擎沒有給出目標：{}",
                failures.join("；")
            )),
        }
    }

    /// 反引號 Unicode 前導逐字插入（`` `u<hex>Space``），再 Enter 送出。
    fn write_unicode(
        &mut self,
        target: &str,
        failures: Vec<String>,
    ) -> Result<ChunkReport, String> {
        let mut record = Vec::new();
        let mut all_keys = Vec::new();
        let mut literal_preedit = false;
        for (position, ch) in target.chars().enumerate() {
            let tokens = unicode_prefix_tokens(ch);
            for (inner, token) in tokens.iter().enumerate() {
                let note = if position == 0 && inner == 0 {
                    Some(format!("unicode 前導「{target}」"))
                } else {
                    None
                };
                let obs = self.apply_token(token)?;
                record.push(Self::step_key(token, note, Expect::default()));
                all_keys.push(token.clone());
                if inner == tokens.len() - 1 {
                    literal_preedit = true;
                    if !obs.preedit.ends_with(ch) {
                        self.reset_composition()?;
                        return Err(format!(
                            "Unicode 前導打完 {ch:?} 後 preedit 是 {:?}",
                            obs.preedit
                        ));
                    }
                }
            }
        }
        let _ = literal_preedit;
        let obs = self.driver.observation();
        if obs.preedit != target {
            self.reset_composition()?;
            return Err(format!(
                "Unicode 前導打完後 preedit 是 {:?}，目標是 {target:?}",
                obs.preedit
            ));
        }
        let candidates = obs.candidates.clone();
        let candidate_count = candidates.len();
        self.commit_enter(
            target,
            &mut record,
            Some("Unicode 前導插入後 Enter 送出".to_string()),
        )?;
        all_keys.push("Enter".to_string());
        self.steps.append(&mut record);
        Ok(ChunkReport {
            kind: ChunkKind::Other.name().to_string(),
            target: target.to_string(),
            method: "unicode".to_string(),
            reading: None,
            keys: all_keys,
            // 跟 zh／ja 的 preedit 路徑一致：Unicode 前導是直接插入 preedit，
            // 不是從候選清單選的，所以 first_choice／selected_index 都記 None
            // （候選窗可能剛好也含目標，但那不是選取；不要讓 stdout 印假 index）。
            first_choice: None,
            selected_index: None,
            candidate_count: Some(candidate_count),
            candidates,
            notes: failures,
        })
    }

    /// ASCII／英文：切到英文模式直接打 ASCII 字元（空白是 `Space`），打完切回中文。
    fn write_ascii(&mut self, target: &str) -> Result<ChunkReport, String> {
        let mut record = Vec::new();
        let mut keys = Vec::new();
        let toggled = !self.driver.observation().english;
        if toggled {
            let obs = self.apply(&Action::Event(HostEvent::Toggle))?;
            record.push(Self::step_event(
                HostEvent::Toggle,
                Some(format!("英文模式：打 ASCII「{target}」")),
                Expect {
                    english: Some(true),
                    ..Expect::default()
                },
            ));
            keys.push("toggle".to_string());
            if !obs.english {
                return Err("Toggle 之後 english 不是 true".to_string());
            }
        }
        let mut prefix = self.doc.clone();
        for ch in target.chars() {
            let token = if ch == ' ' {
                "Space".to_string()
            } else {
                ch.to_string()
            };
            let obs = self.apply_token(&token)?;
            record.push(Self::step_key(&token, None, Expect::default()));
            keys.push(token.clone());
            prefix.push(ch);
            if obs.document != prefix {
                return Err(format!(
                    "ASCII 輸入 {token:?} 後文件是 {:?}，預期 {:?}",
                    obs.document, prefix
                ));
            }
        }
        self.doc = prefix;
        if toggled {
            let obs = self.apply(&Action::Event(HostEvent::Toggle))?;
            record.push(Self::step_event(
                HostEvent::Toggle,
                Some("切回中文".to_string()),
                Expect {
                    english: Some(false),
                    ..Expect::default()
                },
            ));
            keys.push("toggle".to_string());
            if obs.english {
                return Err("Toggle 之後 english 沒有切回 false".to_string());
            }
        }
        self.steps.append(&mut record);
        Ok(ChunkReport {
            kind: ChunkKind::Ascii.name().to_string(),
            target: target.to_string(),
            method: "ascii".to_string(),
            reading: None,
            keys,
            first_choice: None,
            selected_index: None,
            candidate_count: None,
            candidates: Vec::new(),
            notes: Vec::new(),
        })
    }

    /// CJK 之間的空白：`Space`（閒置時交還宿主，虛擬文件加一個空白）。
    fn write_space(&mut self, target: &str) -> Result<ChunkReport, String> {
        let mut record = Vec::new();
        let mut keys = Vec::new();
        let mut prefix = self.doc.clone();
        for _ in target.chars() {
            let obs = self.apply_token("Space")?;
            record.push(Self::step_key("Space", None, Expect::default()));
            keys.push("Space".to_string());
            prefix.push(' ');
            if obs.document != prefix {
                return Err(format!(
                    "空白鍵後文件是 {:?}，預期 {:?}",
                    obs.document, prefix
                ));
            }
        }
        self.doc = prefix;
        self.steps.append(&mut record);
        Ok(ChunkReport {
            kind: ChunkKind::Space.name().to_string(),
            target: target.to_string(),
            method: "literal".to_string(),
            reading: None,
            keys,
            first_choice: None,
            selected_index: None,
            candidate_count: None,
            candidates: Vec::new(),
            notes: Vec::new(),
        })
    }

    /// 非 ASCII 標點／其他字元：先用引擎試反引號前導（含變體候選），試不到
    /// 再用 Unicode 前導逐字插入。
    fn write_punct(&mut self, target: &str, kind: ChunkKind) -> Result<ChunkReport, String> {
        let mut chars = target.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            // 多字元：直接逐字處理會丟分段；先走 unicode。
            let mut report = self.write_unicode(target, Vec::new())?;
            report.kind = kind.name().to_string();
            report
                .notes
                .push("多字元標點：Unicode 前導逐字插入".to_string());
            return Ok(report);
        };
        if let Some(plan) = self.punct_plans.get(&ch).cloned() {
            match self.apply_punct_plan(ch, target, &plan, kind) {
                Ok(report) => return Ok(report),
                Err(_) => {
                    // 快取的方案失敗（理論上不會）；清掉重試。
                    self.punct_plans.remove(&ch);
                }
            }
        }
        match self.discover_punct_plan(ch)? {
            Some(plan) => {
                self.punct_plans.insert(ch, plan.clone());
                self.apply_punct_plan(ch, target, &plan, kind)
            }
            None => {
                let mut report = self.write_unicode(target, Vec::new())?;
                report.kind = kind.name().to_string();
                report.notes.push(format!(
                    "引擎的反引號前導沒有產生 {ch:?}；改用 Unicode 前導逐字插入"
                ));
                Ok(report)
            }
        }
    }

    /// 試一輪反引號前導：哪些鍵（或前導變體的第幾項）會產生 `ch`。
    fn discover_punct_plan(&mut self, ch: char) -> Result<Option<PunctPlan>, String> {
        for key in guess_prefix_keys(ch) {
            let key_text = key.to_string();
            // 單一前導：`` ` `` ＋ key。探測鍵個別失敗（例如某些鍵引擎不收）
            // 只跳過該鍵，不能讓整個探測失敗——否則 Unicode 後備永遠到不了。
            let backtick = match crate::token::KeyToken::parse("`") {
                Ok(token) => token,
                Err(_) => continue,
            };
            if self.probe(&Action::Key(backtick)).is_err() {
                let _ = self.reset_composition();
                continue;
            }
            let obs = match self.apply_token(&key_text) {
                Ok(obs) => obs,
                Err(_) => {
                    let _ = self.reset_composition();
                    continue;
                }
            };
            if obs.preedit == ch.to_string() {
                self.reset_composition()?;
                return Ok(Some(PunctPlan {
                    keys: vec![key_text],
                    index: None,
                    candidate_count: None,
                    candidates: Vec::new(),
                }));
            }
            if let Some(index) = obs.candidates.iter().position(|c| c == &ch.to_string()) {
                let plan = PunctPlan {
                    keys: vec![key_text],
                    index: Some(index),
                    candidate_count: Some(obs.candidates.len()),
                    candidates: obs.candidates.clone(),
                };
                self.reset_composition()?;
                return Ok(Some(plan));
            }
            self.reset_composition()?;
        }
        Ok(None)
    }

    /// 套用前導方案（送鍵、必要時 select、Enter 送出）並記錄 steps。
    fn apply_punct_plan(
        &mut self,
        _ch: char,
        target: &str,
        plan: &PunctPlan,
        kind: ChunkKind,
    ) -> Result<ChunkReport, String> {
        let mut record = Vec::new();
        let mut keys = Vec::new();
        let obs = self.apply_token("`")?;
        record.push(Self::step_key(
            "`",
            Some(format!("全形標點「{target}」：反引號前導")),
            Expect::default(),
        ));
        keys.push("`".to_string());
        if !obs.preedit.ends_with('`') {
            self.reset_composition()?;
            return Err(format!("反引號前導後 preedit 是 {:?}", obs.preedit));
        }
        for key in &plan.keys {
            let obs = self.apply_token(key)?;
            record.push(Self::step_key(key, None, Expect::default()));
            keys.push(key.clone());
            let _ = obs;
        }
        match plan.index {
            None => {
                let obs = self.driver.observation();
                if obs.preedit != target {
                    self.reset_composition()?;
                    return Err(format!(
                        "前導 {} 打完 preedit 是 {:?}，目標 {target:?}",
                        plan.keys.join("+"),
                        obs.preedit
                    ));
                }
                self.commit_enter(target, &mut record, None)?;
                keys.push("Enter".to_string());
                self.steps.append(&mut record);
                Ok(ChunkReport {
                    kind: kind.name().to_string(),
                    target: target.to_string(),
                    method: "prefix".to_string(),
                    reading: None,
                    keys,
                    first_choice: None,
                    selected_index: None,
                    candidate_count: None,
                    candidates: Vec::new(),
                    notes: Vec::new(),
                })
            }
            Some(index) => {
                let (selection, _) = self.select_candidate(
                    index,
                    target,
                    &mut record,
                    Some(format!("前導變體第 {index} 項")),
                )?;
                keys.push(format!("select:{index}"));
                if !record
                    .last()
                    .is_some_and(|step| step.key.as_deref() == Some("Enter"))
                {
                    keys.push("Enter".to_string());
                }
                self.steps.append(&mut record);
                Ok(ChunkReport {
                    kind: kind.name().to_string(),
                    target: target.to_string(),
                    method: "prefix-variant".to_string(),
                    reading: None,
                    keys,
                    first_choice: Some(index == 0),
                    selected_index: Some(selection.index),
                    candidate_count: plan.candidate_count.or(Some(selection.candidate_count)),
                    candidates: plan.candidates.clone(),
                    notes: Vec::new(),
                })
            }
        }
    }
}

/// 前導要試哪些鍵：先猜合理的最後（全形 ASCII 的半形原字元、常見標點），
/// 再逐一試所有可列印 ASCII。
fn guess_prefix_keys(ch: char) -> Vec<char> {
    let mut keys = Vec::new();
    if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
        if let Some(half) = char::from_u32(ch as u32 - 0xFEE0) {
            keys.push(half);
        }
    }
    let common = ",.';:?!()[]-<>/\\=~\"&^_{}|+@#$%*0123456789";
    let mut seen: HashSet<char> = HashSet::new();
    for key in common
        .chars()
        .chain(('!'..='~').filter(|c| !c.is_ascii_alphanumeric()))
    {
        if seen.insert(key) {
            keys.push(key);
        }
    }
    keys.retain(|key| *key != '`' && ('!'..='~').contains(key));
    keys
}

/// 整份 corpus 產生流程共用的狀態（讀音來源、設定、前導標點快取與かな表）。
struct GenerateCtx<'a> {
    readings: &'a Readings,
    options: &'a CorpusOptions,
    punct_plans: HashMap<char, PunctPlan>,
    ka_table: HashMap<String, Vec<String>>,
}

/// 產生單一 segment 的 fixture；成功回傳（fixture、報告）、失敗回傳（原因、目前進度報告）。
fn generate_segment(
    backend: &mut dyn Backend,
    segment: &Segment,
    total: usize,
    ctx: &mut GenerateCtx<'_>,
    source: &CorpusSource,
) -> Result<(Fixture, SegmentReport), Box<SegmentReport>> {
    let readings = ctx.readings;
    let options = ctx.options;
    let ka_table = &ctx.ka_table;
    let punct_plans = &mut ctx.punct_plans;
    let mut report = SegmentReport {
        index: segment.index,
        line: segment.line,
        start: segment.start,
        end: segment.end,
        text: segment.text.clone(),
        status: "failed".to_string(),
        fixture: None,
        chunks: Vec::new(),
        failures: Vec::new(),
    };
    let chunks = plan_chunks(&segment.text, readings);
    if chunks.is_empty() {
        let err = "segment 切不出任何輸入單位".to_string();
        report.failures.push(err);
        return Err(Box::new(report));
    }
    let settings = FixtureSettings::default();
    let transport = match backend.open(&settings, None, &format!("corpus-{}", segment.index)) {
        Ok(transport) => transport,
        Err(err) => {
            report.failures.push(err);
            return Err(Box::new(report));
        }
    };
    let session = match EngineSession::connect(transport, settings.reset_personal()) {
        Ok(session) => session,
        Err(err) => {
            report.failures.push(err);
            return Err(Box::new(report));
        }
    };
    let driver = Driver::new(session, DriverMode::Adapter);
    let mut writer = SegmentWriter {
        driver,
        steps: Vec::new(),
        doc: String::new(),
        chunks: Vec::new(),
        readings,
        options,
        punct_plans,
        ka_table,
    };
    let mut chunk_error: Option<String> = None;
    for chunk in &chunks {
        let result = match chunk.kind {
            ChunkKind::Zh => writer.write_zh(&chunk.target),
            ChunkKind::Ja => writer.write_ja(&chunk.target),
            ChunkKind::Ascii => writer.write_ascii(&chunk.target),
            ChunkKind::Space => writer.write_space(&chunk.target),
            ChunkKind::Punct | ChunkKind::Other => writer.write_punct(&chunk.target, chunk.kind),
        };
        match result {
            Ok(report) => writer.chunks.push(report),
            Err(err) => {
                chunk_error = Some(format!("{:?} {:?}：{err}", chunk.kind.name(), chunk.target));
                break;
            }
        }
    }
    let mut report = SegmentReport {
        chunks: std::mem::take(&mut writer.chunks),
        ..report
    };
    if let Some(err) = chunk_error {
        report.failures.push(err);
        if writer.doc != segment.text {
            report
                .failures
                .push(format!("已送出的文件 {:?} 不是原 segment", writer.doc));
        }
        return Err(Box::new(report));
    }
    // 全部輸入單位都送完：虛擬文件必須等於原 segment。
    if writer.doc != segment.text {
        let err = format!(
            "送完所有輸入單位後文件是 {:?}，原 segment 是 {:?}",
            writer.doc, segment.text
        );
        report.failures.push(err);
        return Err(Box::new(report));
    }
    let fixture_source = Source {
        kind: "corpus".to_string(),
        url: source.url.clone(),
        retrieved: source.retrieved.clone(),
        note: Some(format!(
            "segment {}/{}（行 {}，字元 {}..{}）；來源：{}",
            segment.index + 1,
            total,
            segment.line,
            segment.start,
            segment.end,
            source
                .url
                .clone()
                .or_else(|| source.path.clone())
                .unwrap_or_else(|| source.name.clone())
        )),
    };
    let mut fixture = Fixture::new(
        format!("{}-{}", source.name, segment.index),
        std::mem::take(&mut writer.steps),
        settings,
        DriverMode::Adapter,
    );
    fixture.description = format!(
        "corpus segment：{}",
        segment.text.chars().take(40).collect::<String>()
    );
    fixture.source = Some(fixture_source);
    fixture.expect_document = if options.expect_document {
        Some(segment.text.clone())
    } else {
        None
    };
    report.status = "ok".to_string();
    Ok((fixture, report))
}

/// fixture 寫檔 callback：拿到檔名與 fixture，回傳寫出的路徑（錯誤字串）。
pub type FixtureWriter<'a> = &'a mut dyn FnMut(&str, &Fixture) -> Result<String, String>;

/// 把文字切成 segment、逐段產生 fixture，回傳整份報告。
///
/// `write_fixture` 決定每個成功 segment 的 fixture 要放哪裡（傳 `None` 就只
/// 產生不寫檔）。`source.name` 用作檔名前綴 `<name>-<n>.json`。
pub fn generate_corpus(
    backend: &mut dyn Backend,
    text: &str,
    readings: &Readings,
    source: &CorpusSource,
    options: &CorpusOptions,
    mut write_fixture: Option<FixtureWriter<'_>>,
) -> CorpusReport {
    let segments = segment_text(text, &options.split);
    let total = segments.len();
    let mut ctx = GenerateCtx {
        readings,
        options,
        punct_plans: HashMap::new(),
        ka_table: kana_romaji_table(),
    };
    let mut entries = Vec::new();
    let mut ok = 0usize;
    let mut failed = 0usize;
    for segment in &segments {
        match generate_segment(backend, segment, total, &mut ctx, source) {
            Ok((fixture, mut report)) => {
                if let Some(writer) = write_fixture.as_mut() {
                    let file_name = format!("{}-{}.json", source.name, segment.index);
                    match writer(&file_name, &fixture) {
                        Ok(path) => report.fixture = Some(path),
                        Err(err) => {
                            report.status = "failed".to_string();
                            report.failures.push(format!("寫 fixture 失敗：{err}"));
                            failed += 1;
                            entries.push(report);
                            continue;
                        }
                    }
                }
                ok += 1;
                entries.push(report);
            }
            Err(report) => {
                failed += 1;
                entries.push(*report);
            }
        }
    }
    CorpusReport {
        source: source.clone(),
        chars: text.chars().count(),
        segments: total,
        ok,
        failed,
        warnings: readings.warnings.clone(),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(segments: &[Segment]) -> Vec<&str> {
        segments.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn default_split_cuts_after_punctuation_and_at_newlines() {
        let text = "今天天氣很好，我們去公園。\nHello, world!\n「早安」";
        let segments = segment_text(text, &SplitRules::default());
        assert_eq!(
            texts(&segments),
            vec![
                "今天天氣很好，",
                "我們去公園。",
                "Hello,",
                "world!",
                "「早安」"
            ]
        );
        assert_eq!(segments[0].line, 1);
        assert_eq!(segments[2].line, 2);
        assert_eq!(segments[4].line, 3);
        // 位置是全文的字元索引（去掉頭尾空白後）。
        let chars: Vec<char> = text.chars().collect();
        for segment in &segments {
            let slice: String = chars[segment.start..segment.end].iter().collect();
            assert_eq!(slice, segment.text, "segment {} 的位置", segment.index);
        }
        assert_eq!(segments[1].start, 7);
    }

    #[test]
    fn split_rules_are_configurable() {
        let rules = SplitRules {
            split_after: "。".to_string(),
            split_before: String::new(),
            max_chars: 0,
        };
        let segments = segment_text("一句。二句，三句", &rules);
        assert_eq!(texts(&segments), vec!["一句。", "二句，三句"]);

        let rules = SplitRules {
            split_after: String::new(),
            split_before: String::new(),
            max_chars: 2,
        };
        let segments = segment_text("一二三四五", &rules);
        assert_eq!(texts(&segments), vec!["一二", "三四", "五"]);
    }

    #[test]
    fn opening_brackets_stay_with_the_following_text() {
        let segments = segment_text("天氣（預報）很好", &SplitRules::default());
        assert_eq!(texts(&segments), vec!["天氣", "（預報）", "很好"]);
    }

    #[test]
    fn crlf_counts_as_one_newline() {
        let segments = segment_text("甲\r\n乙\n丙", &SplitRules::default());
        assert_eq!(texts(&segments), vec!["甲", "乙", "丙"]);
        assert_eq!(
            segments.iter().map(|s| s.line).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn zhuyin_keys_match_the_standard_keyboard() {
        assert_eq!(zhuyin_tokens("ㄨㄛˇ").expect("我"), vec!["j", "i", "3"]);
        assert_eq!(
            zhuyin_tokens("ㄐㄧㄣ ㄊㄧㄢ").expect("今天"),
            vec!["r", "u", "p", "Space", "w", "u", "0", "Space"]
        );
        assert_eq!(zhuyin_tokens("ㄇㄚ˙").expect("嗎"), vec!["a", "8", "7"]);
        assert!(zhuyin_tokens("not-zhuyin").is_err());
    }

    #[test]
    fn kana_romaji_round_trips_through_the_engine_state_machine() {
        for (kana, expect_some) in [
            ("きょう", Some("kyou")),
            ("がっこう", None),
            ("しんぶん", None),
            ("べんきょう", None),
            ("こんにちは", None),
            ("コーヒー", Some("ko-hi-")),
            ("んあ", Some("n'a")),
        ] {
            let candidates = kana_romaji_candidates(kana);
            assert!(!candidates.is_empty(), "{kana} 至少要有一組可用的羅馬字");
            for keys in &candidates {
                assert!(romaji_spells(kana, keys), "{kana} ← {keys}");
            }
            if let Some(expected) = expect_some {
                assert!(
                    candidates.iter().any(|keys| keys == expected),
                    "{kana} 的候選 {candidates:?} 應含 {expected}"
                );
            }
        }
        // ん 在母音前要用 n'（nn 會變成 んな）。
        assert!(romaji_spells("んあ", "n'a"));
        assert!(!romaji_spells("んあ", "nna"));
        // 長音符是 `-`。
        assert!(romaji_spells("コーヒー", "ko-hi-"));
        // 片假名也要能反推。
        assert!(!kana_romaji_candidates("コーヒー").is_empty());
    }

    #[test]
    fn plan_chunks_splits_by_language() {
        let mut readings = Readings::default();
        readings
            .zh_words
            .insert("今天".to_string(), vec!["ㄐㄧㄣ ㄊㄧㄢ".to_string()]);
        readings
            .zh_chars
            .insert("天".to_string(), vec!["ㄊㄧㄢ".to_string()]);
        readings
            .ja
            .insert("今日".to_string(), vec!["きょう".to_string()]);
        readings
            .ja
            .insert("はれ".to_string(), vec!["はれ".to_string()]);
        let chunks = plan_chunks("今天 hello，今日はれ", &readings);
        let pairs: Vec<(ChunkKind, &str)> =
            chunks.iter().map(|c| (c.kind, c.target.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                (ChunkKind::Zh, "今天"),
                (ChunkKind::Space, " "),
                (ChunkKind::Ascii, "hello"),
                (ChunkKind::Punct, "，"),
                (ChunkKind::Ja, "今日"),
                (ChunkKind::Ja, "はれ"),
            ]
        );
        // 沒有詞庫詞時單字退回；沒有讀音還是切得出來。
        let chunks = plan_chunks("天", &readings);
        assert_eq!(chunks[0].kind, ChunkKind::Zh);
        assert_eq!(chunks[0].target, "天");
    }

    #[test]
    fn plan_chunks_has_kana_context_uses_japanese_for_han() {
        let mut readings = Readings::default();
        readings
            .zh_chars
            .insert("明".to_string(), vec!["ㄇㄧㄥˊ".to_string()]);
        readings
            .ja
            .insert("明".to_string(), vec!["めい".to_string()]);
        let chunks = plan_chunks("あ明", &readings);
        assert_eq!(
            chunks
                .iter()
                .map(|c| (c.kind, c.target.as_str()))
                .collect::<Vec<_>>(),
            vec![(ChunkKind::Ja, "あ"), (ChunkKind::Ja, "明")]
        );
        let chunks = plan_chunks("明", &readings);
        assert_eq!(chunks[0].kind, ChunkKind::Zh);
    }

    #[test]
    fn readings_load_filtered_from_real_files() {
        // 用資料根的 lexicon 檔（有才有得測；缺資料照測試慣例報）。
        let Some(root) = ht_testdata::root() else {
            ht_testdata::report_missing("缺少資料根：HT_TESTDATA");
            return;
        };
        if !root.join("lexicon").join("chars.tsv").is_file() {
            ht_testdata::report_missing("缺少 lexicon/chars.tsv");
            return;
        }
        let readings = Readings::load(&root, "今天我日本語").expect("載入讀音");
        assert!(
            !readings.zh_chars.get("我").expect("我 有讀音").is_empty(),
            "我 要有讀音"
        );
        if readings.ja.is_empty() {
            assert!(!readings.warnings.is_empty(), "沒有日文讀音要有 warning");
        } else {
            assert!(readings.zh_words.contains_key("今天"), "今天 是詞庫詞");
        }
    }

    #[test]
    fn unicode_prefix_tokens_are_backtick_u_hex_space() {
        assert_eq!(
            unicode_prefix_tokens('の'),
            vec!["`", "u", "3", "0", "6", "e", "Space"]
        );
    }

    #[test]
    fn guess_prefix_keys_tries_halfwidth_first_for_fullwidth() {
        let keys = guess_prefix_keys('，');
        assert_eq!(keys[0], ',');
        assert!(keys.contains(&'.'));
        assert!(!keys.contains(&'`'));
    }
}
