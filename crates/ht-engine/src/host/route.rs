//! 可移植的按鍵路由：這一鍵進不進引擎、走 Key 還是 Literal、還是由宿主處理。
//!
//! 這些決策原本長在 `ht-tsf/src/service.rs`（`wants_key`、`handle_key`、
//! `english_key_policy`、`english_route`、`commit_before_host_key`）與
//! `ht-tsf/src/keys.rs`，只有 Windows 才編得到、只有實機才驗得到。這裡用
//! 不帶平台概念的 [`HostKey`] 重寫成純函式，Linux 直接測：
//!
//! - 英文模式 printable：沒有組字交還宿主、組字中走 Literal、候選窗開著
//!   走 Key（數字選字要進引擎）。
//! - 組字中的 Shift＋字母／數字走字面；標點與符號仍交引擎（反引號前導要
//!   看到那一鍵）。
//! - PageUp／PageDown 不是換頁鍵：交還宿主，但先送出組字。
//! - Ctrl＋標點只有引擎認得的字元才進引擎。
//! - 數字鍵盤與具名鍵在沒有組字時交還宿主。
//! - 沒在組字時只有 idle_keys 列出的鍵先送引擎。
//! - 單按 Shift 切換中英（左右各自可設定、有時間與滑鼠點選的排除條件）。
//!
//! 搬過來的行為與 `ht-tsf` 逐條對齊，`ht-tsf` 這一版還沒改：cutover 之後
//! 它會改成呼叫這裡，刪掉自己那一份（見 `host` 模組文件）。

use ht_core::{Key, KeyCode};

use super::event::{HostKey, KeySource, ShiftSide};
use super::HostConfig;

/// 英文模式這一鍵的文字路徑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnglishRoute {
    /// 不進引擎，直接交還宿主。
    Host,
    /// 送字面，接在既有組字後面。
    Literal,
    /// 送一般語意鍵。
    Key,
}

/// 英文模式可送 Literal 的字面字元：空白（0x20）到 `~`（0x7e）。
pub fn english_printable_char(c: u16) -> Option<char> {
    (0x20..=0x7e).contains(&c).then(|| char::from(c as u8))
}

/// 依外殼狀態決定英文模式的文字路徑。
///
/// `printable` 由呼叫端用實際鍵盤狀態判定；`navigating` 是候選窗或選單開著：
/// 這時 printable 走 Key，數字選字、字母選項才回得到 engine。中文模式一律
/// 回 [`EnglishRoute::Key`]，由組字政策處理。
pub fn english_route(
    english: bool,
    composing: bool,
    printable: bool,
    navigating: bool,
) -> EnglishRoute {
    if !english {
        return EnglishRoute::Key;
    }
    if !composing {
        return EnglishRoute::Host;
    }
    if navigating {
        return EnglishRoute::Key;
    }
    if printable {
        EnglishRoute::Literal
    } else {
        EnglishRoute::Key
    }
}

/// 組字中的 Shift＋鍵要不要走「字面」而不是送給引擎。
///
/// 只有字母與數字走字面：Shift＋A 要留下大寫 `A`，不能讓前面的注音被重新
/// 規劃。標點與符號（`Shift+[` 的 `{`、`Shift+1` 的 `!`）必須送給引擎，
/// 反引號前導的符號表才看得到這一鍵。
pub fn shift_literal(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || !ch.is_ascii_alphanumeric() {
        return None;
    }
    Some(text.to_string())
}

/// 組字中（沒有修飾鍵）要吃的鍵，必須和送出後的結果一致，否則宿主會讓按鍵消失。
///
/// 轉得成協定鍵的鍵核心在組字中都處理；個別鍵的 handled 由核心回報。
pub fn composing_wants(protocol: Option<&str>) -> bool {
    protocol.is_some()
}

/// 組字中要先送出組字、再交給宿主的按鍵（#106）：Ctrl／Alt／Win 組合鍵
/// （單按修飾鍵本身除外），以及轉不成協定按鍵、核心不會處理的鍵。
pub fn commits_before_host_key(key: &HostKey, modified: bool, protocol: Option<&str>) -> bool {
    !key.is_modifier() && !key.is_lock_or_ime() && (modified || protocol.is_none())
}

/// Ctrl＋標點的字元對應鍵名（#168／#231）；不是這幾個字元回 `None`。
pub fn ctrl_punct_name(c: &str) -> Option<&'static str> {
    Some(match c {
        "," => "Ctrl+,",
        "." => "Ctrl+.",
        "'" => "Ctrl+'",
        ";" => "Ctrl+;",
        "?" => "Ctrl+?",
        "!" => "Ctrl+!",
        ":" => "Ctrl+:",
        "(" => "Ctrl+(",
        ")" => "Ctrl+)",
        _ => return None,
    })
}

/// 引擎認得這個 Ctrl＋標點鍵名：最早的六個鍵只要引擎開了 Ctrl 標點，
/// `Ctrl+: ( )` 要引擎的 `ctrl_punctuation_keys` 列了那個字元。
pub fn ctrl_punct_known(key: &str, engine_keys: &str) -> bool {
    match key.strip_prefix("Ctrl+") {
        Some(c) if c.chars().count() == 1 => ",.';?!".contains(c) || engine_keys.contains(c),
        _ => false,
    }
}

/// 協定鍵名轉回核心的語意鍵；不該交給輸入法的鍵回 `None`。
///
/// 與 `ht-tsf` 的 `keys::from_protocol` 同一張對照表：大寫字母是小寫鍵加
/// Shift、`ShiftLeft` 是 Shift＋←、`KP1` 是數字鍵盤的 `1`。
pub fn core_key_from_protocol(key: &str) -> Option<Key> {
    if key == "BackTab" || key == "ShiftTab" {
        return Some(Key::new(KeyCode::ShiftTab, None, false));
    }
    let (base, shift) = match key.strip_prefix("Shift") {
        Some(rest) if !rest.is_empty() => (if rest == "Space" { " " } else { rest }, true),
        _ => (key, false),
    };
    if let Some(rest) = base.strip_prefix("Ctrl+") {
        let ch = single_char(rest)?;
        return Some(Key::new(KeyCode::Char(ch), Some(ch), shift).with_ctrl());
    }
    let code = match base {
        "Enter" => KeyCode::Enter,
        "Escape" => KeyCode::Escape,
        "Backspace" => KeyCode::Backspace,
        "Delete" => KeyCode::Delete,
        "Convert" => KeyCode::Convert,
        "NonConvert" => KeyCode::NonConvert,
        "Tab" => KeyCode::Tab,
        "Left" => KeyCode::ArrowLeft,
        "Right" => KeyCode::ArrowRight,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "PageUp" => KeyCode::PageUp,
        "PageDown" => KeyCode::PageDown,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        " " => KeyCode::Space,
        other => {
            if let Some(n) = other.strip_prefix('F') {
                if let Ok(n) = n.parse::<u8>() {
                    if (1..=24).contains(&n) {
                        return Some(Key::new(KeyCode::F(n), None, shift));
                    }
                }
            }
            let original = other.strip_prefix("KP").unwrap_or(other);
            let ch = single_char(original)?;
            let upper = ch.is_ascii_uppercase();
            let ch = if upper { ch.to_ascii_lowercase() } else { ch };
            if !('!'..='~').contains(&ch) {
                return None;
            }
            return Some(Key::new(KeyCode::Char(ch), Some(ch), shift || upper));
        }
    };
    Some(Key::new(code, None, shift))
}

/// 單一字元；不是剛好一個字元就回 `None`。
fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}

/// 路由時看得到的 host 狀態。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouteState {
    /// 英文模式。
    pub english: bool,
    /// 上一次呈現的畫面在組字。
    pub composing: bool,
    /// 候選窗開著（`navigating`）。
    pub navigating: bool,
    /// 符號／表情選單開著。
    pub menu_open: bool,
}

impl RouteState {
    /// 候選窗或選單開著：英文 printable 這時要走 Key。
    pub fn window_open(self) -> bool {
        self.navigating || self.menu_open
    }
}

/// 這一鍵的路由結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// 不是按鍵事件（停頓、焦點、候選點選、切換模式）。
    None,
    /// 交還宿主；`commit_first` 表示交還之前先把組字送出。
    Pass {
        /// 是否先送出組字（#106）。
        commit_first: bool,
    },
    /// 送一般語意鍵；`protocol` 是協定鍵名。
    Key {
        /// 協定鍵名。
        protocol: String,
    },
    /// 送字面。
    Literal {
        /// 要附加的字面文字。
        text: String,
    },
    /// 命中快捷鍵的 chord。
    Chord {
        /// 正規化 chord。
        chord: String,
        /// 綁定的 action。
        action: String,
    },
    /// 日文變換鍵。
    Convert {
        /// 協定鍵名。
        protocol: String,
    },
    /// Ctrl＋標點。
    CtrlPunct {
        /// 協定鍵名（`Ctrl+,` 這種）。
        protocol: String,
    },
}

impl Route {
    /// 這一鍵是否被輸入法吃掉（不交還宿主）。
    pub fn consumed(&self) -> bool {
        matches!(
            self,
            Route::Key { .. }
                | Route::Literal { .. }
                | Route::Chord { .. }
                | Route::Convert { .. }
                | Route::CtrlPunct { .. }
        )
    }

    /// 路由種類的穩定名稱；trace 與 log 用。
    pub fn as_str(&self) -> &'static str {
        match self {
            Route::None => "none",
            Route::Pass { .. } => "pass",
            Route::Key { .. } => "key",
            Route::Literal { .. } => "literal",
            Route::Chord { .. } => "chord",
            Route::Convert { .. } => "convert",
            Route::CtrlPunct { .. } => "ctrl_punct",
        }
    }

    /// 送進引擎的協定鍵名；不是語意鍵的路由回 `None`。
    pub fn protocol(&self) -> Option<&str> {
        match self {
            Route::Key { protocol }
            | Route::Convert { protocol }
            | Route::CtrlPunct { protocol } => Some(protocol),
            _ => None,
        }
    }
}

/// 這一鍵的路由決策。
///
/// 純函式：只看 host 狀態與設定，不碰 session，也不改任何狀態。順序與
/// `ht-tsf` 的 `OnKeyDown`／`wants_key` 一致，改動前先看那兩段的註解。
pub fn route(key: &HostKey, state: RouteState, config: &HostConfig) -> Route {
    // 英文模式且還有組字：可列印字元送 literal，接在既有組字後面。候選窗
    // 開著時改走 Key（數字選字、字母選項要進 engine）。
    if state.english && state.composing && !key.modifiers.command() && !key.is_modifier() {
        if let Some(text) = key.literal() {
            if english_route(true, true, true, state.window_open()) == EnglishRoute::Literal {
                return Route::Literal { text };
            }
        }
    }
    // Shift＋字母／數字先走字面：先於快捷鍵與「先送出組字」，否則組字區會
    // 消失、A 變成應用程式直接打進文件。
    if state.composing
        && !state.english
        && key.modifiers.shift
        && !key.modifiers.command()
        && !key.is_space()
    {
        if let Some(text) = key.literal().and_then(|text| shift_literal(&text)) {
            return Route::Literal { text };
        }
    }
    // 已綁定的快捷鍵：不是文字輸入，英文模式也一樣。
    if let Some((chord, action)) = bound_chord(key, config) {
        return Route::Chord { chord, action };
    }
    // PageUp／PageDown 不屬於文字輸入：連候選窗／選單開著也交還宿主。
    if key.is_page_key() {
        return Route::Pass {
            commit_first: commits_before_host(key, state, config),
        };
    }
    // 英文模式沒有組字時是純 raw：一般按鍵一律交還宿主。
    if english_route(state.english, state.composing, false, state.window_open())
        == EnglishRoute::Host
    {
        return Route::Pass {
            commit_first: false,
        };
    }
    // Ctrl＋標點：只有中文模式、只有引擎認得的字元。
    if !state.english && key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.win {
        if let Some(name) = ctrl_punct(key) {
            if config.ctrl_punct && ctrl_punct_known(name, &config.ctrl_punct_keys) {
                return Route::CtrlPunct {
                    protocol: name.to_string(),
                };
            }
        }
    }
    // 其他組合鍵與修飾鍵本身：交還宿主（組字中先送出組字）。
    if key.modifiers.command() || key.is_modifier() {
        return Route::Pass {
            commit_first: commits_before_host(key, state, config),
        };
    }
    // 英文模式：組字中的 printable 走 Literal，具名鍵走 Key。
    if state.english {
        let printable = key.literal();
        match english_route(
            true,
            state.composing,
            printable.is_some(),
            state.window_open(),
        ) {
            EnglishRoute::Literal => {
                if let Some(text) = printable {
                    return Route::Literal { text };
                }
            }
            EnglishRoute::Host => {
                return Route::Pass {
                    commit_first: false,
                }
            }
            EnglishRoute::Key => {}
        }
    }
    // 組字中的日文變換鍵（変換／無変換、F6–F10）。
    if state.composing && config.convert_keys && key.is_convert() {
        if let Some(protocol) = key.styled_protocol(config.vocab_keys, config.shift_space) {
            return Route::Convert { protocol };
        }
    }
    let styled = key.styled_protocol(false, config.shift_space);
    // Shift＋空白打全形的風格：先送引擎，由核心決定全半形。
    if styled.as_deref() == Some("ShiftSpace") {
        return Route::Key {
            protocol: "ShiftSpace".to_string(),
        };
    }
    // 選單開著時由選單吃鍵：Tab／Shift+Tab 換分頁、方向鍵移動、數字選字、
    // Enter 插入、Esc 關閉。
    if state.menu_open {
        return match styled {
            Some(protocol) if composing_wants(Some(&protocol)) => Route::Key { protocol },
            _ => Route::Pass {
                commit_first: commits_before_host(key, state, config),
            },
        };
    }
    // 組字中：轉得成協定鍵的都送引擎，個別鍵的 handled 由核心回報。
    if state.composing {
        return match key.styled_protocol(config.vocab_keys, config.shift_space) {
            Some(protocol) if composing_wants(Some(&protocol)) => Route::Key { protocol },
            _ => Route::Pass {
                commit_first: commits_before_host(key, state, config),
            },
        };
    }
    // 沒在組字：數字鍵盤與具名鍵交還宿主。
    if key.source == KeySource::Keypad || key.named.is_some() {
        return Route::Pass {
            commit_first: false,
        };
    }
    // 沒在組字：只有 idle_keys 列出的鍵先送引擎。
    match styled {
        Some(protocol) if config.idle_key(&protocol) => Route::Key { protocol },
        _ => Route::Pass {
            commit_first: false,
        },
    }
}

/// 組字中交還宿主的按鍵要先送出組字（#106）的判定。
fn commits_before_host(key: &HostKey, state: RouteState, config: &HostConfig) -> bool {
    let page = key.is_page_key();
    if !state.composing {
        return false;
    }
    if state.english && !page {
        return false;
    }
    if !page && config.convert_keys && key.is_convert() {
        return false;
    }
    if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.win {
        if let Some(name) = ctrl_punct(key) {
            if config.ctrl_punct && ctrl_punct_known(name, &config.ctrl_punct_keys) {
                return false;
            }
        }
    }
    // PageUp／PageDown 不看協定鍵：它們不再是換頁鍵，先送出組字。
    let protocol = if page {
        None
    } else {
        key.styled_protocol(false, false)
    };
    page || commits_before_host_key(key, key.modifiers.command(), protocol.as_deref())
}

/// Ctrl＋標點的鍵名；只按著 Ctrl（可以加 Shift，沒有 Alt／Win）才算。
fn ctrl_punct(key: &HostKey) -> Option<&'static str> {
    if key.is_modifier() || key.named.is_some() || key.source == KeySource::Keypad {
        return None;
    }
    ctrl_punct_name(&key.text?.to_string())
}

/// 命中的快捷鍵：回傳（正規化 chord、綁定的 action）。
///
/// 修飾鍵本身沒有 chord。設定表是 action → chord（引擎的 `bindings`），這裡
/// 反向比對；同一張表由 `ht-settings` 產生，不另外寫一份 chord 語法。
fn bound_chord(key: &HostKey, config: &HostConfig) -> Option<(String, String)> {
    if key.is_modifier() {
        return None;
    }
    let chord = key.chord()?;
    config
        .keybinds
        .iter()
        .find(|(_, bound)| bound.as_str() == chord)
        .map(|(action, _)| (chord, action.clone()))
}

/// 哪些鍵是單按 Shift 切換中英的設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShiftConfig {
    /// 左 Shift 是否切換。
    pub left: bool,
    /// 右 Shift 是否切換。
    pub right: bool,
    /// 按下到放開的時限（毫秒）。
    pub tap_ms: u64,
}

impl ShiftConfig {
    /// 引擎沒有回報 `shift_tap_ms` 時的單按時限。
    pub const DEFAULT_TAP_MS: u64 = 300;

    /// 這一邊的 Shift 是否切換中英。
    pub fn toggles(self, side: ShiftSide) -> bool {
        match side {
            ShiftSide::Left => self.left,
            ShiftSide::Right => self.right,
        }
    }
}

impl Default for ShiftConfig {
    /// 右 Shift 切換、左 Shift 照系統原本的用途（與 `ht-tsf` 的預設相同）。
    fn default() -> Self {
        Self {
            left: false,
            right: true,
            tap_ms: Self::DEFAULT_TAP_MS,
        }
    }
}

/// 單按 Shift 的狀態機（左右各一份）。
///
/// 連續 TestKeyDown、長按重複及 Shift 組合鍵不切換，按下到放開超過時限
/// （`shift_tap_ms`）也不切換：按著 Shift 猶豫、或 Shift 配合滑鼠選取時不
/// 誤切（#117／#206）。時間與滑鼠狀態由呼叫端帶入，測試不必等真的時鐘。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShiftTap {
    down: bool,
    solo: bool,
    since: u64,
    mouse: u16,
}

impl ShiftTap {
    /// `target`：這一鍵是否為追蹤的那一個 Shift；`now`：事件時間；
    /// `mouse`：當下的滑鼠鍵狀態。
    pub fn observe(&mut self, target: bool, repeat: bool, modified: bool, now: u64, mouse: u16) {
        if target {
            if !self.down && !repeat {
                self.down = true;
                self.solo = !modified;
                self.since = now;
                self.mouse = mouse;
            }
            if modified {
                self.solo = false;
            }
        } else if self.down {
            self.solo = false;
        }
    }

    /// 現在放開是否算單按（不看時間、不改變狀態）。
    pub fn solo(&self, modified: bool, mouse: u16) -> bool {
        self.down && self.solo && !modified && mouse == self.mouse && mouse >> 8 == 0
    }

    /// 現在放開是否算單按，而且按下到現在沒有超過 `limit` 毫秒（不改變狀態）。
    pub fn tap(&self, modified: bool, mouse: u16, now: u64, limit: u64) -> bool {
        self.solo(modified, mouse) && now.saturating_sub(self.since) <= limit
    }

    /// 放開：回傳是否算單按，並重設狀態。時鐘倒退不會溢位。
    pub fn release(&mut self, modified: bool, mouse: u16, now: u64, limit: u64) -> bool {
        let toggle = self.tap(modified, mouse, now, limit);
        *self = Self::default();
        toggle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::event::{Modifiers, NamedKey};

    fn config() -> HostConfig {
        HostConfig::default().with_idle_keys("`abcdefghijklmnopqrstuvwxyz,./;12345")
    }

    fn state(english: bool, composing: bool) -> RouteState {
        RouteState {
            english,
            composing,
            navigating: false,
            menu_open: false,
        }
    }

    #[test]
    fn english_composing_printables_go_literal_and_idle_printables_go_host() {
        let config = config();
        let composing = state(true, true);
        for ch in ['a', 'A', '@', ' '] {
            let key = if ch == ' ' {
                HostKey::named(NamedKey::Space)
            } else {
                HostKey::char(ch)
            };
            assert_eq!(
                route(&key, composing, &config),
                Route::Literal {
                    text: ch.to_string()
                },
                "{ch:?} 在英文組字中要走字面"
            );
        }
        assert_eq!(
            route(&HostKey::char('a'), state(true, false), &config),
            Route::Pass {
                commit_first: false
            },
            "英文模式沒有組字時 printable 交還宿主"
        );
        assert_eq!(
            route(
                &HostKey::char('1'),
                RouteState {
                    navigating: true,
                    ..state(true, true)
                },
                &config
            ),
            Route::Key {
                protocol: "1".to_string()
            },
            "候選窗開著時數字要進引擎選字"
        );
    }

    #[test]
    fn shift_literal_in_chinese_composition_keeps_the_letter() {
        let config = config();
        let composing = state(false, true);
        assert_eq!(
            route(&HostKey::char('A').with_shift(), composing, &config),
            Route::Literal {
                text: "A".to_string()
            }
        );
        assert_eq!(
            route(&HostKey::char('!').with_shift(), composing, &config),
            Route::Key {
                protocol: "!".to_string()
            },
            "Shift＋標點要送引擎，反引號前導才看得到那一鍵"
        );
    }

    #[test]
    fn page_keys_pass_but_commit_the_composition_first() {
        let config = config();
        assert_eq!(
            route(
                &HostKey::named(NamedKey::PageDown),
                state(false, true),
                &config
            ),
            Route::Pass { commit_first: true },
            "PageDown 交還宿主，但組字要先送出"
        );
        assert_eq!(
            route(
                &HostKey::named(NamedKey::PageDown),
                state(false, false),
                &config
            ),
            Route::Pass {
                commit_first: false
            }
        );
    }

    #[test]
    fn idle_keys_decide_whether_a_key_starts_a_composition() {
        let config = config();
        assert_eq!(
            route(&HostKey::char('j'), state(false, false), &config),
            Route::Key {
                protocol: "j".to_string()
            }
        );
        assert_eq!(
            route(&HostKey::char('6'), state(false, false), &config),
            Route::Pass {
                commit_first: false
            },
            "6 不在 idle_keys，沒在組字時交還宿主"
        );
        assert_eq!(
            route(
                &HostKey::named(NamedKey::Enter),
                state(false, false),
                &config
            ),
            Route::Pass {
                commit_first: false
            },
            "具名鍵沒在組字時交還宿主"
        );
        assert_eq!(
            route(&HostKey::char('1').keypad(), state(false, false), &config),
            Route::Pass {
                commit_first: false
            },
            "數字鍵盤交還宿主"
        );
    }

    #[test]
    fn ctrl_punctuation_only_reaches_the_engine_when_enabled() {
        let key = HostKey::char(';').with_ctrl();
        let off = config();
        assert_eq!(
            route(&key, state(false, false), &off),
            Route::Pass {
                commit_first: false
            },
            "引擎沒開 Ctrl 標點時交還宿主"
        );
        let on = config().with_ctrl_punct(true);
        assert_eq!(
            route(&key, state(false, false), &on),
            Route::CtrlPunct {
                protocol: "Ctrl+;".to_string()
            }
        );
        assert_eq!(
            route(&HostKey::char(';').with_ctrl(), state(true, true), &on),
            Route::Pass {
                commit_first: false
            },
            "英文模式沒有 Ctrl 標點"
        );
        assert_eq!(
            route(
                &HostKey::char(';').with_modifiers(Modifiers {
                    ctrl: true,
                    alt: true,
                    ..Modifiers::NONE
                }),
                state(false, false),
                &on
            ),
            Route::Pass {
                commit_first: false
            },
            "AltGr 是 Ctrl＋Alt，不是 Ctrl 標點"
        );
    }

    #[test]
    fn convert_keys_only_apply_while_composing() {
        let config = config();
        assert_eq!(
            route(
                &HostKey::named(NamedKey::Convert),
                state(false, true),
                &config
            ),
            Route::Convert {
                protocol: "Convert".to_string()
            }
        );
        assert_eq!(
            route(
                &HostKey::named(NamedKey::Convert),
                state(false, false),
                &config
            ),
            Route::Pass {
                commit_first: false
            },
            "沒在組字時変換鍵交還宿主"
        );
    }

    #[test]
    fn bound_chords_win_even_in_english_mode() {
        let mut config = config();
        config
            .keybinds
            .insert("symbol_menu".to_string(), "ctrl+alt+;".to_string());
        let key = HostKey::char(';').with_modifiers(Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::NONE
        });
        assert_eq!(
            route(&key, state(true, false), &config),
            Route::Chord {
                chord: "ctrl+alt+;".to_string(),
                action: "symbol_menu".to_string()
            }
        );
    }

    #[test]
    fn modifier_keys_and_command_combinations_pass_after_commit() {
        let config = config();
        assert_eq!(
            route(
                &HostKey::named(NamedKey::Shift(ShiftSide::Right)),
                state(false, true),
                &config
            ),
            Route::Pass {
                commit_first: false
            },
            "修飾鍵本身不算要交還的按鍵"
        );
        assert_eq!(
            route(&HostKey::char('s').with_ctrl(), state(false, true), &config),
            Route::Pass { commit_first: true },
            "組字中的 Ctrl+S 先送出組字再交還宿主"
        );
    }

    #[test]
    fn menu_open_keeps_number_selection_in_the_engine() {
        let config = config();
        let menu = RouteState {
            menu_open: true,
            composing: true,
            ..state(false, true)
        };
        assert_eq!(
            route(&HostKey::char('2'), menu, &config),
            Route::Key {
                protocol: "2".to_string()
            }
        );
        assert_eq!(
            route(&HostKey::named(NamedKey::Enter), menu, &config),
            Route::Key {
                protocol: "Enter".to_string()
            }
        );
    }

    #[test]
    fn protocol_names_round_trip_to_core_keys() {
        assert_eq!(
            core_key_from_protocol("A"),
            Some(Key::new(KeyCode::Char('a'), Some('a'), true))
        );
        assert_eq!(
            core_key_from_protocol("ShiftLeft"),
            Some(Key::new(KeyCode::ArrowLeft, None, true))
        );
        assert_eq!(
            core_key_from_protocol("ShiftSpace"),
            Some(Key::new(KeyCode::Space, None, true))
        );
        assert_eq!(
            core_key_from_protocol("BackTab"),
            Some(Key::new(KeyCode::ShiftTab, None, false))
        );
        assert_eq!(
            core_key_from_protocol("KP1"),
            Some(Key::new(KeyCode::Char('1'), Some('1'), false))
        );
        assert_eq!(
            core_key_from_protocol("Ctrl+;"),
            Some(Key::new(KeyCode::Char(';'), Some(';'), false).with_ctrl())
        );
        assert_eq!(
            core_key_from_protocol("F7"),
            Some(Key::new(KeyCode::F(7), None, false))
        );
        assert_eq!(core_key_from_protocol("Shift"), None);
    }

    #[test]
    fn shift_tap_needs_a_short_solo_press_without_the_mouse() {
        const LIMIT: u64 = ShiftConfig::DEFAULT_TAP_MS;
        let mut tap = ShiftTap::default();
        tap.observe(true, false, false, 0, 0);
        tap.observe(true, false, false, 10, 0); // TestKeyDown 可重複
        tap.observe(true, true, false, 20, 0); // 長按
        assert!(tap.release(false, 0, 100, LIMIT));
        assert!(!tap.release(false, 0, 100, LIMIT), "放開只算一次");

        let mut tap = ShiftTap::default();
        tap.observe(true, false, false, 0, 0);
        tap.observe(false, false, false, 10, 0); // Shift＋字母
        assert!(!tap.release(false, 0, 50, LIMIT));

        let mut tap = ShiftTap::default();
        tap.observe(true, false, false, 0, 0);
        assert!(
            !tap.release(false, 0b1, 100, LIMIT),
            "Shift＋左鍵點選不切換"
        );

        let mut tap = ShiftTap::default();
        tap.observe(true, false, false, 1_000, 0);
        assert!(!tap.release(false, 0, 1_301, LIMIT), "超過時限不切換");
        let mut tap = ShiftTap::default();
        tap.observe(true, false, false, 1_000, 0);
        assert!(tap.release(false, 0, 1_300, LIMIT), "剛好在時限內仍切換");
    }

    #[test]
    fn ctrl_punct_known_follows_the_engine_capability() {
        assert!(ctrl_punct_known("Ctrl+,", ""));
        assert!(ctrl_punct_known("Ctrl+?", ""));
        assert!(!ctrl_punct_known("Ctrl+:", ""));
        assert!(ctrl_punct_known("Ctrl+:", ":"));
        assert!(!ctrl_punct_known("Ctrl+Enter", ""));
    }
}
