//! `ht-tsf`：照 0c 架構完整重做 TSF 的外殼。
//!
//! 目前階段（T6）已具備：T1a 的 `session` 與 State→Snapshot 轉換層、T1b 的
//! `ipc`／`keys`、T5 的 `edit`、T7a 的 `privacy`，以及本階段的 `service`（TIP
//! 狀態機、Present、兩條 su 硬要求）與 `langbar`（完整 ITfLangBarItemButton）。
//!
//! 非 Windows 平台只編 `session` 與 `log`，讓 Linux CI 的 `cargo check --workspace`
//! 不被 Windows API 擋住。共用的註冊常式放在 `ht-tsf-register`；COM DLL 的
//! 進入點與 class factory 在 `ht-tsf-dll`（只產 cdylib），本 crate 只產 rlib。
//! 舊版 TSF 已移除。

pub mod session;

/// 測試用的 mock 引擎後端：只記錄請求、回傳測試排定的回應（不模擬引擎決策）。
#[cfg(test)]
mod mock_backend;

/// 連線世代、重啟期限與失敗分類；正式路徑由 `ipc::Client` 持有。
///
/// `Transport` 的簽名會用到 [`conn_state::ConnState`]，但欄位不對外開放；
/// 這裡只藏文件，不把它當成穩定的公開 API。
#[doc(hidden)]
pub mod conn_state;

/// 焦點重設的清除集合（Linux 也編、也測）。
#[cfg(any(windows, test))]
pub(crate) mod focus_clear;

/// 讀不到 InputScope 屬性時的欄位政策（Linux 也編、也測）。
#[cfg(any(windows, test))]
pub(crate) mod field_policy;

/// 熱鍵取得焦點文件的決策（Linux 也編、也測）。
pub mod hotkey_focus;

/// 全域快捷鍵：設定 → `RegisterHotKey` → engine `Request::Key`。
///
/// chord 解析與註冊清單在 Linux 也編、也測；訊息視窗只在 Windows 編譯。
pub mod hotkey;

/// 逾時重試政策：單次 I/O 逾時與整體期限分開（Linux 也編、也測）。
#[cfg(any(windows, test))]
pub(crate) mod ipc_retry;

/// 請求的整體預算分類（Linux 也編、也測）。
#[cfg(any(windows, test))]
pub(crate) mod ipc_budget;

/// 視窗回呼的 panic 防護（Linux 也編、也測）。
#[cfg(any(windows, test))]
pub(crate) mod window_guard;

/// 引擎 pipe 名稱：與 `ht-transport` 共用同一份解析規則（Linux 也編、也測）。
pub mod pipe;

/// 候選窗的純版面（Linux 也編、也測）。
pub mod candidate_layout;

/// 輸入指示器的純狀態：圖示文字、提示與選單（Linux 也編、也測）。
pub mod indicator;

/// 候選窗呈現失敗的重試上限與軟體繪製退回（Linux 也編、也測）。
pub mod render_fallback;

/// 診斷紀錄、COM 邊界 `guarded`、物件計數。T7a 的過渡實作在 T6 改接這裡。
pub mod log;

/// debug build 的 TSF 錄製器（`HT_TSF_TRACE_PATH` → `ht-replay` trace JSONL）。
///
/// **release 建置不編譯這個模組**（`debug_assertions`），`service`／`session`
/// 的 hook 也跟著消失。非 Windows 只在測試裡編（Linux 跑 writer 單元測試）。
#[cfg(all(any(windows, test), debug_assertions))]
pub mod recorder;

// 讓起始自 0c 移植、之後大幅改寫的模組維持 `crate::guarded()` / `crate::object_created()` 的寫法。
#[cfg(windows)]
#[allow(unused_imports)]
pub(crate) use log::{guarded, object_created, object_destroyed};

#[cfg(windows)]
pub mod candidate;
#[cfg(windows)]
pub mod caret;
#[cfg(windows)]
pub mod displayattr;
#[cfg(windows)]
pub mod edit;
#[cfg(windows)]
pub mod guids;
#[cfg(windows)]
pub mod ipc;
#[cfg(windows)]
pub mod ipc_transport;
#[cfg(windows)]
pub mod keys;
#[cfg(windows)]
pub mod langbar;
#[cfg(windows)]
pub mod msctf;
pub(crate) mod pending;
#[cfg(windows)]
pub mod privacy;
#[cfg(windows)]
pub mod service;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod ui_message;
#[cfg(windows)]
pub mod ui_window;
#[cfg(windows)]
pub mod window_destroy;

pub use session::{
    response_to_reply, state_to_snapshot_value, to_ht_request, Client, Mode, Segment, Session,
    Snapshot, Transport, PROTOCOL_VERSION,
};

// T7b：UIElement（候選窗）與 IMM32 相容層。
#[cfg(windows)]
pub mod cuas;
#[cfg(windows)]
pub mod uielement;

// T8a 的 host 測試模組宣告在 service.rs 末端：它們要注入 TextService 的私有 State，
// 必須是 service 模組的子模組（見 service.rs 的 #[cfg(test)] #[path] mod 宣告）。

// host 測試共用一把序列化鎖：privacy 的 cache／epoch 與 hotkey 的註冊狀態是行程全域，
// Windows 的 focus 測試還會建真正的訊息視窗，平行執行會互相干擾。
#[cfg(test)]
mod host_test_lock;
