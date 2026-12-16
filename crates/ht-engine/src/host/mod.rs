//! Engine 自己的 host frontend：跨平台、可測、不依賴 Windows。
//!
//! 方向（使用者已定案）：TSF 變成純 adapter，只取得按鍵事件、執行 TSF／
//! Windows API、渲染候選窗；**其他所有決策都放回 engine 進程**，之後主要
//! 在 Linux 開發與測試。這個模組是第一個垂直切片：按鍵路由、gating、
//! Shift 單按、中英模式與呈現資料都在這裡，Linux 編得過也測得動。
//!
//! # 分層
//!
//! - [`event`]：adapter 送進來的原始事件（按鍵、焦點／欄位、點選、停頓、
//!   組字被宿主終止）。型別可 serde，之後換成跨行程協定不必重寫。
//! - [`route`]：可移植的路由決策。這一鍵進不進 engine、走 `Key` 還是
//!   `Literal`、還是由宿主處理、要不要先送出組字。
//! - [`decide`]：送進核心之後的決策（Enter 兩段式、`handled`、候選點選）。
//!   管線路徑與 host frontend 共用同一份。
//! - [`frame`]：回給 adapter 的結果。`state` 就是協定 `Response::State`，
//!   呈現程式碼與管線共用同一個映射。
//! - [`session`]：`HostSession`，包住 `ht_core::Session`，持有外殼原本自己
//!   保存的狀態（中英模式、Shift 單按、Caps、焦點／欄位、畫面版本）。
//! - [`trace`]：文字 trace 的測試骨架（見下）。
//!
//! # 用 trace 先紅再修
//!
//! 使用者實機回報的 bug，先加一個 trace 讓它在 Linux 變紅，再改引擎：
//!
//! 1. 在 `testdata/host/traces/` 新增一個 JSON（格式見 [`trace`]）。
//! 2. `cargo nextest run -p ht-engine --test host_trace` 會載入整個目錄，
//!    每一步都印出實際值與預期值的差異。
//! 3. 改引擎，直到 trace 綠燈；不需要 Windows 機器、不需要實機 log。
//!
//! 需要真實詞庫的案例照既有慣例走 `HT_TESTDATA`；缺資料時用
//! `ht_testdata::report_missing` 跳過。
//!
//! # 這一版還沒搬的
//!
//! TSF COM 生命週期、`ITfComposition`／caret／edit session、CUAS／IMM32、
//! 候選窗繪製、InputScope 探測本身、隱私判定的探測（只留結果型別
//! [`event::FieldClass`]）、「keydown 吃掉、keyup 也吃掉」的 vk 配對記錄、
//! Windows 的 vk／lParam → [`HostKey`] 轉換（含 Caps、自動重複與時間）。
//!
//! `ht-tsf` 已完成 cutover：它只送 [`HostEvent`] 並照 [`Frame`] 執行，原本
//! 自己那一份決策已刪（`service.rs` 的 `wants_key`／`handle_key`／
//! `english_key_policy`／`commit_before_host_key`、`keys.rs` 的 `ShiftTap`／
//! `named`／`to_key`、`route.rs`、`chord.rs`）。

pub mod decide;
pub mod event;
pub mod frame;
pub mod route;
pub mod session;
pub mod trace;

use std::collections::BTreeMap;

use ht_core::session::{idle_keys, Session, SessionConfig};
use ht_core::zh::keyboard::Keyboard;

pub use decide::{apply_idle, apply_key, apply_select, KeyOutcome, SelectOutcome};
pub use event::{
    FieldClass, FocusObs, HostEvent, HostKey, KeySource, Modifiers, NamedKey, ShiftSide,
};
pub use frame::{Frame, HostAction};
pub use route::{english_route, EnglishRoute, Route, RouteState, ShiftConfig, ShiftTap};
pub use session::{HostSession, Probe};
pub use trace::{run_case, Expect, TraceCase, TraceStep};

/// host frontend 的設定：原本散在 health 與 settings、由外殼自己解讀的欄位。
///
/// 引擎進程內直接由 [`HostConfig::from_effective`] 從生效設定算出，不必再
/// 繞一圈 health 字串；adapter 只送事件，不送這些設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    /// 沒在組字時先送引擎的可見 ASCII（`input_style::idle_keys`）。
    ///
    /// `None` 表示「沒有任何鍵在閒置時先送引擎」：保守、不吞鍵。舊外殼的
    /// 退回路徑（tone keys／starts composition）只在沒有引擎設定時才有意義，
    /// 引擎自己一定算得出來。
    pub idle_keys: Option<String>,
    /// Shift＋空白打全形的風格：`ShiftSpace` 要先送引擎。
    pub shift_space: bool,
    /// 中英切換鍵。
    pub shift: ShiftConfig,
    /// 快捷鍵：action → 正規化 chord（引擎 health 的 `bindings` 同一張表）。
    pub keybinds: BTreeMap<String, String>,
    /// Ctrl＋標點打全形。
    pub ctrl_punct: bool,
    /// 引擎認得的 Ctrl＋標點字元清單（`ctrl_punctuation_keys`）。
    pub ctrl_punct_keys: String,
    /// 可否送 #123 的新鍵名（Shift＋方向鍵／刪除鍵）。
    pub vocab_keys: bool,
    /// 日文變換鍵（変換／無変換、F6–F10）是否可用。
    pub convert_keys: bool,
}

impl Default for HostConfig {
    /// 引擎的保守預設：沒有 idle_keys（不吞任何鍵）、只有右 Shift 切換中英、
    /// 沒有快捷鍵、Ctrl 標點關閉、日文變換鍵可用。
    fn default() -> Self {
        Self {
            idle_keys: None,
            shift_space: false,
            shift: ShiftConfig::default(),
            keybinds: BTreeMap::new(),
            ctrl_punct: false,
            ctrl_punct_keys: String::new(),
            vocab_keys: false,
            convert_keys: true,
        }
    }
}

impl HostConfig {
    /// 從核心 session 的設定推出（idle_keys 由輸入風格算、Ctrl 標點照設定）。
    ///
    /// 中英切換鍵與快捷鍵不在 `SessionConfig` 裡（那是引擎層設定），要用
    /// [`HostConfig::from_effective`] 或 builder 補。
    pub fn from_session(session: &Session) -> Self {
        Self::from_session_config(&session.config_snapshot())
    }

    /// 從一份 `SessionConfig` 推出。
    pub fn from_session_config(config: &SessionConfig) -> Self {
        let style = &config.style;
        Self {
            idle_keys: Some(idle_keys(
                Keyboard::standard(),
                style.mixed_input,
                &style.emoji_shortcut,
            )),
            shift_space: matches!(
                style.rules.shift_space.as_str(),
                "fullwidth" | "space" | "single"
            ),
            ctrl_punct: config.ctrl_punct,
            ctrl_punct_keys: ht_proto::host::DEFAULT_CTRL_PUNCT_KEYS.to_string(),
            vocab_keys: true,
            convert_keys: true,
            ..Self::default()
        }
    }

    /// 從引擎的生效設定推出（含中英切換鍵與快捷鍵）。
    pub fn from_effective(effective: &crate::config::EffectiveSettings) -> Self {
        let toggle = effective.toggle_key.as_str();
        Self {
            idle_keys: Some(idle_keys(
                Keyboard::standard(),
                effective.mixed_input,
                &effective.emoji_shortcut,
            )),
            shift: ShiftConfig {
                left: toggle == "both" || toggle == "left",
                right: toggle == "both" || toggle == "right",
                tap_ms: ShiftConfig::DEFAULT_TAP_MS,
            },
            keybinds: effective.bindings.clone(),
            ctrl_punct: effective.ctrl_punctuation,
            ctrl_punct_keys: effective.ctrl_punctuation_keys.clone(),
            vocab_keys: effective.vocab_keys,
            convert_keys: true,
            shift_space: effective.shift_space,
        }
    }

    /// 指定 idle_keys。
    pub fn with_idle_keys(mut self, keys: impl Into<String>) -> Self {
        self.idle_keys = Some(keys.into());
        self
    }

    /// 指定中英切換鍵。
    pub fn with_shift(mut self, shift: ShiftConfig) -> Self {
        self.shift = shift;
        self
    }

    /// 指定快捷鍵表。
    pub fn with_keybinds(mut self, keybinds: BTreeMap<String, String>) -> Self {
        self.keybinds = keybinds;
        self
    }

    /// 開關 Ctrl＋標點。
    pub fn with_ctrl_punct(mut self, on: bool) -> Self {
        self.ctrl_punct = on;
        self
    }

    /// 指定引擎額外認得的 Ctrl＋標點字元。
    pub fn with_ctrl_punct_keys(mut self, keys: impl Into<String>) -> Self {
        self.ctrl_punct_keys = keys.into();
        self
    }

    /// 開關 #123 的新鍵名。
    pub fn with_vocab_keys(mut self, on: bool) -> Self {
        self.vocab_keys = on;
        self
    }

    /// 開關日文變換鍵。
    pub fn with_convert_keys(mut self, on: bool) -> Self {
        self.convert_keys = on;
        self
    }

    /// 開關 Shift＋空白打全形。
    pub fn with_shift_space(mut self, on: bool) -> Self {
        self.shift_space = on;
        self
    }

    /// 沒在組字時，這個協定鍵名要不要先送引擎。
    pub fn idle_key(&self, protocol: &str) -> bool {
        let Some(keys) = self.idle_keys.as_deref() else {
            return false;
        };
        protocol.chars().count() == 1 && keys.contains(protocol)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_keys_come_from_the_input_style() {
        let mut config = SessionConfig::default();
        config.style.mixed_input = true;
        let host = HostConfig::from_session_config(&config);
        assert!(host.idle_key("j"), "混打時字母先送引擎");
        assert!(host.idle_key("1"), "混打時數字也在 idle_keys");
        assert!(!host.idle_key("Enter"), "具名鍵不是單一字元");
        assert!(!host.idle_key("KP1"), "數字鍵盤的協定名不是單一字元");

        let empty = HostConfig::default();
        assert!(!empty.idle_key("j"), "沒有 idle_keys 時不吞任何鍵");
    }

    #[test]
    fn effective_settings_carry_toggle_keys_and_bindings() {
        let goos = crate::config::platform_goos();
        let mut settings = ht_settings::settings::Settings::default_for_platform(goos);
        settings.toggle_key = "both".to_string();
        let effective =
            crate::config::effective(&settings, &crate::config::Overrides::default(), goos);
        let host = HostConfig::from_effective(&effective);
        assert!(host.shift.left && host.shift.right, "both 表示左右都切換");
        assert_eq!(
            host.keybinds.len(),
            effective.bindings.len(),
            "快捷鍵表原樣帶進 frontend"
        );
        assert!(host.vocab_keys, "引擎認得 #123 新鍵名");
        assert_eq!(host.ctrl_punct_keys, effective.ctrl_punctuation_keys);
        assert!(
            route::ctrl_punct_known("Ctrl+:", &host.ctrl_punct_keys),
            "Ctrl+: ( ) 由設定來源帶進 frontend"
        );
        assert!(!host.shift_space, "預設風格 shift_space=disabled");
    }

    #[test]
    fn effective_settings_carry_shift_space_from_the_active_profile() {
        let goos = crate::config::platform_goos();
        let mut settings = ht_settings::settings::Settings::default_for_platform(goos);
        settings
            .profile_action(
                ht_settings::profiles::ProfileAction::Select,
                "microsoft",
                "",
                goos,
            )
            .expect("選用微軟風格");
        let effective =
            crate::config::effective(&settings, &crate::config::Overrides::default(), goos);
        assert!(effective.shift_space, "微軟風格的 shift_space 是 fullwidth");
        let host = HostConfig::from_effective(&effective);
        assert!(host.shift_space, "Shift+Space 要由設定來源帶進 frontend");
        assert!(host.vocab_keys);
        assert!(route::ctrl_punct_known("Ctrl+:", &host.ctrl_punct_keys));
    }

    #[test]
    fn session_config_carries_host_capabilities() {
        let mut config = SessionConfig::default();
        config.style.rules.shift_space = "fullwidth".to_string();
        config.ctrl_punct = true;
        let host = HostConfig::from_session_config(&config);
        assert!(host.shift_space);
        assert!(host.vocab_keys);
        assert!(host.ctrl_punct);
        assert!(route::ctrl_punct_known("Ctrl+(", &host.ctrl_punct_keys));
    }
}
