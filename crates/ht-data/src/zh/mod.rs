//! 注音資料包：`lexicon.bin`、`lm.bin` 與 `manifest.json`。
//!
//! 對照前身 Go `core/binfmt`、`core/lexicon/compact.go` 與
//! `core/lm/compact.go`。檔案以 `memmap2` 映射，詞條與詞表都直接借用
//! 映射內容；[`Bundle::open`] 會先比對 manifest 的大小與 SHA-256，再驗證
//! 各自格式的魔術字、版本、CRC32 與欄位範圍。

pub mod encode;
pub mod error;
pub mod format;
pub mod ledger;
pub mod lexicon;
pub mod lm;
pub mod merge;

#[cfg(test)]
mod tests;

pub use error::ZhDataError;
pub use format::{
    FileInfo, Manifest, Reader, LEXICON_MAGIC, LEXICON_VERSION, LM_MAGIC, LM_VERSION,
};
pub use ledger::{
    chars_origin_map, check_origins, collect_origins, parse_ledger, validate_ledger,
    words_origin_map, LedgerRow, LICENSE_WHITELIST,
};
pub use lexicon::{
    Entries, EntryView, Lexicon, FLAG_CORRECTION, FLAG_RARE, FLAG_TIER_MASK, FLAG_TIER_SHIFT,
};
pub use lm::{Lm, BOS, UNSEEN};

use std::path::Path;

/// 一份完整載入的注音資料包。
pub struct Bundle {
    /// 詞庫。
    pub lexicon: Lexicon,
    /// unigram 與 bigram 語言模型。
    pub lm: Lm,
    /// 驗證過的 manifest。
    pub manifest: Manifest,
}

impl Bundle {
    /// 從資料目錄載入 `manifest.json`、`lexicon.bin` 與 `lm.bin`。
    ///
    /// 兩個二進位檔都必須符合 manifest 的大小與 SHA-256。
    pub fn open(dir: impl AsRef<Path>) -> Result<Bundle, ZhDataError> {
        let dir = dir.as_ref();
        Bundle::open_split(dir, dir)
    }

    /// 從分開的目錄載入詞典與語言模型。
    ///
    /// 出貨的資料根目錄把詞典放 `build-zh/`、bigram 放 `build-zh-bigram/`：
    /// `manifest.json` 與 `lm.bin` 在 `bigram_dir`，`lexicon.bin` 在
    /// `lexicon_dir`。manifest 仍同時記錄兩個檔案的 size 與 SHA-256。
    pub fn open_split(
        lexicon_dir: impl AsRef<Path>,
        bigram_dir: impl AsRef<Path>,
    ) -> Result<Bundle, ZhDataError> {
        let lexicon_dir = lexicon_dir.as_ref();
        let bigram_dir = bigram_dir.as_ref();
        let manifest = Manifest::load(bigram_dir)?;
        let lexicon_info = manifest
            .file("lexicon.bin")
            .ok_or_else(|| ZhDataError::Layout("manifest 缺少 lexicon.bin 的記錄".into()))?
            .clone();
        let lm_info = manifest
            .file("lm.bin")
            .ok_or_else(|| ZhDataError::Layout("manifest 缺少 lm.bin 的記錄".into()))?
            .clone();
        let lexicon = Lexicon::open_verified(lexicon_dir.join("lexicon.bin"), &lexicon_info)?;
        let lm = Lm::open_verified(bigram_dir.join("lm.bin"), &lm_info)?;
        Ok(Bundle {
            lexicon,
            lm,
            manifest,
        })
    }
}
