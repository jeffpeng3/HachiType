//! debug build 的 engine 錄製器 → `ht-replay` trace 的端到端測試。
//!
//! 開一個真引擎（in-process `InProcessBackend`：同一份 `Engine::with_factory`
//! ＋`Engine::handle`＋真資料），設 `HT_TRACE_PATH` 讓 engine recorder 錄下
//! `Request::Host`／`Response::Host`，再用 `Trace::load` ＋`run_trace`（就是
//! `ht-replay trace` 子命令走的同一條路）重播，逐欄比對 frame。
//!
//! 需要真資料；缺資料照 `ht_testdata::report_missing` 跳過。env 是行程全域的，
//! 這裡用一把 static lock 序列化（gate 的 nextest 是 process-per-test，但
//! Windows 的 `cargo test` 是同一行程多執行緒）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use ht_proto::{HostEvent, HostKey, NamedKey};
use ht_replay::{run_trace, Backend, EngineSession, FixtureSettings, InProcessBackend, Trace};

fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn data_root() -> Option<PathBuf> {
    let root = ht_testdata::root()?;
    root.is_dir().then_some(root)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ht-replay-trace-recorder-{}-{}-{tag}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("時間")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("建暫存目錄");
    dir
}

fn cleanup(dir: &Path) {
    // 手動驗證 CLI 時可以留著檔（`HT_TRACE_KEEP=1 cargo nextest run ...`）。
    if std::env::var_os("HT_TRACE_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(dir);
    } else {
        eprintln!("保留錄製目錄：{}", dir.display());
    }
}

#[test]
fn engine_recorder_trace_replays_frame_for_frame_in_ht_replay() {
    let Some(root) = data_root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let _guard = env_lock();
    let dir = temp_dir("e2e");
    let path = dir.join("trace.jsonl");
    std::env::set_var("HT_TRACE_PATH", &path);

    let mut backend = InProcessBackend::load(&root).expect("載入引擎資料");
    let settings = FixtureSettings::default();
    let events = vec![
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('3')),
        HostEvent::Key(HostKey::named(NamedKey::Down)),
        HostEvent::Key(HostKey::named(NamedKey::Enter)),
    ];

    // 錄：真引擎 + engine recorder（env 在 Engine 建立時讀）。
    let mut frames = Vec::new();
    {
        let transport = backend
            .open(&settings, None, "trace-recorder")
            .expect("開引擎連線");
        let mut session =
            EngineSession::connect(transport, settings.reset_personal()).expect("握手");
        for event in events.clone() {
            let frame = session.host(event).unwrap_or_else(|err| panic!("{err}"));
            frames.push(frame);
        }
    }
    std::env::remove_var("HT_TRACE_PATH");

    // 檔案：JSONL，header + 每則事件一行，都是合法 JSON。
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("讀不到錄製檔 {}：{err}", path.display()));
    let raw_lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("每行都是 JSON"))
        .collect();
    assert_eq!(
        raw_lines.len(),
        events.len() + 1,
        "header + {} 則事件：\n{text}",
        events.len()
    );
    assert_eq!(raw_lines[0]["kind"], "header");
    assert_eq!(raw_lines[0]["format"], "hachitype-replay-trace");
    assert_eq!(raw_lines[0]["format_version"], 1);
    assert!(raw_lines[0]["recorded_by"]
        .as_str()
        .expect("recorded_by")
        .contains("ht-engine debug recorder v1"));

    // 錄製器的檔要能原樣被 Trace::parse 讀成 trace（就是 ht-replay trace 的解析器）。
    let trace = Trace::parse(&text).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(trace.events.len(), events.len());
    assert!(
        trace
            .recorded_by
            .as_deref()
            .is_some_and(|by| by.contains("ht-engine debug recorder v1")),
        "{:?}",
        trace.recorded_by
    );
    for (index, (event, frame)) in events.iter().zip(&frames).enumerate() {
        let recorded = &trace.events[index];
        assert_eq!(recorded.event, *event, "第 {} 則事件", index + 1);
        assert_eq!(
            recorded.frame.as_ref(),
            Some(frame),
            "第 {} 則 frame 要與引擎回的一模一樣",
            index + 1
        );
        assert!(
            recorded.time_ms.is_some(),
            "第 {} 則要有 time_ms",
            index + 1
        );
    }
    assert!(trace.system.is_empty(), "engine 錄製器不寫系統側旁註");
    // 從檔案讀（ht-replay trace 的入口）也得到同一份 trace。
    let loaded = Trace::load(&path).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(loaded.events.len(), events.len());
    assert_eq!(loaded.events[3].event, events[3]);

    // 重播：另一個後端（同一份真資料、同樣的預設 settings），frame 逐欄相同。
    let report = run_trace(&mut backend, &trace, &dir);
    assert!(
        report.ok(),
        "engine 錄的 trace 在 ht-replay 重播要通過：\n{}",
        report.render(true)
    );
    assert_eq!(report.steps.len(), events.len());

    // TSF extension（event.system＋kind=system 行）不影響重播：把同一份事件
    // 加上系統側旁註再重播，frame 比對仍要通過。
    let mut annotated: Vec<serde_json::Value> = raw_lines.clone();
    annotated[1]["system"] = serde_json::json!({
        "kind": "raw_key",
        "callback": "OnKeyDown",
        "vk": 0x35,
        "scan": 6,
        "text": "5",
        "caps": false,
        "repeat": false,
        "keypad": false,
        "time_ms": 10,
        "field": "normal",
    });
    annotated.push(serde_json::json!({
        "kind": "system",
        "system": {"kind": "blocked_key", "note": "blocked key withheld"},
        "time_ms": 11,
    }));
    let annotated_text = annotated
        .iter()
        .map(|line| serde_json::to_string(line).expect("序列化"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let annotated_trace = Trace::parse(&annotated_text).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(annotated_trace.system.len(), 1);
    assert!(annotated_trace.events[0].system.is_some());
    let report = run_trace(&mut backend, &annotated_trace, &dir);
    assert!(
        report.ok(),
        "有系統側旁註的 trace 重播要通過：\n{}",
        report.render(true)
    );
    assert_eq!(report.steps.len(), events.len());

    // Negative control：改壞第 4 則錄製的 frame → 重播要紅並指出欄位。
    let mut broken = trace.clone();
    let frame = broken.events[3].frame.as_mut().expect("第 4 則有 frame");
    frame.route = "pass".to_string();
    frame.revision = frame.revision.wrapping_add(7);
    let report = run_trace(&mut backend, &broken, &dir);
    assert!(!report.ok(), "改壞的 frame 一定要紅");
    let rendered = report.render(true);
    assert!(rendered.contains("第 4 步（event:"), "{rendered}");
    assert!(
        rendered.contains("frame 不同：route 錄製 \"pass\""),
        "{rendered}"
    );
    assert!(rendered.contains("revision 錄製"), "{rendered}");

    cleanup(&dir);
}
