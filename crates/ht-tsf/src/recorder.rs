//! debug build 的 TSF 錄製器：把 adapter 送出／收到的 `HostEvent`／`HostFrame`
//! 與系統側觀察寫成 `ht-replay` 能讀的 trace JSONL。
//!
//! **只在 debug build 編譯**（`lib.rs` 以 `cfg(all(any(windows, test),
//! debug_assertions))` 宣告；release DLL 不含這個模組，service 的 hook 也一起
//! 消失）而且 opt-in：環境變數 `HT_TSF_TRACE_PATH=<file>` 沒設定時完全不開檔。
//! 與 engine 的 `HT_TRACE_PATH` 刻意分開，避免兩邊寫同一個檔。
//!
//! 檔案形狀就是 `ht-replay` 的 trace JSONL（見 `crates/ht-replay/src/trace.rs`
//! 與 `docs/port/recording.md`）：第一行 header，之後每則 `HostEvent` 一行
//! `kind: "event"`（`event`＋`frame` 可直接被 `ht-replay trace` 重播）。系統側
//! 的額外觀察放在兩個可選位置：
//!
//! - 事件行上的 `system` 物件：產生這一則事件的系統側觀察（原始按鍵的
//!   vk／scan／text／modifiers／caps／repeat／keypad／time、焦點欄位類別、
//!   候選點選、hotkey 等）。由 [`set_event_context`] 附上下一次
//!   [`record_host_event`]。
//! - 獨立的 `kind: "system"` 行：沒有對應事件的觀察（被擋下的按鍵、adapter
//!   動作摘要、CUAS／IMM32 狀態等）。由 [`note_system`] 寫入。
//!
//! # 隱私
//!
//! `FieldClass::Blocked`（密碼欄）與安全模式的按鍵**不得**寫出任何按鍵內容：
//! [`key_context`] 對 `Blocked` 只回固定的 `blocked key withheld` 摘要（不含
//! vk、scan、文字）。Normal／Private 欄位會原樣寫入按鍵與文字，trace 檔等於
//! 輸入紀錄，請收好（檔案建立後會把 ACL／權限收緊為只有目前使用者）。
//!
//! # 寫入失敗
//!
//! 開檔或寫檔失敗只記一次 log 並停掉錄製，不影響輸入路徑（panic 也不行：
//! 呼叫端都是在 COM 回呼裡）。
//!
//! # 執行緒／生命週期
//!
//! 錄製器是 thread-local：一個 TIP 的 UI 執行緒一份，第一次錄製時才依
//! `HT_TSF_TRACE_PATH` 開檔（`File::create`，覆寫同名舊檔）並寫 header。同一
//! 執行緒重新 Activate／引擎重連會接續同一個檔；重播對不上時改開新檔路徑。
//! 每一行寫完立刻 flush。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ht_proto::host::{FieldClass, FocusObs, HostEvent, HostFrame, HostKey, KeySource};
use serde_json::{json, Value};

/// TSF 錄製開關的環境變數（與 engine 的 `HT_TRACE_PATH` 分開）。
pub(crate) const TRACE_ENV: &str = "HT_TSF_TRACE_PATH";

/// trace 的 `format` 值（與 `ht-replay` 的 `TRACE_FORMAT` 相同）。
const TRACE_FORMAT: &str = "hachitype-replay-trace";

/// trace 格式版本。
const TRACE_VERSION: u32 = 1;

/// header 的補充說明。
const NOTES: [&str; 2] = [
    "Blocked／安全模式欄位的按鍵內容不會寫入；Normal／Private 欄位的按鍵與文字會原樣寫入，檔案可能含使用者輸入",
    "事件行上的 system 欄位與 kind=system 行是系統側旁註，ht-replay trace 重播時忽略",
];

/// `recorded_by` 字串。
pub(crate) fn recorded_by() -> String {
    format!(
        "ht-tsf debug recorder v1 (ht-tsf {})",
        env!("CARGO_PKG_VERSION")
    )
}

/// 一次錄製的寫入器。
struct Writer {
    path: PathBuf,
    file: Option<BufWriter<File>>,
    started: Instant,
    /// 寫失敗過就停錄。
    failed: bool,
    /// 要附在下一則 `HostEvent` 行上的系統側上下文。
    pending: Option<Value>,
}

impl Writer {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            started: Instant::now(),
            failed: false,
            pending: None,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// 追加一行；失敗時記一次並停錄（不 panic、不影響呼叫端）。
    fn append(&mut self, line: &Value) {
        if let Err(err) = self.try_append(line) {
            crate::log::log(&format!(
                "HT_TSF_TRACE_PATH 錄製失敗，停止錄製 {}：{err}",
                self.path.display()
            ));
            self.failed = true;
            self.file = None;
        }
    }

    fn try_append(&mut self, line: &Value) -> std::io::Result<()> {
        if self.file.is_none() {
            let file = File::create(&self.path)?;
            // trace 可能含輸入文字：收緊成只有目前使用者可讀寫。
            crate::log::restrict_private_file(&self.path);
            let mut writer = BufWriter::new(file);
            let header = json!({
                "kind": "header",
                "format": TRACE_FORMAT,
                "format_version": TRACE_VERSION,
                "name": file_stem(&self.path),
                "description": "ht-tsf debug recorder：HostEvent／HostFrame 與系統側旁註",
                "recorded_by": recorded_by(),
                "settings": {},
                "notes": NOTES,
            });
            write_line(&mut writer, &header)?;
            self.file = Some(writer);
        }
        let writer = self.file.as_mut().expect("上面剛開好檔");
        write_line(writer, line)?;
        writer.flush()
    }
}

fn write_line(writer: &mut BufWriter<File>, line: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(line).map_err(std::io::Error::other)?;
    writer.write_all(text.as_bytes())?;
    writer.write_all(b"\n")
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

thread_local! {
    /// `None`＝尚未初始化（第一次錄製時才讀環境變數）；
    /// `Some(None)`＝停用（環境變數未設定／空字串）；`Some(Some(w))`＝錄製中。
    static RECORDER: std::cell::RefCell<Option<Option<Writer>>> =
        const { std::cell::RefCell::new(None) };
}

/// 對目前執行緒的寫入器做事；未啟用或已失敗時不做任何事。
fn with_writer(f: impl FnOnce(&mut Writer)) {
    RECORDER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(open_from_env());
        }
        if let Some(Some(writer)) = slot.as_mut() {
            if !writer.failed {
                f(writer);
            }
        }
    });
}

/// 依 `HT_TSF_TRACE_PATH` 決定要不要錄；未設定或空字串就是停用。
fn open_from_env() -> Option<Writer> {
    let path = std::env::var_os(TRACE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())?;
    Some(Writer::new(path))
}

/// 測試用：直接設定目前執行緒的錄製器（不讀環境變數）。
#[cfg(test)]
pub(crate) fn reset_for_test(path: Option<PathBuf>) {
    RECORDER.with(|cell| {
        *cell.borrow_mut() = Some(path.map(Writer::new));
    });
}

/// 測試用：目前在這個執行緒錄到的檔是否已失敗停錄。
#[cfg(test)]
pub(crate) fn failed_for_test() -> bool {
    RECORDER.with(|cell| {
        matches!(
            cell.borrow().as_ref(),
            Some(Some(Writer { failed: true, .. }))
        )
    })
}

/// 附上產生下一則 `HostEvent` 的系統側上下文（原始按鍵、欄位類別、hotkey…）。
pub(crate) fn set_event_context(value: Value) {
    with_writer(|writer| {
        writer.pending = Some(value);
    });
}

/// 寫一則沒有對應 `HostEvent` 的系統側旁註（`kind: "system"` 行）。
pub(crate) fn note_system(value: Value) {
    with_writer(|writer| {
        let time_ms = writer.elapsed_ms();
        let line = json!({
            "kind": "system",
            "system": value,
            "time_ms": time_ms,
        });
        writer.append(&line);
    });
}

/// 記一則 adapter→engine 的 `HostEvent` 與收到的 `HostFrame`。
///
/// `frame` 是 `None` 表示引擎當下沒有可用回應（fail-open）；`unavailable` 時
/// 加一行 `note` 說明，重播時該事件仍然會送出去（只是不比 frame）。
pub(crate) fn record_host_event(event: &HostEvent, frame: Option<&HostFrame>, unavailable: bool) {
    with_writer(|writer| {
        let time_ms = writer.elapsed_ms();
        let mut line = json!({
            "kind": "event",
            "event": event,
            "time_ms": time_ms,
        });
        if let Some(frame) = frame {
            line["frame"] = json!(frame);
        }
        if unavailable {
            line["note"] = json!("engine unavailable: no HostFrame");
        }
        if let Some(system) = writer.pending.take() {
            line["system"] = system;
        }
        writer.append(&line);
    });
}

/// 系統側的原始按鍵觀察（對應 Windows 的 `WPARAM`／`LPARAM`）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawKey {
    /// 哪個 TSF 回呼（`OnTestKeyDown`／`OnKeyDown`／`OnKeyUp`…）。
    pub callback: &'static str,
    /// 虛擬鍵碼（`wparam`）。
    pub vk: u32,
    /// 掃描碼（`lparam` 的高字組低 8 位元）。
    pub scan: u32,
    /// 轉換後的協定按鍵（與送給 engine 的是同一份）。
    pub key: HostKey,
}

/// 從 `lparam` 取出掃描碼（與 Windows 的 `(lparam >> 16) & 0xff` 相同）。
pub(crate) fn scan_code(lparam: isize) -> u32 {
    ((lparam as usize >> 16) & 0xff) as u32
}

/// 產生按鍵的系統側上下文。
///
/// **紅線**：`FieldClass::Blocked`（密碼欄／安全模式）一律只回
/// `{"kind":"blocked_key","note":"blocked key withheld"}`，不含 vk／scan／text。
/// Normal／Private 才寫原始按鍵觀察；`text` 就是那一鍵產生的字元（可能含
/// 使用者輸入，文件有警告）。
pub(crate) fn key_context(field: FieldClass, raw: Option<RawKey>) -> Value {
    match (field, raw) {
        (FieldClass::Blocked, _) => json!({
            "kind": "blocked_key",
            "note": "blocked key withheld",
        }),
        (_, None) => json!({
            "kind": "key",
            "note": "key details withheld",
        }),
        (field, Some(raw)) => {
            let key = raw.key;
            json!({
                "kind": "raw_key",
                "callback": raw.callback,
                "vk": raw.vk,
                "scan": raw.scan,
                "text": key.text.map(|ch| ch.to_string()),
                "named": key.named,
                "modifiers": key.modifiers,
                "caps": key.caps,
                "repeat": key.repeat,
                "keypad": matches!(key.source, KeySource::Keypad),
                "time_ms": key.time_ms,
                "field": field,
            })
        }
    }
}

/// 被擋下的欄位（`FieldClass::Blocked`／安全模式）只能記這段摘要：
/// 不含 vk、scan 或按鍵文字。`callback` 是看到這個按鍵的 TSF 回呼名。
pub(crate) fn blocked_key_context(callback: &'static str) -> Value {
    json!({
        "kind": "blocked_key",
        "callback": callback,
        "note": "blocked key withheld",
    })
}

/// 焦點／欄位類別的系統側上下文（不含任何文字）。
pub(crate) fn focus_context(obs: FocusObs) -> Value {
    json!({
        "kind": "focus",
        "field": obs.field,
        "secure": obs.secure,
        "focused": obs.focused,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_proto::host::{HostAction, HostKey};
    use ht_proto::Response;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ht-tsf-recorder-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("時間")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("建暫存目錄");
        dir
    }

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("讀不到 {}：{err}", path.display()))
            .lines()
            .map(|line| serde_json::from_str(line).expect("每行都是 JSON"))
            .collect()
    }

    fn sample_frame(revision: u32) -> HostFrame {
        HostFrame {
            route: "key".to_string(),
            action: HostAction::Consume,
            committed: String::new(),
            state: Response::state(ht_proto::Snapshot::from_preedit("ㄐ")),
            revision,
            english: false,
            commit_first: false,
        }
    }

    #[test]
    fn host_events_and_system_context_land_in_replay_jsonl() {
        let dir = temp_dir("events");
        let path = dir.join("tsf.jsonl");
        reset_for_test(Some(path.clone()));

        let key = HostKey::char('j').with_caps().at(42);
        let raw = RawKey {
            callback: "OnKeyDown",
            vk: 74,
            scan: 36,
            key,
        };
        set_event_context(key_context(FieldClass::Normal, Some(raw)));
        record_host_event(&HostEvent::Key(key), Some(&sample_frame(1)), false);
        note_system(json!({"kind": "blocked_key", "note": "blocked key withheld"}));
        record_host_event(&HostEvent::Toggle, None, true);

        let lines = lines(&path);
        assert_eq!(lines.len(), 4, "header + 2 事件 + 1 系統旁註");
        assert_eq!(lines[0]["kind"], "header");
        assert_eq!(lines[0]["format"], "hachitype-replay-trace");
        assert_eq!(lines[0]["format_version"], 1);
        assert_eq!(lines[0]["name"], "tsf");
        assert!(lines[0]["recorded_by"]
            .as_str()
            .expect("recorded_by")
            .contains("ht-tsf debug recorder v1"));
        assert_eq!(lines[1]["kind"], "event");
        assert_eq!(lines[1]["event"]["kind"], "key");
        assert_eq!(lines[1]["event"]["text"], "j");
        assert_eq!(lines[1]["frame"]["route"], "key");
        assert_eq!(lines[1]["frame"]["revision"], 1);
        assert_eq!(lines[1]["system"]["kind"], "raw_key");
        assert_eq!(lines[1]["system"]["vk"], 74);
        assert_eq!(lines[1]["system"]["scan"], 36);
        assert_eq!(lines[1]["system"]["caps"], true);
        assert_eq!(lines[1]["system"]["time_ms"], 42);
        assert_eq!(lines[1]["system"]["callback"], "OnKeyDown");
        assert_eq!(lines[2]["kind"], "system");
        assert_eq!(lines[2]["system"]["note"], "blocked key withheld");
        assert_eq!(lines[3]["kind"], "event");
        assert_eq!(lines[3]["event"]["kind"], "toggle");
        assert!(lines[3].get("frame").is_none(), "沒 frame 時不寫 frame");
        assert!(lines[3]["note"]
            .as_str()
            .expect("note")
            .contains("engine unavailable"));

        reset_for_test(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocked_fields_never_serialize_key_content() {
        let secret = 'X';
        let raw = RawKey {
            callback: "OnKeyDown",
            vk: 88,
            scan: 45,
            key: HostKey::char(secret).with_modifiers(ht_proto::Modifiers::SHIFT),
        };
        // 就算呼叫端不小心把 raw 一起傳進來，Blocked 也只留固定摘要。
        let value = key_context(FieldClass::Blocked, Some(raw));
        let text = value.to_string();
        assert!(text.contains("blocked key withheld"), "{text}");
        assert!(!text.contains('X'), "blocked 欄位不得含按鍵文字：{text}");
        assert!(!text.contains("88"), "blocked 欄位不得含鍵碼：{text}");
        assert!(!text.contains("vk"), "{text}");
        assert_eq!(value["kind"], "blocked_key");
        assert!(value.get("text").is_none());

        // 沒有 raw 時也不含按鍵內容。
        let withheld = key_context(FieldClass::Private, None);
        assert_eq!(withheld["note"], "key details withheld");
        assert!(withheld.get("text").is_none());

        // service 擋下按鍵時用的摘要：只有回呼名與固定文字，沒有 vk／文字。
        let blocked = blocked_key_context("OnKeyDown");
        let blocked_text = blocked.to_string();
        assert_eq!(blocked["kind"], "blocked_key");
        assert_eq!(blocked["callback"], "OnKeyDown");
        assert!(
            blocked_text.contains("blocked key withheld"),
            "{blocked_text}"
        );
        assert!(!blocked_text.contains("vk"), "{blocked_text}");
        assert!(!blocked_text.contains("text"), "{blocked_text}");

        // Normal／Private 才寫原始按鍵觀察。
        let shown = key_context(
            FieldClass::Private,
            Some(RawKey {
                callback: "OnKeyDown",
                vk: 88,
                scan: 45,
                key: HostKey::char('X'),
            }),
        );
        assert_eq!(shown["kind"], "raw_key");
        assert_eq!(shown["text"], "X");
        assert_eq!(shown["field"], "private");
    }

    #[test]
    fn scan_code_matches_the_windows_lparam_shift() {
        // lparam = (scan << 16) | ...
        assert_eq!(scan_code(0x0036_0001), 0x36);
        assert_eq!(scan_code(0x0001), 0);
    }

    #[test]
    fn write_failure_stops_recording_and_does_not_panic() {
        let dir = temp_dir("failure");
        let path = dir.join("missing").join("tsf.jsonl");
        reset_for_test(Some(path));
        note_system(json!({"kind": "blocked_key", "note": "blocked key withheld"}));
        assert!(failed_for_test(), "開檔失敗後要標記停錄");
        // 後續呼叫不再 panic、也不再嘗試。
        record_host_event(&HostEvent::Toggle, None, true);
        assert!(failed_for_test());
        reset_for_test(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_recorder_does_not_create_anything() {
        let dir = temp_dir("disabled");
        reset_for_test(None);
        set_event_context(json!({"kind": "raw_key"}));
        note_system(json!({"kind": "focus"}));
        record_host_event(&HostEvent::Toggle, None, false);
        assert!(!failed_for_test());
        let entries: Vec<_> = std::fs::read_dir(&dir).expect("讀目錄").collect();
        assert!(entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn focus_context_carries_no_text() {
        let obs = FocusObs {
            field: FieldClass::Blocked,
            secure: true,
            focused: true,
        };
        let value = focus_context(obs);
        assert_eq!(value["kind"], "focus");
        assert_eq!(value["field"], "blocked");
        assert_eq!(value["secure"], true);
        assert_eq!(value["focused"], true);
        assert!(!value.to_string().contains("Note"), "只有欄位類別");
    }
}
