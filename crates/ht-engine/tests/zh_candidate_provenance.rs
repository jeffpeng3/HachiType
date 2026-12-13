//! 注音 lane 的候選 provenance：打完一串注音符鍵後，開候選窗要能看到
//! 同音候選與「原始輸入」，選原始輸入要能整串變回按鍵。
//!
//! 走引擎實際路徑（`load_engine_data` → `Session::press`）。
//!
//! 需要 `HT_TESTDATA`；資料不存在時跳過。

use ht_core::session::Session;
use ht_core::{Key, KeyCode, Mode};

mod support;

fn session(data: &ht_engine::loader::EngineData) -> Session {
    Session::new(data.session_config(Mode::Mixed))
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 打完 `20030704`（注音鍵：2=ㄉ 0=ㄢ 3=ˇ 7=˙ 4=ˋ）開候選窗：
/// 要有目前音節的其他同音候選，也要有「原始輸入 20030704」可選回整串。
#[test]
fn digit_string_candidate_window_has_homophones_and_raw_input() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "20030704");
    // 未開窗清單：目前音節（ㄢˋ）的同音候選 + 原始輸入都要在。
    let list = surfaces(&s);
    for homophone in ["按", "岸", "暗"] {
        assert!(
            list.iter().any(|surface| surface == homophone),
            "未開窗清單應有 ㄢˋ 同音候選 {homophone}，實際 {list:?}"
        );
    }
    assert!(
        list.iter().any(|surface| surface == "20030704"),
        "未開窗清單應有原始輸入 20030704，實際 {list:?}"
    );
    // 開候選窗（Down）：逐字元候選窗也要有原始輸入，且不止一個字。
    let opened = s.press(Key::new(KeyCode::Down, None, false));
    let window: Vec<&str> = opened
        .candidates
        .iter()
        .map(|candidate| candidate.surface.as_str())
        .collect();
    assert!(
        window.len() > 1,
        "開窗後候選應多於一個（同音字），實際 {window:?}"
    );
    assert!(
        window.contains(&"20030704"),
        "開窗後應有原始輸入候選 20030704，實際 {window:?}"
    );
    // 選原始輸入：整串變回 20030704。
    if let Some(index) = opened
        .candidates
        .iter()
        .position(|candidate| candidate.surface == "20030704")
    {
        s.choose_candidate(index).expect("套用原始輸入候選");
    }
    assert_eq!(s.commit(), "20030704", "選原始輸入後整串應變回 20030704");
}
