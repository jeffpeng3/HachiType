//! settle 重解後，整句重解的 top-1 與 stateless 整句解碼一致。
//!
//! 任務 zh-settle：在 settle（停頓）與下一鍵之前套用「整句重解」；開啟＋同步
//! flush 後，composition 等於同一串讀音的 stateless `nbest`。原本視窗解碼與
//! stateless 的 3 題分歧（`/tmp/opencode/parity-stateless-result.md`）已由
//! settle 重解修正：這支測試改驗「兩條路徑一致」。
//!
//! 兩層驗證：
//!
//! 1. **核心解碼**：`redecode_full`（settle 用的整句 `nbest`，與
//!    `stateless_top1` 同詞典／ctx／LM／beam）對 3 題都等於正解。這層不依賴
//!    Session。
//! 2. **Session 整合**：3 題都用 `type_reading`＋`zh_settle_flush()`，
//!    `preedit()` 等於正解。無聲調音節（ㄕ／ㄓ，用空白補一聲）不再把注音
//!    lane 交回混打：長句中途 `ㄕㄟ` 的按鍵 `go` 不會被英文原型詞搶走。
//!
//! canary：`enabled=false`（或拿掉 flush）時，120／56 的 `preedit` 回到視窗
//! 解碼結果（與正解不同），證明非同步重解真的有作用。
//!
//! 機制、參數與防護見 `docs/port/decoder.md`「注音 settle 整句重解」與
//! `docs/port/testing.md`「視窗解碼與 stateless n-best」（更新後）。

use std::sync::Arc;
use std::time::Duration;

use ht_core::candidate::LearningHint;
use ht_core::decode::{Decoder, Locks, DEFAULT_BEAM};
use ht_core::lattice::Lattice;
use ht_core::score::LmScorer;
use ht_core::session::{redecode_full, Session, SettleRequest, ZhSettleConfig};
use ht_core::{Key, Mode};

mod support;

/// 一題：評測集 id、讀音、正解（stateless top1 應等於它）。
struct Case {
    id: &'static str,
    reading: &'static str,
    gold: &'static str,
}

/// 2026-12-12 診斷的 3 題（`/mnt/work/jc/eval/bopomola`，lm `ed41faf9`）。
/// 視窗解碼時 120／56 兩題的 Session 顯示與正解不同（前綴釘住）；settle 重解後
/// 一致。57 在無聲調修正後於視窗即正確。
const CASES: &[Case] = &[
    Case {
        id: "dev/user-reported/120",
        reading: "ㄕㄨㄛ ㄕˋ ㄊㄚ ㄗㄨㄛˋ ㄉㄜ˙ ㄧ ㄐㄧㄢˋ ㄅㄨˋ ㄕㄨˇ ㄐㄧㄠˇ ㄅㄣˇ",
        gold: "說是他做的一鍵部署腳本",
    },
    Case {
        id: "dev/homophones/56",
        reading: "ㄨㄛˇ ㄨㄣˋ ㄉㄠˋ ㄌㄜ˙ ㄗㄨㄟˋ ㄒㄧㄣ ㄉㄜ˙ ㄒㄧㄠ ㄒㄧˊ",
        gold: "我問到了最新的消息",
    },
    Case {
        id: "dev/homophones/57",
        reading: "ㄌㄠˇ ㄕ ㄨㄣˋ ㄉㄠˋ ㄕㄟˊ ㄓ ㄉㄠˋ ㄉㄚˊ ㄢˋ",
        gold: "老師問道誰知道答案",
    },
];

/// stateless 整句解碼的 top1；重現 `ht-cli bench` 的
/// `ZhConverter::nbest(reading, 32)` 呼叫列（同詞典／ctx／LM／beam／評分器，
/// `crates/ht-cli/src/converter.rs`）。
fn stateless_top1(data: &ht_engine::loader::EngineData, reading: &str) -> Option<String> {
    let resources = &data.zh;
    let syllables = ht_core::zh::syllable::parse_reading(reading);
    if syllables.is_empty() {
        return None;
    }
    let units: Vec<&str> = syllables.iter().map(|s| s.as_str()).collect();
    let lattice = Lattice::build(&units, &resources.lexicon, &resources.ctx).ok()?;
    let scorer = resources
        .lm
        .as_deref()
        .filter(|lm| lm.bigrams() > 0)
        .map(|lm| LmScorer::new(&resources.ctx, lm));
    let (hypotheses, _) = match scorer.as_ref() {
        Some(scorer) => {
            let mut decoder = Decoder::new(&resources.lexicon, &resources.ctx).with_scorer(scorer);
            decoder.beam = DEFAULT_BEAM;
            decoder.nbest(&lattice, &Locks::new(), false, 32)
        }
        None => {
            let decoder = Decoder::new(&resources.lexicon, &resources.ctx);
            decoder.nbest(&lattice, &Locks::new(), false, 32)
        }
    };
    hypotheses.first().map(|hypothesis| hypothesis.text.clone())
}

/// settle 整句重解的 top1：用 `redecode_full`（settle 實際送進執行緒的解碼），
/// 讀音直接由 `parse_reading` 給（不經 Session；`type_reading` 的無聲調副作用
/// 已於無聲調修正中移除）。
/// 無 user 選字 → `locks` 空；測試預算設成不計算時間。
fn settle_top1(data: &ht_engine::loader::EngineData, reading: &str) -> Option<String> {
    let syllables = ht_core::zh::syllable::parse_reading(reading);
    if syllables.is_empty() {
        return None;
    }
    let readings: Vec<String> = syllables.iter().map(|s| s.as_str().to_string()).collect();
    let n = readings.len();
    let request = SettleRequest {
        readings,
        locks: Locks::new(),
        epoch: 0,
        n,
        lexicon: Arc::clone(&data.zh.lexicon),
        ctx: data.zh.ctx.clone(),
        lm: data.zh.lm.clone(),
        hint: Arc::new(LearningHint::none()),
        learning: false,
        rerank: None,
        max_candidates: 32,
        budget: Duration::from_secs(3600),
        left: String::new(),
        select: ht_core::zh::select::SelectOptions::default(),
    };
    redecode_full(&request).map(|result| result.surface)
}

/// 建一個啟用 settle 重解（同步、固定 cap 64）的 Session；與 `replay` 同參數。
fn settle_session(data: &ht_engine::loader::EngineData) -> Session {
    let mut config = data.session_config(Mode::Mixed);
    config.max_candidates = 32;
    config.learning = false;
    // 測試／CI：固定 cap 64、不做自適應、同步 flush。
    config.zh_settle = ZhSettleConfig::test_fixed();
    Session::new(config)
}

/// 逐鍵打完整串讀音；與 `replay_cmd::type_reading`／`zh_reading_rules.rs` 相同。
fn type_reading(session: &mut Session, reading: &str) {
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }
}

/// 核心解碼層：3 題的 settle 整句重解 top1 都等於 stateless top1＝正解。
#[test]
fn settle_redecode_matches_stateless() {
    // 與 `replay` 相同：日文神經模型與本測試無關，關掉避免多載一份模型。
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }
    let Some(data) = support::data() else {
        ht_testdata::skip_missing!("缺少測試資料：HT_TESTDATA");
    };
    // 資料根的 `models/` 會被 `load_engine_data` 裝上 zh-select，而
    // `Decoder::nbest` 內部會呼叫 `rerank_nbest` 重排。評測路徑
    // （`replay`／`bench`）為可重現都關掉模型；這裡一併關。
    ht_engine::loader::disable_select_model();

    for case in CASES {
        // stateless（評測路徑）：top1 必須等於正解。
        let stateless = stateless_top1(data, case.reading);
        assert_eq!(
            stateless.as_deref(),
            Some(case.gold),
            "{}：stateless n-best top1 應為 {:?}，實際 {:?}",
            case.id,
            case.gold,
            stateless.as_deref().unwrap_or("(無候選)"),
        );
        // settle 整句重解（核心解碼）：top1 等於 stateless＝正解。
        let settle = settle_top1(data, case.reading);
        assert_eq!(
            settle.as_deref(),
            stateless.as_deref(),
            "{}：settle 整句重解 top1 應等於 stateless {:?}，實際 {:?}",
            case.id,
            case.gold,
            settle.as_deref().unwrap_or("(無候選)"),
        );
    }
}

/// Session 整合層：3 題用 `type_reading`＋`zh_settle_flush()`，`preedit()`
/// 等於正解（stateless top1）。
#[test]
fn settle_session_flush_matches_stateless() {
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }
    let Some(data) = support::data() else {
        ht_testdata::skip_missing!("缺少測試資料：HT_TESTDATA");
    };
    ht_engine::loader::disable_select_model();

    for case in CASES {
        let mut session = settle_session(data);
        type_reading(&mut session, case.reading);
        let flushed = session.zh_settle_flush();
        assert!(flushed, "{}：settle flush 應套用", case.id);
        let preedit = session.preedit();
        assert_eq!(
            preedit, case.gold,
            "{}：開啟＋同步 flush 後 preedit 應等於 stateless top1 {:?}，實際 {:?}",
            case.id, case.gold, preedit,
        );
        let stats = session.zh_settle_stats().expect("settle 已啟用");
        assert!(stats.applied >= 1, "{}：applied 應至少 1", case.id);
    }
}

/// canary：`enabled=false`（拿掉重解）時，120／56 的 `preedit` 回到視窗
/// 解碼結果（與正解不同），證明非同步重解真的有作用。57 在注音 lane 修正後
/// 視窗解碼已經等於正解，沒有可當 canary 的錯誤視窗結果；它的覆蓋由
/// `settle_session_flush_matches_stateless` 與 `settle-eval grid` 提供。
#[test]
fn canary_without_redecode_keeps_window_result() {
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }
    let Some(data) = support::data() else {
        ht_testdata::skip_missing!("缺少測試資料：HT_TESTDATA");
    };
    ht_engine::loader::disable_select_model();

    for case in CASES {
        let mut config = data.session_config(Mode::Mixed);
        config.max_candidates = 32;
        config.learning = false;
        config.zh_settle.enabled = false;
        let mut session = Session::new(config);
        type_reading(&mut session, case.reading);
        let preedit = session.preedit();
        if case.id == "dev/homophones/57" {
            // 視窗解碼已等於正解；這是修正注音 lane 後的預期結果。
            assert_eq!(
                preedit, case.gold,
                "{}：關閉 settle 重解時視窗結果應已等於正解",
                case.id,
            );
        } else {
            // 視窗解碼的舊結果（與正解不同）；關閉時不變。
            assert_ne!(
                preedit, case.gold,
                "{}：關閉 settle 重解時 preedit 不應等於正解（應是視窗結果 {:?}）",
                case.id, preedit,
            );
        }
        assert!(
            session.zh_settle_stats().is_none(),
            "{}：關閉時不該有 settle 統計",
            case.id,
        );
    }
}
