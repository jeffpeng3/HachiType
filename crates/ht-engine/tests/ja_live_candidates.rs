//! `hachi` 在 ja-lane 逐字変換路徑要產生完整候選集，不是只剩 `8`。
//!
//! 需要 `HT_TESTDATA`；資料不存在時跳過。

use ht_core::session::{Session, SessionConfig};
use ht_core::{Key, KeyCode, Mode};
use ht_engine::config;
use ht_settings::settings::Settings;

mod support;

/// 走 `ht-engine` 真正的設定轉換：`primary_language = ja` → `ja_only = true`。
fn ja_primary_config() -> SessionConfig {
    let data = support::data().expect("呼叫端已確認測試資料存在");
    let goos = config::platform_goos();
    let mut settings = Settings::default_for_platform(goos);
    settings.primary_language = "ja".to_string();
    let effective = config::effective(&settings, &config::Overrides::default(), goos);
    assert!(effective.ja_only, "日文主要語言要轉成 ja_only");
    config::session_config(data.session_config(Mode::Mixed), &effective)
}

fn hachi_surfaces(
    config: SessionConfig,
    idle_before_window: bool,
) -> (String, Vec<String>, Vec<String>, String, String) {
    let mut s = Session::new(config);
    for ch in "hachi".chars() {
        s.press(Key::char(ch, false));
    }
    if idle_before_window {
        // `ja_only` 逐鍵輸入時短讀音照既有延遲規則等停頓才轉；使用者停頓後
        // 畫面才顯示轉換結果，這裡用同一條公開入口模擬那次停頓。
        s.ja_live_idle();
    }
    let preedit = s.preedit();
    let before: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    s.press(Key::new(KeyCode::Down, None, false));
    let after: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    // 從開窗的清單裡挑非首選的日文詞，確認套用與 Enter 都正確。
    let index = s
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == "鉢")
        .expect("開窗清單要有 鉢");
    s.choose_candidate(index).expect("選 鉢 要能套用");
    let applied = s.preedit();
    s.press(Key::new(KeyCode::Enter, None, false));
    let committed = s.commit();
    (preedit, before, after, applied, committed)
}

/// 真引擎路徑：`load_engine_data` → `session_config(Mode::Mixed)` → 逐鍵
/// `Session::press`。預設設定與日文主要語言（`ja_only`）設定都要在 `hachi`
/// 看到完整候選集，按 ↓ 開候選窗後也是同一組詞彙，且仍保留全形 `８`。
#[test]
fn hachi_real_engine_path_has_full_candidate_list() {
    if support::data().is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    }
    let data = support::data().expect("上面已確認存在");
    let configs = [
        ("default", data.session_config(Mode::Mixed), true, false),
        ("ja-primary", ja_primary_config(), false, true),
    ];
    for (name, config, exact_before, idle_before_window) in configs {
        let (preedit, before, after, applied, committed) =
            hachi_surfaces(config, idle_before_window);
        assert_eq!(preedit, "8", "{name}: hachi 預覽字面");
        let expected = ["8", "鉢", "ハチ", "蜂", "は血"];
        let before_refs: Vec<&str> = before.iter().map(String::as_str).collect();
        if exact_before {
            assert_eq!(
                before_refs, expected,
                "{name}: 打完 hachi 的候選清單：{before_refs:?}"
            );
        } else {
            // `config::session_config` 把 `max_candidates` 設成 production
            // 預設（200），清單更長；前五項仍要是既有契約的這五條。
            assert_eq!(
                &before_refs[..expected.len()],
                expected,
                "{name}: 打完 hachi 的候選清單前五項：{before_refs:?}"
            );
        }
        let after_refs: Vec<&str> = after.iter().map(String::as_str).collect();
        for want in expected {
            assert!(
                after_refs.contains(&want),
                "{name}: 按 ↓ 開候選窗的清單缺 {want}：{after_refs:?}"
            );
        }
        assert!(
            after_refs.contains(&"８"),
            "{name}: ↓ 開窗仍要保留全形 ８：{after_refs:?}"
        );
        assert_eq!(applied, "鉢", "{name}: 選 鉢 後的 preedit");
        assert_eq!(committed, "鉢", "{name}: 選 鉢 後 Enter 送出");
    }
}

/// 日文 lane 尾端字面空白不能進候選 target：`hachi` + Space + ↓ 選
/// `鉢`／`8`／`８` 都要保留原本的空白，候選字面也不得帶尾端空白。
#[test]
fn hachi_space_candidates_preserve_trailing_literal_space() {
    if support::data().is_none() {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    }
    let data = support::data().expect("上面已確認存在");
    let configs = [
        ("default", data.session_config(Mode::Mixed), false),
        ("ja-primary", ja_primary_config(), true),
    ];
    let expected = ["8", "鉢", "ハチ", "蜂", "は血"];
    for (name, config, idle_before_space) in configs {
        for spaces in [" ", "  "] {
            for target in ["鉢", "8", "８"] {
                let mut s = Session::new(config.clone());
                for ch in "hachi".chars() {
                    s.press(Key::char(ch, false));
                }
                if idle_before_space {
                    s.ja_live_idle();
                }
                for ch in spaces.chars() {
                    s.press(Key::char(ch, false));
                }
                let before = format!("8{spaces}");
                assert_eq!(s.preedit(), before, "{name}: 前置 preedit");
                s.press(Key::new(KeyCode::Down, None, false));
                let list: Vec<&str> = s
                    .candidates()
                    .iter()
                    .map(|candidate| candidate.surface.as_str())
                    .collect();
                for want in expected {
                    assert!(
                        list.contains(&want),
                        "{name} {spaces:?}: ↓ 清單缺 {want}：{list:?}"
                    );
                }
                assert!(
                    list.contains(&"８"),
                    "{name} {spaces:?}: ↓ 清單缺全形 ８：{list:?}"
                );
                assert!(
                    list.iter()
                        .all(|surface| !surface.chars().any(char::is_whitespace)),
                    "{name} {spaces:?}: 候選字面不得含尾端空白：{list:?}"
                );
                let index = list
                    .iter()
                    .position(|surface| *surface == target)
                    .unwrap_or_else(|| panic!("{name} {spaces:?}: ↓ 清單缺 {target}：{list:?}"));
                s.choose_candidate(index).expect("候選要能套用");
                assert_eq!(
                    s.preedit(),
                    format!("{target}{spaces}"),
                    "{name} {spaces:?}: 套用 {target} 後要保留尾端空白"
                );
                s.press(Key::new(KeyCode::Enter, None, false));
                assert_eq!(
                    s.commit(),
                    format!("{target}{spaces}"),
                    "{name} {spaces:?}: Enter 要送出 {target} 加原本空白"
                );
            }
        }
    }
}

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
