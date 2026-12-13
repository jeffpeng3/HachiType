//! 注音 lane 打數字串 `20030704`：unit 要逐音節保留按鍵與讀音，候選窗要有
//! 目前音節（ㄢˋ）的同音候選與整段原始輸入 `20030704`；選原始輸入整串變回
//! 按鍵。模糊音選字後重開候選不能只剩自己。全部走引擎實際路徑
//! （`load_engine_data` → `Session::press`），用真實詞庫鎖住。

use ht_core::key::Key;
use ht_core::session::{DisplayUnitMeta, Session};
use ht_core::KeyCode;
use ht_core::Mode;

mod support;

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn down() -> Key {
    key(KeyCode::Down)
}

fn escape() -> Key {
    key(KeyCode::Escape)
}

fn base(data: &ht_engine::loader::EngineData) -> Session {
    let mut config = data.session_config(Mode::Mixed);
    config.max_candidates = 200;
    Session::new(config)
}

fn type_digits(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn type_reading(session: &mut Session, reading: &str) {
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 關掉還開著的候選窗（如果有），再按一次 `↓` 重新開啟。
fn reopen(session: &mut Session) -> Vec<String> {
    if session.snapshot().navigating {
        session.press(escape());
    }
    session.press(down());
    surfaces(session)
}

/// 數字串 `20030704` 的 unit provenance：每個音節保留實際按鍵與讀音，
/// 不退成 Unknown。
///
/// 畫面是 `ㄉㄢ俺ㄢ˙案`：ㄉㄢ（按鍵 `20`）與 ㄢ˙（按鍵 `07`）未轉換、
/// 照注音符號顯示；ㄢˇ→俺（按鍵 `03`）、ㄢˋ→案（按鍵 `04`）已轉成漢字。
#[test]
fn digit_run_units_keep_keys_and_reading() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "20030704");
    let units: Vec<(&str, &str, Option<&str>, DisplayUnitMeta)> = s
        .units()
        .iter()
        .map(|unit| {
            (
                unit.surface.as_str(),
                unit.keys.as_str(),
                unit.reading.as_deref(),
                unit.meta,
            )
        })
        .collect();
    assert_eq!(
        units,
        vec![
            ("ㄉ", "2", Some("ㄉ"), DisplayUnitMeta::Zhuyin),
            ("ㄢ", "0", Some("ㄢ"), DisplayUnitMeta::Zhuyin),
            ("俺", "03", Some("ㄢˇ"), DisplayUnitMeta::Han),
            ("ㄢ", "0", Some("ㄢ"), DisplayUnitMeta::Zhuyin),
            ("˙", "7", Some("˙"), DisplayUnitMeta::Zhuyin),
            ("案", "04", Some("ㄢˋ"), DisplayUnitMeta::Han),
        ],
        "每個 unit 要保留所屬音節的實際按鍵與讀音"
    );
}

/// 打完 `20030704` 按 ↓：候選窗要有目前音節（ㄢˋ）的同音候選與整段原始
/// 輸入 `20030704`。
#[test]
fn digit_run_window_has_homophones_and_raw_input() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "20030704");
    let snap = s.press(down());
    assert!(snap.navigating, "↓ 要開候選窗");
    let list = surfaces(&s);
    for want in ["按", "岸", "暗", "黯"] {
        assert!(
            list.iter().any(|item| item == want),
            "ㄢˋ 的同音候選 {want:?} 應在清單：{list:?}"
        );
    }
    assert!(
        list.iter().any(|item| item == "20030704"),
        "整段原始輸入 20030704 應在清單：{list:?}"
    );
}

/// 選「原始輸入」`20030704`：整串要變回按鍵字面。
#[test]
fn digit_run_choose_raw_input_restores_whole_run() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "20030704");
    s.press(down());
    let list = surfaces(&s);
    let index = list
        .iter()
        .position(|item| item == "20030704")
        .unwrap_or_else(|| panic!("找不到原始輸入候選 20030704：{list:?}"));
    let snap = s.choose_candidate(index).expect("套用候選");
    assert_eq!(snap.preedit, "20030704", "選原始輸入後整串要變回按鍵");
}

/// 模糊音（ㄗ/ㄓ）：打 `ㄗㄨㄥ` 選模糊候選「中」後重開候選窗，候選數
/// >1，含剛選的字與其他 ㄓㄨㄥ 同音字。
#[test]
fn fuzzy_choice_reopen_keeps_homophones() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_reading(&mut s, "ㄗㄨㄥ");
    s.press(down());
    let list = surfaces(&s);
    let index = list
        .iter()
        .position(|item| item == "中")
        .unwrap_or_else(|| panic!("模糊音候選 中 應在清單：{list:?}"));
    s.choose_candidate(index).expect("套用候選");
    let list = reopen(&mut s);
    assert!(list.len() > 1, "選字後重開候選不能只剩自己：{list:?}");
    assert!(
        list.iter().any(|item| item == "中"),
        "重開後仍要有剛選的 中：{list:?}"
    );
    assert!(
        list.iter()
            .any(|item| ["諄", "鍾", "忠", "鐘", "終"].contains(&item.as_str())),
        "重開後要有其他 ㄓㄨㄥ 同音字：{list:?}"
    );
}
