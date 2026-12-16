//! ht-replay 的 e2e：手寫 fixture 對真引擎（in-process `Engine::handle` 與
//! 真 `ht-engine` 子行程），以及錯誤 expectation 要紅、trace 重播要比 frame。
//!
//! 需要真資料（`HT_TESTDATA`／repo 兄弟目錄 `hachitype-data`）：缺資料照
//! `ht_testdata::report_missing` 慣例跳過。子行程模式另外需要 `ht-engine`
//! 執行檔：`cargo nextest run --workspace`（gate）會建它；只跑
//! `cargo nextest run -p ht-replay` 而 target 裡沒有這支執行檔時跳過。
//!
//! debug build 載入真資料約 40 秒（每個 test binary 一次）；子行程模式再加
//! 一次引擎啟動。所以 in-process 資料用 `OnceLock` 共用、子行程只在一個
//! 測試裡開一顆引擎。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use ht_proto::{HostEvent, HostKey, NamedKey};
use ht_replay::{
    locate_engine, run_fixture, run_trace, Backend, EngineSession, Fixture, FixtureSettings,
    InProcessBackend, ProcessBackend, Trace, TraceEvent,
};
use ht_testdata::repo_testdata;

/// 真資料根目錄；沒有就回 `None`（呼叫端走 `report_missing`）。
fn data_root() -> Option<PathBuf> {
    let root = ht_testdata::root()?;
    root.is_dir().then_some(root)
}

/// 缺資料就照慣例跳過（`HT_REQUIRE_DATA=1` 時 panic）。
fn require_data() -> Option<PathBuf> {
    let root = data_root();
    if root.is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
    }
    root
}

/// 手寫 fixture 的目錄（repo 的 `testdata/replay/`）。
fn fixtures_dir() -> PathBuf {
    repo_testdata().join("replay")
}

/// `testdata/replay/` 下的 fixture 檔（排序）。
fn fixture_paths() -> Vec<PathBuf> {
    let dir = fixtures_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("讀不到 {}：{err}", dir.display()))
        .map(|entry| entry.expect("目錄項目").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} 沒有 fixture", dir.display());
    paths
}

/// in-process 後端（資料只載入一次，整個 test binary 共用）。
fn in_process() -> MutexGuard<'static, InProcessBackend> {
    static BACKEND: OnceLock<Mutex<InProcessBackend>> = OnceLock::new();
    let backend = BACKEND.get_or_init(|| {
        let root = data_root().expect("呼叫端已確認資料存在");
        Mutex::new(InProcessBackend::load(&root).expect("載入引擎資料"))
    });
    backend.lock().unwrap_or_else(|err| err.into_inner())
}

#[test]
fn every_fixture_parses_and_validates() {
    for path in fixture_paths() {
        let fixture = Fixture::load(&path).unwrap_or_else(|err| panic!("{err}"));
        let base = path.parent().expect("fixture 一定有上層目錄");
        fixture
            .validate(Some(base))
            .unwrap_or_else(|errors| panic!("{}：{}", path.display(), errors.join("；")));
        assert!(!fixture.name.is_empty(), "{} 缺 name", path.display());
        assert!(
            !fixture.description.is_empty(),
            "{} 缺 description",
            path.display()
        );
    }
}

#[test]
fn repo_fixtures_are_in_the_stable_format() {
    // Rust 的 `Fixture::to_json()` 與 `scripts/fixture_editor.py format` 要
    // 產出一樣的位元組；repo 裡的 fixture 都要是那份穩定格式。
    for path in fixture_paths() {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{err}"));
        let fixture = Fixture::load(&path).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            fixture.to_json().expect("序列化"),
            text,
            "{} 不是穩定格式（跑 uv run python scripts/fixture_editor.py format {}）",
            path.display(),
            path.display()
        );
    }
}

#[test]
fn hand_written_fixtures_pass_in_process() {
    if require_data().is_none() {
        return;
    }
    let mut backend = in_process();
    let mut failures = Vec::new();
    let mut ran = 0usize;
    for path in fixture_paths() {
        let fixture = Fixture::load(&path).unwrap_or_else(|err| panic!("{err}"));
        let base = path.parent().expect("fixture 一定有上層目錄");
        let mut report = run_fixture(&mut *backend, &fixture, base);
        report.path = Some(path.clone());
        if !report.ok() {
            failures.push(report.render(true));
        } else {
            ran += 1;
        }
    }
    assert!(
        failures.is_empty(),
        "{} 個 fixture 有 {} 個失敗：\n{}",
        ran + failures.len(),
        failures.len(),
        failures.join("\n")
    );
    assert!(ran >= 2, "至少要有兩個手寫 fixture，實際 {ran}");
}

#[test]
fn a_wrong_expectation_fails_and_names_the_step_and_the_request() {
    if require_data().is_none() {
        return;
    }
    let mut backend = in_process();
    let base = fixtures_dir();
    let mut fixture = Fixture::load(&base.join("zh-hachi.json")).expect("fixture");
    // 第 5 步是 key:i，preedit 實際是「8」；改成錯的預期。
    fixture.steps[4].expect.preedit = Some("ㄏ".to_string());
    let report = run_fixture(&mut *backend, &fixture, &base);
    assert!(!report.ok(), "錯誤的 expectation 一定要紅");
    assert_eq!(report.failure_count(), 1, "{}", report.render(true));
    let rendered = report.render(true);
    assert!(rendered.contains("FAIL zh-hachi"), "{rendered}");
    assert!(rendered.contains("第 5 步（key:i）"), "{rendered}");
    assert!(rendered.contains("preedit 預期 \"ㄏ\""), "{rendered}");
    assert!(rendered.contains("實際 \"8\""), "{rendered}");
    assert!(rendered.contains("送出的請求："), "{rendered}");
    assert!(rendered.contains("\"op\":\"host\""), "{rendered}");
    assert!(rendered.contains("\"kind\":\"probe\""), "{rendered}");
    assert!(rendered.contains("\"text\":\"i\""), "{rendered}");
    assert!(
        rendered.contains("FAIL zh-hachi"),
        "報表結尾要有 FAIL：{rendered}"
    );
    // --quiet 的模式也看得到失敗與送出的請求。
    let quiet = report.render(false);
    assert!(quiet.contains("FAIL 第 5 步（key:i）"), "{quiet}");
    assert!(quiet.contains("送出的請求："), "{quiet}");

    // expect_document 不符也要紅，而且指出預期／實際。
    let mut fixture = Fixture::load(&base.join("zh-hachi.json")).expect("fixture");
    fixture.expect_document = Some("9".to_string());
    let report = run_fixture(&mut *backend, &fixture, &base);
    assert!(!report.ok(), "expect_document 不正要紅");
    let rendered = report.render(true);
    assert!(
        rendered.contains("expect_document 預期 \"9\"，實際 \"8\""),
        "{rendered}"
    );
}

#[test]
fn a_select_step_that_chose_a_non_first_candidate_reports_it() {
    if require_data().is_none() {
        return;
    }
    let mut backend = in_process();
    let base = fixtures_dir();
    let fixture = Fixture::load(&base.join("zh-555-select.json")).expect("fixture");
    let select_index = fixture
        .steps
        .iter()
        .position(|step| step.select.is_some())
        .expect("fixture 要有 select 步驟");
    let original = fixture.steps[select_index].clone();

    // 1. 只改錄下來的選取紀錄：選取的斷言仍通過，observed 不同只記 note（不紅）。
    let mut recorded_only = fixture.clone();
    if let Some(observed) = recorded_only.steps[select_index].observed.as_mut() {
        if let Some(selection) = observed.selection.as_mut() {
            selection.index = 0;
        }
    }
    let report = run_fixture(&mut *backend, &recorded_only, &base);
    assert!(
        report.ok(),
        "observed 只是紀錄，不該讓 fixture 紅：\n{}",
        report.render(true)
    );
    let rendered = report.render(true);
    assert!(
        rendered.contains("note：observed（錄製時）與現在不同"),
        "{rendered}"
    );
    assert!(rendered.contains("selection："), "{rendered}");

    // 2. 真的改 select 的索引 → 預期不符要紅（preedit 先被抓到，選取紀錄也一起列出）。
    let mut different = fixture.clone();
    different.steps[select_index].select = Some(0);
    let report = run_fixture(&mut *backend, &different, &base);
    assert!(!report.ok(), "選到不同候選要紅");
    let rendered = report.render(true);
    assert!(rendered.contains("第 6 步（select:0）"), "{rendered}");
    assert!(rendered.contains("preedit 預期 \"ㄓㄓ子\""), "{rendered}");
    assert!(rendered.contains("\"kind\":\"select\""), "{rendered}");
    assert!(rendered.contains("\"id\":0"), "{rendered}");
    assert_eq!(
        report.steps[5]
            .observation
            .selection
            .as_ref()
            .map(|s| s.index),
        Some(0)
    );

    // 3. 只改 selected_index 的斷言 → selected_index 不符（preedit 改成實際值，
    //    讓比對走到 selected_index 這一項）。
    let mut wrong_assert = different.clone();
    let _ = &original;
    wrong_assert.steps[select_index].expect.preedit = Some("ㄓㄓ只".to_string());
    wrong_assert.steps[select_index].expect.selected_index = Some(1);
    let report = run_fixture(&mut *backend, &wrong_assert, &base);
    assert!(!report.ok(), "selected_index 不符要紅");
    let rendered = report.render(true);
    assert!(
        rendered.contains("selected_index 預期 1，實際 0"),
        "{rendered}"
    );
}

#[test]
fn the_real_engine_process_matches_in_process() {
    let Some(root) = require_data() else {
        return;
    };
    // 這個測試是「真子行程 vs in-process 逐值一致」的證據，不能靜默跳過：
    // 找不到引擎執行檔就失敗（訊息說清楚怎麼建）。要刻意跳過必須明示
    // `HT_REPLAY_SKIP_ENGINE_PROCESS=1`，而且會印一行 SKIP。
    let engine = match locate_engine(None) {
        Ok(engine) => engine,
        Err(err) => {
            if std::env::var_os("HT_REPLAY_SKIP_ENGINE_PROCESS").is_some() {
                eprintln!("SKIP（明確設定 HT_REPLAY_SKIP_ENGINE_PROCESS=1）：{err}");
                return;
            }
            panic!(
                "找不到 ht-engine 執行檔，真子行程與 in-process 的比對沒有跑到：{err}\n\
                 gate（cargo nextest run --workspace）會建 workspace 的 bin；\
                 只單跑這個 crate 時先 `cargo build -p ht-engine --bin ht-engine`\
                 （或用 --engine／HT_ENGINE_BIN）。\
                 真的確定要跳過才設 HT_REPLAY_SKIP_ENGINE_PROCESS=1。"
            );
        }
    };
    eprintln!("子行程模式使用的引擎：{}", engine.display());
    let base = fixtures_dir();
    let path = base.join("zh-hachi.json");
    let fixture = Fixture::load(&path).expect("fixture");

    let mut process_backend = ProcessBackend::new(engine, root);
    let process_report = run_fixture(&mut process_backend, &fixture, &base);
    assert!(
        process_report.ok(),
        "子行程模式失敗：\n{}",
        process_report.render(true)
    );

    let mut backend = in_process();
    let inproc_report = run_fixture(&mut *backend, &fixture, &base);
    assert!(
        inproc_report.ok(),
        "in-process 模式失敗：\n{}",
        inproc_report.render(true)
    );

    assert_eq!(
        inproc_report.steps.len(),
        process_report.steps.len(),
        "兩種後端跑的步數不同"
    );
    for (inproc, process) in inproc_report.steps.iter().zip(&process_report.steps) {
        assert_eq!(
            inproc.label, process.label,
            "第 {} 步標籤不同",
            inproc.index
        );
        assert_eq!(
            inproc.observation, process.observation,
            "第 {} 步（{}）in-process 與子行程觀察值要一致",
            inproc.index, inproc.label
        );
    }
    assert_eq!(inproc_report.document, process_report.document);
    assert_eq!(process_report.document, "8");
}

#[test]
fn a_trace_recorded_from_the_engine_replays_and_detects_a_changed_frame() {
    if require_data().is_none() {
        return;
    }
    let mut backend = in_process();
    let settings = FixtureSettings::default();
    let events: Vec<HostEvent> = vec![
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('5')),
        HostEvent::Key(HostKey::char('3')),
        HostEvent::Key(HostKey::named(NamedKey::Down)),
        HostEvent::Key(HostKey::named(NamedKey::Enter)),
    ];
    // 錄：直接開一條 session，把每個 frame 記下來（等同未來 debug recorder 做的事）。
    let trace_events = {
        let transport = backend
            .open(&settings, None, "trace-e2e")
            .expect("開引擎連線");
        let mut session =
            EngineSession::connect(transport, settings.reset_personal()).expect("握手");
        let mut recorded = Vec::new();
        for event in events.clone() {
            let frame = session.host(event).unwrap_or_else(|err| panic!("{err}"));
            recorded.push(TraceEvent {
                event,
                frame: Some(frame),
                expect: None,
                time_ms: None,
                note: None,
                system: None,
            });
        }
        recorded
    };
    let trace = Trace {
        format: ht_replay::trace::TRACE_FORMAT.to_string(),
        format_version: ht_replay::trace::TRACE_VERSION,
        name: "trace-e2e".to_string(),
        description: "5553 → ↓ → Enter".to_string(),
        recorded_by: Some("ht-replay tests".to_string()),
        settings: settings.clone(),
        notes: Vec::new(),
        events: trace_events,
        system: Vec::new(),
    };

    // JSONL 圓環：寫檔、讀回、重播要比對 frame 全對。
    let dir = std::env::temp_dir().join(format!("ht-replay-trace-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("暫存目錄");
    let jsonl_path = dir.join("trace.jsonl");
    std::fs::write(&jsonl_path, trace.to_jsonl().expect("JSONL 序列化")).expect("寫 JSONL");
    let loaded = Trace::load(&jsonl_path).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(loaded.name, trace.name);
    assert_eq!(loaded.events.len(), trace.events.len());
    let report = run_trace(&mut *backend, &loaded, &dir);
    assert!(
        report.ok(),
        "錄下來的 trace 重播要通過：\n{}",
        report.render(true)
    );
    assert_eq!(report.steps.len(), events.len());
    // JSON 形式也讀得回來。
    let json = trace.to_json().expect("JSON 序列化");
    let parsed = Trace::parse(&json).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(parsed.name, trace.name);
    assert_eq!(parsed.events.len(), trace.events.len());

    // 改壞一個錄製 frame：重播要紅，並指出是第幾則、哪個欄位。
    let mut broken = trace.clone();
    let frame = broken.events[3]
        .frame
        .as_mut()
        .expect("第 4 則有錄到 frame");
    frame.route = "pass".to_string();
    frame.revision = frame.revision.wrapping_add(7);
    let report = run_trace(&mut *backend, &broken, &dir);
    assert!(!report.ok(), "frame 不同要紅");
    let rendered = report.render(true);
    assert!(rendered.contains("第 4 步（event:"), "{rendered}");
    assert!(
        rendered.contains("frame 不同：route 錄製 \"pass\""),
        "{rendered}"
    );
    assert!(rendered.contains("revision 錄製"), "{rendered}");
    assert!(rendered.contains("送出的請求："), "{rendered}");

    // expect 部分斷言也要能用。
    let mut partial = trace.clone();
    partial.events[0].frame = None;
    partial.events[0].expect = Some(ht_replay::Expect {
        preedit: Some("ㄓ".to_string()),
        composing: Some(true),
        ..ht_replay::Expect::default()
    });
    let report = run_trace(&mut *backend, &partial, &dir);
    assert!(report.ok(), "部分斷言相符要通過：\n{}", report.render(true));
    partial.events[0].expect = Some(ht_replay::Expect {
        preedit: Some("ㄨ".to_string()),
        ..ht_replay::Expect::default()
    });
    let report = run_trace(&mut *backend, &partial, &dir);
    assert!(!report.ok(), "部分斷言不符要紅");
    assert!(
        report.render(true).contains("preedit 預期 \"ㄨ\""),
        "{}",
        report.render(true)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_personal_seed_is_reported_without_touching_the_engine() {
    // 這個測試不需要資料：fixture 驗證就會擋下。純粹確認 validate 路徑。
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = Fixture::parse(
        r#"{
            "format": "hachitype-replay-fixture",
            "format_version": 1,
            "name": "bad-seed",
            "settings": { "personal_seed": "no-such-personal-dir" },
            "steps": [{ "key": "h" }]
        }"#,
    )
    .expect("解析");
    let errors = fixture.validate(Some(dir)).expect_err("seed 不存在要失敗");
    assert!(
        errors.iter().any(|e| e.contains("personal_seed")),
        "{errors:?}"
    );
}
