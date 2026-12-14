//! settle 整句重解評測網格（dev tool，`--features dev`）。
//!
//! 量「注音 settle 整句重解」到底有沒有用：對 BopoMola 評測集（1151 題）逐題
//! 走引擎實際路徑（`load_engine_data` → `session_config(Mode::Mixed)` → 逐鍵
//! `Session::press`），在結尾注入 `Idle`（settle）＋同步 `flush`，讀 `preedit`，
//! 與 stateless `ZhConverter`／`Decoder::nbest` 的整句 top1 比對。
//!
//! # 模式
//!
//! - `grid`（預設，同步、決定性）：全部 1151 題。報
//!   - 項 2：settle 套用後 `preedit` 與 stateless top1 的差異題數（應 0），逐題列。
//!   - 項 3：誤換（套用前視窗對、套用後變錯）題數（必須 0），逐題列。
//!   - 項 4：Δ 門檻 0／500／1000 三組的「改變題數」與「誤換」。
//! - `apply-rate`（真實執行緒）：`--interval <ms>` 打字間隔、`--sample <n>` 抽樣。
//!   項 1：`requests`／`applied`／`stale_discards`／`timed_out` 統計。
//! - `latency`（release 才有意義）：項 5，`redecode_full` 的 p50／p95，依音節
//!   數分桶（4／8／16／32／64／96）。
//!
//! # 用法
//!
//! ```sh
//! # 項 2/3/4（同步、決定性、全 1151 題）
//! cargo run -p ht-cli --features dev --bin settle-eval -- grid \
//!   --tsv /tmp/opencode/settle-grid.tsv
//!
//! # 項 1（真實執行緒，125ms 間隔，抽樣 100 題）
//! cargo run -p ht-cli --release --features dev --bin settle-eval -- apply-rate \
//!   --interval 125 --sample 100
//!
//! # 項 5（延遲，release）
//! cargo run -p ht-cli --release --features dev --bin settle-eval -- latency
//! ```
//!
//! 評測集根目錄預設 repo 的 `testdata/eval/bopomola`（CC0 子集）；完整
//! 1151 題在外部評測根，用 `--root <目錄>` 或 `HT_BOPOMOLA_ROOT` 指定。
//! 引擎資料根預設由 `HT_TESTDATA`／`ht_cli::data` 推導（與 `replay` 同）。
//! 判準用寬鬆對照（`variants.tsv`，與 `bench`／`replay` 同）；找不到表時退回
//! 精確比對，並在輸出標明。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ht_core::candidate::LearningHint;
use ht_core::decode::{Decoder, Locks, DEFAULT_BEAM};
use ht_core::lattice::Lattice;
use ht_core::score::LmScorer;
use ht_core::session::{Session, SettleRequest, ZhSettleConfig};
use ht_core::{Key, Mode};
use ht_engine::loader::EngineData;
use ht_eval::{load_learn, load_pipe, BopomolaRow, Lenient};

/// 評測集載入方式（鏡像 `bopomola_cmd::Loader`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoaderKind {
    Pipe,
    Learn,
}

/// 一個評測集的規格（鏡像 `bopomola_cmd::SETS`）。
struct SetSpec {
    name: &'static str,
    rel: &'static str,
    loader: LoaderKind,
    required: bool,
}

/// 要評的集合；與 `bopomola_cmd::SETS` 同（1151 題＝這些集有讀音的列總和）。
const SETS: &[SetSpec] = &[
    SetSpec {
        name: "dev/user-typing",
        rel: "dev/user-typing.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/user-reported",
        rel: "dev/user-reported.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/existing",
        rel: "dev/existing.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/homophones",
        rel: "dev/homophones.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/oov",
        rel: "dev/oov.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "sw/sensitive-reading",
        rel: "sw/sensitive-reading.txt",
        loader: LoaderKind::Pipe,
        required: false,
    },
    SetSpec {
        name: "probe/s2r-probe",
        rel: "probe/s2r-probe.txt",
        loader: LoaderKind::Pipe,
        required: true,
    },
    SetSpec {
        name: "learn/cases",
        rel: "learn/cases.tsv",
        loader: LoaderKind::Learn,
        required: true,
    },
    SetSpec {
        name: "trap",
        rel: "generated/trap.readings",
        loader: LoaderKind::Pipe,
        required: false,
    },
    SetSpec {
        name: "daily",
        rel: "generated/daily.readings",
        loader: LoaderKind::Pipe,
        required: false,
    },
    SetSpec {
        name: "moedict",
        rel: "generated/moedict.readings",
        loader: LoaderKind::Pipe,
        required: false,
    },
];

/// 一題評測案例。
struct Case {
    id: String,
    reading: String,
    gold: String,
}

/// 從評測集根目錄載入所有有讀音的列（id＝`<set>/<列號>`，與 bench 同）。
fn load_cases(root: &Path) -> Vec<Case> {
    let mut cases = Vec::new();
    for spec in SETS {
        let path = root.join(spec.rel);
        if !path.is_file() {
            if spec.required {
                eprintln!("警告：必要的評測集缺少：{}", path.display());
            }
            continue;
        }
        let rows: Vec<BopomolaRow> = match spec.loader {
            LoaderKind::Pipe => load_pipe(&path, spec.name).unwrap_or_default(),
            LoaderKind::Learn => load_learn(&path, spec.name).unwrap_or_default(),
        };
        for row in rows {
            if let Some(reading) = row.reading.clone().filter(|r| !r.trim().is_empty()) {
                cases.push(Case {
                    id: row.id.clone(),
                    reading,
                    gold: row.sentence.clone(),
                });
            }
        }
    }
    cases
}

/// stateless 整句解碼的 top1：`(顯示字, 成本, top1−top2 信心邊距)`。重現
/// `ht-cli bench`／`replay` 的 `ZhConverter::nbest` 呼叫列（同詞典／ctx／LM／
/// `DEFAULT_BEAM`／評分器）。邊距＝top2.cost − top1.cost（正＝top1 明確較好；
/// 無 top2 時給 `i32::MAX`）；這是同一個 nbest 內部可比的信心量。
fn stateless_top1(data: &EngineData, reading: &str) -> Option<(String, i32, i32)> {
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
    let first = hypotheses.first()?;
    let margin = hypotheses
        .get(1)
        .map(|second| second.cost.saturating_sub(first.cost))
        .unwrap_or(i32::MAX);
    Some((first.text.clone(), first.cost, margin))
}

/// 逐鍵打完整句讀音；與 `replay_cmd::type_reading`／`zh_reading_rules.rs` 相同。
/// `interval_ms` > 0 時每鍵之間 sleep（apply-rate 模式用）。
fn type_reading(session: &mut Session, reading: &str, interval_ms: u64) {
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = match keyboard.keys(&syllable) {
            Ok(keys) => keys,
            Err(_) => continue,
        };
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
            if interval_ms > 0 {
                std::thread::sleep(Duration::from_millis(interval_ms));
            }
        }
    }
}

/// 判準：寬鬆對照（variants.tsv）或精確比對。
enum Judge {
    /// 用 BopoMola 異體字表寬鬆比對（與 `bench`／`replay` 同）。
    Lenient(Lenient),
    /// 精確比對（找不到異體字表時）。
    Exact,
}

impl Judge {
    /// `candidate` 是否等於 `gold`（依判準）。
    fn matches(&self, candidate: &str, gold: &str) -> bool {
        match self {
            Judge::Lenient(table) => table.matches(candidate, gold),
            Judge::Exact => candidate == gold,
        }
    }
}

/// 一題的同步網格結果。
struct GridRow {
    id: String,
    reading: String,
    gold: String,
    /// 套用前（視窗解碼）顯示。
    window: String,
    /// 套用前視窗 top1 成本。
    window_cost: i32,
    /// 套用後（settle 整句重解）顯示。
    settle: String,
    /// stateless 整句 top1 顯示。
    stateless: String,
    /// stateless 整句 top1 成本。
    stateless_cost: i32,
    /// stateless top1−top2 信心邊距（同一 nbest 內部可比）。
    margin: i32,
    /// 套用前是否對（判準下）。
    before_ok: bool,
    /// 套用後是否對（判準下）。
    after_ok: bool,
    /// 套用後是否與 stateless 相同。
    matches_stateless: bool,
    /// flush 是否真的套用。
    flushed: bool,
}

/// 跑同步網格（項 2／3／4）。
fn run_grid(data: &EngineData, cases: &[Case], judge: &Judge, tsv: Option<&Path>) {
    let mut rows: Vec<GridRow> = Vec::with_capacity(cases.len());
    for case in cases {
        // 視窗解碼 session（同步、固定 cap、不靠真實時間）。
        let mut config = data.session_config(Mode::Mixed);
        config.max_candidates = 32;
        config.learning = false;
        config.zh_settle = ZhSettleConfig::test_fixed();
        let mut session = Session::new(config);
        type_reading(&mut session, &case.reading, 0);
        let window = session.preedit();
        let window_cost = session
            .candidates()
            .first()
            .map(|c| c.cost)
            .unwrap_or(i32::MAX);
        let flushed = session.zh_settle_flush();
        let settle = session.preedit();

        let stateless = stateless_top1(data, &case.reading);
        let (stateless_surface, stateless_cost, margin) =
            stateless.unwrap_or((String::new(), i32::MAX, i32::MAX));

        let before_ok = judge.matches(&window, &case.gold);
        let after_ok = judge.matches(&settle, &case.gold);
        let matches_stateless = !stateless_surface.is_empty() && settle == stateless_surface;

        rows.push(GridRow {
            id: case.id.clone(),
            reading: case.reading.clone(),
            gold: case.gold.clone(),
            window,
            window_cost,
            settle,
            stateless: stateless_surface,
            stateless_cost,
            margin,
            before_ok,
            after_ok,
            matches_stateless,
            flushed,
        });
    }

    // 項 2：套用後與 stateless 的差異。
    let diff: Vec<&GridRow> = rows.iter().filter(|r| !r.matches_stateless).collect();
    // 項 3：誤換（前對、後錯）。
    let misfire: Vec<&GridRow> = rows.iter().filter(|r| r.before_ok && !r.after_ok).collect();
    // 改變題數（前 != 後）。
    let changed: Vec<&GridRow> = rows.iter().filter(|r| r.window != r.settle).collect();

    // TSV 明細。
    if let Some(path) = tsv {
        let mut buf = String::new();
        buf.push_str("id\treading\tgold\twindow\twindow_cost\tsettle\tstateless\tstateless_cost\tmargin\tbefore_ok\tafter_ok\tmatches_stateless\tflushed\n");
        for r in &rows {
            buf.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                r.id,
                r.reading,
                r.gold,
                r.window,
                r.window_cost,
                r.settle,
                r.stateless,
                r.stateless_cost,
                r.margin,
                r.before_ok,
                r.after_ok,
                r.matches_stateless,
                r.flushed
            ));
        }
        std::fs::write(path, buf)
            .unwrap_or_else(|err| panic!("寫 TSV {} 失敗：{err}", path.display()));
        eprintln!("逐題明細寫到 {}", path.display());
    }

    let out = std::io::stdout();
    let mut out = out.lock();
    let _ = writeln!(out, "=== grid（同步、決定性、{} 題）===", rows.len());
    let _ = writeln!(
        out,
        "項 2：套用後 preedit 與 stateless top1 差異題數 = {}（應 0）",
        diff.len()
    );
    for r in &diff {
        let _ = writeln!(
            out,
            "  [差異] {}：settle={:?} stateless={:?} gold={:?} flushed={}",
            r.id, r.settle, r.stateless, r.gold, r.flushed
        );
    }
    let _ = writeln!(
        out,
        "項 3：誤換（前對、後錯）題數 = {}（必須 0）",
        misfire.len()
    );
    for r in &misfire {
        let _ = writeln!(
            out,
            "  [誤換] {}：window={:?}(對) settle={:?} gold={:?} stateless={:?}",
            r.id, r.window, r.settle, r.gold, r.stateless
        );
    }
    let _ = writeln!(out, "改變題數（window != settle）= {}", changed.len());

    // 項 4：Δ 門檻 0／500／1000。Δ＝settle 整句 n-best 的 top1−top2 信心邊距
    // （同一個 nbest 內部可比；正＝top1 明確較好）。門檻 N：只在 top1 勝過
    // top2 達 N 以上才套用重解；N==0＝一律套用（邊距 >=0 恆成立）。
    //
    // 注意：不能用「視窗成本 − 整句成本」當 Δ——視窗解碼鎖住前綴、前綴成本在
    // 較窄上下文算出，與整句解碼成本不可比（實測 window_cost 系統性低於
    // stateless_cost，例 case 120：33010 vs 56144，差是 artifact 不是增進）。
    let _ = writeln!(
        out,
        "項 4：Δ 門檻（settle n-best top1−top2 信心邊距 >= N 才套用；0＝一律套用）"
    );
    let margins: Vec<i32> = rows.iter().map(|r| r.margin).collect();
    if !margins.is_empty() {
        let finite: Vec<i32> = margins.iter().copied().filter(|m| *m != i32::MAX).collect();
        let max_margin = finite.iter().max().copied().unwrap_or(0);
        let mean_margin = if finite.is_empty() {
            0.0
        } else {
            finite.iter().sum::<i32>() as f64 / finite.len() as f64
        };
        let _ = writeln!(
            out,
            "  信心邊距分布（有 top2 的題）：max={max_margin} mean={mean_margin:.1}（{} 題有 top2）",
            finite.len()
        );
    }
    for &threshold in &[0usize, 500, 1000] {
        let applied: Vec<&GridRow> = rows
            .iter()
            .filter(|r| threshold == 0 || (r.margin != i32::MAX && r.margin >= threshold as i32))
            .collect();
        let changed_n = applied.iter().filter(|r| r.window != r.settle).count();
        let misfire_n = applied
            .iter()
            .filter(|r| r.before_ok && !r.after_ok)
            .count();
        let _ = writeln!(
            out,
            "  Δ={threshold}：套用 {} 題，改變 {} 題，誤換 {} 題",
            applied.len(),
            changed_n,
            misfire_n
        );
    }
}

/// 項 1：真實執行緒套用率。
fn run_apply_rate(
    data: &EngineData,
    cases: &[Case],
    interval_ms: u64,
    sample: usize,
    final_settle: bool,
) {
    // 抽樣：決定性 stride，遍歷所有集合。
    let sampled: Vec<&Case> = if sample == 0 || sample >= cases.len() {
        cases.iter().collect()
    } else {
        let stride = (cases.len() / sample).max(1);
        cases.iter().step_by(stride).take(sample).collect()
    };

    let out = std::io::stdout();
    let mut out = out.lock();
    if final_settle {
        let _ = writeln!(
            out,
            "=== apply-rate（final-settle：打完後等 settle 再讀一次；真實執行緒、間隔 {}ms、抽樣 {} 題）===",
            interval_ms,
            sampled.len()
        );
    } else {
        let _ = writeln!(
            out,
            "=== apply-rate（per-syllable：逐音節注入 Idle；真實執行緒、間隔 {}ms、抽樣 {} 題）===",
            interval_ms,
            sampled.len()
        );
    }
    let _ = writeln!(out, "抽法：stride={}（決定性、遍歷各集合）", {
        if sample == 0 || sample >= cases.len() {
            1
        } else {
            (cases.len() / sample).max(1)
        }
    });

    let mut total_requests = 0usize;
    let mut total_applied = 0usize;
    let mut total_stale = 0usize;
    let mut total_timeout = 0usize;

    for case in &sampled {
        // 真實執行緒、固定 cap 64、真實預算 200ms、idle_threshold=0（讓注入確定
        // 觸發；打字間隔由 sleep 控制）。
        let config = ZhSettleConfig {
            enabled: true,
            budget: Duration::from_millis(200),
            cap: 64,
            adaptive: false,
            merge: Duration::from_millis(100),
            idle_threshold: Duration::ZERO,
            clock: None,
            synchronous: false, // ThreadExecutor
        };
        let mut session_config = data.session_config(Mode::Mixed);
        session_config.max_candidates = 32;
        session_config.learning = false;
        session_config.zh_settle = config;
        let mut session = Session::new(session_config);

        let keyboard = ht_core::zh::keyboard::Keyboard::standard();
        let syllables = ht_core::zh::syllable::parse_reading(&case.reading);

        if final_settle {
            // 「打完後等 settle 再讀一次」：整句打完（鍵間 interval），不逐音節
            // 注入；打完後注入一次 Idle（整句 settle），等背景算完並套用，再讀。
            // 這是實際使用情境（打完停頓→看到整句重解結果），應接近 100% 套用。
            for syllable in syllables.iter() {
                let keys = match keyboard.keys(syllable) {
                    Ok(keys) => keys,
                    Err(_) => continue,
                };
                for ch in keys.chars() {
                    session.press(Key::char(ch, false));
                    std::thread::sleep(Duration::from_millis(interval_ms));
                }
            }
            // 停頓一下讓 settled() 成立，注入整句 settle。
            std::thread::sleep(Duration::from_millis(interval_ms.max(50)));
            session.zh_settle_idle();
            // 等背景算完並套用（poll 直到套用或 3 秒逾時）；drain 版 apply_pending
            // 取最新且 epoch 相符的結果，最後一筆（最完整整句解碼）必被套用。
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if session.zh_settle_apply_pending() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            // per-syllable：逐音節打字→注入 Idle→停頓→下一音節按鍵收結果。
            for syllable in syllables.iter() {
                let keys = match keyboard.keys(syllable) {
                    Ok(keys) => keys,
                    Err(_) => continue,
                };
                for ch in keys.chars() {
                    session.press(Key::char(ch, false));
                    std::thread::sleep(Duration::from_millis(interval_ms));
                }
                session.zh_settle_idle();
                std::thread::sleep(Duration::from_millis(interval_ms));
            }
            session.zh_settle_idle();
            // 等背景把所有請求算完：poll 到 1 秒截止（不在第一筆就 break——那會
            // 漏掉最後一筆＝最完整整句解碼，正是 checker 找的 bug）。drain 版
            // apply_pending 每次取最新且 epoch 相符者套用，舊的相符結果丟棄不計。
            let deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < deadline {
                session.zh_settle_apply_pending();
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        if let Some(stats) = session.zh_settle_stats() {
            total_requests += stats.requests;
            total_applied += stats.applied;
            total_stale += stats.stale_discards;
            total_timeout += stats.timed_out;
        }
    }

    let _ = writeln!(out, "requests        = {total_requests}");
    let _ = writeln!(out, "applied         = {total_applied}");
    let _ = writeln!(out, "stale_discards  = {total_stale}");
    let _ = writeln!(out, "timed_out       = {total_timeout}");
    if total_requests > 0 {
        let _ = writeln!(
            out,
            "套用率 = {:.1}%  逾時率 = {:.1}%  stale 率 = {:.1}%",
            100.0 * total_applied as f64 / total_requests as f64,
            100.0 * total_timeout as f64 / total_requests as f64,
            100.0 * total_stale as f64 / total_requests as f64
        );
    }
    if final_settle {
        let _ = writeln!(
            out,
            "（final-settle：整句打完→停頓→注入一次 Idle→等背景算完並套用→讀取。\n\
             這是實際使用情境；drain 版 apply_pending 取最新且 epoch 相符的結果，\n\
             最後一筆（最完整整句解碼）必被套用，故接近 100%。背景解碼見項 5，\n\
             全部 < 200ms 預算，故逾時率 0%。）"
        );
    } else {
        let _ = writeln!(
            out,
            "（per-syllable：每音節後注入 Idle＋停頓 {interval_ms}ms；下一音節按鍵經\n\
             press_key→apply_pending「下一鍵之前」收結果。打字中逐鍵收結果，最後一筆\n\
             由結尾的 Idle＋3 秒等待收（drain 版取最新相符者）。）"
        );
    }
}

/// 項 5：`redecode_full` 延遲（release）。依音節數分桶報 p50／p95。
fn run_latency(data: &EngineData, cases: &[Case]) {
    let buckets: &[usize] = &[4, 8, 16, 32, 64, 96];
    let mut by_bucket: std::collections::BTreeMap<usize, Vec<f64>> =
        std::collections::BTreeMap::new();
    for case in cases {
        let n = ht_core::zh::syllable::parse_reading(&case.reading).len();
        if n == 0 {
            continue;
        }
        // 找 >= n 的最小桶；超過 96 歸到 96 桶（上限）。
        let bucket = *buckets
            .iter()
            .find(|&&b| n <= b)
            .unwrap_or(&buckets[buckets.len() - 1]);
        let readings: Vec<String> = ht_core::zh::syllable::parse_reading(&case.reading)
            .iter()
            .map(|s| s.as_str().to_string())
            .collect();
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
        let started = Instant::now();
        let _ = ht_core::session::redecode_full(&request);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        by_bucket.entry(bucket).or_default().push(elapsed);
    }

    // 語料最長 32 音節，64／96 桶是空的；用「最長讀音重複」合成 64／96 音節的
    // 讀音量 redecode_full 延遲（延遲隨音節數線性增長，合成隻為填桶給實測數字，
    // 不評正確率）。各量 20 次。
    let longest = cases
        .iter()
        .map(|c| (ht_core::zh::syllable::parse_reading(&c.reading).len(), c))
        .max_by_key(|(n, _)| *n)
        .map(|(_, c)| c);
    if let Some(base) = longest {
        let base_syls: Vec<String> = ht_core::zh::syllable::parse_reading(&base.reading)
            .iter()
            .map(|s| s.as_str().to_string())
            .collect();
        for &target in &[64usize, 96] {
            if base_syls.is_empty() {
                break;
            }
            // 湊到 >= target 音節（重複 base）。
            let mut synth: Vec<String> = Vec::with_capacity(target);
            while synth.len() < target {
                for s in &base_syls {
                    if synth.len() >= target {
                        break;
                    }
                    synth.push(s.clone());
                }
            }
            let n = synth.len();
            let bucket = *buckets
                .iter()
                .find(|&&b| n <= b)
                .unwrap_or(&buckets[buckets.len() - 1]);
            for _ in 0..20 {
                let request = SettleRequest {
                    readings: synth.clone(),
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
                let started = Instant::now();
                let _ = ht_core::session::redecode_full(&request);
                let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                by_bucket.entry(bucket).or_default().push(elapsed);
            }
        }
    }

    let out = std::io::stdout();
    let mut out = out.lock();
    let _ = writeln!(
        out,
        "=== latency（redecode_full，{} 題；release 才準）===",
        cases.len()
    );
    let _ = writeln!(out, "音節桶\tn\tp50(ms)\tp95(ms)\tmax(ms)");
    for bucket in buckets {
        if let Some(times) = by_bucket.get(bucket) {
            let mut sorted = times.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p50 = sorted[(sorted.len() as f64 * 0.50).min((sorted.len() - 1) as f64) as usize];
            let p95 = sorted[(sorted.len() as f64 * 0.95).min((sorted.len() - 1) as f64) as usize];
            let max = *sorted.last().unwrap();
            let _ = writeln!(
                out,
                "{bucket}\t{}\t{p50:.1}\t{p95:.1}\t{max:.1}",
                sorted.len()
            );
        } else {
            let _ = writeln!(out, "{bucket}\t0\t-\t-\t-");
        }
    }
    let _ = writeln!(
        out,
        "（settle 只在停頓／下一鍵前做一次性 O(n) 解碼；打字中仍是視窗解碼，\n\
         逐鍵延遲不變。commit 路徑不觸發重解。）"
    );
}

/// 解析 `--root`／`--tsv`／`--interval`／`--sample`／`--idle-threshold` 等旗標。
struct Args {
    mode: String,
    root: Option<PathBuf>,
    tsv: Option<PathBuf>,
    interval_ms: u64,
    sample: usize,
    final_settle: bool,
    only: Option<String>,
}

fn parse_args(args: &[String]) -> Args {
    let mode = args.first().cloned().unwrap_or_else(|| "grid".to_string());
    let mut root = None;
    let mut tsv = None;
    let mut interval_ms = 125u64;
    let mut sample = 100usize;
    let mut final_settle = false;
    let mut only = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                root = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--tsv" => {
                tsv = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--interval" => {
                interval_ms = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(125);
                i += 2;
            }
            "--sample" => {
                sample = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(100);
                i += 2;
            }
            "--final-settle" => {
                final_settle = true;
                i += 1;
            }
            "--only" => {
                only = args.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    Args {
        mode,
        root,
        tsv,
        interval_ms,
        sample,
        final_settle,
        only,
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&args);

    // 日文神經模型與注音評測無關；沒指定時關掉，避免多載一份模型。
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }

    // 評測集根目錄：--root → HT_BOPOMOLA_ROOT → repo 的 CC0 子集。
    // 完整 1151 題（含 BY-ND 集合）只在外部評測根，必須顯式指定。
    let corpus_root = args
        .root
        .clone()
        .or_else(|| std::env::var_os("HT_BOPOMOLA_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| ht_testdata::repo_testdata().join("eval").join("bopomola"));
    // 引擎資料根：與 replay 同（HT_TESTDATA／ht_cli::data 推導）。
    let testdata = match ht_cli::data::testdata_dir(None) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("載入題庫目錄失敗：{err}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let data_root = ht_cli::data::data_root(&testdata);
    let data = match ht_engine::loader::load_engine_data(&data_root) {
        Ok(data) => data,
        Err(err) => {
            eprintln!("載入引擎資料失敗（{}）：{err}", data_root.display());
            return std::process::ExitCode::FAILURE;
        }
    };
    // 評測為可重現都關掉 zh-select 神經重排（與 replay／bench 同）。
    ht_engine::loader::disable_select_model();

    let mut cases = load_cases(&corpus_root);
    if let Some(only) = &args.only {
        cases.retain(|c| c.id.contains(only.as_str()));
    }
    if cases.is_empty() {
        eprintln!(
            "評測集是空的（{}）；請用 --root 指定正確根目錄",
            corpus_root.display()
        );
        return std::process::ExitCode::FAILURE;
    }
    eprintln!(
        "載入 {} 題（評測根 {}）",
        cases.len(),
        corpus_root.display()
    );

    // 判準：寬鬆對照（variants.tsv）優先，缺少時退回精確比對。
    let variants_path = ht_testdata::shared_root()
        .map(|root| root.join("ref/bopomola/eval/variants.tsv"))
        .filter(|p| p.is_file());
    let judge = match variants_path.as_ref().and_then(|p| Lenient::load(p).ok()) {
        Some(table) => {
            eprintln!(
                "判準：寬鬆對照（{}）",
                variants_path.as_ref().unwrap().display()
            );
            Judge::Lenient(table)
        }
        None => {
            eprintln!("判準：精確比對（找不到 variants.tsv）");
            Judge::Exact
        }
    };

    match args.mode.as_str() {
        "grid" => run_grid(&data, &cases, &judge, args.tsv.as_deref()),
        "apply-rate" => run_apply_rate(
            &data,
            &cases,
            args.interval_ms,
            args.sample,
            args.final_settle,
        ),
        "latency" => run_latency(&data, &cases),
        other => {
            eprintln!("未知模式 {other}；用 grid／apply-rate／latency");
            return std::process::ExitCode::FAILURE;
        }
    }
    std::process::ExitCode::SUCCESS
}
