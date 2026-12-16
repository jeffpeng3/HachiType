//! Windows 按鍵事件 → 協定 [`HostKey`] 的 adapter 轉換。
//!
//! 這裡只做「adapter 才看得到的事」：虛擬鍵碼、`lParam`、執行緒的鍵盤狀態、
//! `ToUnicode`、Caps Lock、數字鍵盤與滑鼠鍵狀態。**路由決策不在這個檔案**：
//! 這一鍵進不進引擎、走 Key 還是 Literal、還是由宿主處理、要不要先送出組字、
//! 中英模式與 Shift 單按，全部由引擎的 host frontend（`ht_engine::host`）決定。
//!
//! 具名鍵（Enter、PageDown…）與實際產生的字元分開帶：引擎用
//! [`HostKey::styled_protocol`] 轉成協定鍵名，`text` 是 `ToUnicode` 的結果
//! （已含 Shift／Caps 的大小寫）。
//!
//! 留在這個檔案的其他東西是 adapter 的例外：全域快捷鍵的 `RegisterHotKey`
//! 比對、IMM32 重排的按鍵白名單、切換簡體字的 `Ctrl+Shift+F11`、以及
//! 「TestKeyDown 說吃、OnKeyDown 沿用同一個決定」的 [`Tested`]。

use ht_proto::host::{HostKey, KeySource, Modifiers, NamedKey, ShiftSide};
use ht_proto::{Key, KeyCode};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardState, ToUnicode, VK_BACK, VK_CAPITAL, VK_CONTROL,
    VK_CONVERT, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F24,
    VK_HOME, VK_KANA, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_NONCONVERT, VK_NUMLOCK, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT,
    VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

pub fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

/// Caps Lock 是否鎖定（這個執行緒收到按鍵當下的狀態，#173）。不看鍵盤燈號。
pub fn caps_lock_on() -> bool {
    unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 1 != 0 }
}

/// 系統的輸入法開關熱鍵（Ctrl＋Space）是否按著：鍵盤開關 compartment 改變時用來分辨使用者按的熱鍵，
/// 與 TIP 啟用、換程式時系統的重設（#117）。Ctrl 看這個執行緒的按鍵狀態（只有前景、收到按鍵的執行緒才是按著），
/// Space 在熱鍵觸發時執行緒狀態可能還沒更新，所以也看實體按鍵狀態。
pub fn ctrl_space_down() -> bool {
    unsafe {
        GetKeyState(VK_CONTROL.0 as i32) < 0
            && (GetKeyState(VK_SPACE.0 as i32) < 0 || GetAsyncKeyState(VK_SPACE.0 as i32) < 0)
    }
}

/// Ctrl、Alt、Win（左右任一）目前是否按著（這個執行緒收到按鍵當下的狀態）。
pub fn modifier_down() -> bool {
    let (ctrl, alt, win) = ctrl_alt_win();
    ctrl || alt || win
}

/// Ctrl、Alt、Win（左右任一）目前是否按著（這個執行緒收到按鍵當下的狀態）。
pub fn ctrl_alt_win() -> (bool, bool, bool) {
    unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
            GetKeyState(VK_LWIN.0 as i32) < 0 || GetKeyState(VK_RWIN.0 as i32) < 0,
        )
    }
}

/// 修飾鍵狀態（協定的 [`Modifiers`]）。
fn modifiers() -> Modifiers {
    let (ctrl, alt, win) = ctrl_alt_win();
    Modifiers {
        shift: shift_down(),
        ctrl,
        alt,
        win,
    }
}

pub fn is_modifier(vk: u32) -> bool {
    let v = vk as u16;
    [
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
        VK_CAPITAL,
    ]
    .iter()
    .any(|k| k.0 == v)
}

/// 這一鍵是左或右 Shift（`VK_SHIFT` 由掃描碼分左右）；都不是回傳 None。
/// 只帶修飾狀態、不可能被輸入法吃掉、也不必送進引擎的鍵。
///
/// Shift 不算：引擎要在 Shift 按下時記下時間，單按放開才切換中英。
pub fn is_pure_modifier(vk: u32) -> bool {
    is_modifier(vk) && shift_side(vk, 0).is_none()
}

pub fn shift_side(vk: u32, lparam: isize) -> Option<ShiftSide> {
    let scan = ((lparam >> 16) & 0xff) as u16;
    match vk as u16 {
        v if v == VK_RSHIFT.0 => Some(ShiftSide::Right),
        v if v == VK_LSHIFT.0 => Some(ShiftSide::Left),
        v if v == VK_SHIFT.0 && scan == 0x36 => Some(ShiftSide::Right),
        v if v == VK_SHIFT.0 => Some(ShiftSide::Left),
        _ => None,
    }
}

/// 具名鍵；不是具名鍵回傳 None。
///
/// 名字與引擎的 [`NamedKey`] 同一套；轉不成具名鍵的字元鍵由
/// [`HostKey::text`] 帶字元。
pub fn named_key(vk: u32, lparam: isize) -> Option<NamedKey> {
    if let Some(side) = shift_side(vk, lparam) {
        return Some(NamedKey::Shift(side));
    }
    let v = vk as u16;
    Some(match v {
        x if x == VK_RETURN.0 => NamedKey::Enter,
        x if x == VK_ESCAPE.0 => NamedKey::Escape,
        x if x == VK_BACK.0 => NamedKey::Backspace,
        x if x == VK_DELETE.0 => NamedKey::Delete,
        x if x == VK_TAB.0 => NamedKey::Tab,
        x if x == VK_LEFT.0 => NamedKey::Left,
        x if x == VK_RIGHT.0 => NamedKey::Right,
        x if x == VK_UP.0 => NamedKey::Up,
        x if x == VK_DOWN.0 => NamedKey::Down,
        x if x == VK_PRIOR.0 => NamedKey::PageUp,
        x if x == VK_NEXT.0 => NamedKey::PageDown,
        x if x == VK_HOME.0 => NamedKey::Home,
        x if x == VK_END.0 => NamedKey::End,
        x if x == VK_SPACE.0 => NamedKey::Space,
        // 日文變換鍵（T15）：引擎依設定決定要不要處理，adapter 只送出鍵。
        x if x == VK_CONVERT.0 => NamedKey::Convert,
        x if x == VK_NONCONVERT.0 => NamedKey::NonConvert,
        x if x == VK_KANA.0 => NamedKey::Kana,
        x if x == VK_CONTROL.0 || x == VK_LCONTROL.0 || x == VK_RCONTROL.0 => NamedKey::Control,
        x if x == VK_MENU.0 || x == VK_LMENU.0 || x == VK_RMENU.0 => NamedKey::Alt,
        x if x == VK_LWIN.0 || x == VK_RWIN.0 => NamedKey::Win,
        x if x == VK_CAPITAL.0 => NamedKey::CapsLock,
        x if x == VK_NUMLOCK.0 => NamedKey::NumLock,
        x if x == VK_SCROLL.0 => NamedKey::ScrollLock,
        vk if (VK_F1.0..=VK_F24.0).contains(&vk) => NamedKey::F((vk - VK_F1.0 + 1) as u8),
        _ => return None,
    })
}

/// 這一鍵實際產生的字面文字；空白是 `" "`，其餘只接受可見 ASCII。
///
/// [`literal`] 走的是 `ToUnicode`，所以 Shift+A 是 `"A"`、Shift+1 是 `"!"`，
/// 不受中文模式的注音鍵盤排列影響。
pub fn literal(vk: u32, lparam: isize, caps_lock: bool) -> Option<String> {
    if is_space_key(vk) {
        return Some(" ".into());
    }
    printable(vk, lparam, caps_lock)
}

/// 這一鍵是不是空白鍵。
pub fn is_space_key(vk: u32) -> bool {
    vk as u16 == VK_SPACE.0
}

/// 依目前鍵盤狀態把虛擬鍵轉成字元；接受空白到可見 ASCII（0x20–0x7e）。
///
/// Caps Lock 一律照鍵盤狀態（#168 反轉）：開著時字母是大寫字面，中文／混合模式也一樣，
/// 不因模式消掉鎖定位元。標點、數字與 Shift 符號不受 Caps Lock 影響。
/// `caps_lock` 只保留呼叫端的模式語意，不再改變大小寫。
pub fn printable(vk: u32, lparam: isize, _caps_lock: bool) -> Option<String> {
    let mut state = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut state).is_err() {
            return None;
        }
    }
    printable_with(vk, lparam, &mut state)
}

/// [`printable`] 用指定的鍵盤狀態轉換（測試走同一條路）。
pub fn printable_with(vk: u32, lparam: isize, state: &mut [u8; 256]) -> Option<String> {
    let scan = ((lparam >> 16) & 0xff) as u32;
    // 不讓 Ctrl／Alt 影響轉換（組合鍵在引擎路由擋掉；Ctrl＋標點要的是
    // 不按 Ctrl 時的字元）
    for k in [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
    ] {
        state[k.0 as usize] = 0;
    }
    unsafe {
        let mut buf = [0u16; 8];
        // 0x4：不改變鍵盤的 dead-key 狀態（Windows 10 1607+）
        let n = ToUnicode(vk, scan, Some(state), &mut buf, 0x4);
        if n != 1 {
            return None;
        }
        visible_ascii(buf[0]).map(|ch| ch.to_string())
    }
}

/// 可送給引擎的字面字元：空白（0x20）到 `~`（0x7e）。
fn visible_ascii(c: u16) -> Option<char> {
    (0x20..=0x7e).contains(&c).then(|| char::from(c as u8))
}

/// 數字鍵盤的數字與運算鍵（VK_NUMPAD0–9、VK_MULTIPLY…VK_DIVIDE）；NumLock 關閉時系統改送方向鍵等，不在此列。
pub fn is_keypad(vk: u32) -> bool {
    (0x60..=0x6f).contains(&vk)
}

/// 這一鍵與執行緒的鍵盤狀態轉成協定的 [`HostKey`]。
///
/// 這是 adapter 唯一允許做的按鍵轉換：具名鍵身分、`ToUnicode` 的結果、
/// 修飾鍵、Caps Lock、自動重複、鍵盤來源、時間與滑鼠鍵狀態。
pub fn host_key(vk: u32, lparam: isize) -> HostKey {
    let mut state = [0u8; 256];
    let printable = unsafe {
        GetKeyboardState(&mut state)
            .is_ok()
            .then(|| literal_with(vk, lparam, &mut state))
            .flatten()
    };
    host_key_from(vk, lparam, named_key(vk, lparam), printable)
}

/// [`host_key`] 的本體：轉換結果由呼叫端帶入，測試不必碰真的鍵盤狀態。
fn host_key_from(vk: u32, lparam: isize, named: Option<NamedKey>, text: Option<String>) -> HostKey {
    HostKey {
        named,
        text: text.and_then(|text| {
            let mut chars = text.chars();
            let ch = chars.next()?;
            chars.next().is_none().then_some(ch)
        }),
        modifiers: modifiers(),
        caps: caps_lock_on(),
        // lParam 的第 30 位：這個鍵原本就按著（自動重複）。
        repeat: lparam & (1 << 30) != 0,
        source: if is_keypad(vk) {
            KeySource::Keypad
        } else {
            KeySource::Keyboard
        },
        time_ms: now_ms(),
        mouse: mouse_state(),
    }
}

/// [`literal`] 用指定的鍵盤狀態轉換（測試走同一條路）。
fn literal_with(vk: u32, lparam: isize, state: &mut [u8; 256]) -> Option<String> {
    if is_space_key(vk) {
        return Some(" ".into());
    }
    printable_with(vk, lparam, state)
}

/// IMM32 程式裡，組字送出後要把這一鍵重排（再 PostMessage 一次）給程式的按鍵（#66）：
/// Ctrl 組合鍵（Ctrl 按著、Alt 與 Win 沒按著，修飾鍵本身除外，AltGr 是 Ctrl＋Alt 所以不算），
/// 以及 F1 到 F12 除了 F10（Alt 與 Win 沒按著，可帶 Ctrl 或 Shift）。
/// F10 與 Alt 組合鍵是系統按鍵（WM_SYSKEYDOWN），重排的一般按鍵訊息重現不了選單，所以不收。
/// 呼叫端已先經引擎的「先送出組字」判定篩過，這裡只決定其中哪些要重排。
pub fn reposts_after_commit(vk: u32, ctrl: bool, alt: bool, win: bool) -> bool {
    if alt || win || vk == VK_F10.0 as u32 || is_modifier(vk) {
        return false;
    }
    ctrl || (VK_F1.0 as u32..=VK_F12.0 as u32).contains(&vk)
}

const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_IGNORE_ALL_MODIFIER: u32 = 0x400;
const MOD_ON_KEYUP: u32 = 0x800;
#[cfg(test)]
const MOD_RIGHT: u32 = 0x4000;
#[cfg(test)]
const MOD_LEFT: u32 = 0x8000;

/// ImmGetHotKey 登記的輸入法熱鍵（`hk_mods`、`hk_vk`）是否符合目前這一鍵（#66）。
/// `hk_mods` 的位元（imm.h）：MOD_ALT 0x1、MOD_CONTROL 0x2、MOD_SHIFT 0x4、MOD_LEFT 0x8000、MOD_RIGHT 0x4000
/// （只表示左右，比對時忽略）、MOD_ON_KEYUP 0x800（放開才觸發，按下時一律不符）、
/// MOD_IGNORE_ALL_MODIFIER 0x400（只比 vk）。
pub fn hotkey_matches(
    hk_mods: u32,
    hk_vk: u32,
    vk: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> bool {
    if hk_mods & MOD_ON_KEYUP != 0 || hk_vk != vk {
        return false;
    }
    hk_mods & MOD_IGNORE_ALL_MODIFIER != 0
        || (
            hk_mods & MOD_CONTROL != 0,
            hk_mods & MOD_ALT != 0,
            hk_mods & MOD_SHIFT != 0,
        ) == (ctrl, alt, shift)
}

/// 切換「輸出簡體字」的鍵（#192，settings.SimplifiedHotkeyLabel 的 Ctrl＋Shift＋F11）。
pub const VK_SIMPLIFIED_HOTKEY: u32 = VK_F11.0 as u32;
/// 這一鍵是不是切換簡體字的 Ctrl＋Shift＋F11（#192）：只按著 Ctrl 與 Shift，沒有 Alt、Win。
/// 要不要攔由呼叫端看引擎回報的 simplified_hotkey。
pub fn simplified_hotkey(vk: u32) -> bool {
    unsafe {
        is_simplified_hotkey(
            vk,
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0
                || GetKeyState(VK_LWIN.0 as i32) < 0
                || GetKeyState(VK_RWIN.0 as i32) < 0,
        )
    }
}

/// [`simplified_hotkey`] 的判斷本身（測試用）。
pub fn is_simplified_hotkey(vk: u32, ctrl: bool, shift: bool, other: bool) -> bool {
    vk == VK_SIMPLIFIED_HOTKEY && ctrl && shift && !other
}

/// OnTestKeyDown 對一個鍵的決定，留給接著的 OnKeyDown 沿用（#192）：要問引擎的決定
/// （一次 probe IPC）在 TestKeyDown 問一次，兩次答案不會因為引擎剛好在中間斷線或改了設定
/// 而不同（TestKeyDown 說要吃、OnKeyDown 卻交給應用程式）。
///
/// 只給緊接的那一次 OnKeyDown 用：OnKeyDown 一進來就取走（不論之後是否在 allowed() 提早回傳），
/// OnTestKeyDown 與放開按鍵一進來就清掉（TestKeyDown 說不吃時 TSF 不會再呼叫 OnKeyDown）。
#[derive(Default)]
pub struct Tested(Option<(u32, bool)>);
impl Tested {
    pub fn record(&mut self, vk: u32, decision: bool) {
        self.0 = Some((vk, decision));
    }
    /// OnTestKeyDown、OnTestKeyUp、OnKeyUp 一進來就呼叫。
    pub fn forget(&mut self) {
        self.0 = None;
    }
    /// OnKeyDown 一進來就呼叫：TestKeyDown 剛為同一個鍵決定過就回傳那個決定（只用一次）。
    pub fn take(&mut self, vk: u32) -> Option<bool> {
        match self.0.take() {
            Some((tested, decision)) if tested == vk => Some(decision),
            _ => None,
        }
    }
}

/// 按鍵事件的時間（毫秒，單調遞增）。在 TestKeyDown／KeyUp 當下取，宿主忙碌時與實際按放有些落差，
/// 但不依賴 GetMessageTime（TSF 不一定在宿主取出這個按鍵訊息時呼叫我們）。
pub fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// 滑鼠按鍵的狀態（#206）：這個執行緒的 GetKeyState，每個按鍵的低位元在每次按下時翻轉（低 8 位元），
/// 高位元是正按著（高 8 位元）。按下 Shift 時記下，放開時翻轉過（中間點過滑鼠：Shift＋點選延伸選取）或還按著
/// （Shift＋拖曳）就不算單按。宿主處理完滑鼠訊息才輪到 Shift 放開的按鍵訊息，執行緒的狀態已經更新。
pub fn mouse_state() -> u16 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
    };
    let mut state = 0u16;
    for (i, vk) in [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .iter()
        .enumerate()
    {
        let k = unsafe { GetKeyState(vk.0 as i32) };
        if k & 1 != 0 {
            state |= 1 << i;
        }
        if k < 0 {
            state |= 1 << (i + 8);
        }
    }
    state
}

/// 全域快捷鍵的結構化按鍵轉成 [`HostKey`]（`WM_HOTKEY` 路徑用）。
///
/// 熱鍵由系統直接送進訊息佇列，沒有 vk／`ToUnicode` 可用；這裡只把 adapter
/// 已經解析好的 chord 換成 host 事件的形狀，路由仍由引擎決定。
pub fn host_key_for(key: &Key) -> HostKey {
    let named = match key.code {
        KeyCode::Enter => Some(NamedKey::Enter),
        KeyCode::Escape => Some(NamedKey::Escape),
        KeyCode::Backspace => Some(NamedKey::Backspace),
        KeyCode::Delete => Some(NamedKey::Delete),
        KeyCode::Tab => Some(NamedKey::Tab),
        KeyCode::ShiftTab => Some(NamedKey::BackTab),
        KeyCode::ArrowLeft => Some(NamedKey::Left),
        KeyCode::ArrowRight => Some(NamedKey::Right),
        KeyCode::Up => Some(NamedKey::Up),
        KeyCode::Down => Some(NamedKey::Down),
        KeyCode::PageUp => Some(NamedKey::PageUp),
        KeyCode::PageDown => Some(NamedKey::PageDown),
        KeyCode::Home => Some(NamedKey::Home),
        KeyCode::End => Some(NamedKey::End),
        KeyCode::Space => Some(NamedKey::Space),
        KeyCode::Convert => Some(NamedKey::Convert),
        KeyCode::NonConvert => Some(NamedKey::NonConvert),
        KeyCode::F(n) => Some(NamedKey::F(n)),
        _ => None,
    };
    let text = key.text.or(match key.code {
        KeyCode::Char(ch) => Some(ch),
        _ => None,
    });
    HostKey {
        named,
        text,
        modifiers: Modifiers {
            shift: key.shift,
            ctrl: key.ctrl,
            alt: key.alt,
            win: false,
        },
        caps: key.caps,
        ..HostKey::default()
    }
}

// ---------------------------------------------------------------------------
// 舊 op 的協定字串 ↔ ht 結構化 Key（其他 wrapper 與測試仍送 Request::Key）
// ---------------------------------------------------------------------------

/// 0c 協定字串鍵 → ht 結構化 [`Key`]。
///
/// TSF 本身不再送 `Request::Key`（host op 是唯一入口），這張表留給其他 wrapper
/// 與既有測試；引擎仍支援舊 op。
pub fn from_protocol(key: &str) -> Option<Key> {
    if key == "BackTab" || key == "ShiftTab" {
        return Some(Key::new(KeyCode::ShiftTab, None, false));
    }
    let (base, shift) = match key.strip_prefix("Shift") {
        Some(rest) if !rest.is_empty() => {
            let base = match rest {
                "Space" => " ",
                other => other,
            };
            (base, true)
        }
        _ => (key, false),
    };

    if let Some(c) = base.strip_prefix("Ctrl+") {
        if c.chars().count() != 1 {
            return None;
        }
        let ch = c.chars().next()?;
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
            if original.chars().count() != 1 {
                return None;
            }
            let mut ch = original.chars().next()?;
            let upper = ch.is_ascii_uppercase();
            if upper {
                ch = ch.to_ascii_lowercase();
            }
            if !('!'..='~').contains(&ch) {
                return None;
            }
            return Some(Key::new(KeyCode::Char(ch), Some(ch), shift || upper));
        }
    };
    Some(Key::new(code, None, shift))
}

/// ht 結構化 [`Key`] → 0c 協定字串鍵。
///
/// 與 [`from_protocol`] 互補；Shift 修飾鍵與 vocab 新鍵名照 0c 約定輸出。
/// 回 `None` 表示 0c 協定沒有對應字串（例如 `ctrl` 為真但 `code` 是具名鍵）。
pub fn to_protocol(key: &Key) -> Option<String> {
    let name = match key.code {
        KeyCode::Enter => "Enter",
        KeyCode::Escape => "Escape",
        KeyCode::Backspace if key.shift => "ShiftBackspace",
        KeyCode::Backspace => "Backspace",
        KeyCode::Delete if key.shift => "ShiftDelete",
        KeyCode::Delete => "Delete",
        KeyCode::Convert => "Convert",
        KeyCode::NonConvert => "NonConvert",
        KeyCode::Tab | KeyCode::ShiftTab => "BackTab",
        KeyCode::ArrowLeft if key.shift => "ShiftLeft",
        KeyCode::ArrowRight if key.shift => "ShiftRight",
        KeyCode::ArrowLeft => "Left",
        KeyCode::ArrowRight => "Right",
        KeyCode::Up => "Up",
        KeyCode::Down => "Down",
        KeyCode::Home => "Home",
        KeyCode::End => "End",
        KeyCode::PageUp => "PageUp",
        KeyCode::PageDown => "PageDown",
        KeyCode::Space if key.shift => "ShiftSpace",
        KeyCode::Space => " ",
        KeyCode::F(n) if (1..=24).contains(&n) => return Some(format!("F{n}")),
        KeyCode::Char(ch) => {
            let mut out = String::new();
            if key.ctrl {
                out.push_str("Ctrl+");
            }
            if key.shift && ch.is_ascii_alphabetic() {
                out.push(ch.to_ascii_uppercase());
            } else {
                out.push(ch);
            }
            return Some(out);
        }
        _ => return None,
    };
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_F13, VK_F4, VK_F5, VK_OEM_4, VK_OEM_COMMA, VK_OEM_PERIOD,
    };

    /// 空的鍵盤狀態：沒有 Shift、Caps 或 Ctrl。
    fn empty_state() -> [u8; 256] {
        [0u8; 256]
    }

    fn key_named(vk: u32) -> Option<NamedKey> {
        named_key(vk, 1)
    }

    #[test]
    fn reposts_after_commit_whitelist() {
        assert!(reposts_after_commit(0x53, true, false, false)); // Ctrl+S
        assert!(reposts_after_commit(0x24, true, false, false)); // Ctrl+Home
        assert!(reposts_after_commit(VK_F5.0 as u32, false, false, false)); // F5
        for vk in VK_F1.0 as u32..=VK_F12.0 as u32 {
            assert_eq!(
                reposts_after_commit(vk, false, false, false),
                vk != VK_F10.0 as u32,
                "F{} {vk:#x}",
                vk - VK_F1.0 as u32 + 1
            );
        }
        assert!(
            !reposts_after_commit(VK_F10.0 as u32, true, false, false),
            "Ctrl+F10"
        );
        assert!(!reposts_after_commit(0x53, false, true, false), "Alt+S");
        assert!(
            !reposts_after_commit(0x51, true, true, false),
            "Ctrl+Alt+Q (AltGr)"
        );
        assert!(!reposts_after_commit(0x53, false, false, true), "Win+S");
        assert!(
            !reposts_after_commit(VK_F5.0 as u32, false, false, true),
            "Win+F5"
        );
        assert!(
            !reposts_after_commit(VK_F4.0 as u32, false, true, false),
            "Alt+F4"
        );
        assert!(!reposts_after_commit(0x2d, false, false, false), "Insert");
        assert!(
            !reposts_after_commit(0x5d, false, false, false),
            "應用程式鍵"
        );
        assert!(
            !reposts_after_commit(VK_F13.0 as u32, false, false, false),
            "F13"
        );
        for vk in 0xadu32..=0xb7 {
            assert!(
                !reposts_after_commit(vk, false, false, false),
                "多媒體鍵 {vk:#x}"
            );
        }
        assert!(
            !reposts_after_commit(0x53, false, false, false),
            "沒有修飾鍵的 S"
        );
        assert!(
            !reposts_after_commit(VK_CONTROL.0 as u32, true, false, false),
            "Ctrl 本身"
        );
        assert!(
            !reposts_after_commit(VK_LCONTROL.0 as u32, true, false, false),
            "左 Ctrl 本身"
        );
        assert!(
            reposts_after_commit(VK_F5.0 as u32, true, false, false),
            "Ctrl+F5"
        );
    }

    #[test]
    fn hotkey_matches_registered_table() {
        assert!(hotkey_matches(
            MOD_CONTROL,
            VK_SPACE.0 as u32,
            VK_SPACE.0 as u32,
            true,
            false,
            false
        ));
        assert!(
            !hotkey_matches(
                MOD_CONTROL,
                VK_SPACE.0 as u32,
                VK_SPACE.0 as u32,
                true,
                false,
                true
            ),
            "多按 Shift"
        );
        assert!(
            !hotkey_matches(
                MOD_CONTROL,
                VK_SPACE.0 as u32,
                VK_SPACE.0 as u32,
                false,
                false,
                false
            ),
            "沒按 Ctrl"
        );
        assert!(
            hotkey_matches(MOD_CONTROL | MOD_SHIFT, 0x31, 0x31, true, false, true),
            "Ctrl+Shift+1"
        );
        assert!(
            hotkey_matches(
                MOD_CONTROL | MOD_LEFT | MOD_RIGHT,
                0x31,
                0x31,
                true,
                false,
                false
            ),
            "左右修飾位元忽略"
        );
        assert!(
            hotkey_matches(MOD_IGNORE_ALL_MODIFIER, 0x31, 0x31, true, true, true),
            "只比 vk"
        );
        assert!(
            !hotkey_matches(MOD_CONTROL | MOD_ON_KEYUP, 0x31, 0x31, true, false, false),
            "放開才觸發"
        );
        assert!(
            !hotkey_matches(MOD_CONTROL, 0x32, 0x31, true, false, false),
            "不同鍵"
        );
        assert!(
            !hotkey_matches(MOD_ALT, 0x31, 0x31, true, false, false),
            "Alt 不符"
        );
    }

    #[test]
    fn simplified_hotkey_is_only_ctrl_shift_f11() {
        assert!(is_simplified_hotkey(
            VK_SIMPLIFIED_HOTKEY,
            true,
            true,
            false
        ));
        assert!(!is_simplified_hotkey(
            VK_SIMPLIFIED_HOTKEY,
            true,
            false,
            false
        ));
        assert!(!is_simplified_hotkey(
            VK_SIMPLIFIED_HOTKEY,
            false,
            true,
            false
        ));
        assert!(!is_simplified_hotkey(
            VK_SIMPLIFIED_HOTKEY,
            true,
            true,
            true
        ));
        assert!(!is_simplified_hotkey(VK_F12.0 as u32, true, true, false));
        assert_eq!(VK_SIMPLIFIED_HOTKEY, VK_F11.0 as u32);
    }

    #[test]
    fn key_down_reuses_the_test_key_down_decision() {
        let mut tested = Tested::default();
        tested.record(VK_RETURN.0 as u32, true);
        assert_eq!(tested.take(VK_RETURN.0 as u32), Some(true), "同一個鍵沿用");
        assert_eq!(tested.take(VK_RETURN.0 as u32), None, "只能用一次");
        tested.record(VK_RETURN.0 as u32, true);
        assert_eq!(tested.take(VK_ESCAPE.0 as u32), None, "別的鍵不沿用");
        assert_eq!(tested.take(VK_RETURN.0 as u32), None, "取錯鍵也清掉");
    }

    #[test]
    fn test_key_down_decision_does_not_outlive_its_key_press() {
        let mut tested = Tested::default();
        tested.record(VK_RETURN.0 as u32, false);
        tested.forget();
        assert_eq!(
            tested.take(VK_RETURN.0 as u32),
            None,
            "TestKeyDown 說不吃時 TSF 不會再呼叫 OnKeyDown，記錄不能留下"
        );
    }

    #[test]
    fn named_keys_use_the_engine_names() {
        for (vk, named) in [
            (VK_RETURN.0 as u32, NamedKey::Enter),
            (VK_ESCAPE.0 as u32, NamedKey::Escape),
            (VK_BACK.0 as u32, NamedKey::Backspace),
            (VK_DELETE.0 as u32, NamedKey::Delete),
            (VK_TAB.0 as u32, NamedKey::Tab),
            (VK_LEFT.0 as u32, NamedKey::Left),
            (VK_RIGHT.0 as u32, NamedKey::Right),
            (VK_UP.0 as u32, NamedKey::Up),
            (VK_DOWN.0 as u32, NamedKey::Down),
            (VK_PRIOR.0 as u32, NamedKey::PageUp),
            (VK_NEXT.0 as u32, NamedKey::PageDown),
            (VK_HOME.0 as u32, NamedKey::Home),
            (VK_END.0 as u32, NamedKey::End),
            (VK_SPACE.0 as u32, NamedKey::Space),
            (VK_CONVERT.0 as u32, NamedKey::Convert),
            (VK_NONCONVERT.0 as u32, NamedKey::NonConvert),
            (VK_CONTROL.0 as u32, NamedKey::Control),
            (VK_MENU.0 as u32, NamedKey::Alt),
            (VK_LWIN.0 as u32, NamedKey::Win),
            (VK_CAPITAL.0 as u32, NamedKey::CapsLock),
            (VK_F13.0 as u32, NamedKey::F(13)),
        ] {
            assert_eq!(key_named(vk), Some(named), "{vk:#x}");
        }
        // 一般字元鍵沒有具名身分；字元放在 text。
        assert_eq!(key_named(0x41), None, "A");
        assert_eq!(key_named(0x31), None, "1");
    }

    #[test]
    fn shift_keys_carry_their_side() {
        assert_eq!(
            named_key(VK_LSHIFT.0 as u32, 1),
            Some(NamedKey::Shift(ShiftSide::Left))
        );
        assert_eq!(
            named_key(VK_RSHIFT.0 as u32, 1),
            Some(NamedKey::Shift(ShiftSide::Right))
        );
        // 一般的 VK_SHIFT 由掃描碼分左右（0x2a 左、0x36 右）。
        assert_eq!(
            named_key(VK_SHIFT.0 as u32, 0x2a << 16),
            Some(NamedKey::Shift(ShiftSide::Left))
        );
        assert_eq!(
            named_key(VK_SHIFT.0 as u32, 0x36 << 16),
            Some(NamedKey::Shift(ShiftSide::Right))
        );
    }

    #[test]
    fn host_key_reports_repeat_keypad_and_time() {
        let key = host_key_from(0x60, 1 | 1 << 14, None, Some("0".into()));
        assert!(key.repeat, "lParam 第 30 位是自動重複");
        assert_eq!(key.source, KeySource::Keypad, "數字鍵盤帶 KP 前綴");
        assert_eq!(key.text, Some('0'));
        assert!(!host_key_from(0x31, 1, None, Some("1".into())).repeat);
        assert_eq!(
            host_key_from(0x31, 1, None, Some("1".into())).source,
            KeySource::Keyboard
        );
        // 具名鍵（空白）也帶字元，引擎的 literal 走 `" "`。
        let space = host_key_from(
            VK_SPACE.0 as u32,
            1,
            Some(NamedKey::Space),
            Some(" ".into()),
        );
        assert_eq!(space.text, Some(' '));
        assert_eq!(space.named, Some(NamedKey::Space));
    }

    #[test]
    fn printable_state_conversion_is_injectable() {
        // 沒有 Shift 的 a：字面是小寫。
        assert_eq!(
            printable_with(0x41, 0x1e << 16, &mut empty_state()),
            Some("a".to_string())
        );
        // Shift 按著：ToUnicode 回大寫，adapter 照實帶出去。
        let mut shifted = empty_state();
        shifted[VK_SHIFT.0 as usize] = 0x80;
        assert_eq!(
            printable_with(0x41, 0x1e << 16, &mut shifted),
            Some("A".to_string())
        );
        // Ctrl 不影響轉換：Ctrl+, 帶的是 `,`（引擎才有 Ctrl 標點的路由）。
        let mut ctrl = empty_state();
        ctrl[VK_CONTROL.0 as usize] = 0x80;
        ctrl[VK_LCONTROL.0 as usize] = 0x80;
        assert_eq!(
            printable_with(VK_OEM_COMMA.0 as u32, 0x33 << 16, &mut ctrl),
            Some(",".to_string())
        );
        // Caps Lock 開著時字母是大寫字面（#168 反轉）。
        let mut caps = empty_state();
        caps[VK_CAPITAL.0 as usize] = 1;
        assert_eq!(
            printable_with(0x41, 0x1e << 16, &mut caps),
            Some("A".to_string())
        );
    }

    #[test]
    fn ctrl_punct_keys_carry_their_base_character() {
        let mut ctrl = empty_state();
        ctrl[VK_CONTROL.0 as usize] = 0x80;
        ctrl[VK_LCONTROL.0 as usize] = 0x80;
        for (vk, scan, expected) in [
            (VK_OEM_COMMA.0 as u32, 0x33, ","),
            (VK_OEM_PERIOD.0 as u32, 0x34, "."),
            (VK_OEM_4.0 as u32, 0x1a, "["),
        ] {
            assert_eq!(
                printable_with(vk, scan << 16, &mut ctrl),
                Some(expected.to_string()),
                "{vk:#x}"
            );
        }
    }

    #[test]
    fn protocol_names_follow_the_engine_mapping() {
        // adapter 把 Windows 鍵轉成 HostKey；協定鍵名由引擎的 styled_protocol 產生。
        let cases = [
            (VK_RETURN.0 as u32, None, None, "Enter"),
            (VK_SPACE.0 as u32, Some(NamedKey::Space), Some(" "), " "),
            (VK_TAB.0 as u32, Some(NamedKey::Tab), None, "Tab"),
            (VK_LEFT.0 as u32, Some(NamedKey::Left), None, "Left"),
            (VK_PRIOR.0 as u32, Some(NamedKey::PageUp), None, "PageUp"),
            (VK_F1.0 as u32 + 6, Some(NamedKey::F(7)), None, "F7"),
            (0x31, None, Some("1"), "1"),
            (0x41, None, Some("A"), "A"),
        ];
        for (vk, named, text, expected) in cases {
            let key = host_key_from(vk, 1, named, text.map(str::to_string));
            assert_eq!(
                key.styled_protocol(false, false).as_deref(),
                Some(expected),
                "{vk:#x}"
            );
        }
    }

    #[test]
    fn vocab_and_named_keys_round_trip() {
        // TSF 不再送 Shift＋方向鍵的 vocab 新鍵名（引擎自行決定），舊 op 的
        // 協定字串對照仍保留給其他 wrapper 與測試。
        for (text, key) in [
            ("BackTab", Key::new(KeyCode::ShiftTab, None, false)),
            ("ShiftSpace", Key::new(KeyCode::Space, None, true)),
            ("ShiftLeft", Key::new(KeyCode::ArrowLeft, None, true)),
            ("ShiftRight", Key::new(KeyCode::ArrowRight, None, true)),
            ("ShiftDelete", Key::new(KeyCode::Delete, None, true)),
            ("ShiftBackspace", Key::new(KeyCode::Backspace, None, true)),
            ("Left", Key::new(KeyCode::ArrowLeft, None, false)),
            (" ", Key::new(KeyCode::Space, None, false)),
        ] {
            assert_eq!(from_protocol(text), Some(key), "{text}");
            assert_eq!(to_protocol(&key).as_deref(), Some(text), "{text}");
        }
        let ctrl_comma = from_protocol("Ctrl+,").expect("Ctrl+, 有對應");
        assert!(ctrl_comma.ctrl);
        assert_eq!(ctrl_comma.code, KeyCode::Char(','));
        assert_eq!(to_protocol(&ctrl_comma).as_deref(), Some("Ctrl+,"));
    }

    #[test]
    fn common_string_keys_map_to_ht_keys() {
        assert_eq!(from_protocol("a"), Some(Key::char('a', false)));
        assert_eq!(from_protocol("A"), Some(Key::char('a', true)));
        assert_eq!(
            from_protocol("Enter"),
            Some(Key::new(KeyCode::Enter, None, false))
        );
        assert_eq!(from_protocol("KP1"), Some(Key::char('1', false)));
        assert_eq!(from_protocol("KP+"), Some(Key::char('+', false)));
        assert_eq!(
            from_protocol("F6"),
            Some(Key::new(KeyCode::F(6), None, false))
        );
        assert_eq!(from_protocol("Shift"), None);
        assert_eq!(
            from_protocol("Convert").map(|key| key.code),
            Some(KeyCode::Convert)
        );
        assert_eq!(
            from_protocol("NonConvert").map(|key| key.code),
            Some(KeyCode::NonConvert)
        );
    }
}
