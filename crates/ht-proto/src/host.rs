//! Host 事件：外殼 adapter 送進引擎的原始輸入。
//!
//! TSF adapter 只負責取得原始按鍵與焦點觀察；「這一鍵進不進引擎、走 Key
//! 還是 Literal、還是由宿主處理」的決策全部回到 engine。這裡的型別刻意
//! 不帶 Win32 概念（沒有 `vk`、沒有 `lparam`），Linux 也編得過、測得動；
//! 之後換成跨行程協定時，這些型別可以直接 serde 過去。
//!
//! 一個 [`HostKey`] 描述「adapter 看到的那一鍵」，不是 TSF 已決策好的語意
//! 鍵：具名鍵（Enter、PageDown…）與實際產生的字元分開帶，修飾鍵、Caps、
//! 自動重複與鍵盤來源（實體鍵盤／數字鍵盤）各自是欄位。語意鍵要到
//! [`super::route`] 之後才會出現。

use ht_core::KeyCode;
use serde::{Deserialize, Serialize};

/// 左右 Shift。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShiftSide {
    /// 左 Shift。
    Left,
    /// 右 Shift。
    Right,
}

/// 具名鍵。
///
/// 一般字元鍵沒有具名身分（`HostKey::named` 是 `None`，字元放在
/// [`HostKey::text`]）。修飾鍵本身也在這裡：Shift／Ctrl／Alt／Win／Caps
/// 與鎖定鍵都不是文字輸入，路由一律交還宿主。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedKey {
    /// Enter。
    Enter,
    /// Escape。
    Escape,
    /// Backspace。
    Backspace,
    /// Delete。
    Delete,
    /// Tab。
    Tab,
    /// Shift+Tab。
    BackTab,
    /// 向左。
    Left,
    /// 向右。
    Right,
    /// 向上。
    Up,
    /// 向下。
    Down,
    /// PageUp（不是換頁鍵，組字中先送出組字）。
    PageUp,
    /// PageDown（同上）。
    PageDown,
    /// Home。
    Home,
    /// End。
    End,
    /// 空白鍵。
    Space,
    /// 日文「変換」。
    Convert,
    /// 日文「無変換」。
    NonConvert,
    /// F1–F24。
    F(u8),
    /// Shift 本身（單按切換中英）。
    Shift(ShiftSide),
    /// Ctrl 本身。
    Control,
    /// Alt 本身。
    Alt,
    /// Win 本身。
    Win,
    /// Caps Lock 本身。
    CapsLock,
    /// Num Lock 本身。
    NumLock,
    /// Scroll Lock 本身。
    ScrollLock,
    /// かな／IME 控制鍵（`VK_KANA` 這一類）。
    Kana,
}

impl NamedKey {
    /// 協定鍵名；沒有協定名稱的鍵回 `None`。
    ///
    /// 名稱與 `ht-tsf` 的 `keys::to_key` 相同（F 鍵另外組字）；修飾鍵與鎖定
    /// 鍵不在這裡，路由會先擋掉。
    pub fn protocol_name(self) -> Option<&'static str> {
        Some(match self {
            NamedKey::Enter => "Enter",
            NamedKey::Escape => "Escape",
            NamedKey::Backspace => "Backspace",
            NamedKey::Delete => "Delete",
            NamedKey::Tab => "Tab",
            NamedKey::BackTab => "BackTab",
            NamedKey::Left => "Left",
            NamedKey::Right => "Right",
            NamedKey::Up => "Up",
            NamedKey::Down => "Down",
            NamedKey::PageUp => "PageUp",
            NamedKey::PageDown => "PageDown",
            NamedKey::Home => "Home",
            NamedKey::End => "End",
            NamedKey::Space => " ",
            NamedKey::Convert => "Convert",
            NamedKey::NonConvert => "NonConvert",
            NamedKey::F(_)
            | NamedKey::Shift(_)
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::Win
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::Kana => return None,
        })
    }

    /// 修飾鍵或鎖定鍵本身：不是文字輸入，路由一律交還宿主。
    pub fn is_modifier(self) -> bool {
        matches!(
            self,
            NamedKey::Shift(_)
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::Win
                | NamedKey::CapsLock
        )
    }

    /// 鎖定鍵與 IME 控制鍵：組字中直接交還宿主，不先送出組字。
    ///
    /// 對照 `ht-tsf` 的 `keys::is_lock_or_ime`（`VK_CAPITAL`、`0x90`、`0x91`、
    /// `0x15..=0x1f`、`0xe5`）：協定裡有名字的 Convert／NonConvert 也在這一段
    /// 虛擬鍵碼內，所以一樣不算「先送出組字」的鍵。
    pub fn is_lock_or_ime(self) -> bool {
        matches!(
            self,
            NamedKey::CapsLock
                | NamedKey::NumLock
                | NamedKey::ScrollLock
                | NamedKey::Kana
                | NamedKey::Convert
                | NamedKey::NonConvert
        )
    }

    /// 日文變換鍵：変換／無変換與 F6–F10。
    pub fn is_convert(self) -> bool {
        matches!(
            self,
            NamedKey::Convert | NamedKey::NonConvert | NamedKey::F(6..=10)
        )
    }

    /// 這一鍵的語意鍵碼；沒有語意鍵碼的鍵（修飾鍵、鎖定鍵）回 `None`。
    pub fn key_code(self) -> Option<KeyCode> {
        Some(match self {
            NamedKey::Enter => KeyCode::Enter,
            NamedKey::Escape => KeyCode::Escape,
            NamedKey::Backspace => KeyCode::Backspace,
            NamedKey::Delete => KeyCode::Delete,
            NamedKey::Tab => KeyCode::Tab,
            NamedKey::BackTab => KeyCode::ShiftTab,
            NamedKey::Left => KeyCode::ArrowLeft,
            NamedKey::Right => KeyCode::ArrowRight,
            NamedKey::Up => KeyCode::Up,
            NamedKey::Down => KeyCode::Down,
            NamedKey::PageUp => KeyCode::PageUp,
            NamedKey::PageDown => KeyCode::PageDown,
            NamedKey::Home => KeyCode::Home,
            NamedKey::End => KeyCode::End,
            NamedKey::Space => KeyCode::Space,
            NamedKey::Convert => KeyCode::Convert,
            NamedKey::NonConvert => KeyCode::NonConvert,
            NamedKey::F(n) => KeyCode::F(n),
            NamedKey::Shift(_)
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::Win
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::Kana => return None,
        })
    }
}

/// 修飾鍵狀態。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    /// Shift 按著。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shift: bool,
    /// Ctrl 按著。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ctrl: bool,
    /// Alt 按著。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alt: bool,
    /// Win 按著。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub win: bool,
}

impl Modifiers {
    /// 什麼都沒按。
    pub const NONE: Self = Self {
        shift: false,
        ctrl: false,
        alt: false,
        win: false,
    };

    /// 只有 Shift。
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };

    /// 只有 Ctrl。
    pub const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };

    /// 只有 Alt。
    pub const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };

    /// 只有 Win。
    pub const WIN: Self = Self {
        win: true,
        ..Self::NONE
    };

    /// 有 Ctrl／Alt／Win 任一：組合鍵空間，不是文字輸入。
    pub fn command(self) -> bool {
        self.ctrl || self.alt || self.win
    }

    /// 沒有任何修飾鍵（serde 預設值省略用）。
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }
}

/// 按鍵來源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// 實體鍵盤。
    #[default]
    Keyboard,
    /// 數字鍵盤（協定鍵名帶 `KP` 前綴）。
    Keypad,
}

impl KeySource {
    /// 預設來源（serde 省略用）。
    pub fn is_keyboard(&self) -> bool {
        matches!(self, Self::Keyboard)
    }
}

/// 引擎預設認得的 Ctrl＋標點字元清單（health 的 `ctrl_punctuation_keys`）。
///
/// 與 `ht-engine` 生效設定的預設值相同。`ht-tsf` 的測試假引擎（`Scripted`）
/// 用它回 health 與模擬 Ctrl 標點路由，避免各自硬寫窄版清單而與
/// `ht-engine` 的 `host::route` 漂移；新的字元由引擎設定
/// `ctrl_punctuation_keys` 帶進 `HostConfig`。
pub const DEFAULT_CTRL_PUNCT_KEYS: &str = ",.';?!:()";

/// 一個原始按鍵事件。
///
/// `text` 是 adapter 用平台鍵盤狀態轉出來的字元（Windows 的 `ToUnicode`），
/// 已經含 Shift／Caps 的大小寫；引擎路由只把它當「這一鍵產生什麼字」，
/// 大小寫語意由 [`super::route`] 決定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKey {
    /// 具名身分；一般字元鍵是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<NamedKey>,
    /// 這一鍵實際產生的字元。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<char>,
    /// 修飾鍵狀態。
    #[serde(default, skip_serializing_if = "Modifiers::is_none")]
    pub modifiers: Modifiers,
    /// Caps Lock 在這一鍵當下是否鎖定。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caps: bool,
    /// 系統自動重複（按住不放）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    /// 按鍵來源。
    #[serde(default, skip_serializing_if = "KeySource::is_keyboard")]
    pub source: KeySource,
    /// 單調遞增的毫秒時間（單按 Shift 的時限判斷用）。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub time_ms: u64,
    /// 當下滑鼠鍵狀態的低 16 位元；Shift＋點選不算單按。
    ///
    /// 格式與 `ht-tsf` 的 `keys::mouse_state` 相同：每個鍵兩個位元（低位是
    /// 點選計數、高位是正按著）。Linux 測試沒有滑鼠時保持 0。
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub mouse: u16,
}

/// serde 預設值省略：0。
fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// serde 預設值省略：0。
fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

impl Default for HostKey {
    fn default() -> Self {
        Self {
            named: None,
            text: None,
            modifiers: Modifiers::NONE,
            caps: false,
            repeat: false,
            source: KeySource::Keyboard,
            time_ms: 0,
            mouse: 0,
        }
    }
}

impl HostKey {
    /// 具名鍵。
    pub fn named(named: NamedKey) -> Self {
        Self {
            named: Some(named),
            ..Self::default()
        }
    }

    /// 一般字元鍵。
    pub fn char(ch: char) -> Self {
        Self {
            text: Some(ch),
            ..Self::default()
        }
    }

    /// 加上修飾鍵。
    pub fn with_modifiers(mut self, modifiers: Modifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    /// Shift 按著。
    pub fn with_shift(self) -> Self {
        self.with_modifiers(Modifiers::SHIFT)
    }

    /// Ctrl 按著。
    pub fn with_ctrl(self) -> Self {
        self.with_modifiers(Modifiers::CTRL)
    }

    /// Caps Lock 鎖定。
    pub fn with_caps(mut self) -> Self {
        self.caps = true;
        self
    }

    /// 系統自動重複。
    pub fn with_repeat(mut self) -> Self {
        self.repeat = true;
        self
    }

    /// 數字鍵盤來的字元。
    pub fn keypad(mut self) -> Self {
        self.source = KeySource::Keypad;
        self
    }

    /// 指定事件時間（毫秒）。
    pub fn at(mut self, time_ms: u64) -> Self {
        self.time_ms = time_ms;
        self
    }

    /// 指定滑鼠鍵狀態。
    pub fn with_mouse(mut self, mouse: u16) -> Self {
        self.mouse = mouse;
        self
    }

    /// 修飾鍵或鎖定鍵本身。
    pub fn is_modifier(&self) -> bool {
        self.named.is_some_and(NamedKey::is_modifier)
    }

    /// 鎖定鍵或 IME 控制鍵。
    pub fn is_lock_or_ime(&self) -> bool {
        self.named.is_some_and(NamedKey::is_lock_or_ime)
    }

    /// PageUp／PageDown：輸入法不再拿來換頁。
    pub fn is_page_key(&self) -> bool {
        matches!(self.named, Some(NamedKey::PageUp | NamedKey::PageDown))
    }

    /// 空白鍵。
    pub fn is_space(&self) -> bool {
        matches!(self.named, Some(NamedKey::Space))
    }

    /// 日文變換鍵（変換／無変換、F6–F10）。
    pub fn is_convert(&self) -> bool {
        self.named.is_some_and(NamedKey::is_convert)
    }

    /// 這一鍵是哪一邊的 Shift。
    pub fn shift_side(&self) -> Option<ShiftSide> {
        match self.named {
            Some(NamedKey::Shift(side)) => Some(side),
            _ => None,
        }
    }

    /// 這一鍵實際產生的字面文字：空白是 `" "`，其餘只接受可見 ASCII。
    ///
    /// 與 `ht-tsf` 的 `keys::literal` 相同：數字鍵盤的數字也落在同一段。
    pub fn literal(&self) -> Option<String> {
        if self.is_space() {
            return Some(" ".to_string());
        }
        let ch = self.text?;
        let code = u32::from(ch);
        (0x20..=0x7e).contains(&code).then(|| ch.to_string())
    }

    /// 協定鍵名（路由用）；不該交給輸入法的鍵回 `None`。
    ///
    /// 這是 `ht-tsf` 的 `keys::to_key` 加 `styled_key` 的移植：
    /// - 有 Ctrl／Alt／Win 或修飾鍵本身 → `None`。
    /// - 具名鍵用協定名稱；Shift+Tab 是 `BackTab`，組字中 Shift＋方向鍵等
    ///   在 `vocab` 開啟時換成 `ShiftLeft` 這類新鍵名。
    /// - 字面字元照傳（含大小寫）；數字鍵盤帶 `KP` 前綴。
    /// - `shift_space` 開啟且是 Shift＋空白時換成 `ShiftSpace`。
    /// - Caps Lock 只改字面大小寫，路由用的字母一律用基礎小寫。
    pub fn styled_protocol(&self, vocab: bool, shift_space: bool) -> Option<String> {
        if self.modifiers.command() || self.is_modifier() {
            return None;
        }
        let mut protocol = match self.named {
            Some(NamedKey::F(n)) => format!("F{n}"),
            Some(named) => {
                named_with(named.protocol_name()?, self.modifiers.shift, vocab)?.to_string()
            }
            None => {
                let ch = self.text?;
                if self.source == KeySource::Keypad {
                    format!("KP{ch}")
                } else {
                    ch.to_string()
                }
            }
        };
        if protocol == " " && self.modifiers.shift && shift_space {
            protocol = "ShiftSpace".to_string();
        }
        if self.caps && protocol.len() == 1 && protocol.as_bytes()[0].is_ascii_alphabetic() {
            protocol.make_ascii_lowercase();
        }
        Some(protocol)
    }

    /// 這一鍵的正規化 chord；沒有修飾鍵或帶 Win 鍵時回 `None`。
    ///
    /// 只用 `ht-settings` 的同一份正規化（修飾鍵順序固定、字母小寫），不另外
    /// 寫第三份 chord 語法。
    pub fn chord(&self) -> Option<String> {
        if self.modifiers.win
            || !(self.modifiers.shift || self.modifiers.ctrl || self.modifiers.alt)
        {
            return None;
        }
        let key = self.chord_key_name()?;
        Some(
            ht_settings::keybinds::Chord {
                ctrl: self.modifiers.ctrl,
                alt: self.modifiers.alt,
                shift: self.modifiers.shift,
                key,
            }
            .as_str(),
        )
    }

    /// chord 的按鍵名稱（不含修飾鍵）：具名鍵小寫、F 鍵 `f<n>`、字母小寫。
    fn chord_key_name(&self) -> Option<String> {
        if let Some(named) = self.named {
            if let NamedKey::F(n) = named {
                return Some(format!("f{n}"));
            }
            let name = named.protocol_name()?;
            return Some(if name == " " {
                "space".to_string()
            } else {
                name.to_ascii_lowercase()
            });
        }
        let ch = self.text?;
        Some(if ch.is_ascii_alphabetic() {
            ch.to_ascii_lowercase().to_string()
        } else {
            ch.to_string()
        })
    }
}

/// `named_with` 的移植：Shift+Tab 換成 `BackTab`，`vocab` 開啟時把
/// Shift＋方向鍵／刪除鍵換成 #123 的新鍵名。
fn named_with(name: &'static str, shift: bool, vocab: bool) -> Option<&'static str> {
    match name {
        "Tab" if shift => Some("BackTab"),
        n if shift && vocab => Some(vocab_key(n).unwrap_or(n)),
        n => Some(n),
    }
}

/// #123 的新鍵名；不是這四個鍵回 `None`。
fn vocab_key(base: &str) -> Option<&'static str> {
    Some(match base {
        "Left" => "ShiftLeft",
        "Right" => "ShiftRight",
        "Delete" => "ShiftDelete",
        "Backspace" => "ShiftBackspace",
        _ => return None,
    })
}

/// 觀察到的欄位類別（隱私政策）。
///
/// 判定本身（InputScope／TSF 屬性探測）留在 adapter；這裡只帶結果，而且
/// 只有 [`FieldClass::Blocked`] 會讓 frontend 完全停止送鍵與呈現組字
/// （fail-closed）。引擎不提供「放寬」的介面。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldClass {
    /// 一般欄位。
    #[default]
    Normal,
    /// 私密欄位：照常輸入，但不寫入學習資料。
    Private,
    /// 密碼欄位：不送引擎、不呈現組字。
    Blocked,
}

/// 焦點／欄位觀察更新。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusObs {
    /// 目前欄位的類別。
    #[serde(default)]
    pub field: FieldClass,
    /// 目前是否在 TSF 的安全模式（系統要求不處理按鍵）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secure: bool,
    /// 焦點是否還在輸入法身上；`false` 代表失焦。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub focused: bool,
}

impl Default for FocusObs {
    fn default() -> Self {
        Self {
            field: FieldClass::Normal,
            secure: false,
            focused: true,
        }
    }
}

/// serde 的預設值：焦點預設還在。
fn default_true() -> bool {
    true
}

/// serde 的 `skip_serializing_if`：值是 `true` 時省略。
fn is_true(value: &bool) -> bool {
    *value
}

/// 一個 host 事件。
///
/// 事件是 engine 的唯一輸入：adapter 不先做任何「這一鍵要不要送」的判斷。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEvent {
    /// 按下（`OnKeyDown`）。
    Key(HostKey),
    /// 放開（`OnKeyUp`）；只有單按 Shift 切換中英會用到。
    KeyUp(HostKey),
    /// 只問會不會吃（`OnTestKeyDown`）；不改任何狀態。
    Probe(HostKey),
    /// 焦點／欄位觀察更新。
    Focus(FocusObs),
    /// 候選窗點選：帶回畫面版本與候選 id。
    Select {
        /// 畫面上看到的那一版。
        revision: u32,
        /// 候選 id（同一個 revision 內唯一）。
        id: i64,
    },
    /// 停頓（ライブ変換與注音 settle）。
    Idle,
    /// 狀態列／輸入指示器切換中英。
    Toggle,
    /// 宿主終止了組字（`OnCompositionTerminated`）：丟掉組字，不送出。
    CompositionTerminated,
    /// 宿主改寫了組字內容：重新呈現目前狀態。
    CompositionChanged,
}

/// adapter 對這一鍵要做的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostAction {
    /// 不攔截，交還宿主。
    Pass,
    /// 吃掉這一鍵（含已經送出的文字）。
    Consume,
}

impl HostAction {
    /// 是否吃掉這一鍵。
    pub fn consumed(self) -> bool {
        self == HostAction::Consume
    }
}

/// 協定上的 host frame：一個 [`HostEvent`] 的決策與畫面。
///
/// `state` 沿用 [`crate::Response::State`]／[`crate::Response::Committed`] 的
/// 既有形狀（`handled`、`committed`、`candidates`、`segments` 都在裡面），
/// `committed` 是這次要寫進文件的文字（空字串時省略），`route` 是路由種類的
/// 穩定名稱，`revision` 是畫面版本（候選點選要帶回同一個值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostFrame {
    /// 路由種類：`none`、`pass`、`key`、`literal`、`chord`、`convert`、`ctrl_punct`。
    #[serde(default)]
    pub route: String,
    /// adapter 要做的事。
    pub action: HostAction,
    /// 這次要寫進文件的文字；沒有送出時省略。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub committed: String,
    /// 等價的協定狀態（`state` 或 `committed`）。
    pub state: crate::Response,
    /// 畫面版本；候選點選要帶回同一個值。
    #[serde(default)]
    pub revision: u32,
    /// 這一刻的中英模式。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub english: bool,
    /// Probe 專用：`action = pass` 且 adapter 必須先送一次同一個 `Key`
    /// （例如組字中的 PageDown）把目前組字 commit 掉，再交還宿主。
    ///
    /// 只有 [`HostEvent::Probe`] 的回應可能為 `true`；真正的 Key 事件本身
    /// 已經完成「先 commit 再 pass」，這個欄位維持 `false`，避免 adapter
    /// 重複送出。舊 host frame 沒有這個欄位時預設 `false`。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commit_first: bool,
}

impl HostFrame {
    /// 目前組字字串。
    pub fn preedit(&self) -> &str {
        self.inner()
            .and_then(|state| match state {
                crate::Response::State { preedit, .. } => Some(preedit.as_str()),
                _ => None,
            })
            .unwrap_or("")
    }

    /// 候選字面，順序即顯示順序。
    pub fn candidates(&self) -> &[String] {
        self.inner()
            .and_then(|state| match state {
                crate::Response::State { candidates, .. } => Some(candidates.as_slice()),
                _ => None,
            })
            .unwrap_or(&[])
    }

    /// 目前高亮的候選索引。
    pub fn highlighted(&self) -> usize {
        self.inner()
            .and_then(|state| match state {
                crate::Response::State { highlighted, .. } => Some(*highlighted),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// 是否已進入明確的候選選取模式。
    pub fn navigating(&self) -> bool {
        self.inner().is_some_and(|state| {
            matches!(
                state,
                crate::Response::State {
                    navigating: true,
                    ..
                }
            )
        })
    }

    /// 是否正在組字（含候選窗或選單開著、preedit 為空的情況）。
    pub fn composing(&self) -> bool {
        self.inner().is_some_and(|state| match state {
            crate::Response::State {
                preedit,
                candidates,
                menu,
                ..
            } => !preedit.is_empty() || !candidates.is_empty() || menu.is_some(),
            _ => false,
        })
    }

    /// 候選是否全部來自字面（未完成的注音不得被解成漢字）。
    pub fn candidates_all_literal(&self) -> bool {
        self.inner().is_some_and(|state| match state {
            crate::Response::State { details, .. } => {
                !details.is_empty()
                    && details
                        .iter()
                        .all(|detail| detail.source == ht_core::CandidateSource::Literal)
            }
            _ => false,
        })
    }

    /// 引擎是否處理了這一鍵。
    pub fn handled(&self) -> Option<bool> {
        match &self.state {
            crate::Response::State { handled, .. } => *handled,
            crate::Response::Committed { .. } => Some(true),
            _ => None,
        }
    }

    /// 這次送出的文字。
    pub fn committed(&self) -> Option<&str> {
        (!self.committed.is_empty()).then_some(self.committed.as_str())
    }

    /// 協定狀態本體：`Committed` 取 commit 後的狀態。
    fn inner(&self) -> Option<&crate::Response> {
        match &self.state {
            crate::Response::State { .. } => Some(&self.state),
            crate::Response::Committed { post_state, .. } => post_state.as_deref(),
            _ => None,
        }
    }

    /// 反序列化後的不變量驗證。
    ///
    /// `state` 必須是既有形狀的 `state` 或 `committed`；內部再交給
    /// [`crate::Response::validate`]。`committed` 與 `state` 的送出文字必須
    /// 一致（`committed` 為空時不檢查）。
    pub fn validate(&self) -> Result<(), String> {
        if self.commit_first && self.action != HostAction::Pass {
            return Err("commit_first 只適用於 action=pass 的 probe 回應".into());
        }
        match &self.state {
            crate::Response::State { committed, .. } => {
                if !self.committed.is_empty() && committed != &self.committed {
                    return Err("host frame committed 與 state.committed 不一致".into());
                }
            }
            crate::Response::Committed { text, .. } => {
                if !self.committed.is_empty() && text != &self.committed {
                    return Err("host frame committed 與 committed.text 不一致".into());
                }
            }
            _ => return Err("host frame 的 state 必須是 state 或 committed".into()),
        }
        self.state.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_keys_route_through_protocol_names() {
        assert_eq!(
            HostKey::char('h').styled_protocol(false, false).as_deref(),
            Some("h")
        );
        assert_eq!(
            HostKey::char('A')
                .with_shift()
                .styled_protocol(false, false)
                .as_deref(),
            Some("A"),
            "Shift+A 的字面是大寫；語意鍵在協定轉換時才拆成小寫加 shift"
        );
        assert_eq!(
            HostKey::char('A')
                .with_caps()
                .styled_protocol(false, false)
                .as_deref(),
            Some("a"),
            "Caps Lock 的路由鍵一律是基礎小寫"
        );
        assert_eq!(
            HostKey::char('1')
                .keypad()
                .styled_protocol(false, false)
                .as_deref(),
            Some("KP1")
        );
    }

    #[test]
    fn named_keys_use_the_same_protocol_names_as_tsf() {
        assert_eq!(
            HostKey::named(NamedKey::Enter)
                .styled_protocol(false, false)
                .as_deref(),
            Some("Enter")
        );
        assert_eq!(
            HostKey::named(NamedKey::Space)
                .styled_protocol(false, false)
                .as_deref(),
            Some(" ")
        );
        assert_eq!(
            HostKey::named(NamedKey::F(7))
                .styled_protocol(false, false)
                .as_deref(),
            Some("F7")
        );
        assert_eq!(
            HostKey::named(NamedKey::Tab)
                .with_shift()
                .styled_protocol(false, false)
                .as_deref(),
            Some("BackTab")
        );
        assert_eq!(
            HostKey::named(NamedKey::Left)
                .with_shift()
                .styled_protocol(true, false)
                .as_deref(),
            Some("ShiftLeft"),
            "vocab 開啟時組字中的 Shift+← 是新鍵名"
        );
        assert_eq!(
            HostKey::named(NamedKey::Left)
                .with_shift()
                .styled_protocol(false, false)
                .as_deref(),
            Some("Left"),
            "vocab 沒開就維持原本的鍵名"
        );
    }

    #[test]
    fn modifiers_and_shift_space_are_not_plain_keys() {
        assert_eq!(
            HostKey::char('a').with_ctrl().styled_protocol(false, false),
            None,
            "Ctrl 組合鍵不進文字輸入"
        );
        assert_eq!(
            HostKey::named(NamedKey::Shift(ShiftSide::Right)).styled_protocol(false, false),
            None,
            "修飾鍵本身不是文字輸入"
        );
        assert_eq!(
            HostKey::named(NamedKey::Space)
                .with_shift()
                .styled_protocol(false, true)
                .as_deref(),
            Some("ShiftSpace")
        );
        assert_eq!(
            HostKey::named(NamedKey::Space)
                .with_shift()
                .styled_protocol(false, false)
                .as_deref(),
            Some(" ")
        );
    }

    #[test]
    fn literal_is_space_or_visible_ascii_only() {
        assert_eq!(
            HostKey::named(NamedKey::Space).literal().as_deref(),
            Some(" ")
        );
        assert_eq!(HostKey::char('@').literal().as_deref(), Some("@"));
        assert_eq!(
            HostKey::char('\u{4e00}').literal(),
            None,
            "非 ASCII 不是字面"
        );
        assert_eq!(HostKey::named(NamedKey::Enter).literal(), None);
    }

    #[test]
    fn chords_normalize_like_the_engine() {
        assert_eq!(
            HostKey::char(';').with_ctrl().chord().as_deref(),
            Some("ctrl+;")
        );
        assert_eq!(
            HostKey::char('S')
                .with_modifiers(Modifiers {
                    alt: true,
                    shift: true,
                    ..Modifiers::NONE
                })
                .chord()
                .as_deref(),
            Some("alt+shift+s"),
            "修飾鍵順序固定、字母小寫"
        );
        assert_eq!(HostKey::char('s').chord(), None, "沒有修飾鍵不是 chord");
        assert_eq!(
            HostKey::char('s').with_modifiers(Modifiers::WIN).chord(),
            None,
            "帶 Win 的組合不是輸入法快捷鍵"
        );
        assert_eq!(
            HostKey::named(NamedKey::Space)
                .with_ctrl()
                .chord()
                .as_deref(),
            Some("ctrl+space")
        );
        assert_eq!(
            HostKey::named(NamedKey::F(11))
                .with_modifiers(Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Modifiers::NONE
                })
                .chord()
                .as_deref(),
            Some("ctrl+shift+f11")
        );
    }

    #[test]
    fn named_key_classes_match_tsf_tables() {
        assert!(HostKey::named(NamedKey::CapsLock).is_modifier());
        assert!(HostKey::named(NamedKey::Shift(ShiftSide::Left)).is_modifier());
        assert!(!HostKey::named(NamedKey::Enter).is_modifier());
        assert!(HostKey::named(NamedKey::PageDown).is_page_key());
        assert!(HostKey::named(NamedKey::Convert).is_convert());
        assert!(HostKey::named(NamedKey::F(6)).is_convert());
        assert!(!HostKey::named(NamedKey::F(5)).is_convert());
        assert!(HostKey::named(NamedKey::Convert).is_lock_or_ime());
        assert!(!HostKey::named(NamedKey::Enter).is_lock_or_ime());
    }

    #[test]
    fn host_events_serialize_with_a_kind_tag() {
        let key = HostEvent::Key(HostKey::char('j').at(12));
        let value = serde_json::to_value(key).expect("序列化");
        assert_eq!(value["kind"], "key");
        assert_eq!(value["text"], "j");
        assert_eq!(value["time_ms"], 12);

        let event: HostEvent =
            serde_json::from_value(serde_json::json!({"kind": "key", "named": "enter"}))
                .expect("反序列化");
        assert_eq!(event, HostEvent::Key(HostKey::named(NamedKey::Enter)));

        let event: HostEvent =
            serde_json::from_value(serde_json::json!({"kind": "select", "revision": 3, "id": 7}))
                .expect("反序列化");
        assert_eq!(event, HostEvent::Select { revision: 3, id: 7 });
    }
}
