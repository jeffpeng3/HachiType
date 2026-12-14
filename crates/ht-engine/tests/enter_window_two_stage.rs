//! 候選窗開著時的兩段式 Enter（install-smoke 檢查 13 的引擎層契約）。
//!
//! UI 探針送 `j`、`i`、`3`、`↓` 開候選窗（`ㄨㄛˇ` → 我），第一次 Enter
//! 只套用高亮候選、關窗、保留組字；第二次 Enter 才送出整段，送出的字是第一
//! 候選「我」。探針的判定規則在 `ht-tsf-smoke` 的 `ui_probe_rules`，這裡把
//! 同一條契約釘在引擎實際可達的路徑上：
//! `load_engine_data` → `EngineData::session_config(Mode::Mixed)` → 逐鍵
//! `Session::press`，並照 `ht-engine` 的 `apply_key` 判斷「這一鍵會不會送出」
//! （組字還在就不送，見 `Request::Key` 的 Enter 分支）。
//!
//! 迴歸背景：0.4.10 的 install-smoke 第 13 項看到 EDIT 裡的組字只有 `j`，
//! 送出卻是 `j嚄`。原因不在引擎：第一鍵 `j` 被 TIP 的欄位政策擋在引擎外
//! （字面 `j` 進到文件，組字從 `i` 的 `ㄛ` 開始），引擎本身對 `ji3` 的
//! 兩段式 Enter 是正確的。這個測試守住引擎這一側，欄位政策那一側見
//! `crates/ht-tsf/src/privacy.rs` 的 `legacy_scope_field`。

use ht_core::session::{Session, SessionConfig};
use ht_core::{Key, KeyCode, Mode, Snapshot};

mod support;

fn session(data: &ht_engine::loader::EngineData) -> Session {
    let mut config: SessionConfig = data.session_config(Mode::Mixed);
    config.learning = false;
    Session::new(config)
}

fn press(s: &mut Session, code: KeyCode) -> Snapshot {
    s.press(Key::new(code, None, false))
}

fn type_keys(s: &mut Session, keys: &str) {
    for ch in keys.chars() {
        s.press(Key::char(ch, false));
    }
}

fn surfaces(snap: &Snapshot) -> Vec<String> {
    snap.candidates.iter().map(|c| c.surface.clone()).collect()
}

#[test]
fn enter_with_candidate_window_applies_then_commits() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);

    // 探針的按鍵：`j`、`i`、`3` 組字，`↓` 開候選窗。
    type_keys(&mut s, "ji3");
    let opened = press(&mut s, KeyCode::Down);
    eprintln!(
        "ji3↓: preedit={:?} candidates={:?} highlighted={}",
        opened.preedit,
        surfaces(&opened),
        opened.highlighted
    );
    assert_eq!(opened.preedit, "我", "ji3 的組字要解成「我」");
    assert!(
        opened.candidates.iter().any(|c| c.surface == "我"),
        "↓ 開窗後候選要含「我」：{:?}",
        surfaces(&opened)
    );

    // 第一次 Enter：只套用高亮候選。組字還在，所以引擎的 Enter 分支不會送出
    // （`ht-engine` 的 `apply_key`：`snapshot.composing()` 就不 commit）。
    let first = press(&mut s, KeyCode::Enter);
    eprintln!(
        "Enter#1: preedit={:?} composing={} pending={} candidates={:?}",
        first.preedit,
        first.composing(),
        s.has_pending_commit(),
        surfaces(&first)
    );
    assert!(
        first.composing(),
        "候選窗開著時第一次 Enter 要保留組字：{:?}",
        first.preedit
    );
    assert!(
        !s.has_pending_commit(),
        "第一次 Enter 不得排入待提交文字（preedit={:?}）",
        first.preedit
    );

    // 第二次 Enter：候選窗已關，整段組字送出，送出的字是第一候選「我」。
    let second = press(&mut s, KeyCode::Enter);
    let committed = s.commit();
    eprintln!(
        "Enter#2: preedit={:?} composing={} commit={:?}",
        second.preedit,
        second.composing(),
        committed
    );
    assert_eq!(committed, "我", "第二次 Enter 要送出第一候選「我」");
}
