//! 出貨執行檔共用的平台小工具，目前只有 panic hook。
//!
//! 歷史上的 `InputHost`／`Clock`／`Scheduler`／`RecordingHost` 抽象從未有
//! production 消費者（核心回傳 `Snapshot`，wrapper 自行轉換；時間由呼叫端
//! 直接傳入），已於 PERF-3 刪除。`clock`／`headless`／`host` 模組檔案保留
//! 空殼註記，避免刪檔；不要在裡面復活未接線的契約——新平台 adapter 真的
//! 需要共同介面時，依當時實際呼叫點重新設計。

mod clock;
mod headless;
mod host;
mod panic_hook;

pub use panic_hook::install_panic_hook;
