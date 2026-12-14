//! PERF-7：unsafe 區塊必須有 SAFETY 註解（clippy 守門）。
#![warn(clippy::undocumented_unsafe_blocks)]

//! 平台無關的輸入法核心：鍵序列、片段、路徑評分、候選。
//!
//! 這個 crate 不直接呼叫作業系統 API（少數 `std::time`／檔案讀取除外，
//! 見各模組註記）；平台整合由 wrapper 消費回傳的 `Snapshot` 完成，
//! 沒有經 `ht-platform` trait 注入這回事（該抽象已刪，PERF-3）。
//!
//! 本檔只負責宣告 module 與轉出公開型別；各 module 的實作由各自的
//! 移植 task 補上，後續不需要再改動這裡。

pub mod big5;
pub mod candidate;
pub mod candidate_layout;
pub mod composition;
pub mod decode;
pub mod emoji;
pub(crate) mod engine;
pub mod inputstyle;
pub mod ja;
pub mod key;
pub mod lang;
pub mod lattice;
pub mod learn;
pub mod learn_guard;
pub mod lm;
pub mod mixed;
pub mod mixed_latin;
pub mod model_set;
pub mod output;
pub mod personal;
pub mod punct;
pub mod reading;
pub mod score;
pub mod segment;
pub mod session;
pub mod suggest;
pub mod symbols;
#[cfg(test)]
pub(crate) mod test_support;
pub mod vocab;
pub mod zh;
pub mod zhconv;

pub use big5::big5_to_unicode;
pub use candidate::{Candidate, CandidateSource};
pub use composition::{
    AutoRun, CompSegment, Composition, ConvertBackend, ConvertContext, ConvertError, Converted,
    Owner, SegmentMeta, UserMark,
};
pub use decode::{Conversion, EngineError};
pub use key::{Key, KeyCode};
pub use lang::{Lang, Mode};
pub use mixed::{MixedResult, MixedSegment, Router};
pub use output::Snapshot;
pub use segment::{Script, Segment};
pub use session::CORE_VERSION;
