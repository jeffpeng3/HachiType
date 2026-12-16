//! 按鍵 token：把「使用者的按鍵序列」寫成可讀的一行文字。
//!
//! fixture 的 `key`／`key_up` 欄位與 interactive repl 都吃同一套語法：
//!
//! - 單一字元：`h`、`3`、`A`、`!`、`;`（空白寫 `Space`）。
//! - 具名鍵（不分大小寫）：`Enter`、`Down`、`Up`、`Left`、`Right`、`Tab`、
//!   `BackTab`、`Escape`、`Backspace`、`Delete`、`PageUp`、`PageDown`、
//!   `Home`、`End`、`Space`、`Convert`、`NonConvert`、`F1`–`F24`、
//!   `ShiftLeft`／`ShiftRight`、`Ctrl`、`Alt`、`Win`、`CapsLock`、`NumLock`、
//!   `ScrollLock`、`Kana`。
//! - 修飾鍵前綴：`Shift+`、`Ctrl+`、`Alt+`、`Win+`（順序不拘），例如
//!   `Shift+Enter`、`Ctrl+;`、`Ctrl+Shift+F11`。`Shift+a` 是 adapter 會看到的
//!   那一鍵：字面是大寫 `A`、`modifiers.shift = true`。非字母的 Shift 組合
//!   （例如 `Shift+1` 實際產生 `!`）請直接寫產生的字元 `!`——引擎收到的是
//!   「這一鍵打出什麼字」，不是鍵盤掃描碼。
//! - 數字鍵盤：`KP1`、`KP9`、`KP0`、`KP.`（`source = keypad`）。
//!
//! 時間不在 token 裡：adapter driver 有假時鐘（每一步 +20ms），raw 事件自己
//! 帶 [`ht_proto::HostKey::time_ms`]。token 解析出來的 [`HostKey`] 的
//! `time_ms` 是 0，由 driver 蓋上假時鐘。

use ht_proto::{HostKey, Modifiers, NamedKey, ShiftSide};

/// 修飾鍵前的名稱。
fn modifier_from(name: &str) -> Option<Modifiers> {
    let mut modifiers = Modifiers::NONE;
    match name.to_ascii_lowercase().as_str() {
        "shift" => modifiers.shift = true,
        "ctrl" | "control" => modifiers.ctrl = true,
        "alt" => modifiers.alt = true,
        "win" | "super" | "meta" => modifiers.win = true,
        _ => return None,
    }
    Some(modifiers)
}

/// 具名鍵（不分大小寫）；不是具名鍵回 `None`。
pub fn named_from(name: &str) -> Option<NamedKey> {
    let lower = name.to_ascii_lowercase();
    let named = match lower.as_str() {
        "enter" | "return" => NamedKey::Enter,
        "escape" | "esc" => NamedKey::Escape,
        "backspace" | "bksp" => NamedKey::Backspace,
        "delete" | "del" => NamedKey::Delete,
        "tab" => NamedKey::Tab,
        "backtab" => NamedKey::BackTab,
        "left" => NamedKey::Left,
        "right" => NamedKey::Right,
        "up" => NamedKey::Up,
        "down" => NamedKey::Down,
        "pageup" | "pgup" => NamedKey::PageUp,
        "pagedown" | "pgdn" | "pagedn" => NamedKey::PageDown,
        "home" => NamedKey::Home,
        "end" => NamedKey::End,
        "space" => NamedKey::Space,
        "convert" => NamedKey::Convert,
        "nonconvert" => NamedKey::NonConvert,
        "shiftleft" | "leftshift" | "lshift" | "shift_l" => NamedKey::Shift(ShiftSide::Left),
        "shiftright" | "rightshift" | "rshift" | "shift_r" => NamedKey::Shift(ShiftSide::Right),
        "control" | "ctrl" => NamedKey::Control,
        "alt" => NamedKey::Alt,
        "win" | "super" | "meta" => NamedKey::Win,
        "capslock" | "caps" => NamedKey::CapsLock,
        "numlock" => NamedKey::NumLock,
        "scrolllock" => NamedKey::ScrollLock,
        "kana" => NamedKey::Kana,
        other => {
            if let Some(digits) = other.strip_prefix('f') {
                if let Ok(n) = digits.parse::<u8>() {
                    if (1..=24).contains(&n) && !digits.starts_with('0') {
                        return Some(NamedKey::F(n));
                    }
                }
            }
            return None;
        }
    };
    Some(named)
}

/// 一個使用者按鍵（adapter 看到的那一鍵）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyToken {
    /// 具名身分。
    pub named: Option<NamedKey>,
    /// 這一鍵產生的字元。
    pub text: Option<char>,
    /// 修飾鍵。
    pub modifiers: Modifiers,
    /// Caps Lock 鎖定。
    pub caps: bool,
    /// 數字鍵盤來的。
    pub keypad: bool,
}

impl KeyToken {
    /// 解析一個 token。
    pub fn parse(token: &str) -> Result<Self, String> {
        if token.is_empty() {
            return Err("空的按鍵 token".to_string());
        }
        // 加號本身也是修飾鍵分隔符：單獨一個 `+` 就是按加號（`Ctrl++` 這種
        // 寫法仍不支援，拆出空部件照樣報錯）。
        if token == "+" {
            return Ok(Self {
                named: None,
                text: Some('+'),
                modifiers: Modifiers::NONE,
                caps: false,
                keypad: false,
            });
        }
        let mut parts: Vec<&str> = token.split('+').collect();
        // `Ctrl++` 之類寫法不支援；拆出空部件就是錯字。
        if parts.iter().any(|part| part.is_empty()) {
            return Err(format!(
                "按鍵 token {token:?} 有空的部件（修飾鍵用 `+` 串接）"
            ));
        }
        let key_part = parts.pop().expect("至少一個部件");
        let mut modifiers = Modifiers::NONE;
        for part in parts {
            let Some(extra) = modifier_from(part) else {
                return Err(format!(
                    "按鍵 token {token:?}：{part:?} 不是修飾鍵（Shift／Ctrl／Alt／Win）"
                ));
            };
            modifiers.shift |= extra.shift;
            modifiers.ctrl |= extra.ctrl;
            modifiers.alt |= extra.alt;
            modifiers.win |= extra.win;
        }

        // 數字鍵盤：KP 前綴加數字或小數點。
        if let Some(rest) = key_part.strip_prefix("KP") {
            let mut chars = rest.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if ch.is_ascii_digit() || ch == '.' {
                    return Ok(Self {
                        named: None,
                        text: Some(ch),
                        modifiers,
                        caps: false,
                        keypad: true,
                    });
                }
            }
        }

        // 單一字元鍵：寫的那個字就是 adapter 看到的字面。
        let mut chars = key_part.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if ch == ' ' {
                return Ok(Self {
                    named: Some(NamedKey::Space),
                    text: None,
                    modifiers,
                    caps: false,
                    keypad: false,
                });
            }
            let text = if modifiers.shift && ch.is_ascii_lowercase() {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            return Ok(Self {
                named: None,
                text: Some(text),
                modifiers,
                caps: false,
                keypad: false,
            });
        }

        let Some(named) = named_from(key_part) else {
            return Err(format!(
                "按鍵 token {token:?}：不認識的鍵名 {key_part:?}（單一字元或 Enter／Down／Space 這類具名鍵）"
            ));
        };
        if named.is_modifier() && !modifiers.is_none() {
            return Err(format!(
                "按鍵 token {token:?}：修飾鍵本身不能再加修飾鍵前綴"
            ));
        }
        Ok(Self {
            named: Some(named),
            text: None,
            modifiers,
            caps: false,
            keypad: false,
        })
    }

    /// 轉成協定上的 [`HostKey`]（`time_ms` 留 0，由 driver 蓋時鐘）。
    pub fn to_host_key(self) -> HostKey {
        let key = if let Some(named) = self.named {
            HostKey::named(named)
        } else {
            HostKey::char(self.text.unwrap_or(' '))
        };
        let key = key.with_modifiers(self.modifiers);
        let key = if self.caps { key.with_caps() } else { key };
        if self.keypad {
            key.keypad()
        } else {
            key
        }
    }

    /// 這是不是字元鍵（不是具名鍵）。
    pub fn is_char(&self) -> bool {
        self.named.is_none()
    }
}

/// 一個「該送給引擎的動作」。fixture 的 step 與 repl 的 token 都化簡成這個。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// 使用者按了一鍵（adapter driver 走 Probe→Key→KeyUp；raw 模式只送 Key）。
    Key(KeyToken),
    /// 明確的放開事件。
    KeyUp(KeyToken),
    /// 明確的 Probe 事件（不經 adapter 流程）。
    Probe(KeyToken),
    /// 原樣送出的 host 事件。
    Event(ht_proto::HostEvent),
    /// 從目前候選窗選第 `index` 個（id 與畫面 revision 由 driver 帶入）。
    Select(usize),
}

/// 解析 repl／token 行的語法：比 [`KeyToken`] 多幾種非按鍵／明確事件的寫法。
///
/// - `idle`、`toggle`、`focus`、`blur`、`composition_terminated`、
///   `composition_changed`、`secure`（安全模式焦點）
/// - `key_up:<token>`（例：`key_up:ShiftLeft`）
/// - `probe:<token>`
/// - `select:<index>`
/// - `event:<HostEvent JSON>`（例如 `event:{"kind":"focus","field":"blocked"}`）
pub fn parse_action(token: &str) -> Result<Action, String> {
    let trimmed = token.trim();
    if let Some(rest) = trimmed.strip_prefix("event:") {
        let event: ht_proto::HostEvent =
            serde_json::from_str(rest).map_err(|err| format!("event JSON 解析失敗：{err}"))?;
        return Ok(Action::Event(event));
    }
    if let Some(rest) = trimmed.strip_prefix("key_up:") {
        return Ok(Action::KeyUp(KeyToken::parse(rest.trim())?));
    }
    if let Some(rest) = trimmed.strip_prefix("probe:") {
        return Ok(Action::Probe(KeyToken::parse(rest.trim())?));
    }
    if let Some(rest) = trimmed.strip_prefix("select:") {
        let index: usize = rest
            .trim()
            .parse()
            .map_err(|_| format!("select: 需要非負整數索引，收到 {rest:?}"))?;
        return Ok(Action::Select(index));
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "idle" => return Ok(Action::Event(ht_proto::HostEvent::Idle)),
        "toggle" => return Ok(Action::Event(ht_proto::HostEvent::Toggle)),
        "focus" => {
            return Ok(Action::Event(ht_proto::HostEvent::Focus(
                ht_proto::FocusObs::default(),
            )))
        }
        "blur" => {
            return Ok(Action::Event(ht_proto::HostEvent::Focus(
                ht_proto::FocusObs {
                    focused: false,
                    ..ht_proto::FocusObs::default()
                },
            )))
        }
        "composition_terminated" => {
            return Ok(Action::Event(ht_proto::HostEvent::CompositionTerminated))
        }
        "composition_changed" => return Ok(Action::Event(ht_proto::HostEvent::CompositionChanged)),
        _ => {}
    }
    Ok(Action::Key(KeyToken::parse(trimmed)?))
}

impl KeyToken {
    /// 一個字元要怎麼寫成 token（repl `:type` 與記錄用）。
    pub fn token_for_char(ch: char) -> String {
        if ch == ' ' {
            "Space".to_string()
        } else {
            ch.to_string()
        }
    }
}

impl Action {
    /// 這個動作對應的 [`HostKey`]（只有 Key／KeyUp／Probe 有）。
    pub fn host_key(&self) -> Option<HostKey> {
        match self {
            Action::Key(token) | Action::KeyUp(token) | Action::Probe(token) => {
                Some(token.to_host_key())
            }
            Action::Event(_) | Action::Select(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_tokens_are_literal() {
        let token = KeyToken::parse("h").expect("h");
        assert_eq!(token.to_host_key(), HostKey::char('h'));
        let token = KeyToken::parse("3").expect("3");
        assert_eq!(token.to_host_key(), HostKey::char('3'));
        // `+` 是修飾鍵分隔符，但單獨一個 `+` 是字面加號。
        let token = KeyToken::parse("+").expect("+");
        assert_eq!(token.to_host_key(), HostKey::char('+'));
        assert_eq!(KeyToken::token_for_char('+'), "+");
        assert!(KeyToken::parse("Ctrl++").is_err(), "Ctrl++ 仍不支援");
    }

    #[test]
    fn named_tokens_map_to_host_named_keys() {
        assert_eq!(
            KeyToken::parse("Down").expect("down").to_host_key(),
            HostKey::named(NamedKey::Down)
        );
        assert_eq!(
            KeyToken::parse("enter").expect("enter").to_host_key(),
            HostKey::named(NamedKey::Enter)
        );
        assert_eq!(
            KeyToken::parse("Space").expect("space").to_host_key(),
            HostKey::named(NamedKey::Space)
        );
        assert_eq!(
            KeyToken::parse("F7").expect("f7").to_host_key(),
            HostKey::named(NamedKey::F(7))
        );
        assert_eq!(
            KeyToken::parse("ShiftLeft").expect("lshift").to_host_key(),
            HostKey::named(NamedKey::Shift(ShiftSide::Left))
        );
    }

    #[test]
    fn modifier_prefixes_build_shift_and_chords() {
        let token = KeyToken::parse("Shift+a").expect("Shift+a");
        assert_eq!(token.text, Some('A'));
        assert!(token.modifiers.shift);
        assert_eq!(token.to_host_key(), HostKey::char('A').with_shift());
        let chord = KeyToken::parse("Ctrl+;").expect("Ctrl+;");
        assert!(chord.modifiers.ctrl);
        assert_eq!(chord.to_host_key().chord().as_deref(), Some("ctrl+;"));
        let chord = KeyToken::parse("ctrl+shift+F11").expect("chord");
        assert_eq!(
            chord.to_host_key().chord().as_deref(),
            Some("ctrl+shift+f11")
        );
    }

    #[test]
    fn keypad_tokens_mark_the_source() {
        let token = KeyToken::parse("KP7").expect("KP7");
        assert!(token.keypad);
        assert_eq!(token.to_host_key(), HostKey::char('7').keypad());
    }

    #[test]
    fn unknown_names_are_errors() {
        let err = KeyToken::parse("Nope").expect_err("要失敗");
        assert!(err.contains("不認識的鍵名"), "{err}");
        let err = KeyToken::parse("Hyper+a").expect_err("要失敗");
        assert!(err.contains("不是修飾鍵"), "{err}");
        let err = KeyToken::parse("ShiftLeft+").expect_err("要失敗");
        assert!(err.contains("空的部件"), "{err}");
        assert!(KeyToken::parse("Shift+ShiftLeft").is_err());
    }

    #[test]
    fn repl_tokens_cover_events_and_select() {
        assert_eq!(
            parse_action("idle").expect("idle"),
            Action::Event(ht_proto::HostEvent::Idle)
        );
        assert_eq!(parse_action("select:2").expect("select"), Action::Select(2));
        assert!(matches!(
            parse_action("key_up:ShiftLeft").expect("key up"),
            Action::KeyUp(KeyToken {
                named: Some(NamedKey::Shift(ShiftSide::Left)),
                ..
            })
        ));
        let event = parse_action(r#"event:{"kind":"focus","field":"blocked"}"#).expect("event");
        assert_eq!(
            event,
            Action::Event(ht_proto::HostEvent::Focus(ht_proto::FocusObs {
                field: ht_proto::FieldClass::Blocked,
                ..ht_proto::FocusObs::default()
            }))
        );
    }
}
