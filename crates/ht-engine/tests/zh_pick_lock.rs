//! 分段選字鎖定（zh-pick-lock）：手選的音節在後續選字後必須保持選定的字面，
//! 不得退回注音符號。
//!
//! 走引擎實際路徑（`load_engine_data` → `Session::press`）。
//! 需要 `HT_TESTDATA`；資料不存在時跳過。

use ht_core::key::Key;
use ht_core::session::Session;
use ht_core::KeyCode;
use ht_core::Mode;

mod support;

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

fn arrow_left(session: &mut Session) {
    session.press(Key::new(KeyCode::ArrowLeft, None, false));
}

fn down(session: &mut Session) {
    session.press(Key::new(KeyCode::Down, None, false));
}

fn pick(session: &mut Session, want: &str) {
    let list: Vec<String> = session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    let index = list
        .iter()
        .position(|surface| surface == want)
        .unwrap_or_else(|| panic!("找不到候選 {want}：{list:?}"));
    session
        .choose_candidate(index)
        .unwrap_or_else(|| panic!("套用候選 {want} 失敗"));
}

/// `20030704` → 選 20 的候選（原始輸入 `20`）→ 選 03 的候選（`俺`）→
/// 第一個仍是選的 `20`，不得退回注音符號 `ㄉㄢ`。
///
/// Negative control：修正前 `20` 會在第二次選字後被重解成 `ㄉㄢ`（紅）。
#[test]
fn digit_run_raw_pick_survives_next_pick() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "20030704");
    assert_eq!(s.preedit(), "ㄉㄢ俺ㄢ˙案", "打完 20030704 的預設顯示");
    // 游標移到第一個音節（ㄉㄢ，rune 0）：Left x6。
    for _ in 0..6 {
        arrow_left(&mut s);
    }
    down(&mut s);
    // 選 20 的原始輸入候選。
    pick(&mut s, "20");
    assert_eq!(s.preedit(), "20俺ㄢ˙案", "選 20 後該音節要固定成原始輸入");
    // 游標已在 俺（rune 2）：直接開窗選 03 的候選。
    down(&mut s);
    pick(&mut s, "俺");
    assert_eq!(
        s.preedit(),
        "20俺ㄢ˙案",
        "第二次選字後，第一次選好的 20 不得退回注音符號 ㄉㄢ"
    );
}

/// 混打 lane 手選漢字後重開候選窗：`hello` ＋ `su3`（ㄋㄧˇ）選「你」，
/// 再按 ↓ 仍要有同音候選與原始按鍵 `su3`，不能因 typed 切片變成漢字而退成
/// 只剩字面。
#[test]
fn mixed_lane_han_pick_reopen_keeps_homophones() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "hellosu3");
    down(&mut s);
    pick(&mut s, "你");
    assert!(
        s.preedit().ends_with('你'),
        "手選後畫面要有你：{:?}",
        s.preedit()
    );
    down(&mut s);
    let list: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    assert!(
        list.iter().any(|surface| surface == "su3"),
        "重開候選要保留原始按鍵 su3：{list:?}"
    );
    let han_count = list
        .iter()
        .filter(|surface| {
            surface
                .chars()
                .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
        })
        .count();
    assert!(
        han_count >= 2,
        "重開要保留其他同音漢字，不能只剩選的字與原始按鍵：{list:?}"
    );
}

/// 選非原始輸入的漢字候選（丹）後再選 03 的候選：第一個仍是丹。
///
/// 與 `digit_run_raw_pick_survives_next_pick` 同一個行為契約（手選音節固定），
/// 但走漢字候選路徑（`picked_zh`，修正前已綠）；當迴歸保衛，確認本修法改動
/// `apply_typed_action` 的 `literal_spans` 處理沒有弄壞漢字手選路徑。
///
/// 第一個音節要用空白補一聲完成：沒打聲調的注音不是完整音節，候選窗只有
/// 字面（見 `tone_contract.rs`），不能拿未完成注音當漢字候選的來源。
#[test]
fn digit_run_han_pick_survives_next_pick() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let mut s = base(data);
    type_digits(&mut s, "20");
    s.press(Key::new(KeyCode::Space, None, false));
    type_digits(&mut s, "030704");
    assert_eq!(
        s.preedit(),
        "單俺ㄢ˙案",
        "打完 20 ＋空白＋030704 的預設顯示"
    );
    for _ in 0..6 {
        arrow_left(&mut s);
    }
    down(&mut s);
    // 選 ㄉㄢ 的漢字候選 丹（非首選；首選是 單）。
    pick(&mut s, "丹");
    let after_first = s.preedit();
    assert!(
        after_first.starts_with("丹"),
        "選 丹 後第一個音節要是 丹：{after_first:?}"
    );
    down(&mut s);
    pick(&mut s, "俺");
    assert!(
        s.preedit().starts_with("丹"),
        "第二次選字後，第一次選好的 丹 不得被蓋掉：{:?}（第一次後 {after_first:?}）",
        s.preedit()
    );
}
