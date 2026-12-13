//! `hachi` 在 ja-lane 逐字変換路徑要產生完整候選集，不是只剩 `8`。
//!
//! 需要 `HT_TESTDATA`；資料不存在時跳過。

use ht_core::session::Session;
use ht_core::{Key, KeyCode, Mode};

mod support;

#[test]
fn hachi_live_has_multiple_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = Session::new(data.session_config(Mode::Mixed));
    for ch in "hachi".chars() {
        s.press(Key::char(ch, false));
    }
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.as_str(), unit.keys.as_str()))
            .collect::<Vec<_>>(),
        [("8", "8")],
        "輸入被轉成數字字面，非日文讀音 unit"
    );
    let surfaces: Vec<&str> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.as_str())
        .collect();
    assert!(surfaces.len() >= 2, "hachi 的候選集少於 2 個：{surfaces:?}");
    assert_ne!(surfaces, ["8"], "hachi 的候選集只有 8：{surfaces:?}");
}

#[test]
fn watashi_wa_preview_keeps_existing_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut config = data.session_config(Mode::Mixed);
    config.ja_only = true;
    let mut s = Session::new(config);
    for ch in "wa".chars() {
        s.press(Key::char(ch, false));
    }
    let surfaces: Vec<&str> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.as_str())
        .collect();
    assert_eq!(surfaces, ["わ", "wa"], "wa preview 不應展開 N-best");
}

/// 手選全形 `８` 後，游標移動與 Enter 都不得把字面蓋回半形 `8`。
///
/// Windows 實機回報（v0.4.8）：`hachi` → 選「８」→ 按 Left → preedit 退回
/// 「8」，Enter 送出空字串。
#[test]
fn hachi_pick_fullwidth_8_survives_cursor_and_commit() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = Session::new(data.session_config(Mode::Mixed));
    for ch in "hachi".chars() {
        s.press(Key::char(ch, false));
    }
    s.press(Key::new(KeyCode::Down, None, false));
    let candidates = s.candidates();
    let surfaces: Vec<&str> = candidates.iter().map(|c| c.surface.as_str()).collect();
    let index = candidates
        .iter()
        .position(|candidate| candidate.surface == "８")
        .unwrap_or_else(|| panic!("候選裡沒有全形 ８：{surfaces:?}"));
    s.choose_candidate(index).expect("候選要能套用");
    assert_eq!(s.preedit(), "８", "選完全形 ８ 後 preedit 必須是 ８");
    s.press(Key::new(KeyCode::ArrowLeft, None, false));
    assert_eq!(s.preedit(), "８", "游標移動不得把手選的全形 ８ 蓋回半形 8");
    s.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(s.commit(), "８", "Enter 要送出全形 ８");
}
