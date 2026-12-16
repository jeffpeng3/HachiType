//! debug build 的 engine 錄製器（`HT_TRACE_PATH`）：透過真正的 `Engine::handle`
//! 走 `Request::Host`／`Response::Host`，驗檔案的 header／事件／frame、env
//! 關閉時不寫檔、寫入失敗不影響輸入、以及第二個 session 另開一個檔。
//!
//! 這一支不需要真資料（`Engine::new()` 用預設空 session）：啟動快、與資料
//! 更新無關。真資料的 `ht-replay trace` 重播一致性在
//! `crates/ht-replay/tests/trace_recorder.rs`。
//!
//! `HT_TRACE_PATH` 是行程環境變數，同一個 test binary 的測試要序列化（gate
//! 用 nextest 是 process-per-test，但 `cargo test` 是同一行程多執行緒）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ht_engine::Engine;
use ht_proto::host::{FocusObs, HostEvent, HostKey, NamedKey, ShiftSide};
use ht_proto::{Request, Response, PROTOCOL_VERSION};

/// 序列化會改 env 的測試。
fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ht-engine-recorder-test-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("時間")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("建暫存目錄");
    dir
}

fn hello(engine: &mut Engine) {
    let response = engine.handle(Request::Hello {
        protocol: PROTOCOL_VERSION,
        client: "recorder-test".into(),
    });
    assert!(
        matches!(response, Response::Ready { .. }),
        "握手要成功：{response:?}"
    );
}

fn lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("讀不到 {}：{err}", path.display()))
        .lines()
        .map(|line| serde_json::from_str(line).expect("每行都是 JSON"))
        .collect()
}

/// 一組代表性 host 事件（涵蓋 Probe／Key／KeyUp／Focus／Select／Idle／Toggle／
/// Composition*）。回傳引擎實際回的 frame 與送出的 event（依序）。
fn sample_events() -> Vec<HostEvent> {
    vec![
        HostEvent::Focus(FocusObs {
            field: ht_proto::FieldClass::Normal,
            secure: false,
            focused: true,
        }),
        HostEvent::Probe(HostKey::char('j')),
        HostEvent::Key(HostKey::char('j')),
        HostEvent::Key(HostKey::named(NamedKey::Shift(ShiftSide::Left))),
        HostEvent::KeyUp(HostKey::named(NamedKey::Shift(ShiftSide::Left))),
        HostEvent::Idle,
        HostEvent::Toggle,
        HostEvent::Select { revision: 0, id: 0 },
        HostEvent::CompositionChanged,
        HostEvent::CompositionTerminated,
    ]
}

#[test]
fn engine_records_host_events_and_frames_as_replay_jsonl() {
    let _guard = env_lock();
    let dir = temp_dir("record");
    let path = dir.join("trace.jsonl");
    std::env::set_var("HT_TRACE_PATH", &path);

    let mut engine = Engine::new();
    hello(&mut engine);
    // 握手前送 Host 事件（被擋下、沒有 Response::Host）不該進 trace。
    let mut bare = Engine::new();
    let pre = bare.handle(Request::Host {
        event: HostEvent::Probe(HostKey::char('x')),
    });
    assert!(matches!(pre, Response::Error { .. }), "未握手要回 error");
    assert!(!path.exists(), "握手前的事件不該開檔");

    let mut recorded = Vec::new();
    for event in sample_events() {
        let response = engine.handle(Request::Host { event });
        response
            .validate()
            .unwrap_or_else(|err| panic!("回應未通過 validate：{err}"));
        let Response::Host { frame } = response else {
            panic!("host 事件應回 Response::Host：{response:?}");
        };
        recorded.push((event, *frame));
    }

    let lines = lines(&path);
    assert_eq!(lines.len(), recorded.len() + 1, "header + 每則事件一行");
    let header = &lines[0];
    assert_eq!(header["kind"], "header");
    assert_eq!(header["format"], "hachitype-replay-trace");
    assert_eq!(header["format_version"], 1);
    assert_eq!(header["name"], "trace");
    let recorded_by = header["recorded_by"].as_str().expect("recorded_by");
    assert!(
        recorded_by.contains("ht-engine debug recorder v1"),
        "{recorded_by}"
    );
    assert!(
        recorded_by.contains(&format!("protocol {PROTOCOL_VERSION}")),
        "{recorded_by}"
    );
    assert!(header["settings"].is_object(), "settings 要是物件");
    assert!(
        header["notes"]
            .as_array()
            .is_some_and(|notes| !notes.is_empty()),
        "header 要有補充說明：{}",
        header["notes"]
    );

    for (index, (event, frame)) in recorded.iter().enumerate() {
        let line = &lines[index + 1];
        assert_eq!(line["kind"], "event");
        assert_eq!(
            line["event"],
            serde_json::to_value(event).expect("event 序列化"),
            "第 {} 則事件 \n{line}",
            index + 1
        );
        assert_eq!(
            line["frame"],
            serde_json::to_value(frame).expect("frame 序列化"),
            "第 {} 則 frame",
            index + 1
        );
        assert!(line["time_ms"].is_u64(), "time_ms 要有值");
    }
    assert_eq!(lines[1]["event"]["kind"], "focus");
    assert_eq!(lines[2]["event"]["kind"], "probe");
    assert_eq!(lines[3]["event"]["kind"], "key");
    assert_eq!(lines[3]["event"]["text"], "j");
    assert_eq!(lines[4]["event"]["kind"], "key");
    assert_eq!(
        lines[4]["event"]["named"],
        serde_json::json!({"shift": "left"})
    );
    assert_eq!(lines[5]["event"]["kind"], "key_up");
    assert_eq!(lines[6]["event"]["kind"], "idle");
    assert_eq!(lines[7]["event"]["kind"], "toggle");
    assert_eq!(lines[8]["event"]["kind"], "select");
    assert_eq!(lines[9]["event"]["kind"], "composition_changed");
    assert_eq!(lines[10]["event"]["kind"], "composition_terminated");

    std::env::remove_var("HT_TRACE_PATH");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_second_session_writes_its_own_file_and_events_keep_order() {
    let _guard = env_lock();
    let dir = temp_dir("sessions");
    let path = dir.join("trace.jsonl");
    std::env::set_var("HT_TRACE_PATH", &path);

    // 主 Engine 是連線 0：握手拿 session 1；accept() 的第二條連線共享同一份
    // registry，握手拿 session 2（因此另一個檔）。
    let mut host = Engine::new();
    hello(&mut host);
    for index in 0..3 {
        let response = host.handle(Request::Host {
            event: HostEvent::Toggle,
        });
        assert!(matches!(response, Response::Host { .. }));
        // 每寫一則就讀一次：檔案的順序要與處理順序一致。
        let seen = lines(&path);
        assert_eq!(
            seen.len(),
            index + 2,
            "第 {} 則之後 header + 事件",
            index + 1
        );
        assert_eq!(
            seen[index + 1]["frame"]["revision"],
            index + 1,
            "Toggle 每次增加 revision"
        );
    }

    let connection = host.accept();
    let mut second = connection.into_engine();
    hello(&mut second);
    let response = second.handle(Request::Host {
        event: HostEvent::Key(HostKey::char('k')),
    });
    assert!(matches!(response, Response::Host { .. }));
    let second_path = dir.join("trace-s2.jsonl");
    assert!(
        second_path.is_file(),
        "第二個 session 要寫到 {}",
        second_path.display()
    );
    let second_lines = lines(&second_path);
    assert_eq!(second_lines.len(), 2, "自己的 header + 1 事件");
    assert_eq!(second_lines[0]["kind"], "header");
    assert_eq!(second_lines[1]["event"]["kind"], "key");
    assert_eq!(second_lines[1]["event"]["text"], "k");
    // 第一個檔沒有被 session 2 的事件污染。
    assert_eq!(lines(&path).len(), 4, "session 1 仍是 header + 3 事件");

    std::env::remove_var("HT_TRACE_PATH");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn env_off_and_bad_path_leave_the_input_path_alone() {
    let _guard = env_lock();
    let dir = temp_dir("off");
    std::env::remove_var("HT_TRACE_PATH");

    // env 沒設定：任何 Host 事件都不開檔。
    let mut quiet = Engine::new();
    hello(&mut quiet);
    for event in sample_events() {
        let response = quiet.handle(Request::Host { event });
        assert!(matches!(response, Response::Host { .. }));
    }
    let entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("讀目錄")
        .map(|entry| entry.expect("項目").path())
        .collect();
    assert!(entries.is_empty(), "env 關閉時不該寫任何檔：{entries:?}");

    // 錯的 env（父目錄不存在）：response 照常是 Response::Host，不 panic、
    // 不影響輸入路徑，也不產生檔案。
    let bad = dir.join("missing").join("trace.jsonl");
    std::env::set_var("HT_TRACE_PATH", &bad);
    let mut broken = Engine::new();
    hello(&mut broken);
    for event in sample_events() {
        let response = broken.handle(Request::Host { event });
        assert!(
            matches!(response, Response::Host { .. }),
            "錄製失敗不能弄壞輸入路徑：{response:?}"
        );
    }
    assert!(!bad.exists(), "錯的路徑不該突然長出檔案");
    let entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("讀目錄")
        .map(|entry| entry.expect("項目").path())
        .collect();
    assert!(entries.is_empty(), "不該有旁檔：{entries:?}");

    std::env::remove_var("HT_TRACE_PATH");
    let _ = std::fs::remove_dir_all(&dir);
}
