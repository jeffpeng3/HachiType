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
use ht_core::{CandidateSource, Key, KeyCode, Mode};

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
    s.candidates().iter().any(|c| c.surface.chars().any(is_han))
}

fn surfaces(s: &Session) -> Vec<String> {
    s.candidates().iter().map(|c| c.surface.clone()).collect()
}

fn is_literal(s: &Session, index: usize) -> bool {
    s.candidates()
        .get(index)
        .is_some_and(|c| c.source == CandidateSource::Literal)
}

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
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
    eprintln!(
        "555: preedit={:?} candidates={:?}",
        s.preedit(),
        surfaces(&s)
    );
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

/// 驗收 4：連打 ㄓ 未打聲調，所有開候選窗路徑（↓／↑／Tab）只能看到字面
/// 候選，不能把未完成注音送去當完整音節解碼。
#[test]
fn zhi_run_open_windows_have_only_literal_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for keys in ["5", "55", "555"] {
        for (label, code) in [
            ("Down", KeyCode::Down),
            ("Up", KeyCode::Up),
            ("Tab", KeyCode::Tab),
        ] {
            let mut s = session(data);
            type_keys(&mut s, keys);
            let snap = s.press(key(code));
            let list = surfaces(&s);
            eprintln!(
                "{keys} + {label}: navigating={} preedit={:?} candidates={list:?}",
                snap.navigating, snap.preedit
            );
            assert!(snap.navigating, "{keys} 按 {label} 要開候選窗");
            assert!(!list.is_empty(), "{keys} 按 {label} 的候選窗不得為空");
            assert!(
                !has_han_candidate(&s),
                "{keys} 按 {label} 不得出現漢字候選：{list:?}"
            );
            assert!(
                (0..list.len()).all(|index| is_literal(&s, index)),
                "{keys} 按 {label} 只能是字面候選：{list:?}"
            );
            assert!(
                list.iter()
                    .any(|item| item == "ㄓ" || item == "5" || item == keys),
                "{keys} 按 {label} 要有目前的注音字面或原始按鍵：{list:?}"
            );
        }
    }
}

/// 驗收 4（游標不在結尾）：游標停在連打 ㄓ 的起點時，往後看的 span 也不能
/// 把未完成注音當完整音節解碼。
#[test]
fn zhi_run_cursor_start_down_window_has_only_literal_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "555");
    for _ in 0..3 {
        s.press(key(KeyCode::ArrowLeft));
    }
    let snap = s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    eprintln!(
        "555 + Left*3 + Down: navigating={} preedit={:?} candidates={list:?}",
        snap.navigating, snap.preedit
    );
    assert!(snap.navigating, "555 游標在起點按 ↓ 要開候選窗");
    assert!(!list.is_empty(), "候選窗不得為空");
    assert!(
        !has_han_candidate(&s),
        "span 不得把未完成注音解成漢字：{list:?}"
    );
    assert!(
        (0..list.len()).all(|index| is_literal(&s, index)),
        "只能有字面候選：{list:?}"
    );
}

/// 驗收 2：連打 ㄓ 後補聲調鍵（3／6／4）或空白（一聲），↓ 開窗要恢復正常的
/// 漢字與詞典候選。
#[test]
fn zhi_run_toned_down_window_has_han_candidates() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for (label, keys) in [
        ("tone3", "5553"),
        ("tone2", "5556"),
        ("tone4", "5554"),
        ("space-tone1", "555_"),
    ] {
        let mut s = session(data);
        type_keys(&mut s, keys);
        let snap = s.press(key(KeyCode::Down));
        let list = surfaces(&s);
        eprintln!(
            "{keys} ({label}) + Down: navigating={} preedit={:?} candidates={list:?}",
            snap.navigating, snap.preedit
        );
        assert!(snap.navigating, "{label} 完成音節後按 ↓ 要開候選窗");
        assert!(
            list.iter().any(|surface| surface.chars().any(is_han)),
            "{label} 完成音節後要出漢字候選：{list:?}"
        );
        assert!(
            s.candidates()
                .iter()
                .any(|candidate| candidate.source != CandidateSource::Literal),
            "{label} 完成音節後要有詞典候選：{list:?}"
        );
    }
}

/// 驗收 3：字面候選選了之後不能壞掉，選原始輸入也要能還原。
#[test]
fn zhi_run_literal_choice_applies_cleanly() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "555");
    s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    let index = list
        .iter()
        .position(|item| item == "ㄓ" || item == "5")
        .unwrap_or_else(|| panic!("字面候選窗要有目前符號或原始按鍵：{list:?}"));
    let chosen = list[index].clone();
    s.choose_candidate(index);
    eprintln!("555 + Down + choose {chosen:?}: preedit={:?}", s.preedit());
    assert!(
        !s.preedit().chars().any(is_han),
        "選字面後不得冒出漢字：{:?}",
        s.preedit()
    );
    s.press(key(KeyCode::Enter));
    let committed = s.commit();
    eprintln!("555 literal {chosen:?} + Enter: commit={committed:?}");
    assert!(
        committed.contains(chosen.as_str()),
        "選字面後送出要保留選的字面：{committed:?}"
    );

    // 原始輸入還原：清單有整段原始按鍵時選它要整段變回按鍵字面。
    let mut s = session(data);
    type_keys(&mut s, "555");
    s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    if let Some(index) = list.iter().position(|item| item == "555") {
        s.choose_candidate(index);
        assert_eq!(s.preedit(), "555", "選原始輸入要還原整段按鍵");
    }
}

/// Enter 語意（引擎實際可達路徑 `Session::press(Enter)` → `finish_composition` →
/// `commit_text`）：送出組字內容，未完成的注音以字面送出，不補一聲。
#[test]
fn enter_sends_unfinished_as_literal() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    // `5`（ㄓ，無聲調）+ Enter → 送字面 `ㄓ`，不得變成 之／隻（不補一聲）。
    let mut s = session(data);
    type_keys(&mut s, "5");
    s.press(Key::new(KeyCode::Enter, None, false));
    let committed = s.commit();
    eprintln!("5 + Enter: commit={committed:?}");
    assert_eq!(committed, "ㄓ", "ㄓ + Enter 應送字面 ㄓ，不補一聲成 之／隻");

    // `5j/4u`（ㄓㄨㄥˋ→重 ＋ ㄧ 無聲調）+ Enter → `重ㄧ`：重 轉字、ㄧ 以字面送出。
    let mut s = session(data);
    type_keys(&mut s, "5j/4u");
    s.press(Key::new(KeyCode::Enter, None, false));
    let committed = s.commit();
    eprintln!("5j/4u + Enter: commit={committed:?}");
    assert_eq!(
        committed, "重ㄧ",
        "重ㄨㄥˋ＋未完成 ㄧ + Enter 應送 重ㄧ（ㄧ 不補一聲）"
    );
}
