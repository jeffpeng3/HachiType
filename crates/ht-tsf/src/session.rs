//! 0c `platforms/windows/tsf/src/session.rs`（main 8f443af）的移植。
//!
//! 狀態機、generation、log 重播、單次嘗試（失敗由下一次按鍵或 timer 重試）
//! 與快照結構照抄。Adapter 只改兩處：`open_request` 改送 ht `hello`，
//! `parse()` 前先將 ht `Response::State` 轉成 0c snapshot 的 JSON 形狀。
//!
//! T0 的 windows-rs API 差異已套用。三類全域差異在本檔的落點：
//!
//! 1. `windows_link::link!` → `windows_core::link!`：session.rs 沒有 link! 宣告；
//!    0c 唯一一處在 msctf.rs（T6），本 crate 不直接依賴 windows-link。
//! 2. `Error::from_win32()` → `Error::from_thread()`：session.rs 沒有 Error 呼叫；
//!    0c 的兩處在 register.rs 與 langbar.rs（T6）。`HRESULT::from_win32(u32)` 沒改名。
//! 3. `Ref<'_, T>` / `OutRef<'_, T>` → `Ref<T>` / `OutRef<T>`：session.rs 沒有 _Impl trait；
//!    0c 的 68 處都不在 session.rs。
//!
//! 0c session.rs 測試原本用 CreateNamedPipeW 等 Win32 API 建立假引擎，移植時改成
//! 記憶體 `Transport`，所以本檔不直接呼叫 Win32。真正的 overlapped I/O 留給 T2。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ht_proto::host::{HostEvent, HostFrame};
use ht_proto::{Response, PROTOCOL_VERSION as HT_PROTOCOL_VERSION};
use serde_json::{json, Value};

use crate::conn_state::{ConnState, Failure, UsableStep};

#[cfg(not(windows))]
use self::keys::from_protocol as protocol_key;
#[cfg(windows)]
use crate::keys::from_protocol as protocol_key;

#[cfg(any(windows, test))]
use crate::ipc_budget::IDLE_TIMEOUT_MS;
/// debug-keypath：0c 的 `zlog` 改接 crate 層，讓按鍵路徑的 log 寫進 tsf.log。
use crate::log::{zlog, zlog_always};
/// 非 Windows 的正式建置不編 `ipc_budget`；上限與它一致。
#[cfg(not(any(windows, test)))]
const IDLE_TIMEOUT_MS: u32 = 2_000;

/// ht 協定版本（0c 的 open 原本帶 0，這裡改帶 hello 的 3）。
pub const PROTOCOL_VERSION: u32 = HT_PROTOCOL_VERSION;

/// hello 的客戶端識別。
const CLIENT_NAME: &str = "ht-tsf";

/// 內部預算標記：0c 的 `display` 轉成 `snapshot` 後仍要走收尾預算。
///
/// 這個欄位只在本行程的 `Session` → `PipeTransport` 之間使用，`ipc::Client`
/// 送訊框前會拿掉，不會出現在引擎收到的 JSON。
pub(crate) const TEARDOWN_HINT: &str = "_ht_teardown";
/// 按鍵路徑的內部標記：讓 IPC 用 [`crate::ipc_budget::KEY_TIMEOUT_MS`] 而不是
/// 啟動／診斷的長預算。送訊框前會拿掉，不進協定。
pub(crate) const KEY_HINT: &str = "_ht_key";

/// 引擎重啟時等待新引擎的期限（0c `ipc::RESTART_WAIT`）；定義在 `conn_state`。
pub use crate::conn_state::RESTART_WAIT;

/// 0c 協定字串鍵與 ht 結構化 [`Key`] 的對照；只有舊 op 的轉換與測試還需要。
///
/// 中英切換、Shift 單按、idle 鍵、Ctrl 標點、vocab 鍵名等決策已搬到
/// `ht-engine` 的 host frontend，這裡不再保留第二份。
pub mod keys {
    #[cfg(not(windows))]
    use ht_proto::{Key, KeyCode};

    /// 0c 協定字串鍵 → ht 結構化 [`Key`]。
    ///
    /// 與 Windows 專用的 `crate::keys::from_protocol` 同一套規則；非 Windows
    /// 建置保留這一份，讓 `to_ht_request` 也能把 private 旗標帶進 Key。
    #[cfg(not(windows))]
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

    /// ht 結構化 [`Key`] → 0c 協定字串鍵；測試用的反向轉換。
    #[cfg(not(windows))]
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
}

/// 一個 host 事件的結果：引擎的決策（`frame`）與要呈現的畫面。
///
/// `frame` 是 `None` 代表引擎沒有回應（連不上、逾時、被擋下）：
/// 呼叫端一律 fail-open，把按鍵交還宿主，不阻塞 TSF 的 UI 執行緒。
#[derive(Clone, Debug)]
pub struct HostOutcome {
    /// 引擎回覆的決策；`None` 表示沒拿到回應。
    pub frame: Option<HostFrame>,
    /// 要呈現的畫面（`state` 或 `committed` 的畫面）。
    pub snapshot: Snapshot,
}

impl HostOutcome {
    /// 沒有引擎回應。
    pub fn unavailable() -> HostOutcome {
        HostOutcome {
            frame: None,
            snapshot: Snapshot::default(),
        }
    }

    /// 引擎有沒有回覆。
    pub fn available(&self) -> bool {
        self.frame.is_some()
    }

    /// 引擎是否吃掉這一鍵。
    pub fn consumed(&self) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| frame.action.consumed())
    }

    /// Probe 專用：交還宿主之前要先送出組字。
    pub fn commit_first(&self) -> bool {
        self.frame.as_ref().is_some_and(|frame| frame.commit_first)
    }

    /// 畫面版本（候選點選要帶回同一個値）。
    pub fn revision(&self) -> u32 {
        self.frame.as_ref().map(|frame| frame.revision).unwrap_or(0)
    }

    /// 這一刻的中英模式。
    pub fn english(&self) -> bool {
        self.frame.as_ref().is_some_and(|frame| frame.english)
    }
}

/// 一個 host 事件的協定信封。
fn host_envelope(event: &HostEvent) -> Value {
    json!({"op": "host", "event": event})
}

/// 測試用：把 host 事件記成舊 op 的名字，讓既有斷言仍看得出送的是哪一種事件。
#[cfg(test)]
fn host_marker(event: &HostEvent) -> &'static str {
    match event {
        HostEvent::Probe(_) => "probe",
        HostEvent::Key(_) => "key",
        HostEvent::KeyUp(_) => "keyup",
        HostEvent::Focus(_) => "focus",
        HostEvent::Select { .. } => "select",
        HostEvent::Idle => "idle",
        HostEvent::Toggle => "toggle",
        HostEvent::CompositionTerminated => "cancel",
        HostEvent::CompositionChanged => "composition_changed",
    }
}

/// 一個組字片段。ht 的 `SegmentInfo` 只有位移與 mode，沒有樣式文字。
#[derive(Clone, Debug, Default)]
pub struct Segment {
    pub text: String,
    pub style: String,
}

/// 開啟中的符號／表情選單：標題與分頁列。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuState {
    /// 分頁列上方的標題；可空。
    pub title: String,
    /// 分頁名稱，順序即顯示順序。
    pub tabs: Vec<String>,
    /// 目前分頁索引，從 0 起算。
    pub tab: usize,
}

/// 0c 快照。註解標出每一欄的 ht 來源；「ht 尚無對應」表示 ht wire 格式沒有
/// 這一項，只能給預設值或由別的欄位推導。
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// 由 ht `Response` 是否為 State 決定。
    pub ok: bool,
    /// ht `State::handled`：`true` 表示引擎吃掉這個請求，`false` 表示要轉送。
    ///
    /// 版本 5 起直接讀引擎欄位；舊引擎沒帶時一律當 `false`，不再用 preedit 推斷。
    pub handled: bool,
    /// 這次回覆送出的文字：`State::committed` 或 `Committed::text`；沒有時空字串。
    pub commit: String,
    /// ht `State::preedit` 依 `segments` 切段；沒有 segments 時整段一段。
    pub preedit: Vec<Segment>,
    /// ht `State::cursor_rune`（權威值）。
    pub cursor_rune: usize,
    /// ht core 有這個欄位但 wire 格式沒送；由 `cursor_rune` 換算。
    pub cursor_utf16: usize,
    /// ht `State::suggestion`，Tab 會接受的補全尾綴。
    pub suggestion: String,
    /// ht `State::candidates`，ID 用順序代替。
    pub candidates: Vec<(i64, String)>,
    /// ht 尚無對應的直接欄位；由 `segments` 起點推導，沒有時 0。
    pub candidate_start: usize,
    /// ht 尚無對應的直接欄位；由 `segments` 範圍推導，沒有時 0。
    pub candidate_length: usize,
    /// 核心給的顯示附註；舊引擎由 `details[i].reading` 補。
    pub candidate_notes: Vec<String>,
    /// 核心給的選字鍵標籤；舊引擎沒有時依位置補 `1`–`0`。
    pub candidate_keys: Vec<String>,
    /// 候選窗一頁幾列；舊引擎沒有時預設十列。
    pub rows: usize,
    /// 候選窗一列幾項；舊引擎沒有時預設單欄。
    pub columns: usize,
    /// ht 尚無對應；0。
    pub page: i64,
    /// ht 尚無對應；0。
    pub pages: i64,
    /// ht `State::highlighted`。
    pub highlight: i64,
    /// ht `State::navigating`：使用者已用方向鍵／翻頁鍵進入選取。
    ///
    /// 候選窗只在這個狀態顯示（新注音的習慣：打字時看組字，按方向鍵才開清單）。
    pub navigating: bool,
    /// 外殼的英文模式。ht wire 沒有整體模式；由外殼保存並在每個回覆補回。
    pub english: bool,
    /// 目前組字是否走日文 lane；重連重建時要沿用，不能退回注音。
    pub japanese: bool,
    /// 引擎回覆的字形開關；舊引擎沒送時為 `None`，由 health 的值頂著。
    pub output_simplified: Option<bool>,
    /// 由 session 的 generation 變化計算，不來自 ht。
    pub reconnected: bool,
    /// ht `State::menu`：開啟中的符號／表情選單；沒有開選單時為 `None`。
    pub menu: Option<MenuState>,
}

impl Snapshot {
    /// 組字區的文字。
    pub fn text(&self) -> String {
        self.preedit.iter().map(|s| s.text.as_str()).collect()
    }

    /// 是否正在組字。
    pub fn composing(&self) -> bool {
        !self.preedit.is_empty() || !self.candidates.is_empty() || self.menu.is_some()
    }

    /// 是否要顯示候選窗。
    ///
    /// 選單開著時一律顯示，不受 `navigating` 影響；其他情況沿用「組字中且
    /// 使用者已進入選取」的規則。內容是否足夠交給呼叫端再判斷。
    pub fn wants_candidate_window(&self) -> bool {
        self.menu.is_some() || self.composing() && self.navigating
    }

    /// 符號／表情選單是否開著。
    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }
}

/// 取 rune 範圍的字串，越界時安靜地夾住。
fn slice_runes(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

/// 把 rune 位置換成 UTF-16 位置（ht wire 只送 cursor_rune）。
fn utf16_at_rune(text: &str, rune: usize) -> usize {
    text.chars().take(rune).map(|c| c.len_utf16()).sum()
}

/// ht `Response::State` → 0c snapshot 的 JSON 形狀。
///
/// 0c 的 `parse()` 完全不懂 ht 型別；這裡先把 ht 的欄位攤成 0c 的字串鍵，
/// 缺的欄位給預設值並在 [`Snapshot`] 的註解標「ht 尚無對應」。
pub fn state_to_snapshot_value(response: &Response) -> Value {
    let Response::State {
        committed,
        preedit,
        candidates,
        details,
        segments,
        highlighted,
        cursor_rune,
        suggestion,
        navigating,
        rows,
        columns,
        handled,
        menu,
        output_simplified,
        ..
    } = response
    else {
        return Value::Null;
    };

    let total_runes = preedit.chars().count();
    let mut preedit_segments: Vec<Value> = Vec::new();
    let mut covered_runes = 0usize;
    // 沒有片段時整段 preedit 都是待處理輸入；`covered_runes` 保持 0，游標才
    // 會跟著移到整段之後。
    let whole_preedit = segments.is_empty();
    if whole_preedit {
        if !preedit.is_empty() {
            preedit_segments.push(json!({"text": preedit, "style": "normal"}));
        }
    } else {
        for segment in segments {
            let start = segment.start.min(total_runes);
            let end = segment.end.min(total_runes);
            // 片段之間若有缺口也照樣顯示；`segments` 的契約是涵蓋整個 preedit，
            // 但舊引擎／舊路徑可能留下沒標到的字。
            if start > covered_runes {
                preedit_segments.push(json!({
                    "text": slice_runes(preedit, covered_runes, start),
                    "style": "normal",
                }));
            }
            let from = start.max(covered_runes);
            if end > from {
                preedit_segments.push(json!({
                    "text": slice_runes(preedit, from, end),
                    "style": if segment.mode == "japanese" { "clause" } else { "normal" },
                }));
            }
            covered_runes = covered_runes.max(end);
        }
    }
    // 日文逐鍵預覽的尾巴是尚未完成的羅馬字，引擎只放在 `preedit`，不在
    // `segments`。這裡若不補回來，外殼每鍵只看到上一次的かな，實機就像
    // 「打完才顯示」。尾巴一律接在最後，游標也跟著移到尾巴之後。
    let tail_runes = total_runes.saturating_sub(covered_runes);
    if tail_runes > 0 && !whole_preedit {
        preedit_segments.push(json!({
            "text": slice_runes(preedit, covered_runes, total_runes),
            "style": "normal",
        }));
    }
    let cursor_rune = if *cursor_rune >= covered_runes {
        (*cursor_rune + tail_runes).min(total_runes)
    } else {
        (*cursor_rune).min(total_runes)
    };

    let (candidate_start, candidate_length) = if segments.is_empty() {
        (0, 0)
    } else {
        let start = segments[0].start;
        let end = segments.last().map(|s| s.end).unwrap_or(start);
        (start, end.saturating_sub(start))
    };

    // 版本 5 起引擎對每個 State 都明確填 handled，外殼直接讀，不再用
    // preedit／candidates 推斷。`None` 只會出現在版本 5 以前的舊引擎；那時
    // 沒有可靠資訊，寧可當成「沒處理」讓外殼轉送，也不要吞掉使用者的按鍵。
    let handled = handled.unwrap_or(false);

    let items: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let detail = details.get(i);
            let note = detail
                .and_then(|d| d.note.clone())
                .or_else(|| detail.map(|d| d.reading.clone()))
                .unwrap_or_default();
            let key = detail
                .and_then(|d| d.key.clone())
                .unwrap_or_else(|| ht_proto::candidate::selection_key(i));
            json!({"id": i as i64, "text": text, "note": note, "key": key})
        })
        .collect();

    json!({
        "handled": handled,
        "commit": committed,
        "japanese": segments.iter().any(|segment| segment.mode == "japanese"),
        "preedit": preedit_segments,
        "cursor": {"rune": cursor_rune, "utf16": utf16_at_rune(preedit, cursor_rune)},
        "suggestion": suggestion.clone().unwrap_or_default(),
        "candidates": {
            "start": candidate_start,
            "length": candidate_length,
            "highlight": highlighted,
            "rows": rows,
            "columns": columns,
            "items": items,
        },
        "navigating": navigating,
        // 舊引擎沒有這個欄位時是 `None`，`parse` 才分得出「沒回報」與「關閉」。
        "output_simplified": output_simplified,
        "menu": menu.as_ref().map(|menu| json!({
            "title": menu.title,
            "tabs": menu.tabs,
            "tab": menu.tab,
        })),
    })
}

/// ht `Response` → 0c reply Value。轉換在 `parse()` 之前完成。
pub fn response_to_reply(response: &Response) -> Value {
    match response {
        // 引擎配置的 id 原樣帶到 0c reply；`Session::ensure_open()` 會記住它，
        // 之後 reset／Drop 的 Close 就送這個 id，而不是寫死 1。舊引擎的 Ready
        // 沒有 session 欄位時，ht-proto 反序列化會補 1，行為與從前一致。
        Response::Ready {
            engine,
            session,
            bindings,
            ..
        } => json!({
            "ok": true, "session": session, "engine": engine, "info": {}, "bindings": bindings,
        }),
        Response::State { .. } => json!({
            "ok": true, "snapshot": state_to_snapshot_value(response),
        }),
        Response::Committed { text, post_state } => match post_state.as_deref() {
            // 版本 5：post_state 是 commit 後的完整 State，外殼直接套用，
            // 不要自己把舊畫面清空或猜候選窗。
            Some(post @ Response::State { .. }) => {
                let mut snapshot = state_to_snapshot_value(post);
                snapshot["handled"] = Value::Bool(true);
                snapshot["commit"] = Value::String(text.clone());
                json!({"ok": true, "snapshot": snapshot})
            }
            // 舊引擎只帶文字：維持舊形狀，至少讓 commit 文字送進文件。
            _ => json!({
                "ok": true, "snapshot": {"handled": true, "commit": text},
            }),
        },
        Response::Error { code, message } => {
            json!({"ok": false, "code": code, "error": message})
        }
        // T3 擴充的 op：health 的 info 攤成 0c 的字串 map，learn_simplified()
        // 就能讀到 output_simplified；其餘回報照 0c Reply 的形狀組。
        Response::Health { info } => json!({
            "ok": true, "info": info.as_info(), "bindings": info.bindings,
            "settings_revision": info.settings_revision,
        }),
        Response::Acknowledged { session } => json!({
            "ok": true, "session": session,
        }),
        Response::Vocab { vocab } => json!({
            "ok": true, "vocab": vocab,
        }),
        // host op：`snapshot` 沿用既有呈現路徑，`host` 帶回引擎的決策
        // （action／revision／english／commit_first）。
        Response::Host { frame } => json!({
            "ok": true,
            "snapshot": host_frame_snapshot(frame),
            "host": serde_json::to_value(frame).unwrap_or(Value::Null),
        }),
    }
}

/// host frame 的畫面轉成 0c snapshot 的 JSON 形狀。
///
/// `state` 沿用 [`crate::Response::State`]／[`crate::Response::Committed`] 的
/// 既有形狀；`committed` 是這次要寫進文件的文字。
fn host_frame_snapshot(frame: &HostFrame) -> Value {
    match &frame.state {
        Response::State { .. } => {
            let mut snapshot = state_to_snapshot_value(&frame.state);
            if !frame.committed.is_empty() {
                snapshot["commit"] = Value::String(frame.committed.clone());
            }
            snapshot
        }
        Response::Committed { text, post_state } => match post_state.as_deref() {
            Some(post @ Response::State { .. }) => {
                let mut snapshot = state_to_snapshot_value(post);
                snapshot["handled"] = Value::Bool(true);
                snapshot["commit"] = Value::String(text.clone());
                snapshot
            }
            _ => json!({"handled": true, "commit": text}),
        },
        _ => Value::Null,
    }
}

/// 這個 handle 請求是不是 Enter（0c 字串鍵或 ht 結構化 Key 都認得）。
fn is_enter_request(request: &Value) -> bool {
    if request["key"].as_str() == Some("Enter") {
        return true;
    }
    request["key"]["code"]["kind"].as_str() == Some("enter")
}

/// 0c envelope → ht 請求。
///
/// `open` 是唯一在 [`open_request`] 已经改成 hello 的地方；其餘 op 依
/// planning 文件對應到 key／toggle／commit。`health`、`close` 與設定類
/// 請求在 T3 的 ht-proto op 扩充前由 Transport 直接處理。
pub fn to_ht_request(envelope: &Value) -> Value {
    match envelope["op"].as_str().unwrap_or("") {
        "handle" => match envelope["req"]["type"].as_str().unwrap_or("") {
            "key" => {
                // 0c 的 key 是字串鍵名，ht 的 `Key` 是 struct（code／text／shift）。
                // **一定**要轉：送 {"op":"key","key":"l"} 會讓引擎反序列化失敗，
                // pipe listener 直接把連線關掉，外殼之後每次寫入都失敗——實機
                // tsf.log 的「call: 寫入失敗，斷線」就是這樣來的。
                let raw = &envelope["req"]["key"];
                let private = envelope["req"]["private"].as_bool() == Some(true);
                let caps = envelope["req"]["caps"].as_bool() == Some(true);
                let shift = envelope["req"]["shift"].as_bool() == Some(true);
                if let Some(name) = raw.as_str() {
                    if let Some(mut key) = protocol_key(name) {
                        key.private = private;
                        key.caps = caps;
                        key.shift |= shift;
                        return json!({"op": "key", "key": key});
                    }
                }
                let mut key = raw.clone();
                if private && key.is_object() {
                    key["private"] = Value::Bool(true);
                }
                if caps && key.is_object() {
                    key["caps"] = Value::Bool(true);
                }
                if shift && key.is_object() {
                    key["shift"] = Value::Bool(true);
                }
                json!({"op": "key", "key": key})
            }
            "literal" => json!({
                "op": "literal",
                "text": envelope["req"]["text"].as_str().unwrap_or(""),
            }),
            "commit" => json!({"op": "commit"}),
            // 0c 的 display 是「給我目前的顯示狀態」。ht 沒有這個 op，送過去會回
            // UnknownOp；那個請求又進了重播紀錄，之後每次 ensure_open 重播都會
            // 失敗，整個 session 就再也開不起來（實機：每個鍵都「server 不可用」）。
            "display" => json!({"op": "snapshot"}),
            // 停頓觸發的ライブ変換：引擎沒有日文組字時回目前快照，是便宜的 no-op。
            "idle" => json!({
                "op": "idle",
                "session": envelope["session"].as_u64().unwrap_or(0),
            }),
            // 候選窗滑鼠點選：ht 有真正的 select op，index 是候選的絕對索引。
            // 舊路徑靠 fallback 會送出協定不認得的 op，引擎回 UnknownOp。
            "select" => json!({
                "op": "select",
                "index": envelope["req"]["index"].as_u64().unwrap_or(0),
                "session": envelope["session"].as_u64().unwrap_or(0),
            }),
            // 0c 的 cancel 是「宿主終止了組字，丟掉它」。ht 沒有 cancel op，
            // 對應的動作是按 Escape：引擎清掉組字。送原樣會回 UnknownOp，
            // 而且每次宿主終止組字都會重試三次（實機 log 會連三行「未知的操作」）。
            "cancel" => match protocol_key("Escape") {
                Some(key) => json!({"op": "key", "key": key}),
                None => json!({"op": "snapshot"}),
            },
            other => {
                let mut request = envelope["req"].clone();
                request["op"] = Value::from(other);
                request
            }
        },
        _ => envelope.clone(),
    }
}

/// 非同步 idle 送出的結果。
pub enum IdleSend {
    /// 已寫出去，等 [`Transport::poll_idle`] 收回應。
    Pending,
    /// mock／同步 transport：回應已經到了。
    Ready(Value),
    /// 沒送出去。
    Failed,
}

/// 非同步 idle 的回應狀態。
pub enum IdlePoll {
    Pending,
    Ready(Value),
    /// 連線沒了或狀態已丟棄。
    Gone,
}

/// 一次非同步 idle 的憑證；只在同一個 session 內有效。
#[derive(Clone, Copy)]
pub struct IdleTicket {
    token: u64,
}

/// [`Session::idle_poll`] 的結果。
#[allow(clippy::large_enum_variant)] // Snapshot 大，但一次只有一個在手上
pub enum IdleOutcome {
    /// 引擎還在算。
    Pending,
    /// 收到了，而且組字狀態沒變。
    Complete(Snapshot),
    /// 送出後狀態已變（按鍵、重連、另一個 idle），這次結果丟棄。
    Stale,
    /// 連線斷了。
    Lost,
}

/// IPC transport。T2 在這裡接 windows-rs 0.62 的 overlapped I/O。
///
/// 世代、重啟期限與失敗分類由 transport 持有；正式路徑是
/// [`crate::ipc::Client`]。上層只透過 [`Transport::state`] 查詢與轉移狀態。
pub trait Transport {
    /// 送出 ht 請求，回傳 ht `Response` 的 JSON；擴充 op 可回 0c 形狀的 reply。
    fn request(&mut self, request: &Value) -> Option<Value>;
    /// 停頓重繪：預設與一般請求相同，正式 transport 會保留逾時後的連線。
    fn request_idle(&mut self, request: &Value) -> Option<Value> {
        self.request(request)
    }
    /// 非同步停頓重繪：送出後立刻返回。
    ///
    /// 預設實作直接把同步結果當成已到齊的回應，讓 mock 不必實作輪詢；
    /// 正式管道會覆寫成「只寫出去，之後用 [`Transport::poll_idle`] 收」。
    fn send_idle(&mut self, request: &Value) -> IdleSend {
        match self.request_idle(request) {
            Some(reply) => IdleSend::Ready(reply),
            None => IdleSend::Failed,
        }
    }
    /// 收非同步 idle 的回應；預設沒有東西可收。
    fn poll_idle(&mut self) -> IdlePoll {
        IdlePoll::Gone
    }
    /// 目前是否持有連線。
    fn connected(&self) -> bool;
    /// 建立連線；成功後 transport 會遞增 generation。
    fn connect(&mut self) -> bool;
    /// 只連已在執行的對端，**不啟動、不等待**（Activate 的探測用）。
    ///
    /// 預設等於 [`Transport::connect`]；正式管道會覆寫成不啟動引擎的版本，
    /// 否則每個載入 TIP 的程式（連 explorer 也是）都會在 Activate 時叫起引擎。
    fn connect_existing(&mut self) -> bool {
        if self.state().closing_writer() && self.state().restart_pending() {
            return false;
        }
        if self.connected() {
            return true;
        }
        self.connect()
    }
    /// 關閉連線。
    fn close(&mut self);
    /// 不送請求，只看對端是否還活著。
    fn alive(&mut self) -> bool;
    /// 連線狀態：正式路徑由 `ipc::Client` 持有。
    fn state(&self) -> &ConnState;
    fn state_mut(&mut self) -> &mut ConnState;

    /// 每次重新連線後遞增；session 屬於某一代連線。
    fn generation(&self) -> u32 {
        self.state().generation()
    }

    /// 這條 client 現在能不能把請求送到引擎（T-04 的唯一判斷）。
    fn usable(&mut self, may_start: bool) -> bool {
        if self.connected() {
            if self.alive() {
                return true;
            }
            {
                let state = self.state_mut();
                state.note_failure(Failure::PeerClosed);
                state.expect_restart();
            }
            self.close();
        }
        let step = {
            let state = self.state();
            state.usable_step(false, may_start)
        };
        match step {
            UsableStep::WaitNoStart => false,
            UsableStep::WaitProbeKey => true,
            UsableStep::Connect | UsableStep::ConnectAfterFailure => self.connect(),
            UsableStep::ConnectExisting => self.connect_existing(),
            UsableStep::Ready => true,
            UsableStep::ProbeAlive => unreachable!("connected 已在上方處理"),
        }
    }

    /// 建立連線失敗：對端不在就記下重啟期限。
    fn note_connect_failure(&mut self) {
        if !self.alive() {
            self.state_mut().expect_restart();
        }
    }

    /// 收到 reply 後更新重啟期限；需要時關掉連線。
    fn note_reply(&mut self, reply: &Value) {
        if self.state_mut().note_reply(reply) {
            self.close();
        }
    }

    /// 測試用：模擬對端關掉連線。
    fn disconnect_for_test(&mut self) {
        self.close();
    }
}

/// 沒有引擎時的 transport：所有請求都失敗。
#[derive(Default)]
pub struct NullTransport {
    state: ConnState,
}

impl Transport for NullTransport {
    fn request(&mut self, _request: &Value) -> Option<Value> {
        self.state.after_call_failure(true, false);
        None
    }
    fn connected(&self) -> bool {
        false
    }
    fn connect(&mut self) -> bool {
        false
    }
    fn close(&mut self) {}
    fn alive(&mut self) -> bool {
        false
    }
    fn state(&self) -> &ConnState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut ConnState {
        &mut self.state
    }
}

/// 0c `Client` 的測試 seam：所有連線狀態都委派給 [`Transport`]。
pub struct Client {
    transport: Box<dyn Transport>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// 沒有引擎的 client；測試用 [`Client::with_transport`] 換掉 transport。
    pub fn new() -> Client {
        Self::with_transport(Box::new(NullTransport::default()))
    }

    /// 換入 transport。
    pub fn with_transport(transport: Box<dyn Transport>) -> Client {
        Client { transport }
    }

    /// 測試：模擬對端關掉連線。
    #[cfg(test)]
    pub(crate) fn disconnect_for_test(&mut self) {
        self.transport.disconnect_for_test();
    }

    /// 測試：縮短重啟期限，避免測試真的等 5 秒。
    #[cfg(test)]
    pub(crate) fn set_restart_until_for_test(&mut self, until: Instant) {
        self.transport.state_mut().set_restart_until(until);
    }

    /// 測試：讀取目前的失敗分類。
    #[cfg(test)]
    pub(crate) fn last_failure(&self) -> Option<Failure> {
        self.transport.state().last_failure()
    }

    /// 測試：直接設定失敗分類。
    #[cfg(test)]
    pub(crate) fn set_last_failure_for_test(&mut self, failure: Failure) {
        self.transport.state_mut().note_failure(failure);
    }

    /// 測試：清掉重啟期限。
    #[cfg(test)]
    pub(crate) fn abandon_restart_for_test(&mut self) {
        self.transport.state_mut().abandon_restart();
    }

    /// 測試：是否還在等新引擎。
    #[cfg(test)]
    pub(crate) fn restart_pending(&self) -> bool {
        self.transport.state().restart_pending()
    }

    /// 每次重新連線後遞增；session 屬於某一代連線。
    pub fn generation(&self) -> u32 {
        self.transport.generation()
    }

    /// 上一次請求失敗是逾時／I/O 失敗（對端還活著），不是重啟。
    pub fn take_transport_failure(&mut self) -> bool {
        self.transport.state_mut().take_transport_failure()
    }

    /// 上一次失敗是否發生在送出請求之前。
    pub fn request_not_sent(&self) -> bool {
        self.transport.state().request_not_sent()
    }

    /// 取走「請求還沒送出」的標記；用來決定重連後是否重送。
    pub fn take_request_not_sent(&mut self) -> bool {
        self.transport.state_mut().take_request_not_sent()
    }

    /// 目前是否持有連線。
    pub fn connected(&self) -> bool {
        self.transport.connected()
    }

    /// 這條 client 現在能不能把請求送到引擎。
    ///
    /// 實作在 [`Transport::usable`]：正式路徑由 `ipc::Client` 的狀態決定。
    pub fn usable(&mut self, may_start: bool) -> bool {
        self.transport.usable(may_start)
    }

    /// 記下請求失敗；對端關線與單純逾時由 transport 分類。
    pub fn note_request_failure(&mut self) {
        self.transport.state_mut().note_request_failure();
    }

    /// 引擎回了 `ok=false`，下一次要重新握手。
    pub fn note_rejected(&mut self) {
        self.transport.state_mut().note_failure(Failure::Rejected);
    }

    /// 最近一次失敗已由成功回覆或 ownership 解決。
    pub fn clear_failure(&mut self) {
        self.transport.state_mut().clear_failure();
    }

    /// 只連已經在執行的引擎，不啟動、不等待。
    pub fn connect_existing(&mut self) -> bool {
        self.transport.connect_existing()
    }

    /// 確保已連上。
    pub fn connect(&mut self) -> bool {
        if self.transport.connected() {
            return true;
        }
        self.transport.connect()
    }

    /// 放掉連線；下一次呼叫照常重連。
    pub fn release(&mut self) {
        self.transport.close();
    }

    /// 按鍵路徑的請求：加上內部標記，讓 IPC 整體預算壓到
    /// [`crate::ipc_budget::KEY_TIMEOUT_MS`]。
    fn call_key(&mut self, mut envelope: Value) -> Option<Value> {
        envelope[KEY_HINT] = Value::Bool(true);
        self.call(&envelope)
    }

    /// 送出請求並讀回 0c 形狀的 reply；翻譯與轉換都在 `parse()` 之前。
    pub fn call(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope, false)
    }

    /// 停頓重繪：逾時不關連線，下一請求沿用同一個 session。
    pub fn call_idle(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope, true)
    }

    /// 非同步停頓重繪：只送出，不等人。
    pub fn send_idle(&mut self, envelope: &Value) -> IdleSend {
        let request = to_ht_request(envelope);
        match self.transport.send_idle(&request) {
            IdleSend::Ready(raw) => IdleSend::Ready(self.decode_reply(raw)),
            IdleSend::Pending => IdleSend::Pending,
            IdleSend::Failed => IdleSend::Failed,
        }
    }

    /// 收非同步停頓重繪的回應。
    pub fn poll_idle(&mut self) -> IdlePoll {
        match self.transport.poll_idle() {
            IdlePoll::Ready(raw) => IdlePoll::Ready(self.decode_reply(raw)),
            other => other,
        }
    }

    fn call_with(&mut self, envelope: &Value, keep_on_failure: bool) -> Option<Value> {
        self.transport.state_mut().set_request_not_sent(false);
        if !self.connect() {
            // 對端已經關掉連線（引擎退出／重啟）時，連不上的這一次就要記下重啟期限；
            // 和 alive() 與 give_up() 的判斷一致，讓 Preflight 立刻知道要等。
            self.transport.note_connect_failure();
            return None;
        }
        let mut request = to_ht_request(envelope);
        // `to_ht_request` 對 key 會重建請求物件，內部預算標記要重新補上。
        if envelope[KEY_HINT].as_bool() == Some(true) {
            request[KEY_HINT] = Value::Bool(true);
        }
        // 0c 的 display 在協定上就是 snapshot；加上內部標記，讓 IPC 用收尾預算，
        // 不與互動 snapshot 混在一起。按鍵路徑另帶 KEY_HINT，仍以 150 ms 為上限。
        if envelope["op"].as_str() == Some("handle")
            && envelope["req"]["type"].as_str() == Some("display")
        {
            request[TEARDOWN_HINT] = Value::Bool(true);
        }
        let raw = if keep_on_failure {
            self.transport.request_idle(&request)
        } else {
            self.transport.request(&request)
        };
        // 失敗狀態（是否關線、要不要重播）由 transport 自己記；idle 逾時
        // 只保留畫面，不把這次失敗帶到下一個 session。
        let raw = raw?;
        let reply = self.decode_reply(raw);
        // health 帶回慢請求時留一行診斷；沒有慢請求的 health 不寫，避免洗版。
        if envelope["op"].as_str() == Some("health") {
            let info = &reply["info"];
            if let Some(op) = info["last_slow_op"].as_str() {
                let number = |value: &Value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .or_else(|| value.as_u64().map(|n| n.to_string()))
                        .unwrap_or_else(|| "?".to_string())
                };
                zlog!(
                    "health: last_slow_op={} last_slow_ms={} last_slow_input_len={}",
                    op,
                    number(&info["last_slow_ms"]),
                    number(&info["last_slow_input_len"])
                );
            }
        }
        Some(reply)
    }

    /// 把 transport 回來的原始 JSON 轉成 0c 形狀的 reply，並更新重啟期限。
    fn decode_reply(&mut self, raw: Value) -> Value {
        let reply = match serde_json::from_value::<Response>(raw.clone()) {
            Ok(response) => response_to_reply(&response),
            Err(_) => raw, // T3 之前的 health／close 等擴充 op
        };
        self.transport.note_reply(&reply);
        reply
    }
}

/// health 回報的新 session 開始時的模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Chinese,
    English,
}

fn initial_mode(info: &Value) -> Option<Mode> {
    match info["initial_mode"].as_str()? {
        "english" => Some(Mode::English),
        "zhuyin" => Some(Mode::Chinese),
        // `japanese` 不再是外殼的輸入模式：日文由 core 依片段推斷，
        // 能力只看 health 的 capability。
        _ => None,
    }
}

#[allow(dead_code)]
fn initial_english(info: &Value) -> Option<bool> {
    initial_mode(info).map(|mode| mode == Mode::English)
}

/// 開 session 的請求。Adapter 改點一：0c `open` 改成 ht `hello`。
fn open_request() -> Value {
    json!({"op": "hello", "protocol": PROTOCOL_VERSION, "client": CLIENT_NAME})
}

/// 0c 的 `parse()`：吃 0c reply 的 `snapshot` 物件，原樣移植。
fn parse(reply: &Value) -> Snapshot {
    let mut s = Snapshot::default();
    let Some(j) = reply.get("snapshot") else {
        return s;
    };
    s.ok = true;
    s.handled = j["handled"].as_bool().unwrap_or(false);
    s.commit = j["commit"].as_str().unwrap_or("").to_string();
    s.suggestion = j["suggestion"].as_str().unwrap_or("").to_string();
    s.japanese = j["japanese"].as_bool().unwrap_or(false);
    // 舊引擎的 State 沒有這個欄位；缺席時留 `None`，不要當成關閉。
    s.output_simplified = j["output_simplified"].as_bool();
    if let Some(p) = j["preedit"].as_array() {
        for g in p {
            s.preedit.push(Segment {
                text: g["text"].as_str().unwrap_or("").to_string(),
                style: g["style"].as_str().unwrap_or("normal").to_string(),
            });
        }
    }
    s.cursor_rune = j["cursor"]["rune"].as_u64().unwrap_or(0) as usize;
    s.cursor_utf16 = j["cursor"]["utf16"].as_u64().unwrap_or(0) as usize;
    // `navigating` 是 snapshot 的兄弟欄位，不在 candidates 物件裡。
    s.navigating = j["navigating"].as_bool().unwrap_or(false);
    if let Some(menu) = j.get("menu").filter(|menu| !menu.is_null()) {
        s.menu = Some(MenuState {
            title: menu["title"].as_str().unwrap_or("").to_string(),
            tabs: menu["tabs"]
                .as_array()
                .map(|tabs| {
                    tabs.iter()
                        .filter_map(|tab| tab.as_str())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            tab: menu["tab"].as_u64().unwrap_or(0) as usize,
        });
    }
    if let Some(c) = j.get("candidates") {
        s.rows = match c["rows"].as_u64().unwrap_or(0) {
            0 => ht_proto::candidate_layout::DEFAULT_ROWS,
            rows => (rows as usize).min(ht_proto::candidate_layout::DEFAULT_ROWS),
        };
        s.columns = match c["columns"].as_u64().unwrap_or(0) {
            0 => ht_proto::candidate_layout::VERTICAL_COLUMNS,
            columns => (columns as usize).clamp(
                ht_proto::candidate_layout::VERTICAL_COLUMNS,
                ht_proto::candidate_layout::MAX_COLUMNS,
            ),
        };
        s.candidate_start = c["start"].as_u64().unwrap_or(0) as usize;
        s.candidate_length = c["length"].as_u64().unwrap_or(0) as usize;
        s.highlight = c["highlight"].as_i64().unwrap_or(0);
        if let Some(items) = c["items"].as_array() {
            for it in items {
                s.candidates.push((
                    it["id"].as_i64().unwrap_or(0),
                    it["text"].as_str().unwrap_or("").to_string(),
                ));
                s.candidate_notes
                    .push(it["note"].as_str().unwrap_or("").to_string());
                let index = s.candidate_keys.len();
                s.candidate_keys.push(match it["key"].as_str() {
                    Some(key) => key.to_string(),
                    None => ht_proto::candidate::selection_key(index),
                });
            }
        }
        let per_page = (s.rows * s.columns).max(1);
        s.page = (s.highlight.max(0) as usize / per_page) as i64;
        s.pages = s.candidates.len().div_ceil(per_page) as i64;
    }
    s
}

/// 套用 reply 需要的上下文；`apply_reply` 的參數太多，集中在這裡。
struct ApplyReply<'a> {
    request: Value,
    kind: &'a str,
    want_english: bool,
    generation_before: u32,
    keep_enter: bool,
    keep_composition: bool,
}

/// 引擎錯誤回覆的分類；只讀 `code`，不比對 `error` 訊息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplyError {
    /// session 已不屬於這條連線：丟掉 id，下一次按鍵重新握手。
    Ownership,
    /// 這條連線未握手：重新握手一次再送同一個請求。
    NotHandshaked,
    /// 其他錯誤：維持原本的致命路徑。
    Other,
}

fn classify_reply_error(reply: &Value) -> ReplyError {
    match reply["code"].as_str() {
        Some("ownership") => ReplyError::Ownership,
        Some("not_handshaked") => ReplyError::NotHandshaked,
        _ => ReplyError::Other,
    }
}

/// bindings／設定值的快取時效；焦點或 Activate 在這段時間內不重問。
const HEALTH_FRESH: Duration = Duration::from_secs(5);

/// 一份 health 快取：目前設定、取得時的連線世代與時間。
///
/// 所有 health 欄位（bindings、簡體、idle、模式與能力）都從這裡讀；按鍵路徑
/// 只准讀取，刷新只發生在 `ensure_health`。
#[derive(Clone, Debug)]
struct HealthCache {
    info: Value,
    generation: u32,
    at: Option<Instant>,
    /// 已向引擎確認新 session 的開始模式。
    mode_known: bool,
}

impl HealthCache {
    fn new() -> HealthCache {
        HealthCache {
            info: Value::Null,
            generation: 0,
            at: None,
            mode_known: false,
        }
    }

    /// 有內容的 info；空物件視同沒有快取。
    fn info(&self) -> Option<&Value> {
        self.info
            .as_object()
            .filter(|info| !info.is_empty())
            .map(|_| &self.info)
    }

    /// 同一世代且時效內才算新鮮。
    fn is_fresh(&self, generation: u32, fresh: Duration) -> bool {
        self.info().is_some()
            && self.generation == generation
            && self.at.is_some_and(|at| at.elapsed() < fresh)
    }

    /// 讀取用：沒有快取時回 `null`。
    fn info_or_null(&self) -> &Value {
        self.info().unwrap_or(&Value::Null)
    }
}

/// 一個輸入欄位在 server 上的 session：請求、重連後的重播、快照的解讀。
pub struct Session {
    client: Client,
    /// 測試用：`handle` 送出的每個請求的 type，依序記下。
    #[cfg(test)]
    pub(crate) sent: Vec<String>,
    id: u64,
    generation: u32,
    /// 中英模式的鏡像：唯一權威是引擎 host frontend 回覆的 `HostFrame.english`，
    /// 外殼只在這裡記最後一次看到的値（langbar 與 Shift 前置判斷會讀）。
    english: bool,
    pub english_state: Snapshot,
    log: Vec<Value>,
    /// host 路徑的重播紀錄：引擎吃掉、畫面仍在組字的 `Key` 事件。
    ///
    /// 舊 `handle` 路徑的 `log` 只記 `key`／`literal` op；adapter 改用
    /// `host` 之後，交接期間打進來的鍵要靠這一份重播，重連後才不會丟字。
    host_log: Vec<HostEvent>,
    /// 傳輸失敗後，下一次連上先送 display 對齊引擎目前的組字，不重播按鍵。
    align_pending: bool,
    /// 引擎目前的「輸出簡體字」：`None` 表示沒有回報能力，`Some` 是權威值。
    simplified: Option<bool>,
    /// 日文能力旗標（health 的鏡像，只有測試與診斷讀）。
    japanese_cap: bool,
    convert_keys_cap: bool,
    clause_display_cap: bool,
    /// 版本 8 以前的 `Request::Key` 不再由 TSF 送；`private` 旗標留在這裡只給
    /// 舊 op 的相容路徑（輸出簡體等）與測試。
    private: bool,
    /// health 的唯一快取；按鍵路徑只讀這裡。
    health: HealthCache,
    /// 下一次 `ensure_health` 是否用啟動預算（Activate 的舊行為）。
    health_startup: bool,
    /// 本地狀態版次：每套用一則回應就加一，用來丟棄遲到的非同步 idle。
    epoch: u64,
    /// 正在等回應的非同步 idle；token 不符就代表已作廢。
    idle_token: u64,
    idle_request: Option<Value>,
    idle_ready: Option<Value>,
    idle_conn_generation: u32,
    idle_epoch: u64,
    /// 引擎回報的 action → 正規化 chord；只在本地比對，命中才送按鍵。
    bindings: BTreeMap<String, String>,
    /// 上次學到的 `settings_revision`。
    bindings_revision: u64,
}

impl Session {
    /// 建立沒有引擎的 session。
    pub fn new() -> Session {
        Session::with_client(Client::new())
    }

    /// 測試：換掉用戶端（模擬引擎斷線）。
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_client_for_test(&mut self, client: Client) {
        self.client = client;
    }

    /// 測試：直接設定 chord 綁定，不經 health。
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_bindings_for_test(
        &mut self,
        bindings: impl IntoIterator<Item = (String, String)>,
    ) {
        self.bindings = bindings.into_iter().collect();
    }

    /// 用指定的 client 建立 session。
    pub fn with_client(client: Client) -> Session {
        Session {
            client,
            #[cfg(test)]
            sent: Vec::new(),
            id: 0,
            generation: 0,
            english: false,
            english_state: Snapshot::default(),
            log: Vec::new(),
            host_log: Vec::new(),
            align_pending: false,
            simplified: None,
            japanese_cap: false,
            convert_keys_cap: false,
            clause_display_cap: false,
            private: false,
            health: HealthCache::new(),
            health_startup: false,
            epoch: 0,
            idle_token: 0,
            idle_request: None,
            idle_ready: None,
            idle_conn_generation: 0,
            idle_epoch: 0,
            bindings: BTreeMap::new(),
            bindings_revision: 0,
        }
    }

    /// 從 health／open 的 info 記下「輸出簡體字」的能力與目前的值。
    ///
    /// 只有引擎宣告 `output_simplified_live` 時才會有值；舊引擎沒有這個
    /// 能力時保持 `None`，指示器與快捷鍵都當成不可用。
    fn learn_simplified(&mut self, info: &Value) -> bool {
        let before = self.simplified;
        self.simplified =
            (info["output_simplified_live"] == "true").then(|| info["output_simplified"] == "true");
        before != self.simplified
    }

    /// 從 health／open 的 info 記下日文能力旗標。
    ///
    /// 這只是能力回報的鏡像（測試與診斷讀），按鍵決策已由引擎的 host
    /// frontend 依自己的設定決定。`Ready` 的真實線路沒有 `info`（舊引擎或
    /// 精簡回覆）；空物件不能用來清掉已學到的能力。
    fn learn_capabilities(&mut self, info: &Value) {
        if info.as_object().is_none_or(|info| info.is_empty()) {
            return;
        }
        self.japanese_cap = info["japanese"] == "true";
        self.convert_keys_cap = info["convert_keys"] == "true";
        self.clause_display_cap = info["clause_display"] == "true";
    }

    /// 從 Ready／Health 的回應學到 bindings 與設定版次。
    fn learn_bindings(&mut self, reply: &Value) {
        if let Some(map) = reply["bindings"].as_object() {
            self.bindings = map
                .iter()
                .filter_map(|(action, chord)| {
                    chord
                        .as_str()
                        .map(|chord| (action.clone(), chord.to_string()))
                })
                .collect();
        }
        self.bindings_revision = reply["settings_revision"]
            .as_u64()
            .or_else(|| {
                reply["info"]["settings_revision"]
                    .as_str()
                    .and_then(|value| value.parse().ok())
            })
            .unwrap_or(self.bindings_revision);
    }

    /// 這一鍵的 chord 是否綁了 action；只查本地表，不產生 IPC。
    pub fn binding_for(&self, chord: &str) -> Option<&str> {
        self.bindings
            .iter()
            .find(|(_, bound)| bound.as_str() == chord)
            .map(|(action, _)| action.as_str())
    }

    /// 把一份 health／hello 的 info 放進唯一快取，並套用能力與簡體狀態。
    ///
    /// 空物件是舊引擎的 `Ready`：不覆蓋已學到的值，也不更新快取時間。
    fn learn_info(&mut self, info: &Value) {
        if info.as_object().is_none_or(|info| info.is_empty()) {
            return;
        }
        self.health.info = info.clone();
        self.health.generation = self.client.generation();
        self.health.at = Some(Instant::now());
        self.learn_capabilities(info);
        self.learn_simplified(info);
    }

    /// health 的唯一刷新入口；快取在同一世代且時效內就直接使用。
    ///
    /// 按鍵路徑不准呼叫這個方法；只有 Activate、OnSetFocus、換欄位與重連會用。
    /// 失敗時保留舊快取，讓按鍵路徑仍能讀到最後一次成功的值。
    fn ensure_health(&mut self, fresh: Duration) -> bool {
        if self.health.is_fresh(self.client.generation(), fresh) {
            return true;
        }
        if !self.client.connected() {
            return false;
        }
        let request = json!({"op": "health"});
        // Activate 的舊行為可以等引擎載入久一點；其他刷新仍走按鍵／探測預算。
        let reply = if self.health_startup {
            self.client.call(&request)
        } else {
            self.client.call_key(request)
        };
        let Some(reply) = reply else {
            return false;
        };
        if reply["ok"] != true {
            return false;
        }
        self.learn_bindings(&reply);
        self.learn_info(&reply["info"]);
        true
    }

    /// 主動向引擎更新 bindings；連不上時保留上一次的表。
    ///
    /// `settings_revision` 沒變就不換表，避免每次焦點更新都重建。
    pub fn refresh_bindings(&mut self) -> bool {
        let before = self.bindings.clone();
        let revision = self.bindings_revision;
        if !self.ensure_health(HEALTH_FRESH) {
            return false;
        }
        before != self.bindings || revision != self.bindings_revision
    }

    /// 「輸出簡體字」目前的值；`None` 表示引擎沒有回報這個能力。
    pub fn simplified(&self) -> Option<bool> {
        self.simplified
    }

    /// 換欄位時重新確認「輸出簡體字」。
    pub fn refresh_simplified(&mut self) -> bool {
        let before = self.simplified;
        let probe = !self.client.connected();
        if probe && !self.client.connect_existing() {
            return false;
        }
        let refreshed = self.ensure_health(Duration::ZERO);
        if probe && self.id == 0 {
            self.client.release();
        }
        refreshed && before != self.simplified
    }

    /// 換欄位用的 refresh_simplified：時效內不再問。
    pub fn refresh_simplified_after(&mut self, fresh: Duration) -> bool {
        if self.health.is_fresh(self.client.generation(), fresh) {
            return false;
        }
        self.refresh_simplified()
    }

    /// 切換「輸出簡體字」。
    pub fn output_simplified(&mut self, on: bool) -> Snapshot {
        if self.simplified.is_none() {
            return Snapshot::default();
        }
        self.handle(json!({"type": "output_simplified", "on": on}))
    }

    /// 不知道中英模式時，從快取學新 session 開始時的模式。
    ///
    /// `from_key` 為真代表在按鍵路徑：只讀快取，絕不送 health。只有 Activate
    /// 會傳 `false`，在那裡刷新一次並可以建立連線。
    pub fn learn_mode(&mut self, from_key: bool) -> bool {
        zlog!(
            "learn_mode 進入 from_key={} mode_known={}",
            from_key,
            self.health.mode_known
        );
        if self.health.mode_known {
            return false;
        }
        let before_english = self.english;
        let before_simplified = self.simplified;
        if from_key {
            if self.health.info().is_none() {
                zlog!("learn_mode 跳過：按鍵路徑沒有 health 快取");
                return false;
            }
        } else {
            let probe = !self.client.connected();
            if probe && !self.client.connect_existing() {
                zlog!("learn_mode 放棄：connect_existing 失敗");
                return false;
            }
            // Activate 不在按鍵回呼上：沿用舊的啟動預算等引擎載入。
            self.health_startup = true;
            let refreshed = self.ensure_health(Duration::ZERO);
            self.health_startup = false;
            if probe && self.id == 0 {
                self.client.release();
            }
            if !refreshed {
                zlog!("learn_mode 放棄：health 沒有 ok");
                return false;
            }
        }
        self.health.mode_known = true;
        if let Some(mode) = self.health.info().and_then(initial_mode) {
            self.english = mode == Mode::English;
        }
        let changed = before_english != self.english || before_simplified != self.simplified;
        zlog!(
            "learn_mode 結束 changed={} mode_known={} english={}",
            changed,
            self.health.mode_known,
            self.english
        );
        changed
    }

    /// 測試：設定日文能力（不經引擎）。
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_japanese_for_test(&mut self, convert_keys: bool) {
        self.japanese_cap = true;
        self.convert_keys_cap = convert_keys;
        self.clause_display_cap = convert_keys;
    }

    /// 引擎是否支援日文。
    pub fn japanese_supported(&self) -> bool {
        self.japanese_cap
    }

    /// 引擎是否認得變換／無變換與 F6 到 F10。
    pub fn convert_keys(&self) -> bool {
        self.japanese_supported() && self.convert_keys_cap
    }

    /// 引擎是否回報文節樣式與目前文節。
    pub fn clause_display(&self) -> bool {
        self.japanese_supported() && self.clause_display_cap
    }

    /// 目前是否英文模式（引擎回覆的鏡像）。
    pub fn english(&self) -> bool {
        self.english
    }

    /// 這條連線的世代：換代代表引擎重新握手，host frontend 也是新的。
    pub fn connection_generation(&self) -> u32 {
        self.client.generation()
    }

    /// 用快捷鍵切換簡體字是否可用；只讀 health 快取。
    pub fn simplified_hotkey(&self) -> bool {
        let info = self.health.info_or_null();
        self.simplified.is_some() && info["simplified_hotkey"] == "true"
    }

    /// server 是否可用。按鍵、計時器與 available() 共用 [`Client::usable`]。
    pub fn available(&mut self) -> bool {
        self.client.usable(true)
    }

    /// 記下請求失敗；對端關線與單純逾時要分開，才能決定重播策略。
    fn note_request_failure(&mut self) {
        self.client.note_request_failure();
    }

    /// 開 session 並在必要時重播。
    fn ensure_open(&mut self) -> bool {
        if self.id != 0 && self.generation == self.client.generation() && self.client.connected() {
            return true;
        }
        let reply = self.client.call_key(open_request());
        let Some(reply) = reply else {
            self.id = 0;
            return false;
        };
        if !reply["ok"].as_bool().unwrap_or(false) {
            zlog_always!(
                "open: code={} error={}",
                reply["code"].as_str().unwrap_or("-"),
                reply["error"].as_str().unwrap_or("?")
            );
            self.id = 0;
            return false;
        }
        // 記住引擎在 Ready 配置的 id；reset／Drop 的 Close 必須送同一個值。
        // 舊引擎或手工偽造的 reply 沒有 session 時退回 1，與原本的固定值相同。
        self.id = reply["session"].as_u64().filter(|id| *id != 0).unwrap_or(1);
        self.generation = self.client.generation();
        let ready_info = &reply["info"];
        let has_ready_info = ready_info.as_object().is_some_and(|info| !info.is_empty());
        // `Ready.bindings` 不論有沒有 info 都要學；能力旗標才需要補 health。
        self.learn_bindings(&reply);
        if has_ready_info {
            self.learn_info(ready_info);
            // 開機直接英文只套用在還沒學過模式的第一次開 session；重連後保留
            // 使用者自己切換的狀態。
            if ready_info["start_mode"] == "english" && !self.health.mode_known {
                self.english = true;
            }
        } else if self.ensure_health(Duration::ZERO) {
            // 真實引擎的 `Response::Ready` 沒有 info；重連後不能因此把能力
            // 清成 false，補一次 health 把 japanese／convert_keys／簡體等
            // 旗標與 start_mode 拿回來。失敗時保留上一次學到的值。
            let info = self.health.info_or_null();
            if info["start_mode"] == "english" && !self.health.mode_known {
                self.english = true;
            }
        }
        if let Some(info) = reply["info"].as_object() {
            zlog_always!(
                "open: session={} server={} data={}",
                self.id,
                info.get("executable_sha256")
                    .and_then(|v| v.as_str())
                    .map(|s| &s[..s.len().min(12)])
                    .unwrap_or("?"),
                info.get("data_sha256")
                    .and_then(|v| v.as_str())
                    .map(|s| &s[..s.len().min(12)])
                    .unwrap_or("?")
            );
        }
        // 重播只補上斷線前已確認成功的按鍵；斷線當下的組字在失敗那一刻
        // 就已 commit 給應用程式（[`Session::commit_composition_on_disconnect`]），
        // 不會進到這裡。
        let log = self.log.clone();
        for req in &log {
            let r = self
                .client
                .call_key(json!({"op": "handle", "session": self.id, "req": req}));
            if r.is_none() {
                self.id = 0;
                return false;
            }
        }
        let host_log = self.host_log.clone();
        for event in &host_log {
            let reply = self.client.call_key(host_envelope(event));
            if reply.is_none() {
                self.id = 0;
                return false;
            }
        }
        if self.align_pending {
            // 上次是逾時而不是重啟：引擎可能已經處理過那個請求，重播會重複輸入。
            // 只問目前組字，讓外殼狀態與引擎一致；引擎回空但本地還有組字時
            // 保留畫面，下一次按鍵再送 key。
            let reply = self
                .client
                .call_key(json!({"op": "handle", "session": self.id, "req": {"type": "display"}}));
            let Some(reply) = reply else {
                // 對齊也失敗：不要每一鍵都卡在對齊，下一次按鍵直接送 key。
                self.align_pending = false;
                self.id = 0;
                return false;
            };
            if reply["ok"].as_bool().unwrap_or(false) {
                let snapshot = parse(&reply);
                if snapshot.ok {
                    if self.english_state.composing() && snapshot.text().is_empty() {
                        // 引擎回空但畫面還有組字：保留這一鍵的畫面，下一次
                        // 按鍵直接送 key，不再重試對齊。
                        zlog_always!("對齊：引擎回空組字，保留目前畫面；下一次按鍵直接送出");
                        self.align_pending = false;
                        self.id = 0;
                        return false;
                    }
                    zlog!(
                        "對齊：重連後 snapshot preedit={} candidates={}",
                        snapshot.text(),
                        snapshot.candidates.len()
                    );
                    self.english_state = snapshot;
                }
            }
            self.align_pending = false;
        }
        // 引擎每條連線都是新的 host frontend（中英模式預設中文）。外殼已知的
        // 模式要補送一次 Toggle，否則重連後模式會漂回中文；回覆的 english
        // 仍是權威値。
        if self.english {
            let reply = self.client.call_key(host_envelope(&HostEvent::Toggle));
            if let Some(frame) = reply
                .filter(|reply| reply["ok"].as_bool() == Some(true))
                .and_then(|reply| reply.get("host").cloned())
                .and_then(|value| serde_json::from_value::<HostFrame>(value).ok())
            {
                self.english = frame.english;
            }
        }
        true
    }

    /// 連線失敗且目前有組字：把組字 commit 給應用程式一次並清空本地狀態。
    ///
    /// 與失焦同一語意（Windows service 的 `leave_focus` 先送組字再清狀態）：
    /// 新 session 無法接續舊組字，與其重連後重建畫面，不如直接送出。回傳的
    /// 快照帶 `commit`，`present()` 會把文字插進文件；`handled=true` 吃掉這一鍵。
    /// 之後的按鍵從新 session 開始。
    ///
    /// 只有連線真的斷了（對端關線、傳輸失敗、連不上或開不了 session）才有意義；
    /// 版本 6 的逾時保留連線與 session，下一鍵繼續用同一個，不進這裡。沒有組字
    /// 或連線還活著時回 `None`，呼叫端照舊保留畫面。
    fn commit_composition_on_disconnect(&mut self) -> Option<Snapshot> {
        if self.client.connected() || !self.english_state.composing() {
            return None;
        }
        // 清掉可能殘留的失敗標記：這一鍵已經決定不重送，也不留給下一次誤觸發。
        self.client.take_request_not_sent();
        self.client.take_transport_failure();
        let preedit = self.english_state.text();
        zlog_always!(
            "連線中斷且組字中：commit {} 字組字並清空，下一鍵重開 session",
            preedit.chars().count()
        );
        let snapshot = Snapshot {
            ok: true,
            handled: true,
            english: self.english,
            commit: preedit,
            ..Snapshot::default()
        };
        self.english_state = Snapshot::default();
        self.log.clear();
        self.host_log.clear();
        self.align_pending = false;
        self.id = 0;
        Some(snapshot)
    }

    /// 傳輸失敗（引擎還活著、連線已關）且沒有組字：丟棄重播紀錄，下一次連上
    /// 先用 snapshot 對齊組字。有組字時走 [`Session::commit_composition_on_disconnect`]，
    /// 不進這裡。
    fn note_transport_failure(&mut self) {
        if !self.client.take_transport_failure() {
            return;
        }
        if !self.log.is_empty() {
            zlog_always!(
                "傳輸失敗：丟棄 {} 筆重播紀錄，改用 snapshot 對齊",
                self.log.len()
            );
        }
        self.log.clear();
        self.host_log.clear();
        self.align_pending = true;
    }

    /// 最後一次成功組字快照；沒有組字時回預設值。
    ///
    /// `commit` 是一次性事件，重放時要清掉，避免同一次提交被送進文件兩次。
    /// `ok` 設為 true 讓外殼照常套用（內容等於目前畫面）。
    fn kept_snapshot(&self, handled: bool) -> Snapshot {
        let mut kept = self.english_state.clone();
        kept.ok = true;
        kept.handled = handled;
        kept.commit.clear();
        kept.reconnected = false;
        kept
    }

    /// 失敗時要保留組字還是照舊回空快照。
    fn keep_or_default(&self, keep: bool) -> Snapshot {
        if keep {
            self.kept_snapshot(true)
        } else {
            Snapshot::default()
        }
    }

    /// 送出一個 proto.Request。連線中斷時自動重連、重開 session 並重播。
    pub fn handle(&mut self, request: Value) -> Snapshot {
        self.handle_retrying(request, true)
    }

    /// 把一個 host 事件送給引擎，拿回決策與畫面。
    ///
    /// 這是 adapter 的唯一按鍵入口：按鍵探測／按下／放開、焦點觀察、候選點選、
    /// 停頓與中英切換都走這裡。引擎的 host frontend 是唯一權威，外殼只照
    /// `HostFrame` 執行（交還宿主或吃掉、寫入 `committed`）。
    ///
    /// 連不上或引擎沒有回應時回傳沒有 frame 的結果：呼叫端一律 fail-open
    /// （按鍵交還宿主），不阻塞 TSF 的 UI 執行緒。
    pub fn host(&mut self, event: HostEvent) -> HostOutcome {
        let envelope = host_envelope(&event);
        #[cfg(test)]
        self.sent.push(host_marker(&event).to_string());
        if !self.client.usable(true) || !self.ensure_open() {
            self.note_request_failure();
            return HostOutcome::unavailable();
        }
        let mut reply = self.client.call_key(envelope.clone());
        // 引擎重開過（這條連線沒握手）：重新握手再送一次，只重試一次。
        if reply.as_ref().is_some_and(|value| {
            value["ok"].as_bool() == Some(false)
                && classify_reply_error(value) == ReplyError::NotHandshaked
        }) {
            zlog_always!("host 引擎回 not_handshaked：重新握手後重送一次");
            self.id = 0;
            self.client.clear_failure();
            reply = self
                .ensure_open()
                .then(|| self.client.call_key(envelope))
                .flatten();
        }
        let Some(reply) = reply else {
            zlog_always!("host 引擎沒有回應（忙碌或重啟中）：交還宿主");
            if !self.client.request_not_sent() {
                self.note_transport_failure();
            }
            self.note_request_failure();
            return HostOutcome::unavailable();
        };
        let outcome = self.accept_host(reply);
        self.record_host_event(&event, &outcome);
        outcome
    }

    /// 記下要重播的 host 事件。
    ///
    /// 只有引擎吃掉、畫面仍在組字的 `Key` 才值得重播：`Probe` 不改狀態、
    /// `Pass` 的鍵由宿主處理、提交或組字結束就代表這段已經完成。
    fn record_host_event(&mut self, event: &HostEvent, outcome: &HostOutcome) {
        if !outcome.available() {
            return;
        }
        let composing = outcome.snapshot.composing();
        if !outcome.snapshot.commit.is_empty() || !composing {
            self.host_log.clear();
            return;
        }
        if matches!(event, HostEvent::Key(_)) && outcome.consumed() {
            self.host_log.push(*event);
        }
    }

    /// 套用一則 host op 的回應。
    fn accept_host(&mut self, reply: Value) -> HostOutcome {
        self.epoch = self.epoch.wrapping_add(1);
        if reply["ok"].as_bool() != Some(true) {
            zlog_always!(
                "host: code={} error={}",
                reply["code"].as_str().unwrap_or("-"),
                reply["error"].as_str().unwrap_or("?")
            );
            if classify_reply_error(&reply) == ReplyError::Ownership {
                self.id = 0;
            }
            return HostOutcome::unavailable();
        }
        let frame = reply
            .get("host")
            .and_then(|value| serde_json::from_value::<HostFrame>(value.clone()).ok());
        let mut snapshot = parse(&reply);
        if let Some(frame) = frame.as_ref() {
            // 中英模式與畫面版本以引擎為準；外殼只鏡射。
            self.english = frame.english;
            self.health.mode_known = true;
        }
        snapshot.english = self.english;
        self.english_state = snapshot.clone();
        // 這一則成功了：上一次的失敗分類（逾時、拒絕）不再沿用。
        self.client.clear_failure();
        zlog!(
            "host 回 ok={} action={:?} route={} english={} composing={} commit_len={}",
            snapshot.ok,
            frame.as_ref().map(|frame| frame.action),
            frame
                .as_ref()
                .map(|frame| frame.route.as_str())
                .unwrap_or("-"),
            self.english,
            snapshot.composing(),
            snapshot.commit.chars().count()
        );
        HostOutcome { frame, snapshot }
    }

    /// 送出一個請求；`retry` 為 `false` 時只連已在執行的引擎。
    ///
    /// 只有「請求還沒送出」的失敗（pending idle 的遲到回應讀不到）會在同一個
    /// 呼叫內重連並重送一次，避免使用者的按鍵被吃掉。真正送出後才失敗的請求
    /// 仍不重送，避免重複輸入。
    fn handle_retrying(&mut self, request: Value, retry: bool) -> Snapshot {
        let retry_request = request.clone();
        let kind = retry_request["type"].as_str().unwrap_or("");
        let snapshot = self.handle_once(request, retry);
        if kind != "idle" && self.client.take_request_not_sent() {
            zlog_always!("handle op={kind} 請求還沒送出：重連後重送一次");
            return self.handle_once(retry_request, true);
        }
        snapshot
    }

    /// 單次送出；重送政策在 [`Session::handle_retrying`]。
    fn handle_once(&mut self, mut request: Value, retry: bool) -> Snapshot {
        if self.private {
            request["private"] = Value::Bool(true);
        }
        let generation_before = self.client.generation();
        let kind = request["type"].as_str().unwrap_or("").to_string();
        // 組字中按 Enter 時，這一鍵無論引擎成敗都不能交還宿主：交還就會多
        // 一個換行。保留最後一次成功的組字快照當退路。
        let keep_enter =
            kind == "key" && is_enter_request(&request) && self.english_state.composing();
        let idle = kind == "idle";
        let keep_idle = idle && self.english_state.composing();
        // 按鍵失敗不能用空 snapshot 讓宿主以為組字結束：連線還留著時保留
        // 畫面上的組字，下一次按鍵再重連；連線真的斷了則把組字 commit 出去
        // （[`Session::commit_composition_on_disconnect`]）。Enter 額外要求
        // handled=true。
        let keep_composition = self.english_state.composing();
        // ht 的 State 只有組字片段帶模式，Committed 完全不帶；外殼的中英
        // 模式得自己記住，成功後補回快照。
        #[cfg(test)]
        self.sent.push(kind.clone());
        let connected = self.client.usable(retry);
        if !connected || !self.ensure_open() {
            // idle 只是這次沒重繪：保留畫面。對方真的關線也留著，下一次按鍵
            // 再重連；計時器不該把使用者的組字清掉。
            if idle {
                zlog_always!("handle op={kind} 暫時沒有回應：保留組字");
                self.note_request_failure();
                return self.keep_or_default(keep_idle);
            }
            // 連不上或開不了 session，而畫面上還有組字：引擎已經不在（組字
            // 代表它幾秒前還在）。把組字 commit 給應用程式再清空，與失焦
            // 同一語意；之後的按鍵從新 session 開始。
            if let Some(snapshot) = self.commit_composition_on_disconnect() {
                self.note_request_failure();
                return snapshot;
            }
            // 引擎還活著只是這次沒回：不要在同一個按鍵上重試到整體期限，
            // 直接放行，下一次按鍵重連後用 snapshot 對齊。請求還沒送出時
            // 保留重播紀錄，外層會重連後重送。
            if !self.client.request_not_sent() {
                self.note_transport_failure();
            }
            zlog_always!("handle op={kind} 引擎忙碌或不可用：保留組字，下一鍵再試");
            self.note_request_failure();
            return self.keep_or_default(keep_composition);
        }
        // 重開 session 可能剛學到新的能力，按鍵請求要用重連後的模式，
        // 而不是進迴圈前的快照。
        let want_english = self.english;
        zlog!(
            "handle 送引擎 op={} session={} req={}",
            kind,
            self.id,
            request
        );
        let envelope = json!({"op": "handle", "session": self.id, "req": request.clone()});
        let mut reply = if idle {
            self.client.call_idle(&envelope)
        } else {
            self.client.call_key(envelope)
        };
        // 引擎說這條連線還沒握手（例如引擎重開過）：重新握手一次，再把同一個
        // 請求送一次。只重試一次；第二次仍失敗就回現有失敗路徑。
        if reply.as_ref().is_some_and(|value| {
            value["ok"].as_bool() == Some(false)
                && classify_reply_error(value) == ReplyError::NotHandshaked
        }) {
            zlog_always!("handle op={kind} 引擎回 not_handshaked：重新握手後重送一次");
            self.id = 0;
            self.client.clear_failure();
            reply = if self.ensure_open() {
                let envelope = json!({"op": "handle", "session": self.id, "req": request.clone()});
                if idle {
                    self.client.call_idle(&envelope)
                } else {
                    self.client.call_key(envelope)
                }
            } else {
                None
            };
        }
        let Some(reply) = reply else {
            if idle {
                zlog_always!("handle op={kind} 逾時：保留組字與連線");
                self.note_request_failure();
                return self.keep_or_default(keep_idle);
            }
            // 請求已送出卻沒有回應：連線真的斷了（不是版本 6 保留連線的逾時）
            // 且還有組字時，把組字 commit 給應用程式再清空。
            if !self.client.request_not_sent() {
                if let Some(snapshot) = self.commit_composition_on_disconnect() {
                    self.note_request_failure();
                    return snapshot;
                }
                self.note_transport_failure();
            }
            zlog_always!("handle op={kind} 引擎沒有回應（忙碌或重啟中）：保留組字，下一鍵再試");
            self.note_request_failure();
            return self.keep_or_default(keep_composition);
        };
        self.apply_reply(
            reply,
            ApplyReply {
                request,
                kind: &kind,
                want_english,
                generation_before,
                keep_enter,
                keep_composition,
            },
        )
    }

    /// 套用一則解碼成功的 reply；按鍵與非同步 idle 共用同一條路徑。
    ///
    /// 任何一則請求完成都算一次狀態變更：之前送出的 idle 回應就算遲到，
    /// 也不能再覆蓋現在的畫面。
    fn apply_reply(&mut self, reply: Value, ctx: ApplyReply<'_>) -> Snapshot {
        let ApplyReply {
            request,
            kind,
            want_english,
            generation_before,
            keep_enter,
            keep_composition,
        } = ctx;
        self.epoch = self.epoch.wrapping_add(1);
        if !reply["ok"].as_bool().unwrap_or(false) {
            let failure = classify_reply_error(&reply);
            zlog_always!(
                "handle op={} 引擎回 ok=false code={} error={}",
                kind,
                reply["code"].as_str().unwrap_or("-"),
                reply["error"].as_str().unwrap_or("?")
            );
            match failure {
                // session 已不屬於這條連線：下一次按鍵重新握手即可。不要標成
                // 失敗／restart，否則會多一次失敗往返與 backoff。
                ReplyError::Ownership => {
                    self.id = 0;
                    self.client.clear_failure();
                }
                // not_handshaked 已在 handle_once 重試過一次；走到這裡代表重試
                // 也失敗，維持原本的致命路徑。
                ReplyError::NotHandshaked | ReplyError::Other => {
                    self.id = 0;
                    self.client.note_rejected();
                }
            }
            return self.keep_or_default(keep_composition);
        }
        let mut s = parse(&reply);
        // 停頓重繪沒有結果時保留目前組字。空 preedit 只能是「本來就沒有
        // 組字」；引擎忙碌、逾時或剛換到空 session 都不該讓畫面變空。
        if kind == "idle" && self.english_state.composing() && !s.composing() {
            zlog_always!(
                "idle 沒有結果，保留目前組字 preedit={:?}",
                self.english_state.text()
            );
            return self.kept_snapshot(false);
        }
        // 組字中的 Enter 即使引擎回空組字或 handled=false，也要由輸入法吃下；
        // 同時把畫面上的組字留著，不能因為上游狀態有問題就換行。
        if keep_enter {
            if s.commit.is_empty() && !s.composing() {
                zlog_always!("Enter 沒有結果，保留目前組字並吃掉這一鍵");
                self.client.clear_failure();
                return self.kept_snapshot(true);
            }
            s.handled = true;
        }
        s.reconnected = generation_before != self.client.generation();
        // 引擎的片段模式只描述組字語言，不是外殼的中英模式。外殼模式
        // 一律由自己保存；片段語言留在 `preedit` 樣式與 suggestion 來源。
        s.english = want_english;
        if kind == "output_simplified" {
            s.handled = true;
        }
        if !s.commit.is_empty() || kind == "cancel" || !s.composing() {
            self.log.clear();
        } else if kind != "output_simplified" {
            self.log.push(request);
        }
        self.english = s.english;
        // 引擎的 State 是字形開關的權威值；舊引擎沒送時才沿用 health。
        // 能力以 health 的 `output_simplified_live` 為準，不在這裡把 `None`
        // 變成 `Some(false)`，否則沒有轉換器的引擎會被誤判成可用。
        if let Some(on) = s.output_simplified {
            if self.simplified.is_some() || on {
                self.simplified = Some(on);
            }
        }
        self.health.mode_known = true;
        self.english_state = s.clone();
        self.client.clear_failure();
        zlog!(
            "handle 引擎回 op={} ok={} handled={} composing={} cursor_rune={} preedit={} commit={}",
            kind,
            s.ok,
            s.handled,
            s.composing(),
            s.cursor_rune,
            s.text(),
            s.commit
        );
        s
    }

    /// 清除重播紀錄。
    pub fn reset(&mut self) {
        self.log.clear();
        self.host_log.clear();
        self.align_pending = false;
        self.english_state = Snapshot::default();
        if self.id != 0 && self.generation == self.client.generation() {
            let _ = self
                .client
                .call(&json!({"op": "close", "session": self.id}));
        }
        self.id = 0;
    }

    /// 是否還有引擎端的候選窗／選單狀態（含 `keep_candidates`）。
    ///
    /// 候選窗開著時 `navigating` 為 true；選字後即使組字片段已套用，
    /// `navigating` 仍留著，直到 Escape 或游標離開（核心的 `keepCandidates`）。
    pub fn candidates_open(&self) -> bool {
        self.english_state.navigating || self.english_state.menu.is_some()
    }

    /// 失焦時丟掉引擎端的候選／選單狀態。
    ///
    /// 引擎的 `CompositionTerminated` 就是「宿主終止組字」：與按 Esc 同一條
    /// 路，核心的 `keepCandidates` 一併清掉。沒有開著的候選或選單就不送，
    /// 焦點變化不該為此喚醒引擎。
    pub fn clear_candidates(&mut self) -> HostOutcome {
        if !self.candidates_open() {
            return HostOutcome::unavailable();
        }
        self.host(HostEvent::CompositionTerminated)
    }

    /// 測試與其他 wrapper 用的舊 op 入口：送一個按鍵。
    ///
    /// TSF 自己不再走這裡（host op 是唯一入口），但 `Request::Key` 仍留在
    /// 協定上給其他 wrapper，快照解析與重連狀態機的測試也還需要它。
    #[cfg(test)]
    pub fn key(&mut self, key: &str) -> Snapshot {
        self.key_with_flags(key, false, false)
    }

    /// 測試：送一個按鍵與 Caps／Shift 旗標。
    #[cfg(test)]
    pub fn key_with_flags(&mut self, key: &str, caps: bool, shift: bool) -> Snapshot {
        self.handle(json!({"type": "key", "key": key, "caps": caps, "shift": shift}))
    }

    /// 測試：送出帶修飾鍵的結構化按鍵。
    #[cfg(test)]
    pub fn key_chord(&mut self, key: &ht_proto::Key) -> Snapshot {
        self.handle(json!({"type": "key", "key": key}))
    }

    /// 測試：把字面文字原樣交給引擎接在目前組字後面。
    #[cfg(test)]
    pub fn literal(&mut self, text: &str) -> Snapshot {
        self.handle(json!({"type": "literal", "text": text}))
    }

    /// 停頓後請引擎立刻做日文ライブ変換。
    ///
    /// 引擎對非日文組字是 no-op，回目前快照；外殼用同一條 `present` 套用。
    /// 計時器路徑不重試、不主動啟動引擎，連不上就放棄這一次。
    ///
    /// UI 執行緒不該走這條同步路徑；正式服務用 [`Session::idle_start`] 送出、
    /// 再以 WM_TIMER 呼叫 [`Session::idle_poll`] 收結果。這裡保留同步版本給
    /// 測試與非互動呼叫端。
    pub fn idle(&mut self) -> Snapshot {
        let composing = self.english_state.composing();
        let Some(ticket) = self.idle_start() else {
            return self.keep_or_default(composing);
        };
        let started = Instant::now();
        loop {
            match self.idle_poll(&ticket) {
                IdleOutcome::Complete(snapshot) => return snapshot,
                IdleOutcome::Pending => {
                    if started.elapsed() >= Duration::from_millis(IDLE_TIMEOUT_MS as u64) {
                        self.idle_abandon(&ticket);
                        zlog_always!("idle 逾時：保留組字與連線");
                        self.note_request_failure();
                        return self.keep_or_default(composing);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                IdleOutcome::Stale | IdleOutcome::Lost => {
                    return self.keep_or_default(composing);
                }
            }
        }
    }

    /// 非同步停頓重繪：送出後立刻返回，UI 執行緒不必等引擎算完。
    pub fn idle_start(&mut self) -> Option<IdleTicket> {
        if !self.client.usable(false) {
            zlog!("idle 略過：沒有可用連線");
            return None;
        }
        if !self.ensure_open() {
            zlog_always!("idle 暫時沒有回應：保留組字");
            self.note_request_failure();
            return None;
        }
        #[cfg(test)]
        self.sent.push("idle".to_string());
        let envelope = host_envelope(&HostEvent::Idle);
        let generation = self.client.generation();
        let epoch = self.epoch;
        match self.client.send_idle(&envelope) {
            IdleSend::Pending => {}
            IdleSend::Ready(reply) => self.idle_ready = Some(reply),
            IdleSend::Failed => {
                zlog_always!("idle 沒有送出：保留組字");
                self.note_request_failure();
                return None;
            }
        }
        self.idle_token = self.idle_token.wrapping_add(1);
        self.idle_request = Some(host_envelope(&HostEvent::Idle));
        self.idle_conn_generation = generation;
        self.idle_epoch = epoch;
        zlog!("idle 已非同步送出 session={}", self.id);
        Some(IdleTicket {
            token: self.idle_token,
        })
    }

    /// 收非同步 idle 的回應；狀態在送出後變過就丟棄。
    pub fn idle_poll(&mut self, ticket: &IdleTicket) -> IdleOutcome {
        if ticket.token != self.idle_token {
            return IdleOutcome::Stale;
        }
        if self.client.generation() != self.idle_conn_generation || self.epoch != self.idle_epoch {
            self.idle_token = self.idle_token.wrapping_add(1);
            self.idle_request = None;
            self.idle_ready = None;
            zlog_always!("idle 回應遲到：組字狀態已變，丟棄");
            return IdleOutcome::Stale;
        }
        let reply = match self.idle_ready.take() {
            Some(reply) => reply,
            None => match self.client.poll_idle() {
                IdlePoll::Pending => return IdleOutcome::Pending,
                IdlePoll::Ready(reply) => reply,
                IdlePoll::Gone => {
                    self.idle_token = self.idle_token.wrapping_add(1);
                    self.idle_request = None;
                    self.note_request_failure();
                    zlog_always!("idle 連線沒了：保留組字");
                    return IdleOutcome::Lost;
                }
            },
        };
        self.idle_request = None;
        let outcome = self.accept_host(reply);
        if !outcome.available() {
            return IdleOutcome::Lost;
        }
        IdleOutcome::Complete(outcome.snapshot)
    }

    /// 放棄這次非同步 idle；連線上遲到的回應留給下一個按鍵補讀。
    pub fn idle_abandon(&mut self, ticket: &IdleTicket) {
        if ticket.token == self.idle_token {
            self.idle_token = self.idle_token.wrapping_add(1);
            self.idle_request = None;
            self.idle_ready = None;
        }
    }

    /// 單按 Shift 或輸入指示器按鈕切換中英。
    ///
    /// 中英模式由引擎的 host frontend 持有；這裡只送 [`HostEvent::Toggle`]，
    /// 回覆的 `english` 才是權威値（外殼只鏡射）。連不上時模式不變。
    pub fn toggle(&mut self) -> HostOutcome {
        self.host(HostEvent::Toggle)
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.id != 0 && self.generation == self.client.generation() {
            let _ = self
                .client
                .call(&json!({"op": "close", "session": self.id}));
        }
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn suggestion_source_separates_zhuyin_from_english() {
        let state = |mode: &str, suggestion: Option<&str>| Response::State {
            committed: String::new(),
            preedit: "su".into(),
            cursor: 2,
            candidates: Vec::new(),
            details: Vec::new(),
            segments: vec![ht_proto::SegmentInfo {
                start: 0,
                end: 2,
                mode: mode.into(),
                script: "latin".into(),
            }],
            highlighted: 0,
            cursor_rune: 2,
            suggestion: suggestion.map(str::to_string),
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        };
        // 補全尾綴仍照引擎給的來源顯示；外殼不再自行分類成英文待選字。
        let zhuyin = parse(&response_to_reply(&state("zhuyin", Some("你"))));
        assert_eq!(zhuyin.suggestion, "你");

        let english = parse(&response_to_reply(&state("english", Some("lo"))));
        assert_eq!(english.suggestion, "lo");

        let none = parse(&response_to_reply(&state("english", None)));
        assert!(none.suggestion.is_empty());

        // 片段語言不再變成外殼模式。
        let wire = state_to_snapshot_value(&state("english", Some("lo")));
        assert!(wire.get("mode").is_none(), "{wire}");
        assert!(
            wire.get("suggestion_kind").is_none(),
            "suggestion_kind 已刪除：{wire}"
        );
        assert!(!english.english, "片段語言不是外殼模式");
    }

    #[test]
    fn open_request_is_profile_free() {
        let open = open_request();
        assert_eq!(open["op"], "hello", "adapter 改點一：0c open 改成 ht hello");
        assert_eq!(open["protocol"], PROTOCOL_VERSION);
        assert_eq!(
            open["protocol"], 8,
            "版本 8 新增 host op 並恢復 toggle，握手只收 8"
        );
        assert_eq!(open["client"], CLIENT_NAME);
        assert!(open.get("version").is_none());
        assert!(open.get("language").is_none(), "open 不能帶語言：{open}");
        assert_eq!(
            open.as_object().unwrap().len(),
            3,
            "hello 只有 op／protocol／client：{open}"
        );
    }

    #[test]
    fn initial_mode_has_no_japanese_input_mode() {
        assert_eq!(
            initial_english(&json!({"initial_mode": "english"})),
            Some(true)
        );
        assert_eq!(
            initial_english(&json!({"initial_mode": "zhuyin"})),
            Some(false)
        );
        assert_eq!(
            initial_english(&json!({"initial_mode": "japanese"})),
            None,
            "japanese 不再是外殼模式"
        );
        assert_eq!(
            initial_mode(&json!({"initial_mode": "japanese"})),
            None,
            "日文只看 capability"
        );
        assert_eq!(
            initial_mode(&json!({"initial_mode": "zhuyin"})),
            Some(Mode::Chinese)
        );
        assert_eq!(initial_mode(&json!({"initial_mode": "future"})), None);
        assert_eq!(initial_english(&json!({"version": "old"})), None);
    }

    #[test]
    fn candidate_notes_line_up_with_candidates() {
        let reply: Value = serde_json::from_str(
            r#"{"snapshot":{"handled":true,"candidates":{"page":0,"pages":1,"highlight":0,
                "items":[{"id":0,"text":"吃"},{"id":1,"text":"痴","note":"近音 ㄔ"}]}}}"#,
        )
        .unwrap();
        let s = parse(&reply);
        assert_eq!(s.candidates.len(), 2);
        assert_eq!(
            s.candidate_notes,
            vec!["".to_string(), "近音 ㄔ".to_string()]
        );
        assert_eq!(s.candidate_keys, vec!["1", "2"]);
    }

    #[test]
    fn candidate_range_is_parsed_for_segment_following() {
        let s = parse(&json!({"snapshot": {"handled": true, "candidates": {
            "start": 1, "length": 2, "items": [{"id": 4, "text": "風景"}]}}}));
        assert_eq!((s.candidate_start, s.candidate_length), (1, 2));
        assert_eq!(s.candidates, vec![(4, "風景".to_string())]);
        let old = parse(&json!({"snapshot": {"candidates": {"items": [{"id": 0, "text": "我"}]}}}));
        assert_eq!((old.candidate_start, old.candidate_length), (0, 0));
    }

    #[test]
    fn english_candidates_keep_core_keys_and_notes() {
        let response = Response::State {
            committed: String::new(),
            preedit: "hel".into(),
            cursor: 3,
            candidates: vec!["hello".into(), "help".into()],
            details: vec![
                ht_proto::CandidateDetail {
                    reading: "hello".into(),
                    source: ht_core_source(),
                    cost: 0,
                    learned: false,
                    pos: None,
                    key: Some("1".into()),
                    note: Some("問候".into()),
                },
                ht_proto::CandidateDetail {
                    reading: "help".into(),
                    source: ht_core_source(),
                    cost: 1,
                    learned: false,
                    pos: None,
                    key: Some("2".into()),
                    note: Some("help".into()),
                },
            ],
            segments: vec![ht_proto::SegmentInfo {
                start: 0,
                end: 3,
                mode: "english".into(),
                script: "latin".into(),
            }],
            highlighted: 0,
            cursor_rune: 3,
            suggestion: None,
            label: None,
            navigating: true,
            rows: 10,
            columns: 1,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        };
        let s = parse(&response_to_reply(&response));
        assert_eq!(s.candidate_keys, vec!["1", "2"]);
        assert_eq!(s.candidate_notes, vec!["問候", "help"]);
        assert!(!s.english, "片段語言不再推導成外殼模式");
    }

    #[test]
    fn candidate_keys_follow_the_engine() {
        let s = parse(
            &json!({"snapshot": {"mode": "zhuyin", "candidates": {"items": [
            {"id": 0, "text": "是", "key": "1"}, {"id": 1, "text": "式", "key": "q"}, {"id": 2, "text": "示", "key": ";"}]}}}),
        );
        assert_eq!(s.candidate_keys, vec!["1", "q", ";"]);
        let items: Vec<Value> = (0..10).map(|i| json!({"id": i, "text": "字"})).collect();
        let old = parse(&json!({"snapshot": {"mode": "zhuyin", "candidates": {"items": items}}}));
        assert_eq!(
            old.candidate_keys,
            vec!["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]
        );
        let english = parse(
            &json!({"snapshot": {"mode": "english", "candidates": {"items": [{"id": 0, "text": "hello"}]}}}),
        );
        assert_eq!(english.candidate_keys, vec!["1"], "英文候選也有數字鍵");
    }

    #[test]
    fn preedit_styles_are_parsed() {
        let s = parse(&json!({"snapshot": {"handled": true,
        "preedit": [
            {"text": "我和", "style": "normal"},
            {"text": "世傑", "style": "marked"},
            {"text": "20", "style": "reading"}
        ]}}));
        assert_eq!(s.preedit[1].style, "marked");
        assert_eq!(s.preedit[2].style, "reading");
        assert!(parse(&json!({"snapshot": {"handled": true}}))
            .preedit
            .is_empty());
    }

    #[test]
    fn handled_is_read_from_the_field_not_inferred_from_preedit() {
        let response = Response::state_with_handled(ht_proto::Snapshot::from_preedit("a"), None);
        let wire = state_to_snapshot_value(&response);
        assert_eq!(
            wire["handled"], false,
            "沒有 handled 的舊引擎不能再用 preedit 推斷"
        );

        let response =
            Response::state_with_handled(ht_proto::Snapshot::from_preedit(""), Some(true));
        let wire = state_to_snapshot_value(&response);
        assert_eq!(wire["handled"], true, "preedit 空也可以是 handled");
    }

    #[test]
    fn state_committed_becomes_snapshot_commit() {
        let response =
            Response::state_with_committed(ht_proto::Snapshot::from_preedit(""), Some(true), "我");
        let snapshot = parse(&response_to_reply(&response));
        assert_eq!(snapshot.commit, "我");
        assert!(snapshot.handled);
        assert!(!snapshot.composing());
    }

    #[test]
    fn committed_post_state_is_applied_whole() {
        let response = Response::committed(
            "我",
            ht_proto::Snapshot {
                rows: 10,
                columns: 1,
                ..ht_proto::Snapshot::from_preedit("")
            },
        );
        let snapshot = parse(&response_to_reply(&response));
        assert_eq!(snapshot.commit, "我");
        assert!(snapshot.handled);
        assert_eq!(snapshot.text(), "", "post_state 的 preedit 直接套用");
        assert_eq!(snapshot.rows, 10);
        assert_eq!(snapshot.columns, 1);
    }

    #[test]
    fn japanese_segment_styles_are_parsed() {
        let s = parse(&json!({"snapshot": {
            "handled": true,
            "preedit": [{"text": "今日", "style": "clause"}, {"text": "は", "style": "clause_active"}]
        }}));
        assert!(!s.english, "片段語言不是外殼模式");
        // 引擎沒有 capability 時仍保留核心給的文節樣式。
        assert_eq!(s.preedit[0].style, "clause");
        assert_eq!(s.preedit[1].style, "clause_active");
        assert!(parse(&json!({"snapshot": {"handled": true}}))
            .preedit
            .is_empty());
    }

    #[test]
    fn japanese_capabilities_survive_empty_info() {
        let mut s = Session::new();
        assert!(!s.japanese_supported() && !s.convert_keys() && !s.clause_display());
        s.learn_capabilities(
            &json!({"japanese": "true", "convert_keys": "true", "clause_display": "true"}),
        );
        assert!(s.japanese_supported() && s.convert_keys() && s.clause_display());
        // Ready 沒有 info 時會送空物件；不能用它把能力清掉。重連時另外
        // 補一次 health（見 reconnect_refreshes_capabilities_from_health）。
        s.learn_capabilities(&json!({}));
        assert!(s.japanese_supported() && s.convert_keys() && s.clause_display());
        s.set_japanese_for_test(false);
        assert!(s.japanese_supported());
        assert!(!s.convert_keys() && !s.clause_display());
    }

    /// vocab 新鍵名（Shift＋方向鍵）由引擎依自己的設定產生；adapter 只把
    /// 原始按鍵原樣送出，不再自己組鍵名、也不再依引擎回報降級。
    #[test]
    fn shift_arrow_is_sent_as_a_raw_host_key() {
        use ht_proto::host::{HostKey, Modifiers, NamedKey};

        let shifted = HostKey::named(NamedKey::Left).with_modifiers(Modifiers::SHIFT);
        assert_eq!(
            shifted.styled_protocol(true, false).as_deref(),
            Some("ShiftLeft"),
            "引擎開啟 vocab 時才有新鍵名"
        );
        assert_eq!(
            shifted.styled_protocol(false, false).as_deref(),
            Some("Left"),
            "沒有 vocab 時就是原本的鍵"
        );

        let request = super::host_envelope(&HostEvent::Key(shifted));
        assert_eq!(request["op"], "host");
        assert_eq!(request["event"]["kind"], "key");
        assert_eq!(request["event"]["named"], "left");
        assert_eq!(request["event"]["modifiers"]["shift"], true);
        assert!(
            request.get("key").is_none(),
            "不得再送 0c 字串鍵：{request}"
        );
    }

    // 外殼現在只保存 suggestion 尾綴；英文補全不再有 pending／kind 狀態。
    #[test]
    fn english_suggestion_is_plain_text_without_pending() {
        let state = Response::State {
            committed: String::new(),
            preedit: "hel".into(),
            cursor: 3,
            candidates: vec!["hello".into()],
            details: vec![ht_proto::CandidateDetail {
                reading: "hello".into(),
                source: ht_core_source(),
                cost: 0,
                learned: false,
                pos: None,
                key: None,
                note: None,
            }],
            segments: vec![ht_proto::SegmentInfo {
                start: 0,
                end: 3,
                mode: "english".into(),
                script: "latin".into(),
            }],
            highlighted: 0,
            cursor_rune: 3,
            suggestion: Some("lo".into()),
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        };
        let reply = response_to_reply(&state);
        let s = parse(&reply);
        assert!(s.ok);
        assert_eq!(s.suggestion, "lo");
        assert_eq!(s.text(), "hel");
        assert_eq!(s.cursor_utf16, 3);
        assert_eq!(s.candidate_keys, vec!["1"]);

        let no_suggestion = Response::State {
            committed: String::new(),
            preedit: "hel".into(),
            cursor: 3,
            candidates: Vec::new(),
            details: Vec::new(),
            segments: Vec::new(),
            highlighted: 0,
            cursor_rune: 3,
            suggestion: None,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        };
        let s = parse(&response_to_reply(&no_suggestion));
        assert!(s.suggestion.is_empty(), "沒有 suggestion 就是空字串");
    }

    #[test]
    fn ready_reply_carries_the_engine_session_id() {
        let ready = Response::Ready {
            protocol: PROTOCOL_VERSION,
            engine: "ht-engine test".into(),
            session: 23,
            bindings: Default::default(),
        };
        let reply = response_to_reply(&ready);
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["session"], 23, "adapter 不可再寫死 session 1");
        assert_eq!(reply["engine"], "ht-engine test");

        // 模擬 protocol 3 的舊引擎：Ready 沒有 session 欄位。
        let old: Response =
            serde_json::from_str(r#"{"op":"ready","protocol":3,"engine":"old"}"#).unwrap();
        assert_eq!(
            response_to_reply(&old)["session"],
            1,
            "舊引擎沒有 session 欄位時沿用 1"
        );
    }

    /// 測試用候選來源；只需一個合法的 `CandidateSource` 值。
    fn ht_core_source() -> ht_proto::CandidateSource {
        ht_proto::CandidateSource::Lexicon
    }
}

/// idle 鍵（哪些鍵在沒組字時先送引擎）的決策已搬到引擎的 `HostConfig`；
/// 外殼只送 Probe，不做任何本地過濾。這裡驗 adapter 這一側的契約。
#[cfg(test)]
mod host_probe_tests {
    use super::*;

    #[test]
    fn probe_is_sent_as_a_host_event_with_the_raw_key() {
        use ht_proto::host::HostKey;

        let request = host_envelope(&HostEvent::Probe(HostKey::char('=')));
        assert_eq!(request["op"], "host");
        assert_eq!(request["event"]["kind"], "probe");
        assert_eq!(request["event"]["text"], "=");
        assert!(
            request.get("type").is_none(),
            "不得再走 0c 的 handle op：{request}"
        );

        // 聲調鍵與 idle 鍵都一樣是原始按鍵：要不要吃由引擎回答。
        for ch in ["3", "6", "=", "a"] {
            let request = host_envelope(&HostEvent::Probe(HostKey::char(
                ch.chars().next().unwrap_or('a'),
            )));
            assert_eq!(request["event"]["text"], ch, "{ch}");
        }
    }

    #[test]
    fn probe_does_not_consult_the_adapter_health_cache() {
        // 舊架構在這裡讀 health 的 idle_keys／tone_mark_keys 做本地判斷；cutover
        // 後 Probe 只是一個 host 事件，信封裡沒有任何設定欄位。
        let request = host_envelope(&HostEvent::Probe(ht_proto::host::HostKey::char('a')));
        assert_eq!(
            request.as_object().map(|object| object.len()),
            Some(2),
            "只有 op 與 event：{request}"
        );
        assert!(request.get("info").is_none());
        assert!(request.get("idle_keys").is_none());
    }
}

#[cfg(test)]
mod tests {
    //! 0c 的 named-pipe fixture 改成記憶體 transport：行為與測試名照搬，
    //! 只想驗證狀態機，不碰真的 pipe 與 Windows API。
    use super::*;
    use std::sync::{Arc, Mutex};

    #[cfg(not(windows))]
    use super::keys::to_protocol as protocol_name;
    #[cfg(windows)]
    use crate::keys::to_protocol as protocol_name;

    /// 沒有 private 的字串鍵名也要轉成結構化 Key。
    ///
    /// 少了這一步，引擎收到 `{"op":"key","key":"l"}` 會反序列化失敗並關掉連線，
    /// 外殼之後每次寫入都失敗；實機症狀就是「每鍵都放行、只打出英文」。
    #[test]
    fn to_ht_request_converts_plain_key_names() {
        let envelope = json!({
            "op": "handle",
            "session": 1,
            "req": {"type": "key", "key": "l"},
        });
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "key");
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        match parsed {
            ht_proto::Request::Key { key } => {
                assert_eq!(key.code, ht_proto::KeyCode::Char('l'));
                assert!(!key.private);
            }
            other => panic!("應是 Key 請求：{other:?}"),
        }
    }

    /// Caps Lock 只帶旗標，字串鍵本身仍是基礎字元；Shift 另外帶。
    #[test]
    fn to_ht_request_carries_caps_and_shift_flags() {
        let envelope = json!({
            "op": "handle",
            "session": 1,
            "req": {"type": "key", "key": "a", "caps": true, "shift": true},
        });
        let request = to_ht_request(&envelope);
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        match parsed {
            ht_proto::Request::Key { key } => {
                assert_eq!(key.code, ht_proto::KeyCode::Char('a'));
                assert_eq!(key.text, Some('a'));
                assert!(key.caps);
                assert!(key.shift);
            }
            other => panic!("應是 Key 請求：{other:?}"),
        }
    }

    /// 日文逐鍵預覽：引擎把未完成的羅馬字放在 `preedit`，但 `segments` 只涵蓋
    /// 已轉出的かな。外殼若只照 `segments` 切字，畫面每鍵都少一截，實機就變成
    /// 「打完才顯示」。這裡要求尾巴原樣接回，游標也落在尾巴之後。
    #[test]
    fn japanese_pending_romaji_tail_is_kept_in_preedit() {
        let wire = json!({
            "op": "state",
            "preedit": "わt",
            "cursor": 1,
            "candidates": [],
            "segments": [{"start": 0, "end": 1, "mode": "japanese", "script": "kana"}],
            "cursor_rune": 1
        });
        let response: ht_proto::Response = serde_json::from_value(wire).expect("state 要能解析");
        let reply = response_to_reply(&response);
        let snapshot = parse(&reply);
        assert_eq!(snapshot.text(), "わt", "未完成的羅馬字不可被切掉");
        assert_eq!(snapshot.cursor_rune, 2, "游標要落在未完成羅馬字之後");
        assert_eq!(snapshot.cursor_utf16, 2);

        // 第一鍵還沒有任何かな片段：整段都是未完成的羅馬字。
        let wire = json!({
            "op": "state", "preedit": "w", "cursor": 0, "candidates": [],
            "segments": [], "cursor_rune": 0
        });
        let response: ht_proto::Response = serde_json::from_value(wire).expect("state 要能解析");
        let snapshot = parse(&response_to_reply(&response));
        assert_eq!(snapshot.text(), "w");
        assert_eq!(snapshot.cursor_rune, 1);
    }

    /// 0c 的 `display` 要翻成 ht 的 `snapshot`。
    ///
    /// 直接送 `display` 引擎會回 UnknownOp，而這個請求會被記進重播紀錄；之後
    /// `ensure_open` 每次重播都失敗，session 再也開不起來——實機症狀是進英文
    /// 模式後每個鍵都「server 不可用，放行按鍵」。
    /// 0c 的 cancel 要翻成「按 Escape」，引擎才清得掉組字。
    ///
    /// 送原樣會回 UnknownOp，宿主每次終止組字都重試三次。
    /// 引擎的 `state` 要能一路帶到 TIP 的 `Snapshot`：`navigating` 與候選清單。
    ///
    /// 這是候選窗顯示的唯一依據（`present_in_edit` 的 `show` 條件）；
    /// 少了 `navigating` 就永遠不開窗，少了候選就是空窗。
    #[test]
    fn engine_state_reaches_snapshot_navigating_and_candidates() {
        let wire = json!({
            "op": "state",
            "preedit": "台",
            "cursor": 1,
            "candidates": ["台", "抬", "臺"],
            "details": [
                {"reading": "ㄊㄞˊ", "source": "lexicon", "cost": 9469},
                {"reading": "ㄊㄞˊ", "source": "lexicon", "cost": 12112},
                {"reading": "ㄊㄞˊ", "source": "lexicon", "cost": 12133}
            ],
            "segments": [{"start": 0, "end": 1, "mode": "zhuyin", "script": "latin"}],
            "cursor_rune": 1,
            "navigating": true
        });
        let response: ht_proto::Response = serde_json::from_value(wire).expect("state 要能解析");
        let reply = response_to_reply(&response);
        let snapshot = parse(&reply);
        assert!(snapshot.ok, "reply 要是 ok：{reply:?}");
        assert!(snapshot.navigating, "navigating 要帶到 Snapshot");
        assert!(snapshot.composing(), "有 preedit 就算組字中");
        assert_eq!(snapshot.candidates.len(), 3, "候選要帶到 Snapshot");
        assert_eq!(snapshot.candidates[0].1, "台");
    }

    /// 選單狀態要一路帶到 TSF 的 `Snapshot`，而且不靠 `navigating` 就能顯示。
    #[test]
    fn service_display_maps_menu_state_without_navigating() {
        let wire = json!({
            "op": "state",
            "preedit": "",
            "cursor": 0,
            "candidates": ["，", "、"],
            "details": [
                {"reading": "", "source": "literal", "cost": 0},
                {"reading": "", "source": "literal", "cost": 0}
            ],
            "cursor_rune": 0,
            "navigating": false,
            "menu": {
                "kind": "symbols",
                "title": "標點 · Tab → 括號引號",
                "tabs": ["標點", "括號引號", "數學"],
                "tab": 1
            }
        });
        let response: ht_proto::Response = serde_json::from_value(wire).expect("state 要能解析");
        let snapshot = parse(&response_to_reply(&response));
        let menu = snapshot.menu.as_ref().expect("menu 要帶到 Snapshot");
        assert_eq!(menu.title, "標點 · Tab → 括號引號");
        assert_eq!(menu.tabs, ["標點", "括號引號", "數學"]);
        assert_eq!(menu.tab, 1);
        assert!(snapshot.composing(), "選單開著就算組字");
        assert!(
            snapshot.wants_candidate_window(),
            "選單不需要 navigating 也顯示"
        );
        assert!(!snapshot.navigating);

        // 沒有 menu 時維持原本的顯示規則。
        let plain = Snapshot {
            candidates: vec![(0, "台".into())],
            ..Snapshot::default()
        };
        assert!(!plain.wants_candidate_window(), "沒 navigating 不開候選窗");
        let empty = Snapshot::default();
        assert!(!empty.wants_candidate_window());
    }

    /// Tab／Shift+Tab 送給引擎的鍵：Shift+Tab 走 `BackTab`，引擎端是
    /// `KeyCode::ShiftTab`，核心的選單分頁切換才看得到方向。
    #[test]
    fn tab_and_backtab_reach_the_engine_as_distinct_keys() {
        for (protocol, expected) in [
            ("Tab", ht_proto::KeyCode::Tab),
            ("BackTab", ht_proto::KeyCode::ShiftTab),
        ] {
            let request =
                to_ht_request(&json!({"op": "handle", "req": {"type": "key", "key": protocol}}));
            let ht_proto::Request::Key { key } = serde_json::from_value(request).expect("Key 請求")
            else {
                panic!("{protocol} 應轉成 Key 請求");
            };
            assert_eq!(key.code, expected, "{protocol}");
        }
    }

    #[test]
    fn to_ht_request_maps_cancel_to_escape() {
        let envelope = json!({"op": "handle", "session": 1, "req": {"type": "cancel"}});
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "key");
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        match parsed {
            ht_proto::Request::Key { key } => assert_eq!(key.code, ht_proto::KeyCode::Escape),
            other => panic!("應是 Escape：{other:?}"),
        }
    }

    #[test]
    fn to_ht_request_maps_idle_to_idle_op() {
        let envelope = json!({
            "op": "handle",
            "session": 4,
            "req": {"type": "idle"},
        });
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "idle");
        assert_eq!(request["session"], 4);
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        assert_eq!(parsed, ht_proto::Request::Idle { session: 4 });
    }

    #[test]
    fn to_ht_request_maps_display_to_snapshot() {
        let envelope = json!({
            "op": "handle",
            "session": 1,
            "req": {"type": "display", "columns": 0},
        });
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "snapshot");
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        assert!(matches!(parsed, ht_proto::Request::Snapshot));
    }

    #[test]
    fn display_requests_are_marked_as_teardown() {
        let (mut s, st) = toy_session();
        assert!(s.handle(json!({"type": "display", "columns": 0})).ok);
        s.key("a");
        let requests = st.lock().unwrap().requests.clone();
        let snapshot = requests
            .iter()
            .rev()
            .find(|request| request["op"] == "snapshot")
            .expect("display 要送 snapshot");
        assert_eq!(snapshot[TEARDOWN_HINT], true, "display 要帶收尾標記");
        let key = requests
            .iter()
            .rev()
            .find(|request| request["op"] == "key")
            .expect("key 要送 key");
        assert!(key.get(TEARDOWN_HINT).is_none(), "按鍵不是收尾請求");
        assert_eq!(key[KEY_HINT], true, "按鍵路徑要用 150 ms 預算");
    }

    #[test]
    fn to_ht_request_maps_select_to_protocol_select() {
        let envelope = json!({
            "op": "handle",
            "session": 7,
            "req": {"type": "select", "index": 2},
        });
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "select");
        assert_eq!(request["index"], 2);
        assert_eq!(request["session"], 7);
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        assert_eq!(parsed, ht_proto::Request::Select { index: 2 });
    }

    #[test]
    fn select_snapshot_applies_preedit_and_candidates() {
        let (client, st) = mock_client(|request, _st| match request["op"].as_str() {
            Some("hello") => Some(json!({"ok": true, "session": 1, "info": {}})),
            Some("select") => Some(json!(Response::State {
                committed: String::new(),
                preedit: "窩".into(),
                cursor: 1,
                candidates: vec!["窩".into(), "我".into()],
                details: Vec::new(),
                segments: vec![ht_proto::SegmentInfo {
                    start: 0,
                    end: 1,
                    mode: "zhuyin".into(),
                    script: "bopomofo".into(),
                }],
                highlighted: 0,
                cursor_rune: 1,
                suggestion: None,
                label: None,
                navigating: true,
                rows: 0,
                columns: 0,
                handled: Some(true),
                menu: None,
                output_simplified: None,
            })),
            _ => Some(json!({"ok": true})),
        });
        let mut s = Session::with_client(client);
        let snapshot = s.handle(json!({"type": "select", "index": 1}));
        assert!(snapshot.ok && snapshot.handled);
        assert_eq!(snapshot.text(), "窩");
        assert_eq!(snapshot.candidates.len(), 2);
        assert_eq!(snapshot.candidate_keys, vec!["1", "2"]);

        let requests = st.lock().unwrap().requests.clone();
        let select = requests
            .iter()
            .rev()
            .find(|request| request["op"] == "select")
            .expect("要送出 select");
        assert_eq!(select["index"], 1);
        assert_eq!(select["session"], 1);
    }

    #[test]
    fn select_out_of_range_is_ok_but_not_handled() {
        let (client, _st) = mock_client(|request, _st| match request["op"].as_str() {
            Some("hello") => Some(json!({"ok": true, "session": 1, "info": {}})),
            Some("select") => Some(json!(Response::State {
                committed: String::new(),
                preedit: "ㄨㄛ".into(),
                cursor: 2,
                candidates: vec!["我".into()],
                details: Vec::new(),
                segments: Vec::new(),
                highlighted: 0,
                cursor_rune: 2,
                suggestion: None,
                label: None,
                navigating: false,
                rows: 0,
                columns: 0,
                handled: Some(false),
                menu: None,
                output_simplified: None,
            })),
            _ => Some(json!({"ok": true})),
        });
        let mut s = Session::with_client(client);
        let snapshot = s.handle(json!({"type": "select", "index": 99}));
        assert!(snapshot.ok, "越界仍是成功的請求");
        assert!(!snapshot.handled, "引擎說沒處理，外殼要照實轉出去");
        assert_eq!(snapshot.text(), "ㄨㄛ", "組字不清掉");
    }

    #[test]
    fn to_ht_request_moves_private_flag_into_key() {
        // 0c 的 key 是字串鍵名；private 為 true 時要轉成 ht Key 才帶得過去。
        let envelope = json!({
            "op": "handle",
            "session": 1,
            "req": {"type": "key", "key": "a", "private": true},
        });
        let request = to_ht_request(&envelope);
        assert_eq!(request["op"], "key");
        assert_eq!(request["key"]["private"], true);
        assert_eq!(request["key"]["text"], "a");
        let parsed: ht_proto::Request = serde_json::from_value(request).unwrap();
        match parsed {
            ht_proto::Request::Key { key } => {
                assert!(key.private);
                assert_eq!(key.code, ht_proto::KeyCode::Char('a'));
            }
            other => panic!("應是 Key 請求：{other:?}"),
        }

        // 已經是結構化 Key 的 envelope 直接補 private。
        let structured = json!({
            "op": "handle",
            "session": 1,
            "req": {
                "type": "key",
                "key": {"code": {"kind": "char", "value": "a"}, "text": "a", "shift": false},
                "private": true,
            },
        });
        let request = to_ht_request(&structured);
        assert_eq!(request["key"]["private"], true);
        assert_eq!(request["key"]["text"], "a");

        // private 為 false 時一樣轉成結構化 Key：引擎的 Key 是 struct，
        // 字串形狀會讓它反序列化失敗並關掉連線。
        let plain = json!({
            "op": "handle",
            "session": 1,
            "req": {"type": "key", "key": "a"},
        });
        let request = to_ht_request(&plain);
        assert_eq!(request["key"]["text"], "a");
        assert!(
            request["key"].get("private").is_none(),
            "沒指定就不寫 private"
        );
    }

    #[test]
    fn ready_bindings_drive_chord_matching_and_key_chord_carries_alt() {
        let (client, st) = mock_client(|request, _st| match request["op"].as_str() {
            Some("hello") => Some(
                serde_json::to_value(Response::Ready {
                    protocol: PROTOCOL_VERSION,
                    engine: "toy".into(),
                    session: 1,
                    bindings: [
                        ("emoji_palette".to_string(), "ctrl+alt+.".to_string()),
                        ("symbol_menu".to_string(), "ctrl+alt+,".to_string()),
                    ]
                    .into_iter()
                    .collect(),
                })
                .unwrap(),
            ),
            Some("key") => Some(json!(Response::State {
                committed: String::new(),
                preedit: String::new(),
                cursor: 0,
                candidates: Vec::new(),
                details: Vec::new(),
                segments: Vec::new(),
                highlighted: 0,
                cursor_rune: 0,
                suggestion: None,
                label: None,
                navigating: false,
                rows: 0,
                columns: 0,
                handled: Some(true),
                menu: None,
                output_simplified: None,
            })),
            _ => Some(json!({"ok": true})),
        });
        let mut s = Session::with_client(client);
        // 英文模式由外殼保存；快捷鍵比對不依賴中英模式。
        s.english = true;
        let key = ht_proto::Key::char(',', false).with_ctrl().with_alt();
        let snapshot = s.key_chord(&key);
        assert!(snapshot.ok && snapshot.handled);

        assert_eq!(s.binding_for("ctrl+alt+,"), Some("symbol_menu"));
        assert_eq!(s.binding_for("ctrl+alt+."), Some("emoji_palette"));
        assert_eq!(
            s.binding_for("ctrl+alt+x"),
            None,
            "未命中的 chord 不該有 action"
        );

        let requests = st.lock().unwrap().requests.clone();
        let sent = requests
            .iter()
            .rev()
            .find(|request| request["op"] == "key")
            .expect("要送 key");
        assert_eq!(sent["key"]["alt"], true, "chord 要帶 alt");
        assert_eq!(sent["key"]["ctrl"], true);
        assert_eq!(sent["key"]["text"], ",");
    }

    /// 英文模式的 bindings 更新不得產生 IPC；快取留給 Activate／OnSetFocus。
    #[test]
    fn english_mode_binding_lookup_never_sends_health() {
        let (mut s, st) = toy_session();
        s.english = true;
        s.bindings.insert("symbol_menu".into(), "ctrl+alt+,".into());
        let before = st.lock().unwrap().requests.len();
        assert_eq!(s.binding_for("ctrl+alt+,"), Some("symbol_menu"));
        assert_eq!(
            st.lock().unwrap().requests.len(),
            before,
            "英文模式按鍵路徑不得為了 bindings 送 health"
        );
    }

    #[test]
    fn binding_lookup_is_local_and_does_not_send_requests() {
        let (client, st) = mock_client(|_request, _st| Some(json!({"ok": true})));
        let mut s = Session::with_client(client);
        s.bindings.insert("symbol_menu".into(), "ctrl+alt+,".into());
        s.english = true;
        let before = st.lock().unwrap().requests.len();
        assert_eq!(s.binding_for("ctrl+alt+,"), Some("symbol_menu"));
        assert_eq!(s.binding_for("ctrl+alt+x"), None);
        assert_eq!(
            st.lock().unwrap().requests.len(),
            before,
            "本地比對不得產生按鍵 IPC"
        );
    }

    struct MockState {
        connected: bool,
        down: bool,
        /// 持有中的 handle 已死：`connected` 仍為 true，但 `alive` 為 false。
        peer_dead: bool,
        /// 實際建立連線的次數；驗證重啟期間不重複開連線。
        connects: usize,
        hang: bool,
        /// 下一次請求失敗時模擬「對端還活著、只是慢」的逾時，不是關線。
        /// 版本 6：逾時保留連線與 session，組字也不 commit。
        timeout: bool,
        /// 接下來幾個請求回傳無法解析的回應：關線並記傳輸失敗。逾時不觸發
        /// 這條路，傳輸失敗的覆蓋改由這裡模擬。
        corrupt_left: usize,
        /// 接下來幾個請求直接不回應。
        fail_left: usize,
        reject_left: usize,
        keys: Vec<String>,
        requests: Vec<Value>,
        info: Value,
        english: bool,
        candidates: Vec<String>,
        vocab_keys: Option<String>,
        start_english: bool,
        session: u64,
        /// `true` 時 hello 回真正的 ht Ready 訊框，用來驗證 session id 流轉。
        ready_wire: bool,
        /// 每次按鍵都提交：模擬 Go 的 RestartServer／HandoffServer 假引擎。
        commit_keys: bool,
        /// 交接後第一個按鍵直接提交這段文字。
        handoff_commit: Option<String>,
        /// 下一次 idle 回空的 State（模擬引擎換到空 session 或重繪失敗）。
        idle_empty: bool,
        /// 下一次 idle 成功回這個 preedit（驗證停頓轉換有套用）。
        idle_replace: Option<String>,
        /// 下一次請求在送出前就失敗（模擬補讀遲到 idle 時對方關線）。
        not_sent_once: bool,
        /// idle 已送出但回應還沒到（模擬非同步 pipe）。
        idle_pending: bool,
        /// 下一次 Enter 回空的 State（模擬上游組字已被清掉）。
        enter_drops_composition: bool,
        /// toggle 清掉的注音，切回來時放回。
        cleared_keys: Vec<String>,
        /// 下一個請求原樣回這則 reply（模擬引擎錯誤碼）。
        error_replies: Vec<Value>,
        /// State 不帶 `output_simplified`，模擬舊引擎。
        omit_state_simplified: bool,
        /// host frame 的畫面版本（Probe 不推進，其餘事件推進）。
        revision: u32,
        /// host 路徑最近一次的組字文字；切換模式時原樣保留。
        host_preedit: Option<String>,
    }

    impl MockState {
        fn new() -> Self {
            Self {
                connected: false,
                down: false,
                peer_dead: false,
                connects: 0,
                hang: false,
                timeout: false,
                corrupt_left: 0,
                fail_left: 0,
                reject_left: 0,
                keys: Vec::new(),
                requests: Vec::new(),
                info: json!({}),
                english: false,
                candidates: Vec::new(),
                vocab_keys: None,
                start_english: false,
                session: 1,
                ready_wire: false,
                commit_keys: false,
                handoff_commit: None,
                idle_empty: false,
                idle_replace: None,
                not_sent_once: false,
                idle_pending: false,
                enter_drops_composition: false,
                cleared_keys: Vec::new(),
                error_replies: Vec::new(),
                omit_state_simplified: false,
                revision: 0,
                host_preedit: None,
            }
        }
    }

    /// 測試用回應回呼：把 request 轉成回傳值，必要時改寫 MockState。
    type Respond = Box<dyn Fn(&Value, &mut MockState) -> Option<Value>>;

    struct MockTransport {
        state: Arc<Mutex<MockState>>,
        conn: ConnState,
        respond: Respond,
    }

    impl Transport for MockTransport {
        fn request(&mut self, request: &Value) -> Option<Value> {
            self.conn.set_request_not_sent(false);
            let mut st = self.state.lock().unwrap();
            if st.not_sent_once {
                st.not_sent_once = false;
                st.connected = false;
                let peer_closed = !(st.hang || st.timeout);
                drop(st);
                self.conn.after_call_failure(peer_closed, true);
                return None;
            }
            st.requests.push(request.clone());
            // 無法解析的回應：串流已錯位，關線並記傳輸失敗；有組字時外殼
            // 會把組字 commit 出去。
            if st.corrupt_left > 0 {
                st.corrupt_left -= 1;
                drop(st);
                self.conn.after_call_failure(false, false);
                self.close();
                return None;
            }
            let reply = (self.respond)(request, &mut st);
            // hang／timeout 模擬對方還活著只是慢；其餘失敗照舊當成關線。
            let peer_closed = !(st.hang || st.timeout);
            drop(st);
            match reply {
                Some(reply) => {
                    self.conn.on_reply();
                    Some(reply)
                }
                None => {
                    if peer_closed {
                        self.conn.after_call_failure(true, false);
                        self.close();
                    } else {
                        // 版本 6：對方還活著只是慢——逾時不關線，連線與 session
                        // 保留，也不記傳輸失敗；組字也不 commit。
                        self.conn.set_peer_closed_failure(false);
                    }
                    None
                }
            }
        }
        fn send_idle(&mut self, request: &Value) -> IdleSend {
            let mut st = self.state.lock().unwrap();
            if st.idle_pending {
                st.requests.push(request.clone());
                return IdleSend::Pending;
            }
            st.requests.push(request.clone());
            let reply = (self.respond)(request, &mut st);
            let peer_closed = !(st.hang || st.timeout);
            drop(st);
            match reply {
                Some(reply) => IdleSend::Ready(reply),
                None => {
                    self.conn.set_peer_closed_failure(peer_closed);
                    IdleSend::Failed
                }
            }
        }
        fn poll_idle(&mut self) -> IdlePoll {
            let st = self.state.lock().unwrap();
            if st.idle_pending {
                IdlePoll::Pending
            } else {
                self.conn.set_peer_closed_failure(!(st.hang || st.timeout));
                IdlePoll::Gone
            }
        }
        fn connected(&self) -> bool {
            self.state.lock().unwrap().connected
        }
        fn connect(&mut self) -> bool {
            let mut st = self.state.lock().unwrap();
            if st.connected {
                return true;
            }
            st.connects += 1;
            if st.down {
                return false;
            }
            st.connected = true;
            st.peer_dead = false;
            drop(st);
            self.conn.bump_generation();
            true
        }
        fn close(&mut self) {
            self.state.lock().unwrap().connected = false;
        }
        fn alive(&mut self) -> bool {
            let st = self.state.lock().unwrap();
            st.connected && !st.down && !st.peer_dead
        }
        fn state(&self) -> &ConnState {
            &self.conn
        }
        fn state_mut(&mut self) -> &mut ConnState {
            &mut self.conn
        }
    }

    /// hello 與 health 共用的 info：開始時英文的引擎要同時回報 start_mode／initial_mode。
    fn mock_info(st: &MockState) -> Value {
        let mut info = st.info.clone();
        if let Some(v) = &st.vocab_keys {
            info["vocab_keys"] = Value::from(v.clone());
        }
        if st.start_english {
            info["start_mode"] = Value::from("english");
            info["initial_mode"] = Value::from("english");
        }
        info
    }

    /// 假引擎目前的組字狀態。
    fn toy_composing(st: &mut MockState) -> bool {
        match toy_state(st) {
            Response::State {
                preedit,
                candidates,
                menu,
                ..
            } => !preedit.is_empty() || !candidates.is_empty() || menu.is_some(),
            _ => false,
        }
    }

    /// 假引擎的 host frontend：只實作 adapter 測試需要的決策（Probe 不吃、
    /// Key 進組字、PageDown 先送出組字、Toggle 只切模式、Focus 失焦送出），
    /// 不做完整路由（那是真引擎的工作）。
    fn host_reply(st: &mut MockState, event: HostEvent) -> Response {
        use ht_proto::host::{HostAction, HostFrame};

        fn frame(
            st: &mut MockState,
            action: HostAction,
            handled: bool,
            committed: Option<String>,
        ) -> Response {
            let state = match &committed {
                Some(text) => Response::Committed {
                    text: text.clone(),
                    post_state: Some(Box::new(toy_state(st))),
                },
                None => {
                    let mut state = toy_state(st);
                    if let Response::State { handled: h, .. } = &mut state {
                        *h = Some(handled);
                    }
                    state
                }
            };
            let frame = HostFrame {
                route: "none".into(),
                action,
                committed: committed.unwrap_or_default(),
                state,
                revision: st.revision,
                english: st.english,
                commit_first: false,
            };
            Response::Host {
                frame: Box::new(frame),
            }
        }

        fn composing(st: &mut MockState) -> bool {
            toy_composing(st)
        }

        match event {
            HostEvent::Probe(key) => {
                // Probe 不改任何狀態，也不推進畫面版本。
                let page = key.is_page_key();
                let composing = composing(st);
                let consumed = !key.is_modifier() && !page && !(st.english && !composing);
                let mut reply = frame(
                    st,
                    if consumed {
                        HostAction::Consume
                    } else {
                        HostAction::Pass
                    },
                    consumed,
                    None,
                );
                if let Response::Host { frame } = &mut reply {
                    frame.commit_first = !consumed && page && composing;
                }
                reply
            }
            HostEvent::Key(key) => {
                let composing = composing(st);
                if key.is_page_key() && composing {
                    let text = match toy_state(st) {
                        Response::State { preedit, .. } => preedit,
                        _ => String::new(),
                    };
                    st.keys.clear();
                    st.revision += 1;
                    return frame(st, HostAction::Pass, false, Some(text));
                }
                if st.english && !composing {
                    st.revision += 1;
                    return frame(st, HostAction::Pass, false, None);
                }
                let name = key
                    .styled_protocol(false, false)
                    .or_else(|| key.literal())
                    .unwrap_or_default();
                st.keys.push(name);
                st.revision += 1;
                let mut reply = frame(st, HostAction::Consume, true, None);
                if let Response::Host { frame } = &mut reply {
                    st.host_preedit = match &frame.state {
                        Response::State { preedit, .. } => Some(preedit.clone()),
                        _ => None,
                    };
                }
                reply
            }
            HostEvent::KeyUp(key) => {
                if matches!(
                    key.named,
                    Some(ht_proto::host::NamedKey::Shift(
                        ht_proto::host::ShiftSide::Right
                    ))
                ) && !key.modifiers.command()
                {
                    st.english = !st.english;
                }
                st.revision += 1;
                frame(st, HostAction::Pass, false, None)
            }
            HostEvent::Focus(obs) => {
                if obs.field == ht_proto::host::FieldClass::Blocked {
                    st.keys.clear();
                    st.revision += 1;
                    return frame(st, HostAction::Pass, false, None);
                }
                if !obs.focused {
                    let text = match toy_state(st) {
                        Response::State { preedit, .. } => preedit,
                        _ => String::new(),
                    };
                    st.keys.clear();
                    st.revision += 1;
                    return frame(
                        st,
                        HostAction::Pass,
                        false,
                        (!text.is_empty()).then_some(text),
                    );
                }
                st.revision += 1;
                frame(st, HostAction::Pass, false, None)
            }
            HostEvent::Select { .. } => {
                st.keys.clear();
                st.revision += 1;
                frame(st, HostAction::Consume, true, None)
            }
            HostEvent::Idle => {
                if st.idle_empty {
                    st.idle_empty = false;
                    st.keys.clear();
                } else if let Some(text) = st.idle_replace.take() {
                    st.keys = text.chars().map(String::from).collect();
                }
                st.revision += 1;
                frame(st, HostAction::Consume, true, None)
            }
            HostEvent::Toggle => {
                // 切換模式不動組字：畫面沿用 host 路徑目前的組字，只有
                // `english` 變。
                let state = match st.host_preedit.clone() {
                    Some(text) => toy_state_with_preedit(&text),
                    None => toy_state(st),
                };
                st.english = !st.english;
                st.revision += 1;
                Response::Host {
                    frame: Box::new(HostFrame {
                        route: "none".into(),
                        action: HostAction::Consume,
                        committed: String::new(),
                        state,
                        revision: st.revision,
                        english: st.english,
                        commit_first: false,
                    }),
                }
            }
            HostEvent::CompositionTerminated => {
                st.keys.clear();
                st.revision += 1;
                frame(st, HostAction::Pass, false, None)
            }
            HostEvent::CompositionChanged => {
                st.revision += 1;
                frame(st, HostAction::Pass, false, None)
            }
        }
    }

    /// 小型假引擎：注音按鍵序列對到具體組字字串，其餘照 0c 的 reply 形狀回。
    fn toy_response(request: &Value, st: &mut MockState) -> Option<Value> {
        if st.peer_dead || st.hang {
            return None;
        }
        if st.fail_left > 0 {
            st.fail_left -= 1;
            return None;
        }
        if let Some(error) = st.info["error"].as_str() {
            return Some(json!({"ok": false, "error": error}));
        }
        if !st.error_replies.is_empty() {
            return Some(st.error_replies.remove(0));
        }
        if st.reject_left > 0 {
            st.reject_left -= 1;
            return Some(json!({"ok": false, "error": "引擎正在切換"}));
        }
        match request["op"].as_str().unwrap_or("") {
            "hello" => {
                // 新 session 從開始模式重新起，舊的注音緩衝留在舊 session。
                // 引擎每條連線都是新的 host frontend（中英模式由 adapter 的
                // Toggle 補送），所以這裡不帶入舊的 english。
                st.english = false;
                st.keys.clear();
                st.cleared_keys.clear();
                if st.ready_wire {
                    // T12d：驗證 session id 流轉時回真正的 ht Ready 訊框。
                    let ready = Response::Ready {
                        protocol: PROTOCOL_VERSION,
                        engine: "toy".into(),
                        session: st.session,
                        bindings: Default::default(),
                    };
                    return serde_json::to_value(ready).ok();
                }
                Some(json!({"ok": true, "session": st.session, "info": mock_info(st)}))
            }
            "health" => Some(json!({"ok": true, "info": mock_info(st)})),
            "mode" => {
                st.english = request["on"].as_bool().unwrap_or(false);
                st.keys.clear();
                Some(json!(toy_state(st)))
            }
            "key" => {
                // private 按鍵會被 to_ht_request 轉成結構化 Key；其他維持 0c 字串。
                let key = match request["key"].as_str() {
                    Some(name) => name.to_string(),
                    None => {
                        let name = serde_json::from_value::<ht_proto::Key>(request["key"].clone())
                            .ok()
                            .and_then(|key| protocol_name(&key))
                            .unwrap_or_default();
                        // `to_protocol` 把 Tab 與 ShiftTab 都寫成 "BackTab"（0c 約定）；
                        // TIP 實際送出的是 "Tab"，假引擎要照同一個名字判斷。
                        if name == "BackTab" {
                            "Tab".to_string()
                        } else {
                            name
                        }
                    }
                };
                if st.enter_drops_composition && key == "Enter" {
                    st.enter_drops_composition = false;
                    st.keys.clear();
                    return Some(json!(empty_toy_state()));
                }
                if st.commit_keys {
                    st.keys.push(key.clone()); // 假引擎照 Go 的 RestartServer 記下收到的鍵
                    return Some(json!(Response::Committed {
                        text: key,
                        post_state: None
                    }));
                }
                if let Some(text) = st.handoff_commit.clone() {
                    return Some(json!(Response::Committed {
                        text,
                        post_state: None
                    }));
                }
                st.keys.push(key);
                let reply = toy_state(st);
                // 舊的 `key` op 也更新 host 路徑的組字快取，讓 Toggle 沿用同一份畫面。
                st.host_preedit = match &reply {
                    Response::State { preedit, .. } => Some(preedit.clone()),
                    _ => None,
                };
                Some(json!(reply))
            }
            "toggle" => {
                st.english = !st.english;
                if request["restore"].as_bool().unwrap_or(false) {
                    st.keys = st.cleared_keys.clone();
                } else {
                    st.cleared_keys = st.keys.clone();
                    st.keys.clear();
                }
                Some(json!(toy_state(st)))
            }
            "output_simplified" => {
                // health 的 info 是字串 map；這裡照引擎的線路形狀存。
                st.info["output_simplified"] =
                    Value::from(request["on"].as_bool().unwrap_or(false).to_string());
                Some(json!(toy_state(st)))
            }
            "host" => {
                let event: HostEvent =
                    serde_json::from_value(request["event"].clone()).unwrap_or(HostEvent::Idle);
                Some(json!(host_reply(st, event)))
            }
            "snapshot" => Some(json!(toy_state(st))),
            "idle" if st.idle_empty => {
                st.idle_empty = false;
                Some(json!(empty_toy_state()))
            }
            "idle" if st.idle_replace.is_some() => {
                let text = st.idle_replace.take().unwrap_or_default();
                Some(json!(toy_state_with_preedit(&text)))
            }
            _ => Some(json!({"ok": true})),
        }
    }

    /// 日文組字的本地快照；模擬重連前畫面已有非空 preedit。
    fn japanese_snapshot(text: &str) -> Snapshot {
        let runes = text.chars().count();
        parse(&json!({"snapshot": {
            "handled": true,
            "japanese": true,
            "preedit": [{"text": text, "style": "clause"}],
            "cursor": {"rune": runes, "utf16": runes},
        }}))
    }

    /// 指定 preedit 的 State；模擬停頓重繪成功換上不同的轉換結果。
    fn toy_state_with_preedit(text: &str) -> Response {
        let cursor = text.chars().count();
        let segments = if text.is_empty() {
            Vec::new()
        } else {
            vec![ht_proto::SegmentInfo {
                start: 0,
                end: cursor,
                mode: "zhuyin".to_string(),
                script: "han".to_string(),
            }]
        };
        Response::State {
            committed: String::new(),
            preedit: text.to_string(),
            cursor,
            cursor_rune: cursor,
            candidates: Vec::new(),
            details: Vec::new(),
            segments,
            highlighted: 0,
            suggestion: None,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        }
    }

    /// 空組字的 State；模擬引擎換到新 session 或重繪後沒有結果。
    fn empty_toy_state() -> Response {
        Response::State {
            committed: String::new(),
            preedit: String::new(),
            cursor: 0,
            candidates: Vec::new(),
            details: Vec::new(),
            segments: Vec::new(),
            highlighted: 0,
            cursor_rune: 0,
            suggestion: None,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled: Some(true),
            menu: None,
            output_simplified: None,
        }
    }

    fn toy_state(st: &mut MockState) -> Response {
        // Enter 提交組字、KP 數字鍵盤在半形交還宿主、英文的字詞邊界鍵也交還宿主，
        // 都不進組字區（boundary 判斷仍看最後一個實際收到的鍵）。
        let seq: Vec<&str> = st
            .keys
            .iter()
            .map(String::as_str)
            .filter(|k| {
                *k != "Enter"
                    && !k.starts_with("KP")
                    && !matches!(*k, " " | "Left" | "Delete" | ".")
            })
            .collect();
        let joined = seq.concat();
        let last = st.keys.last().map(String::as_str).unwrap_or("");
        // 英文模式的大寫字面：直接交給應用程式（不進自動補全）。
        let passthrough = st.english && last.len() == 1 && last.as_bytes()[0].is_ascii_uppercase();
        let mut preedit = if passthrough {
            String::new()
        } else if st.english {
            joined.clone()
        } else if joined == "su3cl3" {
            "你好".to_string()
        } else if joined == "su3" {
            "你".to_string()
        } else if joined == "su3c" {
            "你ㄏ".to_string()
        } else if joined == "j" {
            "ㄨ".to_string()
        } else if joined == "ji" {
            "ㄨㄛ".to_string()
        } else if joined == "c" {
            "ㄏ".to_string()
        } else if joined == "s" {
            "ㄙ".to_string()
        } else if joined == "u" {
            "ㄡ".to_string()
        } else if joined == "=" {
            String::new()
        } else {
            joined.clone()
        };

        let boundary = st.english && matches!(last, " " | "Left" | "Delete" | ".");
        let selected = st.english && last == "Tab" && !st.candidates.is_empty();
        let mut commit = String::new();
        if last == "Enter" || boundary {
            commit = std::mem::take(&mut preedit);
        } else if selected {
            commit = st.candidates[0].clone();
            preedit.clear();
        } else if joined == "==" {
            // Emoji 面板開著時第二個 = 提交字面。
            commit = "=".to_string();
            preedit.clear();
        }
        if !commit.is_empty() {
            st.keys.clear(); // 提交後清空組字緩衝
            return Response::Committed {
                text: commit,
                post_state: None,
            };
        }

        let candidates = if joined == "=" || !st.candidates.is_empty() {
            if st.candidates.is_empty() {
                vec!["😀".to_string()]
            } else {
                st.candidates.clone()
            }
        } else {
            Vec::new()
        };
        let suggestion = if st.english && !preedit.is_empty() && preedit.chars().count() < 5 {
            Some("lo".to_string())
        } else {
            None
        };
        let cursor = preedit.chars().count();
        let segments = if preedit.is_empty() {
            Vec::new()
        } else {
            vec![ht_proto::SegmentInfo {
                start: 0,
                end: cursor,
                mode: if st.english { "english" } else { "zhuyin" }.to_string(),
                script: "han".to_string(),
            }]
        };
        // 假引擎仍依內容模擬新引擎的 handled：有組字或候選才算吃掉。
        let handled = Some(!preedit.is_empty() || !candidates.is_empty());
        Response::State {
            committed: String::new(),
            preedit,
            cursor,
            cursor_rune: cursor,
            candidates,
            details: Vec::new(),
            segments,
            highlighted: 0,
            suggestion,
            label: None,
            navigating: false,
            rows: 0,
            columns: 0,
            handled,
            menu: None,
            // 假引擎預設像新版：每次 State 都帶目前值；`omit_state_simplified`
            // 模擬舊引擎，讓外殼退回 health。
            output_simplified: (!st.omit_state_simplified).then(|| {
                // health 的 info 是字串 map；output_simplified 請求記的是布林。
                st.info["output_simplified"].as_bool() == Some(true)
                    || st.info["output_simplified"].as_str() == Some("true")
            }),
        }
    }

    fn mock_client<F>(respond: F) -> (Client, Arc<Mutex<MockState>>)
    where
        F: Fn(&Value, &mut MockState) -> Option<Value> + 'static,
    {
        let state = Arc::new(Mutex::new(MockState::new()));
        let shared = state.clone();
        let transport = MockTransport {
            state,
            conn: ConnState::default(),
            respond: Box::new(respond),
        };
        (Client::with_transport(Box::new(transport)), shared)
    }

    fn toy_session() -> (Session, Arc<Mutex<MockState>>) {
        let (client, state) = mock_client(toy_response);
        (Session::with_client(client), state)
    }

    #[test]
    fn engine_session_id_is_remembered_and_sent_on_close() {
        let (mut s, st) = toy_session();
        {
            let mut state = st.lock().unwrap();
            state.session = 7;
            state.ready_wire = true;
        }

        // 第一次按鍵會先 hello 開 session；Hello 回的是真正的 ht Ready 訊框。
        assert!(s.key("j").ok);
        assert_eq!(s.id, 7, "adapter 必須記住引擎配置的 id");

        s.reset();
        let requests = st.lock().unwrap().requests.clone();
        let close = requests.last().expect("reset 要送 Close");
        assert_eq!(close["op"], "close");
        assert_eq!(close["session"], 7, "Close 要送引擎給的 id，不是 1");
    }

    /// 中英切換是引擎的 host 事件：外殼只送一次 Toggle，模式與畫面以回覆為準。
    ///
    /// 舊架構由外殼自己保存 english（不送 IPC）；cutover 後引擎的
    /// `HostSession` 是唯一權威，Shift 單按與狀態列按鈕都走同一條路。
    #[test]
    fn toggle_only_flips_english_and_keeps_composition() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        let requests = st.lock().unwrap().requests.len();

        let switched = s.toggle();
        assert!(switched.available() && switched.english());
        assert_eq!(switched.snapshot.commit, "", "切英文不得 commit");
        assert!(!switched.snapshot.text().is_empty(), "組字要留著");
        {
            let st = st.lock().unwrap();
            assert_eq!(st.requests.len(), requests + 1, "Toggle 要送一次 IPC");
            let last = st.requests.last().expect("有請求");
            assert_eq!(last["op"], "host");
            assert_eq!(last["event"]["kind"], "toggle");
        }

        let after_english = switched.snapshot.text();
        let back = s.toggle();
        assert!(!back.english(), "再切一次回中文");
        assert_eq!(back.snapshot.text(), after_english, "切換不動組字");
    }

    /// 重開 session 不再送引擎不支援的 `mode`／`caps_lock` 還原請求。
    #[test]
    fn reopen_sends_no_mode_or_caps_lock_restore() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().start_english = true;
        assert!(s.learn_mode(false) && s.english());
        s.key("t");
        s.client.disconnect_for_test();
        s.key("e");
        let requests = st.lock().unwrap().requests.clone();
        let hello = requests
            .iter()
            .rposition(|request| request["op"] == "hello")
            .expect("重連要送 hello");
        let after = &requests[hello + 1..];
        assert!(
            after
                .iter()
                .all(|request| !matches!(request["type"].as_str(), Some("mode" | "caps_lock"))),
            "重連只重播按鍵，不送不支援的還原請求：{after:?}"
        );
    }

    #[test]
    fn literal_request_becomes_a_ht_literal_op() {
        let request =
            to_ht_request(&json!({"op": "handle", "req": {"type": "literal", "text": "A"}}));
        assert_eq!(request, json!({"op": "literal", "text": "A"}));
    }

    #[test]
    fn types_and_commits() {
        let (mut s, _) = toy_session();
        let mut last = Snapshot::default();
        for k in ["s", "u", "3", "c", "l", "3"] {
            last = s.key(k);
            assert!(last.ok, "server 不可用");
            assert!(last.handled);
        }
        assert_eq!(last.text(), "你好");
        assert_eq!(last.cursor_utf16, 2);
        assert!(last.composing());
        let committed = s.key("Enter");
        assert_eq!(committed.commit, "你好");
        assert!(!committed.composing());
        assert!(s.log.is_empty(), "提交後重播紀錄要清空");
    }

    #[test]
    fn emoji_opens_without_preedit_and_double_equals_commits_once() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({"emoji_shortcut": "equals"});
        assert!(!s.refresh_simplified(), "換欄位先刷新唯一快取");
        st.lock().unwrap().requests.clear();
        // idle 鍵決策已由引擎持有：外殼不查 health、也不做本地過濾。
        assert!(
            st.lock()
                .unwrap()
                .requests
                .iter()
                .all(|request| request["op"].as_str() != Some("health")),
            "查設定不得送 health"
        );
        assert_eq!(s.id, 0, "查設定不能建立或改動組字");
        let palette = s.key("=");
        assert!(palette.ok && palette.handled && palette.composing());
        assert_eq!(palette.text(), "");
        assert!(!palette.candidates.is_empty());
        let literal = s.key("=");
        assert_eq!(literal.commit, "=", "第二次 = 提交字面（mock 的 = 沒組字）");
        assert!(!literal.composing());
    }

    #[test]
    fn commit_does_not_send_document_context() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3", "c", "l", "3"] {
            s.key(k);
        }
        let committed = s.key("Enter");
        assert_eq!(committed.commit, "你好");
        assert!(
            st.lock()
                .unwrap()
                .requests
                .iter()
                .all(|r| r["type"].as_str() != Some("context")),
            "TSF 不再送 context 請求"
        );
        s.reset();
    }

    /// 私密欄位走 `HostEvent::Focus`：組字照常、按鍵內容不進重播紀錄、
    /// 也不送文件內容（learning 由引擎依 FieldClass 關掉）。
    #[test]
    fn private_field_composes_without_learning_or_context() {
        use ht_proto::host::{FieldClass, FocusObs, HostKey};

        let (mut s, st) = toy_session();
        let focus = s.host(HostEvent::Focus(FocusObs {
            field: FieldClass::Private,
            secure: false,
            focused: true,
        }));
        assert!(focus.available());
        for ch in ["s", "u", "3", "c", "l", "3"] {
            let ch = ch.chars().next().expect("單一字元");
            let outcome = s.host(HostEvent::Key(HostKey::char(ch)));
            assert!(outcome.consumed(), "{ch} 要由輸入法吃掉");
        }
        let committed = s.host(HostEvent::Key(HostKey::named(
            ht_proto::host::NamedKey::Enter,
        )));
        assert_eq!(committed.snapshot.commit, "你好");
        assert!(
            s.log.is_empty(),
            "host 事件不進重播紀錄，重連不會重播私人按鍵"
        );
        let requests = st.lock().unwrap().requests.clone();
        assert!(
            requests.iter().all(|request| {
                matches!(
                    request["op"].as_str(),
                    Some("hello" | "health" | "host" | "close")
                )
            }),
            "私密欄位只送握手與 host 事件：{requests:?}"
        );
        assert!(
            requests.iter().any(|request| request["op"] == "host"
                && request["event"]["kind"] == "focus"
                && request["event"]["field"] == "private"),
            "私密欄位要先送 Focus(private)：{requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|request| request.get("context").is_none()),
            "不得送文件內容"
        );
        s.reset();
    }

    #[test]
    fn start_english_is_known_before_the_first_key() {
        use ht_proto::host::HostKey;

        let (mut s, st) = toy_session();
        st.lock().unwrap().start_english = true;
        assert!(!s.english());
        assert!(
            s.learn_mode(false) && s.english(),
            "Activate 時就知道開始時是英文"
        );
        assert!(!s.client.connected(), "Activate 的查詢不留連線");
        assert!(!s.learn_mode(true), "問過就不再問");
        // 第一個 host 事件：開 session 時把外殼已知的英文補送給引擎。
        let first = s.host(HostEvent::Probe(HostKey::char('t')));
        assert!(first.available(), "第一個按鍵要有引擎回覆");
        assert!(s.english(), "第一個按鍵仍標成英文模式");
        let toggled = s.toggle();
        assert!(toggled.available() && !toggled.english());
        // 重連後引擎是新的 host frontend；外殼重連時會把已知模式補送一次。
        s.client.disconnect_for_test();
        let back = s.toggle();
        assert!(back.available() && back.english(), "重連後仍是中文模式");
        s.reset();
    }

    #[test]
    fn output_simplified_reply_updates_the_single_value() {
        let (mut menu, st) = toy_session();
        st.lock().unwrap().info =
            json!({"output_simplified_live": "true", "output_simplified": "false"});
        assert_eq!(menu.simplified(), None);
        assert!(menu.refresh_simplified());
        assert_eq!(menu.simplified(), Some(false));
        assert!(!menu.client.connected());
        let snap = menu.output_simplified(true);
        assert!(snap.ok && snap.handled, "{:?}", snap);
        assert_eq!(
            menu.simplified(),
            Some(true),
            "切換後要立刻採用引擎 State 的值，不能等下一次 health"
        );
        assert_eq!(
            snap.output_simplified,
            Some(true),
            "回覆快照本身也要帶引擎的權威值"
        );
        assert!(
            menu.log.iter().all(|r| r["type"] != "output_simplified"),
            "不記進重播紀錄"
        );
        // 下一次普通按鍵的 State 也要回報同一個值。
        assert!(menu.key("j").ok);
        assert_eq!(menu.simplified(), Some(true));
        menu.client.disconnect_for_test();
        assert!(menu.key("Enter").ok);
        assert_eq!(menu.simplified(), Some(true));
    }

    #[test]
    fn simplified_reply_keeps_health_value_when_old_engine_omits_it() {
        let (mut s, st) = {
            let (s, st) = toy_session();
            st.lock().unwrap().info =
                json!({"output_simplified_live": "true", "output_simplified": "true"});
            (s, st)
        };
        assert!(s.refresh_simplified());
        assert_eq!(s.simplified(), Some(true));
        st.lock().unwrap().omit_state_simplified = true;
        // 舊引擎的 State 沒有欄位；切換請求也一樣，值必須維持 health 的結果。
        let snap = s.output_simplified(false);
        assert!(snap.ok, "{:?}", snap);
        assert_eq!(snap.output_simplified, None, "舊引擎的 State 不帶欄位");
        assert_eq!(
            s.simplified(),
            Some(true),
            "沒回報時退回 health 的值，不能自行清零"
        );
    }

    #[test]
    fn simplified_menu_check_matches_the_applied_state() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info =
            json!({"output_simplified_live": "true", "output_simplified": "false"});
        assert!(s.refresh_simplified());

        let snap = s.output_simplified(true);
        assert!(snap.ok && snap.handled, "{:?}", snap);
        // service 的查詢結果就是指示器唯一的輸入。
        let simplified = s.simplified();
        let item = crate::indicator::items(simplified)
            .into_iter()
            .find(|item| item.id == crate::indicator::ID_SIMPLIFIED)
            .expect("選單要有輸出簡體字");
        assert!(item.checked, "引擎說開啟時選單要打勾");
        assert_eq!(
            s.english_state.output_simplified,
            Some(true),
            "交給文件的快照也要標成簡體輸出"
        );
    }

    #[test]
    fn simplified_hotkey_three_presses_toggle_from_the_latest_reply() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info =
            json!({"output_simplified_live": "true", "output_simplified": "false"});
        assert!(s.refresh_simplified());
        assert_eq!(s.simplified(), Some(false));

        let mut sent = Vec::new();
        for _ in 0..3 {
            let on = !s.simplified().unwrap_or(false);
            sent.push(on);
            let snap = s.output_simplified(on);
            assert!(snap.ok && snap.handled, "{:?}", snap);
        }
        assert_eq!(
            sent,
            vec![true, false, true],
            "連按三次要依上一則回覆推算，不能一直用舊值送 on=true"
        );
        assert_eq!(s.simplified(), Some(true));
    }

    #[test]
    fn simplified_state_survives_reconnect() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info =
            json!({"output_simplified_live": "true", "output_simplified": "false"});
        assert!(s.refresh_simplified());
        assert!(s.output_simplified(true).handled);
        assert_eq!(s.simplified(), Some(true));

        s.client.disconnect_for_test();
        let snap = s.key("j");
        assert!(snap.ok, "{:?}", snap);
        assert_eq!(s.simplified(), Some(true), "重連後 health 的簡體狀態不能丟");
    }

    #[test]
    fn simplified_hotkey_follows_the_setting() {
        let (mut s, st) = toy_session();
        assert!(!s.simplified_hotkey(), "設定關閉時不攔");
        st.lock().unwrap().info = json!({"simplified_hotkey": "true", "output_simplified_live": "true",
            "output_simplified": "false"});
        assert!(s.refresh_simplified(), "換欄位時刷新唯一快取");
        assert!(s.simplified_hotkey(), "設定開著");
        assert_eq!(s.simplified(), Some(false));
        let snap = s.output_simplified(true);
        assert!(snap.ok && snap.handled);
    }

    /// 交接期間打進來的 host 鍵：重連後重播，新引擎收到同一段組字。
    ///
    /// 舊 `handle` 路徑有重播紀錄（`log`）；adapter 改用 host 之後要有一份
    /// 對等的紀錄，否則斷線會把打到一半的注音丟掉。
    #[test]
    fn host_keys_are_replayed_after_reconnect() {
        let (mut s, st) = toy_session();
        for k in ['s', 'u'] {
            let outcome = s.host(HostEvent::Key(ht_proto::host::HostKey::char(k)));
            assert!(outcome.consumed(), "{k} 要由引擎吃掉");
            assert!(outcome.snapshot.composing(), "{k} 要進組字");
        }
        s.client.disconnect_for_test();
        {
            let mut state = st.lock().unwrap();
            state.keys.clear();
        }
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('3')));
        assert!(probe.available(), "重連要成功");
        let keys = st.lock().unwrap().keys.clone();
        assert_eq!(
            keys,
            vec!["s".to_string(), "u".to_string()],
            "重連後重播同一段組字"
        );
    }

    /// 重連後引擎是新的 host frontend；外殼重連時把已知的中英模式補送一次。
    #[test]
    fn mode_and_mixed_composition_survive_reconnect() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            s.key(k);
        }
        assert!(s.toggle().english(), "切到英文");
        s.client.disconnect_for_test();
        st.lock().unwrap().requests.clear();
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('b')));
        assert!(probe.available());
        assert!(probe.english(), "重連後引擎仍是外殼切過的英文模式");
        let requests = st.lock().unwrap().requests.clone();
        let hello = requests
            .iter()
            .position(|request| request["op"] == "hello")
            .expect("重連要送 hello");
        assert!(
            requests[hello..]
                .iter()
                .any(|request| request["op"] == "host" && request["event"]["kind"] == "toggle"),
            "重連後要補送一次 Toggle 還原模式：{requests:?}"
        );
        let back = s.toggle();
        assert!(!back.english(), "切回中文");
    }

    /// 打英文單字不該把整個輸入法切成英文模式。
    ///
    /// mixed 模式的 `Snapshot.mode` 是「這一段組字是什麼語言」；打完一句英文
    /// 它會是 english，但中英模式只由 toggle 改變，Caps Lock 不會切換模式。
    /// 實機症狀：打到一半變全英文，要按兩下 Shift 才回來。
    #[test]
    fn english_word_does_not_flip_the_input_mode() {
        let (mut s, st) = toy_session();
        {
            let mut state = st.lock().unwrap();
            state.english = false;
        }
        let first = s.key("h");
        assert!(first.ok, "{first:?}");
        // 假引擎照 mixed 模式回報 english 片段。
        let mut state = st.lock().unwrap();
        state.english = true;
        drop(state);
        let typed = s.key("e");
        assert!(!typed.english, "英文片段不該把輸入模式切成英文：{typed:?}");
        assert!(!s.english(), "外殼的中英模式要維持中文");
    }

    /// 按鍵路徑（Shift、標點、idle_key、learn_mode、簡體熱鍵）只讀快取。
    #[test]
    fn key_paths_read_health_from_the_cache_only() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({
            "left_shift": "true",
            "right_shift": "true",
            "shift_tap_ms": "450",
            "output_simplified_live": "true",
            "output_simplified": "false",
            "simplified_hotkey": "true",
            "ctrl_punctuation": "true",
            "ctrl_punctuation_keys": ",.",
            "idle_keys": "abc",
            "input_style_shift_space": "fullwidth",
        });
        assert!(s.client.connect());
        let _ = s.refresh_bindings(); // 焦點路徑先補滿唯一快取
        st.lock().unwrap().requests.clear();

        assert!(s.simplified_hotkey());
        assert!(!s.learn_mode(true), "按鍵路徑只套用快取裡的模式");
        // 按鍵決策（idle 鍵、Shift 單按、Ctrl 標點）已由引擎依自己的設定
        // 決定；外殼在按鍵路徑只送 host 事件，不讀 health 也不送 health。
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('a')));
        assert!(probe.available(), "probe 要有引擎回覆");

        let requests = st.lock().unwrap().requests.clone();
        assert!(
            requests
                .iter()
                .all(|request| request["op"].as_str() != Some("health")),
            "按鍵路徑不得送 health：{requests:?}"
        );
    }

    /// Activate（learn_mode）與 OnSetFocus（refresh_bindings）共用同一份快取。
    #[test]
    fn activate_and_focus_refresh_one_shared_health_cache() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({"initial_mode": "english", "left_shift": "true"});
        assert!(s.client.connect());
        let count = |st: &Arc<Mutex<MockState>>| {
            st.lock()
                .unwrap()
                .requests
                .iter()
                .filter(|request| request["op"].as_str() == Some("health"))
                .count()
        };

        let before = count(&st);
        let _ = s.refresh_bindings(); // OnSetFocus 要刷新
        assert_eq!(count(&st), before + 1);
        assert!(!s.english(), "還沒學到開始模式");

        let before_activate = count(&st);
        assert!(s.learn_mode(false), "Activate 要刷新並學到開始模式");
        assert_eq!(count(&st), before_activate + 1);
        assert!(s.english());

        let fresh = count(&st);
        assert!(!s.refresh_bindings(), "快取內沒有新設定");
        assert_eq!(count(&st), fresh, "同一份快取仍在時效內，不再送 health");
    }

    /// 重連補 health 後，能力旗標與標點查詢都讀同一份快取。
    #[test]
    fn reconnect_refreshes_the_health_cache_for_key_paths() {
        let (mut s, st) = toy_session();
        {
            let mut state = st.lock().unwrap();
            state.ready_wire = true;
            state.info = json!({
                "japanese": "true",
                "convert_keys": "true",
                "clause_display": "true",
                "output_simplified_live": "true",
                "output_simplified": "true",
                "ctrl_punctuation": "true",
                "ctrl_punctuation_keys": ",",
            });
        }
        assert!(s.key("j").ok);
        assert!(s.japanese_cap && s.convert_keys_cap && s.clause_display_cap);
        assert_eq!(s.simplified(), Some(true));

        s.client.disconnect_for_test();
        st.lock().unwrap().requests.clear();
        assert!(s.key("i").ok, "重連要成功");
        assert!(s.japanese_cap, "重連後 japanese 能力不能清掉");
        assert!(s.convert_keys_cap && s.clause_display_cap);
        assert_eq!(s.simplified(), Some(true));

        st.lock().unwrap().requests.clear();
        // 按鍵決策（Ctrl 標點）已由引擎的設定決定：外殼只送 host 事件。
        assert!(s
            .host(HostEvent::Probe(ht_proto::host::HostKey::char(',')))
            .available());
        let requests = st.lock().unwrap().requests.clone();
        assert!(
            requests
                .iter()
                .all(|request| request["op"].as_str() != Some("health")),
            "重連後的按鍵查詢不得再送 health：{requests:?}"
        );
    }

    /// 引擎忙碌（health 被拒絕）時，按鍵路徑不送 health，也不進重啟等待。
    #[test]
    fn busy_health_does_not_put_key_paths_into_restart_wait() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({
            "simplified_hotkey": "true",
            "output_simplified_live": "true",
            "output_simplified": "false",
        });
        assert!(s.client.connect());
        let _ = s.refresh_bindings();
        st.lock().unwrap().requests.clear();
        st.lock().unwrap().reject_left = 1; // 下一次 health 會回「引擎正在切換」
                                            // 讓快取過期，下一次 refresh_bindings 真的送 health。
        s.health.at = None;

        assert!(!s.refresh_bindings(), "health 被拒絕");
        assert!(s.client.restart_pending(), "health 失敗要等新引擎");
        s.client.abandon_restart_for_test();

        // 按鍵路徑只送 host 事件：不送 health，也不因設定查詢進重啟等待。
        st.lock().unwrap().requests.clear();
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('a')));
        assert!(probe.available(), "Probe 仍要送到引擎");
        assert!(!s.client.restart_pending(), "按鍵不得進入重啟等待");
        let requests = st.lock().unwrap().requests.clone();
        assert!(
            requests
                .iter()
                .all(|request| request["op"].as_str() != Some("health")),
            "忙碌的 health 不該被按鍵觸發：{requests:?}"
        );
    }

    /// 快取過期（換代）時按鍵仍用舊值，不送 health 等新值。
    #[test]
    fn stale_health_cache_keeps_old_values_on_key_paths() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({
            "ctrl_punctuation": "true",
            "ctrl_punctuation_keys": ",",
            "idle_keys": "abc",
        });
        assert!(s.client.connect());
        let _ = s.refresh_bindings();
        // 真的讓快取過期，不是只斷線：at 超過 HEALTH_FRESH。
        s.health.at = Some(Instant::now() - HEALTH_FRESH - Duration::from_millis(1));
        assert!(
            !s.health.is_fresh(s.client.generation(), HEALTH_FRESH),
            "測試前提：快取必須已過期"
        );
        s.client.disconnect_for_test();
        st.lock().unwrap().requests.clear();
        st.lock().unwrap().reject_left = 1;

        let _ = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('a')));
        s.client.take_transport_failure();
        s.client.abandon_restart_for_test();
        let requests = st.lock().unwrap().requests.clone();
        assert!(
            requests
                .iter()
                .all(|request| request["op"].as_str() != Some("health")),
            "按鍵路徑不得刷新：{requests:?}"
        );
    }

    /// T-03 的簡體值、T-04 的可用性與 T-16 的錯誤分類不因快取而改變。
    #[test]
    fn health_cache_keeps_t03_t04_t16_contracts() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({
            "output_simplified_live": "true",
            "output_simplified": "false",
            "simplified_hotkey": "true",
            "ctrl_punctuation": "true",
            "ctrl_punctuation_keys": ",",
        });
        assert!(s.refresh_simplified());
        assert_eq!(s.simplified(), Some(false));
        assert!(s.output_simplified(true).handled);
        assert_eq!(s.simplified(), Some(true), "T-03 以回覆為權威值");

        // health 快取裡還是舊的 false；按鍵路徑不得拿它蓋掉剛切換的值。
        st.lock().unwrap().info["output_simplified"] = Value::from("false");
        assert!(s.simplified_hotkey(), "熱鍵設定仍從快取讀");
        assert_eq!(s.simplified(), Some(true), "T-03 不得被舊快取蓋回");

        assert!(s.available(), "T-04 仍走 Client 的可用性判斷");
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "code": "ownership"})),
            ReplyError::Ownership,
            "T-16 錯誤分類不變"
        );
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "code": "not_handshaked"})),
            ReplyError::NotHandshaked
        );
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "error": "沒有 code"})),
            ReplyError::Other
        );
    }

    /// 停頓重繪回空組字時不能把畫面上的字清掉。
    ///
    /// 實機症狀：neural on 的 idle 很慢（模型推論），外殼用 150 ms 預算等不到
    /// 回應或重連到空 session，就把空 preedit 套進文件；接著 Enter 變成
    /// handled=false，記事本多一個換行。
    #[test]
    /// idle 的結果照引擎回覆套用（引擎保證空組字不會清掉非空組字：
    /// `ht_engine::host::decide::apply_idle` 與它的測試）。
    fn idle_empty_reply_keeps_composition() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().idle_replace = Some("変換".to_string());
        let snap = s.idle();
        assert!(snap.ok, "idle 要回可套用的畫面：{snap:?}");
        assert_eq!(snap.text(), "変換", "引擎給的組字要照實套用");
    }

    /// idle 還在飛時連續按鍵：按鍵照常送出，組字完整、不被切段或提交。
    #[test]
    fn keys_while_idle_is_pending_do_not_split_composition() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().idle_pending = true;
        let ticket = s.idle_start().expect("idle 要送得出去");
        for k in ["c", "l", "3"] {
            let snap = s.key(k);
            assert!(snap.ok, "idle 未回時按鍵 {k} 要成功：{snap:?}");
            assert!(snap.composing(), "組字不得被切斷：{snap:?}");
            assert!(snap.commit.is_empty(), "不得提前送出：{snap:?}");
        }
        assert_eq!(s.english_state.text(), "你好", "三個鍵都要接上");
        assert!(matches!(s.idle_poll(&ticket), IdleOutcome::Stale));
    }

    /// 非同步 idle：送出後狀態沒變才套用結果。
    #[test]
    fn async_idle_applies_when_state_is_unchanged() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().idle_replace = Some("変換".to_string());
        let ticket = s.idle_start().expect("連線還在，idle 要送得出去");
        let IdleOutcome::Complete(snap) = s.idle_poll(&ticket) else {
            panic!("mock 的回應已在手邊，第一次輪詢就要完成");
        };
        assert!(snap.ok && snap.composing(), "{snap:?}");
        assert_eq!(snap.text(), "変換", "停頓後的轉換結果要生效");
    }

    /// 非同步 idle：送出後又按了鍵，遲到的結果一律丟棄。
    #[test]
    fn async_idle_reply_is_discarded_after_a_key() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().idle_replace = Some("変換".to_string());
        let ticket = s.idle_start().expect("idle 要送得出去");
        let after = s.key("4");
        assert!(after.ok, "{after:?}");
        let text_after_key = after.text();
        assert!(
            matches!(s.idle_poll(&ticket), IdleOutcome::Stale),
            "按鍵已改狀態，idle 結果不能覆蓋"
        );
        assert_eq!(
            s.english_state.text(),
            text_after_key,
            "組字要保持按鍵後的結果"
        );
    }

    /// 放棄的 idle 不能再被套用；遲到回應留給下一個按鍵補讀。
    #[test]
    fn abandoned_idle_is_stale() {
        let (mut s, _st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        let ticket = s.idle_start().expect("idle 要送得出去");
        s.idle_abandon(&ticket);
        assert!(matches!(s.idle_poll(&ticket), IdleOutcome::Stale));
    }

    /// 補讀遲到 idle 時對方關線：觸發的按鍵要在重連後重送，不能遺失。
    #[test]
    fn key_is_resent_after_drain_fails_before_send() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().not_sent_once = true;
        let snap = s.key("4");
        assert!(snap.ok, "重連後重送要成功：{snap:?}");
        assert_eq!(snap.text(), "su34", "觸發 drain 的按鍵不能遺失");
    }

    /// idle 逾時（引擎還活著只是慢）同樣不得清空組字。
    #[test]
    fn idle_timeout_keeps_composition() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
        }
        let snap = s.idle();
        assert!(snap.ok && snap.composing(), "idle 逾時要保留組字：{snap:?}");
        assert_eq!(snap.text(), "你");
        assert!(snap.commit.is_empty(), "保留畫面不得重送提交");
        assert!(
            st.lock().unwrap().connected,
            "idle 逾時不得關連線，否則下一個按鍵要重開 session"
        );
        // 下一個按鍵沿用同一條連線與 session，不再送 hello。
        let hellos = || {
            st.lock()
                .unwrap()
                .requests
                .iter()
                .filter(|request| request["op"] == "hello")
                .count()
        };
        let before = hellos();
        let next = s.key("i");
        assert!(next.ok, "idle 逾時後下一個按鍵仍要能用：{next:?}");
        assert_eq!(hellos(), before, "不得因為 idle 逾時重開 session");
    }

    /// 停頓重繪在預算內成功時，轉換結果要真的套用到畫面。
    #[test]
    fn idle_success_applies_the_new_preedit() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().idle_replace = Some("変換".to_string());
        let snap = s.idle();
        assert!(snap.ok && snap.composing(), "{snap:?}");
        assert_eq!(snap.text(), "変換", "停頓後的轉換結果要生效");
        assert!(snap.commit.is_empty());
    }

    /// 組字中按 Enter，引擎逾時也要吃掉這一鍵，不能讓宿主收到換行。
    #[test]
    fn enter_with_composition_is_handled_when_engine_times_out() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
        }
        let snap = s.key("Enter");
        assert!(snap.ok, "Enter 失敗仍要回可套用的狀態：{snap:?}");
        assert!(snap.handled, "組字中的 Enter 不得放行：{snap:?}");
        assert_eq!(snap.text(), "你", "組字要留著");
        assert!(snap.commit.is_empty(), "逾時不得提交");
    }

    /// 組字中按 Enter，上游回空組字也要當成已處理並保留畫面。
    #[test]
    fn enter_with_composition_is_handled_when_engine_drops_composition() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        st.lock().unwrap().enter_drops_composition = true;
        let snap = s.key("Enter");
        assert!(
            snap.ok && snap.handled,
            "上游清空時仍要吃下 Enter：{snap:?}"
        );
        assert_eq!(snap.text(), "你", "不得把空組字套進文件");
        assert!(snap.commit.is_empty());
    }

    #[test]
    fn toggle_keeps_the_composition_through_the_engine() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").handled);
        let before = st.lock().unwrap().requests.len();
        let outcome = s.toggle();
        assert!(outcome.available() && outcome.english(), "切到英文");
        assert_eq!(outcome.snapshot.text(), "ㄨ", "組字留著");
        assert!(outcome.snapshot.commit.is_empty(), "不得提交組字");
        assert_eq!(
            st.lock().unwrap().requests.len(),
            before + 1,
            "切換模式送一個 host 事件"
        );
    }

    /// 沒有引擎時切換模式拿不到權威値：維持原模式、交還宿主（fail-open）。
    #[test]
    fn toggle_without_an_engine_keeps_the_mode() {
        let mut s = Session::new();
        let outcome = s.toggle();
        assert!(!outcome.available(), "沒有引擎就沒有 frame");
        assert!(!s.english(), "模式不變，也不假裝切成英文");
        assert_eq!(outcome.snapshot.commit, "");
    }

    #[test]
    fn toggle_keeps_pending_zhuyin_without_committing() {
        let (mut s, _) = toy_session();
        s.key("j");
        let english = s.toggle();
        assert!(
            english.english() && english.snapshot.composing() && english.snapshot.commit.is_empty(),
            "切到英文不提交、也不丟掉未打完的注音（#90）"
        );
        let back = s.toggle();
        assert!(
            !back.english()
                && back.snapshot.text() == english.snapshot.text()
                && back.snapshot.commit.is_empty(),
            "切回中文也不動組字"
        );
        s.client.disconnect_for_test();
        let replayed = s.key("i");
        assert!(!replayed.english, "斷線重播後仍是注音");
        s.toggle();
        let snap = s.toggle();
        assert!(
            !snap.english() && snap.snapshot.composing() && snap.snapshot.commit.is_empty(),
            "切換之間有交還宿主的按鍵也不提交組字"
        );
        s.reset();
    }

    #[test]
    fn reset_discards_pending_composition_even_after_disconnect() {
        let (mut s, _) = toy_session();
        for k in ["s", "u", "3"] {
            s.key(k);
        }
        s.client.disconnect_for_test();
        s.reset();
        let snap = s.key("c");
        assert_eq!(snap.text(), "ㄏ");
        assert!(snap.commit.is_empty());
    }

    #[test]
    fn passes_through_when_not_handled() {
        let (mut s, _) = toy_session();
        let snap = s.key("Enter");
        assert!(snap.ok);
        assert!(!snap.handled);
        assert!(!snap.composing());
    }

    #[test]
    fn replays_after_reconnect() {
        let (mut s, _) = toy_session();
        for k in ["s", "u", "3"] {
            s.key(k);
        }
        assert_eq!(s.log.len(), 3);
        s.client.disconnect_for_test();
        let snap = s.key("c");
        assert!(snap.ok);
        assert!(snap.reconnected);
        assert_eq!(snap.text(), "你ㄏ");
        let _ = s.handle(json!({"type": "cancel"}));
    }

    #[test]
    fn clear_candidates_sends_composition_terminated_only_when_open() {
        let (client, st) = mock_client(|request, _st| match request["op"].as_str() {
            Some("hello") => Some(json!({"ok": true, "session": 1, "info": {}})),
            Some("host") => {
                let frame = ht_proto::HostFrame {
                    route: "none".into(),
                    action: ht_proto::HostAction::Pass,
                    committed: String::new(),
                    state: empty_toy_state(),
                    revision: 1,
                    english: false,
                    commit_first: false,
                };
                Some(json!(Response::Host {
                    frame: Box::new(frame)
                }))
            }
            _ => Some(json!({"ok": true})),
        });
        let mut s = Session::with_client(client);
        // 選字後核心留著 keepCandidates：快照的 navigating 為 true，候選窗還開著。
        s.english_state.navigating = true;
        let outcome = s.clear_candidates();
        assert!(outcome.available(), "失焦要收到引擎的回覆");
        assert!(
            !s.candidates_open(),
            "CompositionTerminated 之後不再有候選狀態"
        );
        let requests = st.lock().unwrap().requests.clone();
        let event = requests
            .iter()
            .rev()
            .find(|request| request["op"] == "host")
            .expect("要送 host 事件")
            .get("event")
            .cloned()
            .expect("有 event");
        assert_eq!(event["kind"], "composition_terminated");

        // 沒有候選／選單時不送：焦點變化不該為此啟動引擎。
        let before = st.lock().unwrap().requests.len();
        let outcome = s.clear_candidates();
        assert!(!outcome.available());
        assert_eq!(st.lock().unwrap().requests.len(), before, "沒有候選就不送");
    }

    #[test]
    fn closing_writer_releases_the_key_and_commits_on_the_next_key() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().reject_left = 1;
        st.lock().unwrap().handoff_commit = Some("你好".into());
        let first = s.key("Enter");
        assert!(
            !first.ok && first.commit.is_empty(),
            "交接中先放行，不在呼叫端等新引擎"
        );
        assert!(
            st.lock().unwrap().keys.is_empty(),
            "拒絕的請求沒執行，下一次按鍵才重播"
        );
        let snap = s.key("Enter");
        assert!(snap.ok && snap.handled);
        assert_eq!(snap.commit, "你好", "mock 的 Enter 提交目前組字");
        assert_eq!(st.lock().unwrap().keys, Vec::<String>::new());
    }

    #[test]
    fn idle_letters_during_handoff_go_to_the_engine() {
        let (mut s, st) = toy_session();
        // Go 的 HandoffServer 從第一個請求就拒絕：先設好拒絕與引擎設定，
        // 第一次 preflight 才會同時驗證「回落舊推算」與「記下交接期限」。
        // idle 鍵（哪些鍵在沒組字時先送引擎）由引擎決定；adapter 只送 Probe。
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('a')));
        assert!(probe.available(), "引擎在線上時 Probe 要有回覆");
        assert!(!s.client.restart_pending(), "按鍵路徑不得為設定送 health");
        st.lock().unwrap().keys.clear();
        let snap = s.key("a");
        assert!(snap.ok && snap.handled, "OnKeyDown 等交接結束才送");
        assert_eq!(
            st.lock().unwrap().keys,
            vec!["a".to_string()],
            "新引擎收到這個鍵一次"
        );
    }

    /// 分類只讀 `code`：message 寫什麼都不影響，沒有 code 就回舊的致命路徑。
    #[test]
    fn reply_error_classification_reads_code_not_message() {
        assert_eq!(
            classify_reply_error(&json!({
                "ok": false, "code": "ownership", "error": "尚未完成握手"
            })),
            ReplyError::Ownership,
            "message 不參與分類"
        );
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "code": "not_handshaked"})),
            ReplyError::NotHandshaked
        );
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "error": "尚未完成握手"})),
            ReplyError::Other,
            "沒有 code 維持舊行為"
        );
        assert_eq!(
            classify_reply_error(&json!({"ok": false, "code": "internal", "error": "ownership"})),
            ReplyError::Other,
            "只認 code，不認 message"
        );
    }

    #[test]
    fn error_reply_carries_the_code() {
        let reply = response_to_reply(&Response::error(ht_proto::ErrorCode::Ownership, "測試錯誤"));
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["code"], "ownership");
        assert_eq!(reply["error"], "測試錯誤");
    }

    /// ownership：session 已不屬於這條連線。丟掉 id、不記失敗、不設 restart；
    /// 下一次按鍵重新握手就恢復。
    #[test]
    fn ownership_error_reopens_on_the_next_key_without_restart() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        assert_eq!(s.id, 1, "先開好 session");
        let hellos = |st: &Arc<Mutex<MockState>>| {
            st.lock()
                .unwrap()
                .requests
                .iter()
                .filter(|request| request["op"] == "hello")
                .count()
        };
        let hello_count = hellos(&st);

        st.lock().unwrap().error_replies = vec![json!({
            "ok": false, "code": "ownership", "error": "session 不存在或不屬於這個連線"
        })];
        let snap = s.key("k");
        assert!(snap.ok, "保留目前畫面");
        assert_eq!(s.id, 0, "ownership 要丟掉 session id");
        assert!(
            s.client.last_failure().is_none(),
            "ownership 不是引擎故障，不記失敗"
        );
        assert!(!s.client.restart_pending(), "ownership 不設 restart");
        assert_eq!(hellos(&st), hello_count, "這一鍵不重新握手");

        // 下一次按鍵重新握手後正常送出。
        let snap = s.key("k");
        assert!(snap.ok);
        assert_eq!(s.id, 1);
        assert_eq!(hellos(&st), hello_count + 1, "下一鍵重新握手一次");
        assert_eq!(
            st.lock().unwrap().keys.last().map(String::as_str),
            Some("k"),
            "重新握手後同一個按鍵送達"
        );
    }

    /// not_handshaked：先重新握手，再把同一個請求送一次。
    #[test]
    fn not_handshaked_rehandshakes_and_resends_once() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        let before = st.lock().unwrap().requests.len();
        st.lock().unwrap().error_replies = vec![json!({
            "ok": false, "code": "not_handshaked", "error": "尚未完成握手"
        })];

        let snap = s.key("k");
        assert!(snap.ok, "重試後成功");
        assert_eq!(s.id, 1);
        assert!(
            s.client.last_failure().is_none(),
            "重試成功後不留下失敗狀態"
        );
        let requests = st.lock().unwrap().requests.clone();
        let tail = &requests[before..];
        assert_eq!(
            tail.iter()
                .filter(|request| request["op"] == "hello")
                .count(),
            1,
            "重試前要重新握手：{tail:?}"
        );
        assert_eq!(
            tail.iter()
                .filter(|request| request["op"] == "key" && request["key"]["text"] == "k")
                .count(),
            2,
            "同一個請求只重送一次：{tail:?}"
        );
        assert!(
            tail.iter()
                .any(|request| request["op"] == "key" && request["key"]["text"] == "j"),
            "重新握手後要重播之前的按鍵：{tail:?}"
        );
    }

    /// 重試一次仍 not_handshaked：回現有失敗路徑。
    #[test]
    fn repeated_not_handshaked_falls_back_to_the_failure_path() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        let error = json!({"ok": false, "code": "not_handshaked", "error": "尚未完成握手"});
        st.lock().unwrap().error_replies = vec![error.clone(), error];
        let _ = s.key("k");
        assert_eq!(s.id, 0);
        assert!(
            s.client.last_failure().is_some(),
            "重試一次仍失敗才記下失敗"
        );
    }

    /// 其他錯誤碼（含沒有 code）維持原本的致命路徑。
    #[test]
    fn other_error_codes_keep_the_fatal_path() {
        for reply in [
            json!({"ok": false, "code": "internal", "error": "引擎壞了"}),
            json!({"ok": false, "error": "沒有 code"}),
        ] {
            let (mut s, st) = toy_session();
            assert!(s.key("j").ok);
            st.lock().unwrap().error_replies = vec![reply.clone()];
            let _ = s.key("k");
            assert_eq!(s.id, 0, "{reply}: 丟掉 session");
            assert!(s.client.last_failure().is_some(), "{reply}: 記下失敗");
            assert!(!s.client.restart_pending(), "{reply}: 不自行設 restart");
        }
    }

    #[test]
    fn closing_writer_has_a_fixed_deadline() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().hang = true;
        let start = std::time::Instant::now();
        assert!(!s.key("Enter").ok);
        assert!(
            start.elapsed() < RESTART_WAIT,
            "3 次重試就放行，不等重啟期限"
        );
        assert_eq!(st.lock().unwrap().keys.len(), 0, "卡住的引擎沒收到按鍵");
    }

    #[test]
    fn keys_typed_while_the_engine_restarts_reach_the_new_engine_in_order() {
        let (mut s, st) = toy_session();
        assert!(s.key("a").ok);
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = true;
            state.keys.clear();
        }
        let start = Instant::now();
        let probe = s.host(HostEvent::Probe(ht_proto::host::HostKey::char('g')));
        assert!(!probe.available(), "交接中 Probe 交還宿主（fail-open）");
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "TestKeyDown 不等：{:?}",
            start.elapsed()
        );
        // Probe 真的送到引擎、失敗就交還宿主；不得為了等新引擎而卡住 UI。
        s.client.take_transport_failure();
        s.client.abandon_restart_for_test();
        {
            let mut state = st.lock().unwrap();
            state.down = false;
            state.reject_left = 0;
        }
        s.client
            .set_restart_until_for_test(Instant::now() + Duration::from_millis(20));
        let first = s.key("g");
        assert!(first.ok && first.handled, "第一個字母要等到新引擎");
        assert!(first.reconnected);
        for k in ["4", "s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        assert!(!s.client.restart_pending(), "接上新引擎就不再等");
        let keys = st.lock().unwrap().keys.clone();
        assert_eq!(keys.iter().filter(|k| *k == "g").count(), 1, "沒有重複");
        assert!(
            keys.contains(&"4".to_string()) && keys.contains(&"3".to_string()),
            "沒有遺失"
        );
    }

    #[test]
    fn typing_through_a_handover_between_words_loses_nothing() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().commit_keys = true;
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = true;
        }
        {
            let mut state = st.lock().unwrap();
            state.down = false;
            state.keys.clear();
        }
        for k in ["c", "l", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        let keys = st.lock().unwrap().keys.clone();
        assert_eq!(
            keys,
            vec!["c".to_string(), "l".to_string(), "3".to_string()]
        );
    }

    #[test]
    fn composition_survives_the_restart_and_is_replayed_once() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().commit_keys = true;
        assert!(s.key("a").handled);
        s.log.push(json!({"type": "key", "key": "a"}));
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = true;
            state.keys.clear();
        }
        {
            let mut state = st.lock().unwrap();
            state.down = false;
        }
        let snap = s.key("b");
        assert!(snap.handled);
        let a_count = st.lock().unwrap().keys.iter().filter(|k| *k == "a").count();
        assert_eq!(a_count, 1, "新引擎先重播一次組字");
        assert!(st.lock().unwrap().keys.contains(&"b".to_string()));
    }

    /// 引擎沒了且正在組字：這一刻把組字 commit 給應用程式（不卡按鍵），
    /// 之後沒有組字，按鍵直接放行給宿主。
    #[test]
    fn engine_that_never_returns_does_not_block_the_key() {
        let (mut s, st) = toy_session();
        assert!(s.key("a").handled);
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = true;
        }
        s.client
            .set_restart_until_for_test(Instant::now() + Duration::from_millis(30));
        let start = Instant::now();
        let committed = s.key("g");
        let waited = start.elapsed();
        assert!(
            committed.ok && committed.commit == "a",
            "引擎已經不在：組字 commit 出去，不保留畫面：{committed:?}"
        );
        assert!(
            waited < Duration::from_millis(100),
            "單次嘗試，不在 UI 執行緒等重啟：{waited:?}"
        );
        assert!(
            s.client.restart_pending(),
            "重啟期限留給下一次按鍵，不在這裡耗完"
        );
        let start = Instant::now();
        let next = s.key("4");
        assert!(
            !next.ok,
            "組字已清空：這一鍵放行給宿主，不留在 IME：{next:?}"
        );
        assert!(!s.available());
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "之後也不再等：{:?}",
            start.elapsed()
        );
        assert_eq!(st.lock().unwrap().keys, vec!["a".to_string()]);
    }

    /// 引擎已死但上一次沒有留下失敗：下一個鍵要先探測 handle 再重連，
    /// 不能把還握著的舊 handle 當成可用，白付一次請求逾時。
    #[test]
    fn dead_handle_without_a_failure_is_reconnected_before_the_next_key() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        assert!(s.client.last_failure().is_none(), "上一次成功不記失敗");
        {
            let mut state = st.lock().unwrap();
            state.peer_dead = true;
            state.requests.clear();
            state.connects = 0;
        }
        let start = Instant::now();
        let snap = s.key("a");
        assert!(snap.ok && snap.handled, "死掉的 handle 要先重連：{snap:?}");
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "不要等舊 handle 的請求逾時：{:?}",
            start.elapsed()
        );
        assert_eq!(st.lock().unwrap().connects, 1, "只重連一次");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert_eq!(ops.first(), Some(&"hello"), "重連後先開新 session：{ops:?}");
        assert!(ops.contains(&"key"), "同一個按鍵要送到新連線：{ops:?}");
        assert!(s.client.last_failure().is_none(), "成功回覆才清掉失敗狀態");
    }

    /// T-04 的可用性判斷在搬移前先鎖住：五個入口分支都要維持原行為。
    #[test]
    fn usable_keeps_the_t04_branches() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        assert!(s.client.last_failure().is_none());
        st.lock().unwrap().connects = 0;

        // 1. 有連線且對端活著：直接可用，不重連。
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 0);

        // 2. 有 handle 但對端已死：記 PeerClosed、設重啟期限，may_start 時重連一次。
        st.lock().unwrap().peer_dead = true;
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 1, "死 handle 只重連一次");
        assert!(s.client.last_failure().is_some(), "死 handle 記 PeerClosed");

        // 3. 重啟期限內、may_start=false：不開連線。
        s.client.clear_failure();
        s.client
            .set_restart_until_for_test(Instant::now() + Duration::from_secs(1));
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.connects = 0;
        }
        assert!(!s.client.usable(false));
        assert_eq!(st.lock().unwrap().connects, 0);

        // 4. 重啟期限內、尚未失敗：留給按鍵路徑，先回 true 不開線。
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 0);

        // 5. 重啟期限內、上次已失敗：入口先試一次連線。
        s.client.set_last_failure_for_test(Failure::Unresponsive);
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 1);

        // 6. 沒有重啟期限、尚未失敗：可用但不先開線。
        s.client.abandon_restart_for_test();
        s.client.clear_failure();
        st.lock().unwrap().connected = false;
        st.lock().unwrap().connects = 0;
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 0);

        // 7. 沒有重啟期限、上次失敗：先重連。
        s.client.set_last_failure_for_test(Failure::Unresponsive);
        assert!(s.client.usable(true));
        assert_eq!(st.lock().unwrap().connects, 1);

        // 8. 沒有重啟期限、may_start=false：只連已在執行的引擎。
        s.client.clear_failure();
        st.lock().unwrap().connected = false;
        st.lock().unwrap().connects = 0;
        assert!(s.client.usable(false));
        assert_eq!(st.lock().unwrap().connects, 1);
    }

    /// 舊 writer 拒絕時，上層要留著重播紀錄，下層只關自己的 pending；
    /// 新 session 接手後每個按鍵只能重播一次。
    #[test]
    fn handoff_rejection_keeps_the_replay_log_for_the_new_session() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        assert_eq!(s.log.len(), 3);
        st.lock().unwrap().reject_left = 1;
        let rejected = s.key("c");
        assert!(
            rejected.ok && rejected.composing(),
            "舊 writer 拒絕時保留畫面：{rejected:?}"
        );
        assert_eq!(s.log.len(), 3, "上層保留重播紀錄");
        assert!(s.client.restart_pending(), "記下重啟期限");
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.keys.clear();
            state.connects = 0;
        }
        let snap = s.key("l");
        assert!(snap.ok, "新引擎接上後要能送出：{snap:?}");
        assert_eq!(
            st.lock().unwrap().keys,
            vec!["s", "u", "3", "l"],
            "重播一次且不重複"
        );
    }

    /// 切換期間的計時器不推動重啟、不開新連線。組字中的按鍵遇到引擎已經
    /// 不在時，把組字 commit 給應用程式（與失焦同一語意）；計時器照樣不送 idle。
    #[test]
    fn idle_during_handoff_does_not_open_a_connection_and_commits_composition() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).ok, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = true;
            state.connects = 0;
        }
        let failed = s.key("c");
        assert!(
            failed.ok && failed.commit == "你",
            "引擎已經不在：組字 commit 出去，不保留畫面：{failed:?}"
        );
        assert!(!failed.composing(), "本地組字要清空");
        assert!(s.client.restart_pending());
        st.lock().unwrap().connects = 0;
        assert!(s.idle_start().is_none(), "重啟中計時器不送 idle");
        assert_eq!(st.lock().unwrap().connects, 0, "計時器不推動重啟");
    }

    /// 上一次失敗留下失敗狀態，但 transport 仍持有 handle：計時器要照常
    /// 再送一次，不能因為失敗狀態被永久卡住。
    #[test]
    fn idle_timer_retries_after_a_failure_while_the_handle_is_held() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").handled);
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = false;
            state.requests.clear();
        }
        let first = s.idle();
        assert!(first.ok && first.composing(), "失敗仍保留組字：{first:?}");
        assert!(s.client.last_failure().is_some(), "記下失敗");
        assert!(s.client.connected(), "idle 失敗不關線");

        st.lock().unwrap().idle_replace = Some("変換".to_string());
        let snap = s.idle();
        assert!(snap.ok, "下一個計時器要能重試：{snap:?}");
        assert!(s.client.last_failure().is_none(), "成功後清掉失敗");
        let idles = st
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|request| request["op"] == "host" && request["event"]["kind"] == "idle")
            .count();
        assert_eq!(idles, 2, "兩次計時器都要送出");
    }

    /// 等新引擎時 available() 先開一次連線，按鍵沿用同一條，不再開第二條。
    #[test]
    fn restart_pending_does_not_open_a_second_connection_for_a_key() {
        let (mut s, st) = toy_session();
        assert!(s.key("j").ok);
        s.client
            .set_restart_until_for_test(Instant::now() + Duration::from_secs(1));

        // 還持有可用連線：available 與按鍵都不能重開。
        {
            let mut state = st.lock().unwrap();
            state.connects = 0;
        }
        assert!(s.available());
        assert!(s.key("k").ok);
        assert_eq!(st.lock().unwrap().connects, 0, "已持有的連線不重開");

        // 連線收掉了、引擎已回來：available 先不開，按鍵只開一條。
        s.client
            .set_restart_until_for_test(Instant::now() + Duration::from_secs(1));
        {
            let mut state = st.lock().unwrap();
            state.connected = false;
            state.down = false;
            state.connects = 0;
            state.requests.clear();
        }
        assert!(s.client.last_failure().is_none());
        assert!(s.available(), "尚未失敗：留給按鍵路徑各試一次");
        assert_eq!(
            st.lock().unwrap().connects,
            0,
            "available 不在重啟期間先開連線"
        );
        assert!(s.key("l").ok);
        assert_eq!(st.lock().unwrap().connects, 1, "一次按鍵只開一條連線");
    }

    /// 按鍵逾時保留連線後，idle 計時器要能沿用同一條連線直接送出去。
    #[test]
    fn idle_timer_recovers_after_a_failed_key() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
            state.requests.clear();
            state.connects = 0;
        }
        let failed = s.key("c");
        assert!(failed.ok && failed.composing(), "先保留畫面：{failed:?}");
        // 版本 6：逾時不關線，連線與 session 都留著。
        assert!(s.client.connected(), "逾時後連線保留");
        assert!(s.client.last_failure().is_some());

        let snap = s.idle();
        assert!(snap.ok, "計時器要能送出去：{snap:?}");
        assert_eq!(st.lock().unwrap().connects, 0, "連線還在，不必重連");
        let ops: Vec<String> = st
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter_map(|request| request["op"].as_str().map(str::to_string))
            .collect();
        assert!(
            !ops.iter().any(|op| op == "hello"),
            "session 沒重開，不必重新握手：{ops:?}"
        );
        assert!(
            ops.iter().any(|op| op == "host"),
            "idle 是 host 事件，要真的送出：{ops:?}"
        );
    }

    #[test]
    fn a_hung_engine_is_not_a_restart() {
        let (mut s, st) = toy_session();
        assert!(s.key("a").handled);
        st.lock().unwrap().hang = true;
        let start = Instant::now();
        let kept = s.key("g");
        assert!(kept.ok && kept.composing(), "保留畫面上的組字：{kept:?}");
        assert_eq!(kept.text(), "a", "不得回空組字");
        assert!(
            start.elapsed() < RESTART_WAIT,
            "逾時不記成重啟：{:?}",
            start.elapsed()
        );
    }

    /// 按鍵在引擎忙碌時失敗，也不能用空 snapshot 讓宿主終止組字。
    ///
    /// 實機 log：`key=n` 逾時後回 `handled=false preedit=""`，宿主接著送
    /// `cancel`，畫面上的日文組字就被切斷送出。
    #[test]
    fn key_timeout_keeps_composition_for_the_host() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
        }
        let snap = s.key("c");
        assert!(snap.ok, "失敗仍要回可套用的畫面：{snap:?}");
        assert!(snap.handled, "組字中的按鍵要吃掉，不能放給宿主：{snap:?}");
        assert!(snap.composing(), "不得回空組字：{snap:?}");
        assert_eq!(snap.text(), "你", "要保留畫面上的組字");
        assert!(snap.commit.is_empty(), "不得重送提交");
    }

    /// R1：真實 `Ready` 沒有 info，重連後要補 health，不能把能力清成 false。
    #[test]
    fn reconnect_refreshes_capabilities_from_health() {
        let (mut s, st) = toy_session();
        {
            let mut state = st.lock().unwrap();
            state.ready_wire = true;
            state.info = json!({
                "japanese": "true",
                "convert_keys": "true",
                "clause_display": "true",
                "output_simplified_live": "true",
                "output_simplified": "true",
                "mode_memory": "shared",
            });
        }
        assert!(s.key("j").ok);
        assert!(s.japanese_cap);
        assert!(s.convert_keys_cap);
        assert!(s.clause_display_cap);
        assert_eq!(s.simplified(), Some(true));

        s.client.disconnect_for_test();
        assert!(s.key("i").ok);
        assert!(s.japanese_cap, "重連後 japanese 能力不能清掉");
        assert!(s.convert_keys_cap);
        assert!(s.clause_display_cap);
        assert_eq!(s.simplified(), Some(true));
        let healths = st
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|request| request["op"] == "health")
            .count();
        assert!(healths >= 2, "每次重連都要補一次 health：{healths}");
    }

    /// R8：align 收到空 snapshot 時保留這一鍵的畫面；下一鍵直接送出，
    /// 不再重試對齊而卡住輸入。
    #[test]
    fn align_empty_reply_keeps_preedit_then_next_key_is_sent() {
        let (mut s, st) = toy_session();
        assert!(s.key("a").ok);
        s.english_state = japanese_snapshot("今日はいい");
        s.log.clear();
        s.align_pending = true;
        s.client.disconnect_for_test();
        st.lock().unwrap().requests.clear();

        let kept = s.key("k");
        assert!(kept.ok && kept.composing(), "對齊失敗要保留畫面：{kept:?}");
        assert_eq!(kept.text(), "今日はいい");
        assert!(kept.commit.is_empty());

        let snap = s.key("k");
        assert!(snap.ok, "下一次按鍵要真的送出：{snap:?}");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert!(ops.contains(&"snapshot"), "先走 align：{ops:?}");
        assert!(
            ops.contains(&"key"),
            "對齊失敗後下一鍵要送出 key，不能卡在重試：{ops:?}"
        );
    }

    /// 版本 6：按鍵逾時不再斷線——連線、session 與重播紀錄都保留，下一鍵
    /// 直接送出，沒有 hello／重播。逾時只放棄等這一鍵。
    #[test]
    fn transport_timeout_keeps_connection_and_session() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        assert_eq!(s.log.len(), 3);
        let generation = s.client.generation();
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
        }
        let writes_before = crate::log::test_write_count();
        let failed = s.key("c");
        assert!(failed.ok, "失敗仍要回可套用的畫面：{failed:?}");
        assert!(
            crate::log::test_write_count() > writes_before,
            "逾時要被 zlog_always 記進 tsf.log"
        );
        assert!(failed.handled, "引擎忙時按鍵仍要吃掉，不能交給宿主");
        assert!(
            failed.commit.is_empty() && failed.text() == "你",
            "逾時不得提交，且要保留組字：{failed:?}"
        );
        assert!(s.client.connected(), "逾時後連線保留");
        assert_eq!(s.client.generation(), generation, "連線世代不變");
        assert_eq!(s.log.len(), 3, "逾時後重播紀錄保留");
        {
            let mut state = st.lock().unwrap();
            state.timeout = false;
            state.requests.clear();
        }
        let snap = s.key("c");
        assert!(
            snap.ok && !snap.reconnected,
            "下一鍵直接送出，不重連：{snap:?}"
        );
        assert_eq!(snap.text(), "你ㄏ", "同一個 session 繼續組字");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert_eq!(ops, vec!["key"], "只送按鍵，沒有 hello／重播：{ops:?}");
        let keys = st.lock().unwrap().keys.clone();
        assert_eq!(
            keys,
            vec![
                "s".to_string(),
                "u".to_string(),
                "3".to_string(),
                "c".to_string()
            ],
            "session 延續，逾時的鍵不重播：{keys:?}"
        );
    }

    /// 沒有組字時按鍵逾時：handled=false 放行給宿主，連線與 session 保留，
    /// 下一鍵直接可用。
    #[test]
    fn timed_out_key_passes_through_and_connection_survives() {
        let (mut s, st) = toy_session();
        // 先用一次 Enter 開 session（不組字），讓逾時發生在按鍵請求上。
        assert!(s.key("Enter").ok);
        let generation = s.client.generation();
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = true;
            state.requests.clear();
        }
        let snap = s.key("a");
        assert!(!snap.ok, "沒有組字時逾時就放行：{snap:?}");
        assert!(!snap.handled, "這一鍵交還宿主");
        assert!(s.client.connected(), "逾時後連線保留");
        assert_eq!(s.client.generation(), generation, "session 不變");
        {
            let mut state = st.lock().unwrap();
            state.timeout = false;
            state.requests.clear();
        }
        let next = s.key("b");
        assert!(next.ok, "下一鍵直接可用：{next:?}");
        assert!(!next.reconnected, "不必重連");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert_eq!(ops, vec!["key"], "下一鍵只送按鍵：{ops:?}");
    }

    /// 組字中斷線：把組字 commit 給應用程式一次並清空（與失焦同一語意）；
    /// 之後的按鍵從新 session 開始，不重播舊組字、也不再送 restore。
    #[test]
    fn disconnect_while_composing_commits_preedit_once() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        assert_eq!(s.english_state.text(), "你");
        // 對端關線：這一鍵沒有回應。
        {
            let mut state = st.lock().unwrap();
            state.fail_left = 1;
            state.timeout = false;
        }
        let failed = s.key("c");
        assert!(failed.ok, "失敗仍要回可套用的快照：{failed:?}");
        assert!(failed.handled, "斷線這一鍵要吃掉，不能交給宿主");
        assert_eq!(failed.commit, "你", "組字要 commit 一次");
        assert!(!failed.composing(), "本地組字要清空");
        assert!(s.log.is_empty(), "重播紀錄要清空");

        // 下一鍵：重連開新 session，從頭開始組字。
        {
            let mut state = st.lock().unwrap();
            state.requests.clear();
        }
        let snap = s.key("c");
        assert!(snap.ok, "下一鍵要能用：{snap:?}");
        assert!(snap.reconnected, "要重連開新 session");
        assert!(snap.commit.is_empty(), "不得 commit 第二次");
        assert_eq!(snap.text(), "ㄏ", "新 session 從頭開始，不重播舊組字");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert!(ops.contains(&"hello"), "下一鍵要開新 session：{ops:?}");
        assert!(!ops.contains(&"restore"), "restore op 已刪除：{ops:?}");
    }

    /// 傳輸失敗（引擎回無法解析的回應，引擎還活著）：一樣把組字 commit 一次
    /// 並清空；重連後新 session 從頭開始，不再重建畫面。
    #[test]
    fn corrupt_reply_commits_composition_instead_of_rebuilding() {
        let (mut s, st) = toy_session();
        for k in ["s", "u", "3"] {
            assert!(s.key(k).handled, "{k}");
        }
        {
            let mut state = st.lock().unwrap();
            state.corrupt_left = 1;
        }
        let writes_before = crate::log::test_write_count();
        let failed = s.key("c");
        assert!(
            crate::log::test_write_count() > writes_before,
            "傳輸失敗要被 zlog_always 記進 tsf.log"
        );
        assert!(failed.ok, "失敗仍要回可套用的快照：{failed:?}");
        assert!(failed.handled);
        assert_eq!(failed.commit, "你", "組字要 commit 一次");
        assert!(!failed.composing(), "本地組字要清空");
        assert!(s.log.is_empty(), "傳輸失敗後不得保留重播按鍵");

        {
            let mut state = st.lock().unwrap();
            state.requests.clear();
        }
        let snap = s.key("c");
        assert!(snap.ok && snap.reconnected, "{snap:?}");
        assert!(snap.commit.is_empty(), "不得 commit 第二次");
        assert_eq!(snap.text(), "ㄏ", "新 session 從頭開始");
        let requests = st.lock().unwrap().requests.clone();
        let ops: Vec<&str> = requests
            .iter()
            .filter_map(|request| request["op"].as_str())
            .collect();
        assert!(!ops.contains(&"restore"), "restore op 已刪除：{ops:?}");
    }

    #[test]
    fn unrelated_rejections_do_not_wait_for_handoff() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info = json!({"error": "協定版本不符"});
        let start = std::time::Instant::now();
        assert!(!s.key("Enter").ok);
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(st.lock().unwrap().keys.len(), 0);
    }

    /// 重連後由新的 health 決定能力；按鍵路由設定（Shift、全形空白）已由
    /// 引擎持有，外殼不再快取第二份。
    #[test]
    fn handoff_refresh_replaces_capabilities() {
        let (mut s, st) = toy_session();
        st.lock().unwrap().info =
            json!({"output_simplified_live": "true", "output_simplified": "false"});
        assert!(s.refresh_simplified(), "先學到目前的能力");
        assert_eq!(s.simplified(), Some(false));
        for enabled in [true, false] {
            {
                let mut state = st.lock().unwrap();
                state.connected = false;
                state.down = true;
            }
            {
                let mut state = st.lock().unwrap();
                state.down = false;
                state.info = json!({
                    "output_simplified_live": "true",
                    "output_simplified": enabled.to_string(),
                });
            }
            s.client
                .set_restart_until_for_test(Instant::now() + Duration::from_millis(20));
            assert!(s.refresh_simplified(), "重連後由焦點／換欄位刷新能力");
            assert_eq!(s.simplified(), Some(enabled), "first refresh after handoff");
        }
    }
}
