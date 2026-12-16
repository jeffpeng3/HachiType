//! debug build 的 engine 錄製器：把 engine 實際收到的 `Request::Host { event }`
//! 與回傳的 `Response::Host { frame }` 寫成 `ht-replay` 能讀的 trace JSONL。
//!
//! **只在 debug build 編譯**（`#[cfg(debug_assertions)]`；release 建置不含這個
//! 模組，也沒有 hook）而且 opt-in：環境變數 `HT_TRACE_PATH=<file>` 沒設定時
//! 完全不開檔、不做任何事。
//!
//! # 檔案配置（一個 session 一個檔）
//!
//! 行程內每個 session（`Registry::next_session` 的 id，跨連線單調遞增）各有
//! 自己的 trace 檔；同一個 session 的事件依 `Engine::handle` 的處理順序寫入，
//! 順序必然與引擎收到的一致（每個 session 只屬於一條連線 worker thread）：
//!
//! - session id 1（通常只有一條連線的標準情況）：就是 `HT_TRACE_PATH` 本身。
//! - session id N ≥ 2：`<stem>-s<N><ext>`，例如 `trace.jsonl` → `trace-s2.jsonl`。
//!
//! 多連線（socket／named pipe 模式每個 TPC 一條連線）或同一條連線 `Close` 後
//! 重新 `Hello` 都會拿到新的 session id，因此各自一個檔，不會把不同 session 的
//! 事件交錯在同一個檔裡（交錯的事件流重播不回來）。
//!
//! 檔名以「第一次錄到這個 session 的 Host 事件」當下建立（`File::create`，
//! 覆寫同名舊檔）並先寫 header 行；沒有任何 Host 事件就不會產生檔案（空 trace
//! 不是合法的 `ht-replay` trace）。每一行寫完立刻 flush，行程中途結束也讀得回
//! 已寫出的部分。
//!
//! # 寫入失敗
//!
//! 開檔或寫檔失敗只 `log::warn!` 一次並停掉那個 session 的錄製，不會回傳錯誤、
//! 不影響輸入路徑。
//!
//! # 隱私
//!
//! engine 端不會收到密碼欄（`FieldClass::Blocked`）的按鍵；但 Normal／Private
//! 欄位的 `Key` 事件含使用者打的字元／文字，`frame` 也含 preedit 與候選。
//! trace 檔等於輸入紀錄，不要隨便分享。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ht_proto::{HostEvent, HostFrame, PROTOCOL_VERSION};

/// 錄製開關的環境變數。未設定（或空字串）＝不錄。
pub(crate) const TRACE_ENV: &str = "HT_TRACE_PATH";

/// trace 的 `format` 值。與 `ht-replay` 的 `TRACE_FORMAT` 相同；這裡不依賴
/// `ht-replay`（它是 dev crate，方向是它依賴 `ht-engine`，反過來會循環）。
const TRACE_FORMAT: &str = "hachitype-replay-trace";

/// trace 格式版本（`format_version`）。
const TRACE_VERSION: u32 = 1;

/// header 的補充說明。
const NOTES: [&str; 2] = [
    "engine 錄製的是 Request::Host{event} 與回應的 HostFrame；Hello／舊 Request op（Key／Literal／Idle／Toggle 等）不在 trace 裡",
    "Normal／Private 欄位的按鍵與候選文字會原樣寫入；檔案可能含使用者輸入，勿隨意分享",
];

/// header 裡可用的引擎設定（`FixtureSettings` 的形狀；省略的欄位是預設）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct HeaderSettings {
    /// 日文神經轉換；`None` 是沒有設定來源（不寫進 header）。
    pub neural: Option<bool>,
    /// 個人化學習。
    pub learning: bool,
}

impl HeaderSettings {
    /// 轉成 `FixtureSettings` 看得懂的 JSON（省略預設值）。
    fn to_json(self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        if let Some(neural) = self.neural {
            map.insert("neural".to_string(), serde_json::Value::Bool(neural));
        }
        if self.learning {
            map.insert("learning".to_string(), serde_json::Value::Bool(true));
        }
        serde_json::Value::Object(map)
    }
}

/// `recorded_by` 字串：錄製端版本與協定版本。
pub(crate) fn recorded_by() -> String {
    format!(
        "ht-engine debug recorder v1 (ht-engine {}, protocol {PROTOCOL_VERSION})",
        env!("CARGO_PKG_VERSION")
    )
}

/// session id → trace 檔路徑。
///
/// 第一個 session（1）用指定的路徑本身；之後的插 `-s<N>` 在副檔名前面。
pub(crate) fn session_path(base: &Path, session: u64) -> PathBuf {
    if session <= 1 {
        return base.to_path_buf();
    }
    let stem = base
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "trace".to_string());
    let name = match base.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}-s{session}.{ext}"),
        _ => format!("{stem}-s{session}"),
    };
    base.with_file_name(name)
}

/// 一個 session 的 trace 檔。
struct SessionTrace {
    path: PathBuf,
    file: Option<BufWriter<File>>,
    /// 寫失敗過就停錄（記一次錯誤）。
    failed: bool,
}

impl SessionTrace {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            failed: false,
        }
    }

    /// 開檔（第一次）並寫 header，再寫一則事件。錯誤回傳給呼叫端記一次。
    fn append(
        &mut self,
        event: &HostEvent,
        frame: &HostFrame,
        time_ms: u64,
        settings: HeaderSettings,
    ) -> std::io::Result<()> {
        if self.file.is_none() {
            let file = File::create(&self.path)?;
            let mut writer = BufWriter::new(file);
            let name = self
                .path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let header = serde_json::json!({
                "kind": "header",
                "format": TRACE_FORMAT,
                "format_version": TRACE_VERSION,
                "name": name,
                "description": "ht-engine debug recorder：Request::Host 的 HostEvent 與 HostFrame",
                "recorded_by": recorded_by(),
                "settings": settings.to_json(),
                "notes": NOTES,
            });
            writer.write_all(serde_json::to_string(&header)?.as_bytes())?;
            writer.write_all(b"\n")?;
            self.file = Some(writer);
        }
        let line = serde_json::json!({
            "kind": "event",
            "event": event,
            "frame": frame,
            "time_ms": time_ms,
        });
        let writer = self.file.as_mut().expect("上面剛開好檔");
        writer.write_all(serde_json::to_string(&line)?.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()
    }
}

/// 一個 engine（一條連線的 Engine 視圖）持有的錄製器。
pub(crate) struct EngineRecorder {
    /// `None` 表示未啟用（`HT_TRACE_PATH` 未設定）；所有方法都直接返回。
    path: Option<PathBuf>,
    started: Instant,
    sessions: HashMap<u64, SessionTrace>,
}

impl EngineRecorder {
    /// 依環境變數建錄製器；沒設定（或空字串）就是關閉。
    pub(crate) fn new() -> Self {
        let path = std::env::var_os(TRACE_ENV)
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty());
        Self::with_path(path)
    }

    /// 用明確的路徑建錄製器（測試用）。
    pub(crate) fn with_path(path: Option<PathBuf>) -> Self {
        Self {
            path,
            started: Instant::now(),
            sessions: HashMap::new(),
        }
    }

    /// 是否啟用錄製（未設定 `HT_TRACE_PATH` 時 false；呼叫端據此跳過所有工作）。
    pub(crate) fn enabled(&self) -> bool {
        self.path.is_some()
    }

    /// 記一則 `Request::Host { event }`／`Response::Host { frame }`。
    ///
    /// 第 N 個被錄到的 session 用 [`session_path`] 決定檔名。寫入失敗時記一次
    /// warning 並停掉該 session 的錄製；呼叫端永遠不會拿到錯誤。
    pub(crate) fn record_host(
        &mut self,
        session: u64,
        event: HostEvent,
        frame: &HostFrame,
        settings: HeaderSettings,
    ) {
        let Some(base) = self.path.clone() else {
            return;
        };
        let trace = self
            .sessions
            .entry(session)
            .or_insert_with(|| SessionTrace::new(session_path(&base, session)));
        if trace.failed {
            return;
        }
        let time_ms = self.started.elapsed().as_millis() as u64;
        if let Err(err) = trace.append(&event, frame, time_ms, settings) {
            log::warn!(
                "HT_TRACE_PATH 錄製失敗，停止錄製 {}：{err}",
                trace.path.display()
            );
            trace.failed = true;
            trace.file = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ht_proto::host::{HostAction, HostFrame};
    use ht_proto::Response;

    fn frame(revision: u32) -> HostFrame {
        HostFrame {
            route: "key".to_string(),
            action: HostAction::Consume,
            committed: String::new(),
            state: Response::state(ht_core::Snapshot::from_preedit("ㄐ")),
            revision,
            english: false,
            commit_first: false,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ht-engine-recorder-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("時間")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("建暫存目錄");
        dir
    }

    fn lines(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("讀不到 {}：{err}", path.display()))
            .lines()
            .map(|line| serde_json::from_str(line).expect("每行都是 JSON"))
            .collect()
    }

    #[test]
    fn session_paths_keep_the_first_session_on_the_base_path() {
        let base = Path::new("/tmp/x/trace.jsonl");
        assert_eq!(session_path(base, 0), base);
        assert_eq!(session_path(base, 1), base);
        assert_eq!(session_path(base, 2), Path::new("/tmp/x/trace-s2.jsonl"));
        assert_eq!(
            session_path(Path::new("/tmp/x/trace"), 3),
            Path::new("/tmp/x/trace-s3")
        );
    }

    #[test]
    fn disabled_recorder_creates_no_file() {
        let dir = temp_dir("disabled");
        let mut recorder = EngineRecorder::with_path(None);
        assert!(!recorder.enabled());
        recorder.record_host(
            1,
            HostEvent::Key(ht_proto::HostKey::char('j')),
            &frame(1),
            HeaderSettings::default(),
        );
        assert!(recorder.sessions.is_empty(), "關閉時不該記任何 session");
        let entries: Vec<_> = std::fs::read_dir(&dir).expect("讀目錄").collect();
        assert!(entries.is_empty(), "目錄不該有檔案");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_and_events_are_written_as_replay_jsonl() {
        let dir = temp_dir("lines");
        let path = dir.join("trace.jsonl");
        let mut recorder = EngineRecorder::with_path(Some(path.clone()));
        let settings = HeaderSettings {
            neural: Some(false),
            learning: true,
        };
        recorder.record_host(
            1,
            HostEvent::Key(ht_proto::HostKey::char('j')),
            &frame(1),
            settings,
        );
        recorder.record_host(1, HostEvent::Toggle, &frame(2), settings);
        let lines = lines(&path);
        assert_eq!(lines.len(), 3, "header + 2 事件");
        assert_eq!(lines[0]["kind"], "header");
        assert_eq!(lines[0]["format"], "hachitype-replay-trace");
        assert_eq!(lines[0]["format_version"], 1);
        assert_eq!(lines[0]["name"], "trace");
        assert!(lines[0]["recorded_by"]
            .as_str()
            .expect("recorded_by")
            .contains("ht-engine debug recorder v1"));
        assert_eq!(lines[0]["settings"]["neural"], false);
        assert_eq!(lines[0]["settings"]["learning"], true);
        assert_eq!(lines[1]["kind"], "event");
        assert_eq!(lines[1]["event"]["kind"], "key");
        assert_eq!(lines[1]["event"]["text"], "j");
        assert_eq!(lines[1]["frame"]["route"], "key");
        assert_eq!(lines[1]["frame"]["revision"], 1);
        assert!(lines[1]["time_ms"].is_u64());
        assert_eq!(lines[2]["event"]["kind"], "toggle");
        assert_eq!(lines[2]["frame"]["revision"], 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_session_gets_its_own_file_and_first_session_appends() {
        let dir = temp_dir("sessions");
        let path = dir.join("trace.jsonl");
        let mut recorder = EngineRecorder::with_path(Some(path.clone()));
        recorder.record_host(1, HostEvent::Toggle, &frame(1), HeaderSettings::default());
        recorder.record_host(1, HostEvent::Toggle, &frame(2), HeaderSettings::default());
        recorder.record_host(2, HostEvent::Toggle, &frame(1), HeaderSettings::default());
        let first = lines(&path);
        assert_eq!(first.len(), 3, "session 1：header + 2 事件");
        assert_eq!(first[2]["frame"]["revision"], 2);
        let second = lines(&dir.join("trace-s2.jsonl"));
        assert_eq!(second.len(), 2, "session 2：自己的 header + 1 事件");
        assert_eq!(second[0]["kind"], "header");
        assert_eq!(second[1]["frame"]["revision"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_failure_stops_recording_without_panicking() {
        let dir = temp_dir("failure");
        // 父目錄不存在：開檔一定失敗。
        let path = dir.join("missing").join("trace.jsonl");
        let mut recorder = EngineRecorder::with_path(Some(path));
        recorder.record_host(1, HostEvent::Toggle, &frame(1), HeaderSettings::default());
        assert!(recorder.sessions[&1].failed, "失敗後標記停錄");
        assert!(recorder.sessions[&1].file.is_none());
        // 第二次呼叫直接返回，不再嘗試。
        recorder.record_host(1, HostEvent::Toggle, &frame(2), HeaderSettings::default());
        assert!(recorder.sessions[&1].failed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_value_parsing_matches_the_documented_contract() {
        // 空字串視同未設定（`EngineRecorder::new` 的合約）；這裡直接驗 filter 的形狀。
        let empty: Option<PathBuf> = Some(PathBuf::from("")).filter(|p| !p.as_os_str().is_empty());
        assert!(empty.is_none());
        let set: Option<PathBuf> =
            Some(PathBuf::from("/tmp/t.jsonl")).filter(|p| !p.as_os_str().is_empty());
        assert_eq!(set.as_deref(), Some(Path::new("/tmp/t.jsonl")));
    }
}
