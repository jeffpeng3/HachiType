//! # ht-replay：開發期 replay／fixture runner
//!
//! 把「使用者實際打的按鍵序列」變成 fixture、重播、比對 engine 輸出；也能互動
//! 式照著 wiki 打進去觀察引擎反應。這是**開發工具**：不在 installer／release
//! 出貨清單，CLI bin 標 `required-features = ["dev"]`。
//!
//! 模組：
//!
//! - [`fixture`]：fixture JSON 格式（版本、metadata、steps、expect、
//!   `expect_document`）與驗證。
//! - [`token`]：按鍵 token 語法（字元、具名鍵、修飾鍵、keypad、raw event、
//!   `select`）。
//! - [`transport`]：引擎後端——真 `ht-engine` 子行程（stdio framing）與
//!   in-process `Engine::handle`，以及握手／收線。
//! - [`driver`]：adapter 流程（Probe→Key→KeyUp、`commit_first`、虛擬文件）與
//!   raw 事件模式。
//! - [`runner`]：跑 fixture、比對預期、報表。
//! - [`trace`]：debug 錄製器的 replay trace（JSON／JSONL）格式與重播比對。
//! - [`repl`]：interactive repl 的核心（token → 引擎 → 觀察值 → `:save`）。
//! - [`corpus`]：文字 → 按鍵 → fixture 產生器（切段、讀音、候選非首選紀錄）。
//!
//! 完整說明與例子見 `docs/port/replay.md`。送給引擎的路徑一律是
//! `ht_proto::Request::Host`（真 protocol JSON），不複製引擎的路由／決策。
//!
//! 小心：`ht-replay` 不依賴 wall clock（假時鐘每鍵 +20ms；ライブ変換用明確的
//! `idle` 事件，不 sleep），personal 目錄一律隔離在暫存目錄，不碰使用者資料或
//! repo。

pub mod corpus;
pub mod driver;
pub mod fixture;
pub mod repl;
pub mod runner;
pub mod token;
pub mod trace;
pub mod transport;

pub use corpus::{
    generate_corpus, plan_chunks, segment_text, Chunk, ChunkKind, ChunkReport, CorpusOptions,
    CorpusReport, CorpusSource, JaFallback, Readings, Segment, SegmentReport, SplitRules,
};
pub use driver::{Driver, Observation, Selection, StepRun};
pub use fixture::{DriverMode, Expect, Fixture, FixtureSettings, Source, Step};
pub use repl::{Repl, ReplOptions, ReplOutput};
pub use runner::{fixtures_in_dir, run_fixture, CaseReport, StepReport};
pub use token::{parse_action, Action, KeyToken};
pub use trace::{run_trace, Trace, TraceEvent};
pub use transport::{
    locate_engine, Backend, EngineProcess, EngineSession, InProcessBackend, ProcessBackend,
    Transport,
};
