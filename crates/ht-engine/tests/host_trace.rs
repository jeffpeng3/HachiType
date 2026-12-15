//! Host frontend 的 trace 測試：在 Linux 用真資料跑 `testdata/host/traces/`。
//!
//! 每一步都送一個 host 事件進 `HostSession`，並比對回傳 Frame 的決策與畫面。
//! 案例是資料檔，不是程式：使用者實機回報的 bug 直接加一個 JSON 就能在
//! Linux 先紅（格式與跑法見 `ht_engine::host::trace` 的模組文件）。
//!
//! 需要 `HT_TESTDATA`；資料不存在時照既有慣例走 `report_missing` 跳過。

use ht_core::session::{Session, SessionConfig};
use ht_core::Mode;
use ht_engine::host::{run_case, HostConfig, HostSession, TraceCase};

mod support;

/// 走真引擎載入的資料：`EngineData::session_config(Mode::Mixed)`。
fn host(data: &ht_engine::loader::EngineData) -> HostSession {
    let config: SessionConfig = data.session_config(Mode::Mixed);
    let host_config = HostConfig::from_session_config(&config);
    let mut config = config;
    config.learning = false;
    HostSession::new(Session::new(config), host_config)
}

/// `testdata/host/traces/` 下的全部案例。
fn cases() -> Vec<TraceCase> {
    let dir = ht_testdata::repo_testdata().join("host").join("traces");
    let mut cases: Vec<TraceCase> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("讀不到 {}：{err}", dir.display()))
        .map(|entry| entry.expect("目錄項目").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .map(|path| TraceCase::load(&path).unwrap_or_else(|err| panic!("{err}")))
        .collect();
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    cases
}

#[test]
fn host_traces_match_the_engine() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let cases = cases();
    assert!(!cases.is_empty(), "沒有任何 trace 案例");
    let mut failures = Vec::new();
    for case in &cases {
        let mut host = host(data);
        if let Err(err) = run_case(&mut host, case) {
            failures.push(err);
        }
    }
    assert!(
        failures.is_empty(),
        "{} 個 trace 案例有 {} 個失敗：\n{}",
        cases.len(),
        failures.len(),
        failures.join("\n")
    );
    eprintln!("host trace 案例：{} 個全部通過", cases.len());
}

/// 每個案例都要有名字、說明與至少一步；避免留下空殼案例。
#[test]
fn every_trace_case_is_documented() {
    for case in cases() {
        assert!(!case.name.is_empty(), "trace 缺 name");
        assert!(!case.description.is_empty(), "{} 缺 description", case.name);
        assert!(!case.steps.is_empty(), "{} 沒有任何步驟", case.name);
    }
}
