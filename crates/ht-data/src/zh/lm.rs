//! `lm.bin` 的零拷貝讀取：unigram 與 bigram。
//!
//! 對照前身 Go `core/lm/compact.go`。詞依字串排序，unigram 用二分搜尋；
//! bigram 依（前詞, 後詞）排序，每筆只存 3 位元組後詞 ID 與 1 位元組量化
//! 機率，前詞的範圍由 `leftStart` 隱含。產品只支援含 bigram 的資料包，
//! `bigrams` 為 0 的 unigram-only 檔會在開啟時被拒絕；`uni()` 保留給
//! bigram 內插使用。

use std::fs::File;
use std::ops::Range;
use std::path::Path;

use memmap2::Mmap;

use super::error::ZhDataError;
use super::format::{
    le_f32, le_u32, partition_point, span, FileInfo, Reader, LM_MAGIC, LM_VERSION,
};

/// 句首的虛擬詞。
pub const BOS: &str = "<s>";
/// 未登錄詞的 unigram 機率。
pub const UNSEEN: f64 = 1e-8;
/// bigram 機率量化的 log10 範圍。
pub const Q_RANGE: f64 = 8.0;

/// 已開啟的注音語言模型。
pub struct Lm {
    map: Mmap,
    /// 開啟期間持有；Windows share mode 與 Linux flock 都綁在這個 handle。
    _file: File,
    strs: Range<usize>,
    off: Range<usize>,
    uni: Range<usize>,
    left_start: Range<usize>,
    right: Range<usize>,
    q: Range<usize>,
    words: usize,
    bigrams: usize,
}

impl Lm {
    /// 開啟並驗證 `lm.bin`，不檢查 manifest。
    pub fn open(path: impl AsRef<Path>) -> Result<Lm, ZhDataError> {
        Lm::open_inner(path.as_ref(), None)
    }

    /// 開啟 `lm.bin`，並比對 manifest 的大小與 SHA-256。
    pub fn open_verified(path: impl AsRef<Path>, info: &FileInfo) -> Result<Lm, ZhDataError> {
        Lm::open_inner(path.as_ref(), Some(info))
    }

    fn open_inner(path: &Path, info: Option<&FileInfo>) -> Result<Lm, ZhDataError> {
        let file = crate::locked_map::open_read_locked(path).map_err(|source| ZhDataError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        // SAFETY: handle 在 Lm 存活期間保持開啟（Windows 拒寫 share、Linux
        // 共享鎖），映射不會被截斷；資料檔是不可變的唯讀內容。
        let map = unsafe { Mmap::map(&file) }.map_err(|source| ZhDataError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if let Some(info) = info {
            verify_image(path, info, &map)?;
        }
        Lm::parse(map, file)
    }

    fn parse(map: Mmap, file: File) -> Result<Lm, ZhDataError> {
        let data: &[u8] = &map;
        let mut reader = Reader::new(data, LM_MAGIC, LM_VERSION)?;
        let strs = span(data, reader.string()?.as_bytes());
        let off = span(data, reader.u32s()?);
        let uni = span(data, reader.f32s()?);
        let left_start = span(data, reader.u32s()?);
        let right = span(data, reader.bytes()?);
        let q = span(data, reader.bytes()?);
        reader.done()?;

        std::str::from_utf8(&data[strs.clone()]).map_err(|_| ZhDataError::InvalidUtf8 {
            what: "詞表區段",
        })?;

        let words = uni.len() / 4;
        if off.len() / 4 != words + 1
            || left_start.len() / 4 != words + 1
            || right.len() != 3 * q.len()
        {
            return Err(ZhDataError::Layout("各欄長度不一致".into()));
        }

        let lm = Lm {
            map,
            _file: file,
            strs,
            off,
            uni,
            left_start,
            right,
            q,
            words,
            bigrams: 0,
        };
        let bigrams = lm.bytes_at(&lm.q).len();
        if lm.left_start(words) as usize != bigrams {
            return Err(ZhDataError::Layout("bigram 索引長度不符".into()));
        }
        if bigrams == 0 {
            return Err(ZhDataError::MissingBigram);
        }
        let mut lm = Lm { bigrams, ..lm };
        lm.validate()?;
        Ok(lm)
    }

    fn validate(&mut self) -> Result<(), ZhDataError> {
        let strs = std::str::from_utf8(self.bytes_at(&self.strs)).map_err(|_| {
            ZhDataError::InvalidUtf8 {
                what: "詞表區段"
            }
        })?;
        let words = self.words;
        if self.off(0) != 0 {
            return Err(ZhDataError::Layout("第一個詞的位移不是 0".into()));
        }
        if self.off(words) as usize != strs.len() {
            return Err(ZhDataError::Layout("最後一個詞的位移不是詞表長度".into()));
        }
        for index in 0..words {
            let start = self.off(index) as usize;
            let end = self.off(index + 1) as usize;
            if start > end || end > strs.len() {
                return Err(ZhDataError::Layout(format!("詞 {index} 的位移超出範圍")));
            }
            // 整段 `strs` 已在 `parse` 驗證是 UTF-8；再確認每個詞的頭尾都
            // 落在字元邊界，`word()` 才能安全地跳過逐次驗證。
            if !strs.is_char_boundary(start) || !strs.is_char_boundary(end) {
                return Err(ZhDataError::Layout(format!(
                    "詞 {index} 的位移不在 UTF-8 邊界"
                )));
            }
            if index > 0 && self.word(index - 1) >= self.word(index) {
                return Err(ZhDataError::Layout("詞表未排序".into()));
            }
        }
        for index in 0..=words {
            if index < words && self.left_start(index) > self.left_start(index + 1) {
                return Err(ZhDataError::Layout("bigram 索引未排序".into()));
            }
            if index >= words {
                continue;
            }
            let from = self.left_start(index) as usize;
            let to = self.left_start(index + 1) as usize;
            for k in from..to {
                let right = self.right_at(k) as usize;
                if right >= words || (k > from && self.right_at(k - 1) as usize >= right) {
                    return Err(ZhDataError::Layout(
                        "bigram 後詞 ID 超出範圍或未排序".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn bytes_at(&self, range: &Range<usize>) -> &[u8] {
        &self.map[range.clone()]
    }

    #[inline]
    fn off(&self, index: usize) -> u32 {
        le_u32(self.bytes_at(&self.off), index)
    }

    #[inline]
    fn left_start(&self, index: usize) -> u32 {
        le_u32(self.bytes_at(&self.left_start), index)
    }

    fn uni_prob(&self, index: usize) -> f32 {
        le_f32(self.bytes_at(&self.uni), index)
    }

    fn right_at(&self, index: usize) -> u32 {
        let bytes = self.bytes_at(&self.right);
        let at = index * 3;
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0])
    }

    #[inline]
    fn word_bytes(&self, index: usize) -> &[u8] {
        let start = self.off(index) as usize;
        let end = self.off(index + 1) as usize;
        &self.map[self.strs.start + start..self.strs.start + end]
    }

    fn word(&self, index: usize) -> &str {
        // SAFETY: `parse` 已驗證整個詞表區段是 UTF-8，`validate` 也確認每個
        // 詞的頭尾都在字元邊界，所以切出來的位元組一定是合法 UTF-8。
        unsafe { std::str::from_utf8_unchecked(self.word_bytes(index)) }
    }

    #[inline]
    fn find(&self, word: &str) -> Option<usize> {
        // 二分搜尋只比位元組，不必每個比較都做一次 UTF-8 驗證。
        let needle = word.as_bytes();
        let index = partition_point(self.words, |index| self.word_bytes(index) < needle);
        (index < self.words && self.word_bytes(index) == needle).then_some(index)
    }

    fn dequantize(q: u8) -> f64 {
        10f64.powf(-(q as f64) / 255.0 * Q_RANGE)
    }

    /// 詞數。
    pub fn words(&self) -> usize {
        self.words
    }

    /// bigram 筆數；開啟時已保證大於 0。
    pub fn bigrams(&self) -> usize {
        self.bigrams
    }

    /// 檔案大小（位元組）。
    pub fn bytes(&self) -> u64 {
        self.map.len() as u64
    }

    /// P(w)；未登錄回傳 [`UNSEEN`]。
    pub fn uni(&self, word: &str) -> f64 {
        match self.find(word) {
            Some(index) => self.uni_prob(index) as f64,
            None => UNSEEN,
        }
    }

    /// P(w | left)；沒有這個 bigram 回傳 0。
    pub fn bi(&self, left: &str, word: &str) -> f64 {
        self.bi_uni(left, word).0
    }

    /// 一次查 `P(w | left)` 與 `P(w)`，共用 `w` 的二分搜尋結果。
    ///
    /// 內插評分每次都要同時拿 bigram 與 unigram；分開呼叫會把同一個詞的
    /// `find` 做兩次。
    pub fn bi_uni(&self, left: &str, word: &str) -> (f64, f64) {
        let Some(right) = self.find(word) else {
            return (0.0, UNSEEN);
        };
        let p_uni = self.uni_prob(right) as f64;
        let Some(left) = self.find(left) else {
            return (0.0, p_uni);
        };
        let from = self.left_start(left) as usize;
        let to = self.left_start(left + 1) as usize;
        if from == to {
            return (0.0, p_uni);
        }
        let offset = from
            + partition_point(to - from, |step| {
                (self.right_at(from + step) as usize) < right
            });
        let p_bi = if offset < to && self.right_at(offset) as usize == right {
            Lm::dequantize(self.bytes_at(&self.q)[offset])
        } else {
            0.0
        };
        (p_bi, p_uni)
    }

    /// 是否有以 `left` 為前詞的 bigram。
    pub fn has_left(&self, left: &str) -> bool {
        match self.find(left) {
            Some(index) => self.left_start(index) != self.left_start(index + 1),
            None => false,
        }
    }

    /// 依詞表順序走訪所有 unigram。
    pub fn unigrams(&self) -> impl Iterator<Item = (&str, f64)> + '_ {
        (0..self.words).map(|index| (self.word(index), self.uni_prob(index) as f64))
    }

    /// 讀過每個記憶體頁一次，讓冷啟動的 mmap page fault 先發生。
    ///
    /// 回傳讀到的位元組和，呼叫端用 [`std::hint::black_box`] 吃掉，避免被
    /// 最佳化掉。頁面大小固定用 4096：一般平台都是這個值或更小，寧可多讀
    /// 幾次也不要漏頁。`validate()` 只碰索引區，`uni` 與 `q` 兩段仍是
    /// 第一次查詢才載入，因此這裡六段都要走。
    pub fn touch_pages(&self) -> usize {
        fn touch(map: &[u8], range: &Range<usize>, sum: &mut usize) {
            let bytes = &map[range.clone()];
            let mut at = 0;
            while at < bytes.len() {
                *sum = sum.wrapping_add(bytes[at] as usize);
                at += 4096;
            }
            if let Some(last) = bytes.last() {
                *sum = sum.wrapping_add(*last as usize);
            }
        }

        let mut sum = 0;
        for range in [
            &self.strs,
            &self.off,
            &self.uni,
            &self.left_start,
            &self.right,
            &self.q,
        ] {
            touch(&self.map, range, &mut sum);
        }
        sum
    }
}

fn verify_image(path: &Path, info: &FileInfo, map: &[u8]) -> Result<(), ZhDataError> {
    if info.size != map.len() as u64 {
        return Err(ZhDataError::ManifestMismatch {
            file: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            field: "size",
            expected: info.size.to_string(),
            actual: map.len().to_string(),
        });
    }
    let actual = super::format::sha256_hex(map);
    if !info.sha256.eq_ignore_ascii_case(&actual) {
        return Err(ZhDataError::ManifestMismatch {
            file: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            field: "sha256",
            expected: info.sha256.clone(),
            actual,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zh::encode::{encode_lm, Builder};

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("ht-data-lm-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).expect("寫入暫存語言模型");
        path
    }

    #[test]
    fn unigram_and_bigram_follow_storage_order() {
        let uni = vec![("你", 0.125), ("愛", 0.25), ("我", 0.5)];
        let bi = vec![("我", "愛", 0.75), ("你", "我", 0.5)];
        let bytes = encode_lm(&uni, &bi);
        let path = write_temp("full", &bytes);
        let lm = Lm::open(&path).unwrap();
        assert_eq!(lm.words(), 3);
        assert_eq!(lm.bigrams(), 2);
        assert!((lm.uni("我") - 0.5).abs() < 1e-6);
        assert!((lm.bi("我", "愛") - 0.75).abs() < 0.05);
        assert!((lm.bi("你", "我") - 0.5).abs() < 0.05);
        assert_eq!(lm.bi("愛", "我"), 0.0);
        assert!(lm.has_left("我"));
        assert!(!lm.has_left("愛"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn unseen_word_returns_unseen_probability() {
        let bytes = encode_lm(&[("你", 0.25), ("我", 0.5)], &[("我", "你", 0.5)]);
        let path = write_temp("unseen", &bytes);
        let lm = Lm::open(&path).unwrap();
        assert_eq!(lm.uni("我"), 0.5);
        assert_eq!(lm.uni("不存在"), UNSEEN);
        assert_eq!(lm.bi("我", "不存在"), 0.0);
        assert_eq!(lm.bigrams(), 1);
        assert!(lm.has_left("我"));
        assert!(!lm.has_left("你"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn unigram_only_model_is_rejected() {
        let bytes = encode_lm(&[("我", 0.5)], &[]);
        let path = write_temp("unigram-only", &bytes);
        let err = Lm::open(&path).err().expect("unigram-only 應被拒絕");
        assert!(
            err.to_string().contains("bigram"),
            "錯誤訊息要指出必須有 bigram：{err}"
        );
        assert!(matches!(err, ZhDataError::MissingBigram));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn unsorted_words_are_rejected() {
        let bytes = encode_lm(&[("我", 0.5), ("你", 0.5)], &[("我", "你", 0.5)]);
        let path = write_temp("unsorted", &bytes);
        assert!(Lm::open(&path).is_err());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn word_offsets_must_fall_on_utf8_boundaries() {
        // `strs` 是合法的 "€"，但兩個詞的位移把它切成單一位元組；舊的
        // unchecked 路徑會把半個字元當成 `&str`。
        let mut builder = Builder::new(LM_MAGIC, LM_VERSION);
        builder
            .string("€")
            .u32s(&[0, 1, 3])
            .f32s(&[0.5, 0.5])
            .u32s(&[0, 0, 1])
            .bytes(&[0, 0, 0])
            .bytes(&[255]);
        let bytes = builder.finish();
        let path = write_temp("bad-boundary", &bytes);
        match Lm::open(&path) {
            Ok(_) => panic!("詞位移不在字元邊界時要拒絕"),
            Err(err) => assert!(matches!(err, ZhDataError::Layout(_)), "{err}"),
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bigram_quantization_keeps_order() {
        let bytes = encode_lm(
            &[("a", 0.5), ("b", 0.5)],
            &[("a", "b", 0.9), ("b", "a", 0.1)],
        );
        let path = write_temp("order", &bytes);
        let lm = Lm::open(&path).unwrap();
        assert!(lm.bi("a", "b") > lm.bi("b", "a"));
        std::fs::remove_file(path).ok();
    }
}
