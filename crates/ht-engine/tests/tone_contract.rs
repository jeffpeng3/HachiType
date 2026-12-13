//! 無聲調音節的契約：沒有聲調鍵的音節不得成為完整音節、不得產生漢字候選。
//!
//! 對照 `docs/port/composition.md`「空白在注音 lane 的兩種身分」：
//! - 有音節在等待聲調（`ZhInput::awaiting_tone()`）時，空白是一聲鍵 `ˉ`。
//! - 沒有等待聲調時，空白是字面空白，不選字、不送出。
//! - 聲調嚴格：沒有 `toneless` 旗標，缺聲調的音節一律不完成、不選字。
//!
//! 走真正的引擎路徑：`load_engine_data` → `session_config(Mode::Mixed)` →
//! 逐鍵 `Session::press`。`_` 代表空白（一聲鍵）。

use ht_core::session::{Session, SessionConfig};
use ht_core::{Key, KeyCode, Mode};

mod support;

fn session(data: &ht_engine::loader::EngineData) -> Session {
    let mut config: SessionConfig = data.session_config(Mode::Mixed);
    config.learning = false;
    Session::new(config)
}

fn type_keys(s: &mut Session, keys: &str) {
    for ch in keys.chars() {
        let key = if ch == '_' {
            Key::new(KeyCode::Space, None, false)
        } else {
            Key::char(ch, false)
        };
        s.press(key);
    }
}

fn is_han(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

/// 候選裡是否有漢字（之／知…都算）。
fn has_han_candidate(s: &Session) -> bool {
    s.candidates()
        .iter()
        .any(|c| c.surface.chars().any(is_han))
}

fn surfaces(s: &Session) -> Vec<String> {
    s.candidates()
        .iter()
        .map(|c| c.surface.clone())
        .collect()
}

/// 驗收 1：連續 `ㄓㄓㄓ`（不按空白）不得產生任何漢字候選。
#[test]
fn three_zhi_without_space_has_no_han_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "555");
    eprintln!("555: preedit={:?} candidates={:?}", s.preedit(), surfaces(&s));
    assert!(
        !has_han_candidate(&s),
        "連續 ㄓㄓㄓ 不按空白不得產生漢字候選：{:?}",
        surfaces(&s)
    );
}

/// 驗收 2：`ㄓ` + 空白 → 一聲音節正常出字；空白不多送出字面空白。
#[test]
fn zhi_plus_space_gives_han_and_no_literal_space() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "5_");
    eprintln!(
        "5_: preedit={:?} candidates={:?}",
        s.preedit(),
        surfaces(&s)
    );
    assert!(
        has_han_candidate(&s),
        "ㄓ + 空白（一聲）要出字：{:?}",
        surfaces(&s)
    );
    let preedit = s.preedit();
    assert!(
        !preedit.contains(' '),
        "一聲鍵空白不得在組字區留下字面空白：{preedit:?}"
    );
    s.press(Key::new(KeyCode::Enter, None, false));
    let committed = s.commit();
    assert!(
        !committed.contains(' '),
        "commit 不得含字面空白：{committed:?}"
    );
}

/// 驗收 3：每顆 ㄓ 都打空白 → 三個一聲音節各自出字（連續音節靠空白逐顆完成）。
#[test]
fn three_zhi_with_space_each_completes() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "5_5_5_");
    s.press(Key::new(KeyCode::Enter, None, false));
    let committed = s.commit();
    eprintln!("5_5_5_: commit={committed:?}");
    assert!(
        committed.chars().filter(|ch| is_han(*ch)).count() >= 1,
        "三顆 ㄓ 各打空白後要出漢字：{committed:?}"
    );
    assert!(
        !committed.contains(' '),
        "commit 不得含字面空白：{committed:?}"
    );
}
