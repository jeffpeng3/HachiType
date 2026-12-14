//! `eval` 子命令：注音 golden、日文題庫與模糊輸入。
//!
//! 注音 golden 與日文題庫輸出 `ht-eval` 的 [`ht_eval::Report`]，模糊輸入
//! 輸出 [`ht_eval::FuzzyReport`]（語言×擾動的 raw／fallback 指標）。表格
//! 給人看，`--json` 給機器比對。注音 golden 直接驅動
//! [`ht_core::session::Session`]，因為它的案例是「按鍵序列」而不是單一讀音。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ht_core::decode::{Decoder, Locks};
use ht_core::ja::decode::JaContext;
use ht_core::ja::input::{RomajiEvent, RomajiInput};
use ht_core::key::{Key, KeyCode};
use ht_core::lang::Mode;
use ht_core::lattice::Lattice;
use ht_core::learn::writer::{self, LearnOp};
use ht_core::mixed::Router;
use ht_core::segment::Script;
use ht_core::session::{RerankOptions, Session, SessionConfig};
use ht_core::zh::fuzzy as zh_fuzzy;
use ht_core::zh::fuzzy::{Config as FuzzyConfig, Mode as FuzzyMode};
use ht_core::zh::keyboard::Keyboard;
use ht_core::zh::syllable::class_of;
use ht_eval::{
    fuzzy_corpus_problems, load_fuzzy_input, load_fuzzy_manifest, load_golden_mixed,
    load_golden_zh, load_ja_corpus, load_ja_corpus_dir, load_rules, percentile, rank_of, run_ja,
    CaseResult, CorpusMetrics, CorpusRun, EngineInfo, FuzzyCaseResult, FuzzyEngineInfo,
    FuzzyReport, FuzzyRunConfig, GoldenAction, JaCorpusEntry, Report, RuleSet, Run, RunOptions,
};

use crate::cli::{CliError, LeftMode};
use crate::converter::JaConverter;
use crate::data;

/// `eval zh-golden` 子命令的參數。
///
/// 集中成一個型別，避免評測函式堆滿位置參數；欄位順序與用法都照
/// [`crate::cli::Command::EvalZhGolden`]。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoldenOptions {
    /// golden 題庫根目錄；未指定時優先讀 repo 的 `testdata/`。
    pub testdata: Option<PathBuf>,
    /// 注音二進位資料包目錄。
    pub data: Option<PathBuf>,
    /// 覆寫的 bigram 語言模型。
    pub lm: Option<PathBuf>,
    /// bigram 內插權重 μ。
    pub mu: Option<f64>,
    /// 印出 bigram 查詢統計。
    pub stats: bool,
    /// 輸出 JSON。
    pub json: bool,
    /// 啟用注音選字模型重排。
    pub select_model: bool,
}

/// 注音 golden 的 43 個案例。
///
/// 直接從 `cases.json` 載入，逐題跑按鍵序列，逐步比對 `expected/*.jsonl`
/// 的 preedit、游標與候選清單（順序與內容）再加 commit 串接；見
/// `compare_golden_steps`。任何一題失敗都不影響其他題。
///
/// 預設用 golden 自帶的 TSV 詞庫（沒有 bigram），因此基準分數不變；
/// `data` 改用二進位資料包（同層有 `<資料包>-bigram/lm.bin` 時一併接上），
/// `lm` 單獨覆寫 bigram 語言模型，`mu` 調整內插。
pub fn zh_golden(options: GoldenOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let GoldenOptions {
        testdata,
        data: data_dir,
        lm,
        mu,
        stats,
        json,
        select_model,
    } = options;
    let explicit_testdata = testdata.clone();
    let dir = data::golden_testdata_dir(testdata)?;
    if select_model {
        // 模型仍放在外部資料根；預設讀 repo golden 時不要因此找不到 models/。
        let model_dir = explicit_testdata
            .unwrap_or_else(|| data::testdata_dir(None).unwrap_or_else(|_| dir.clone()));
        if let Err(err) = data::install_select_model(Some(&model_dir)) {
            eprintln!("警告：--select-model on 無法載入選字模型，維持統計排序：{err}");
        }
    } else {
        data::disable_select_model();
    }
    let golden_dir = dir.join("golden/zh");
    let suite = load_golden_zh(&golden_dir)
        .map_err(|err| CliError::eval(format!("讀取注音 golden 失敗：{err}")))?;
    let mut resources = match (&data_dir, &lm) {
        (Some(pack), Some(lm_path)) => {
            data::load_zh_bin_resources_with_lm(pack, Some(lm_path.as_path()))?
        }
        (Some(pack), None) => {
            // 產品把 bigram 放在 `<詞庫>-bigram/lm.bin`；`--data build-zh`
            // 只給詞庫目錄時也要接上它，否則 unigram-only 的 lm.bin 會被拒絕。
            let (resources, bigram) = data::load_zh_bin_pack(pack)?;
            if let Some(path) = bigram {
                eprintln!("提示：--data 接上同層 bigram：{}", path.display());
            }
            resources
        }
        (None, Some(path)) => data::load_zh_resources_with_lm(&golden_dir.join("data"), path)?,
        (None, None) => data::load_zh_resources(&golden_dir.join("data"))?,
    };
    if let Some(mu) = mu {
        resources.ctx.bigram_mu = mu;
    }
    let converter = if suite.cases().iter().any(|case| case.options.simplified) {
        Some(data::load_zhconv(&data::data_root(&dir))?)
    } else {
        None
    };

    let mut items = Vec::with_capacity(suite.cases().len());
    let mut durations = Vec::with_capacity(suite.cases().len());
    let mut passed = 0usize;
    let mut failures = Vec::new();

    for case in suite.cases() {
        // 混打已是唯一模式；舊案例的 mixed_input=false 也走 Mixed。
        let mode = Mode::Mixed;
        let mut config = data::zh_session_config(mode, &resources);
        let paging = case.actions.iter().any(|action| {
            action
                .request
                .as_ref()
                .and_then(|request| request.get("type"))
                .and_then(|kind| kind.as_str())
                == Some("page")
        });
        apply_options(&mut config, &case.options, paging, converter.as_ref());
        apply_seed(&mut config, case.seed.as_ref());
        let mut session = Session::new(config);
        // converter 只是資料依賴；真正要不要轉由 session 的輸出旗標決定。
        // 正式引擎也在建立 session 後才依設定打開。
        session.set_output_simplified(case.options.simplified);
        let started = Instant::now();
        let outcome = drive_case(&mut session, &case.actions);
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        let expected = read_expected(
            &golden_dir
                .join("expected")
                .join(format!("{}.jsonl", case.name)),
        );
        let expected_steps = read_expected_steps(
            &golden_dir
                .join("expected")
                .join(format!("{}.jsonl", case.name)),
        );
        let (actual, supported, step_mismatch, blessed) = match outcome {
            Ok(drive) => {
                let mismatch = compare_golden_steps(&drive.steps, &expected_steps);
                let commits = drive.commits.concat();
                (commits, true, mismatch, Some(drive))
            }
            Err(message) => {
                failures.push((
                    case.name.clone(),
                    expected.clone(),
                    format!("未支援：{message}"),
                ));
                (String::new(), false, None, None)
            }
        };
        let exact = supported && actual == expected && step_mismatch.is_none();
        // EVAL-2：`HT_BLESS_ZH_GOLDEN=1` 只重寫不一致的案例（理由見 README）。
        if !exact {
            if let (Some(drive), true) = (&blessed, bless_enabled()) {
                write_blessed_golden(
                    &golden_dir
                        .join("expected")
                        .join(format!("{}.jsonl", case.name)),
                    &case.name,
                    drive,
                )?;
            }
        }
        if exact {
            passed += 1;
        } else if supported {
            let detail = match &step_mismatch {
                Some(message) => format!("{actual}（步驟比對失敗：{message}）"),
                None => actual.clone(),
            };
            failures.push((case.name.clone(), expected.clone(), detail));
        }
        durations.push(duration_ms);
        items.push(CaseResult {
            id: case.name.clone(),
            reading: case_reading(&case.actions),
            reference: expected.clone(),
            output: actual,
            top5: Vec::new(),
            top1: exact,
            top5_hit: exact,
            boundary_scored: false,
            boundary_exact: false,
            boundary_tp: 0,
            boundary_fp: 0,
            boundary_fn: 0,
            duration_ms,
            timed_out: false,
        });
    }

    let n = items.len();
    let gate = golden_gate(passed, n);
    let metrics = CorpusMetrics {
        n,
        top1_rate: ratio(passed, n),
        topk_rate: ratio(passed, n),
        top5_rate: ratio(passed, n),
        top10_rate: ratio(passed, n),
        boundary_n: 0,
        boundary_exact_rate: 0.0,
        boundary_f1: 0.0,
        latency_p50_ms: percentile(&durations, 50.0),
        latency_p95_ms: percentile(&durations, 95.0),
        timeout_rate: 0.0,
    };
    let mut report = Report::new(engine_info(&dir), "");
    report.insert("zh-golden", metrics);
    let run = Run {
        report,
        corpora: vec![CorpusRun {
            name: "zh-golden".to_string(),
            license: "CC0-1.0".to_string(),
            source: "testdata/golden/zh".to_string(),
            sha256: String::new(),
            items,
        }],
    };
    if json {
        writeln!(
            out,
            "{}",
            run.to_json_pretty()
                .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
        return gate.map_or(Ok(()), |message| Err(CliError::eval(message)));
    }
    write!(out, "{}", run.to_table())?;
    writeln!(out, "通過 {passed}/{n}")?;
    if stats {
        let (queries, hits) = resources
            .lm
            .as_ref()
            .map(|lm| (lm.bi_queries(), lm.bi_hits()))
            .unwrap_or((0, 0));
        writeln!(out, "bigram queries={queries} hits={hits}")?;
    }
    for (name, expected, actual) in &failures {
        writeln!(out, "  ✗ {name}: 期望 {expected:?}，得到 {actual:?}")?;
    }
    if select_model {
        write_select_stats(out)?;
    }
    gate.map_or(Ok(()), |message| Err(CliError::eval(message)))
}

/// golden 驗收門檻：案例數必須是 43，且每一題都要通過。
fn golden_gate(passed: usize, n: usize) -> Option<String> {
    const EXPECTED_CASES: usize = 43;
    if n != EXPECTED_CASES {
        Some(format!("注音 golden 案例數應為 {EXPECTED_CASES}，實際 {n}"))
    } else if passed != n {
        Some(format!("注音 golden 只通過 {passed}/{n}，未達全數通過"))
    } else {
        None
    }
}

/// 印出選字模型的推論延遲。
fn write_select_stats(out: &mut dyn Write) -> Result<(), CliError> {
    let Some(stats) = data::select_model_stats() else {
        writeln!(out, "select-model：沒有推論")?;
        return Ok(());
    };
    writeln!(
        out,
        "select-model：推論 {} 次，p50 {:.2} ms，p95 {:.2} ms",
        stats.calls, stats.p50_ms, stats.p95_ms
    )?;
    Ok(())
}

/// `eval ja` 子命令的參數。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JaOptions {
    /// `ht-testdata` 目錄。
    pub testdata: Option<PathBuf>,
    /// `ja/` 目錄裡的題庫名稱，或直接給題庫 `.json` 路徑。
    pub corpus: String,
    /// 日文 pack；未指定時由 `HT_JA_PACK` 與資料根目錄決定。
    pub pack: Option<PathBuf>,
    /// 左文來源。
    pub left: LeftMode,
    /// 是否啟用 Jinen 神經轉換：`auto`（預設）、`quality` 或 `off`。
    pub neural: crate::cli::NeuralMode,
    /// 是否走逐字変換（ライブ変換）。
    pub live: bool,
    /// 逐字変換的觸發條件；`None` 用預設自動変換。
    pub live_trigger: Option<crate::cli::LiveTriggerSpec>,
    /// 神經處理範圍；`None` 由觸發條件決定。
    pub live_scope: Option<crate::cli::LiveScope>,
    /// 停頓後才做神經補正。
    pub live_deferred: bool,
    /// 強制即時補正。
    pub live_inline: bool,
    /// 延遲整句轉換。
    pub live_sentence: bool,
    /// 停頓毫秒數。
    pub live_idle_ms: u64,
    /// 前綴快取（對照）。
    pub live_prefix_cache: bool,
    /// 前綴快取保留文節數。
    pub live_cache_keep: usize,
    /// 補正推論預算（毫秒）。
    pub live_budget_ms: u64,
    /// 補正的額外嚴格倍率；套用在成本差門檻上。
    pub live_correction_ratio: f32,
    /// 尾端保留幾個文節不鎖定。
    pub live_keep_tail: usize,
    /// 印出逐字変換的詳細量測。
    pub live_report: bool,
    /// 輸出聚合報告 JSON。
    pub json: bool,
    /// 輸出含逐題結果的 JSON。
    pub items: bool,
}

/// 跑單一日文題庫。
///
/// `corpus` 可以是 `ja/` 目錄裡的題庫名稱，也可以是 `.json` 路徑；前者由
/// 目錄掃描得到，檔名不寫死。`pack` 未指定時走
/// [`data::resolve_ja_pack`] 的預設順序。
pub fn ja(options: JaOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let JaOptions {
        testdata,
        corpus,
        pack,
        left,
        neural,
        live,
        live_trigger,
        live_scope,
        live_deferred,
        live_inline,
        live_sentence,
        live_idle_ms,
        live_prefix_cache,
        live_cache_keep,
        live_budget_ms,
        live_correction_ratio,
        live_keep_tail,
        live_report,
        json,
        items,
    } = options;
    let dir = data::testdata_dir(testdata)?;
    let (rules, selected) = select_ja_corpora(&dir, &corpus)?;
    let root = data::data_root(&dir);
    let mut neural_config = match neural {
        crate::cli::NeuralMode::Auto => ht_core::session::NeuralConfig::default(),
        crate::cli::NeuralMode::Quality => ht_core::session::NeuralConfig::quality(),
        crate::cli::NeuralMode::Off => {
            // 完全回到舊路徑：不載入模型，也不做門檻判斷。
            ht_core::session::NeuralConfig::off()
        }
    };
    neural_config.correction_gap_ratio = live_correction_ratio;
    if neural != crate::cli::NeuralMode::Off {
        match data::load_ja_neural(&root) {
            Ok(runtime) => {
                neural_config.runtime = Some(runtime);
            }
            Err(err) => {
                eprintln!(
                    "警告：--neural {} 無法載入 Jinen，沿用統計轉換：{err}",
                    neural.as_str()
                );
                neural_config.enabled = false;
            }
        }
    }
    let decoder = data::load_ja_decoder_with_pack(&root, pack.as_deref())?;
    let mut converter = JaConverter::new(decoder).with_neural(neural_config);
    if live {
        // 逐字変換模擬實際輸入：debounce 與時間預算都由評測的牆鐘負責，
        // 控制器本身立刻轉換，延遲才看得到逐鍵成本。
        let sentence =
            live_sentence || (live_trigger.is_none() && live_scope.is_none() && !live_prefix_cache);
        let spec = live_trigger.unwrap_or(crate::cli::LiveTriggerSpec {
            min_units: 12,
            boundary: true,
            idle: true,
        });
        let trigger = if spec.every_key() {
            ht_core::ja::live::Trigger::EveryKey
        } else {
            ht_core::ja::live::Trigger::Auto(ht_core::ja::live::AutoTrigger {
                min_units: spec.min_units,
                boundary: spec.boundary,
                idle: spec.idle,
            })
        };
        let scope = match live_scope {
            Some(crate::cli::LiveScope::Whole) => ht_core::ja::live::NeuralScope::WholeTail,
            Some(crate::cli::LiveScope::Clause) => ht_core::ja::live::NeuralScope::Clause,
            None if !spec.every_key() || live_deferred => ht_core::ja::live::NeuralScope::Clause,
            None => ht_core::ja::live::NeuralScope::WholeTail,
        };
        let timing = if live_inline || (spec.every_key() && !live_deferred) {
            ht_core::ja::live::NeuralTiming::Inline
        } else {
            ht_core::ja::live::NeuralTiming::Deferred
        };
        converter = converter.with_live(ht_core::ja::live::Config {
            enabled: true,
            debounce: std::time::Duration::ZERO,
            budget: std::time::Duration::ZERO,
            trigger,
            neural_scope: scope,
            neural_timing: timing,
            neural_budget: std::time::Duration::from_millis(live_budget_ms),
            keep_tail: live_keep_tail,
            idle_delay: std::time::Duration::from_millis(live_idle_ms),
            deferred_sentence: sentence,
            prefix_cache: live_prefix_cache,
            cache_keep: live_cache_keep,
            ..ht_core::ja::live::Config::default()
        });
    }
    if left == LeftMode::Rolling {
        converter = converter.with_rolling_left();
    }
    let options = RunOptions::from_rules(&rules);
    let run = run_ja(&converter, &rules, &selected, engine_info(&dir), &options);
    let neural_stats = converter.neural_stats();
    if items {
        writeln!(
            out,
            "{}",
            run.to_items_json_pretty()
                .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
    } else if json {
        writeln!(
            out,
            "{}",
            run.to_json_pretty()
                .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
    } else {
        write!(out, "{}", run.to_table())?;
    }
    if let Some(stats) = neural_stats.filter(|_| neural != crate::cli::NeuralMode::Off) {
        if json {
            eprintln!("{}", stats.summary());
        } else {
            writeln!(out, "{}", stats.summary())?;
        }
    }
    if live {
        let latencies = converter.live_latency();
        let line = format!(
            "live：按鍵轉換 {} 次，p50 {:.2} ms，p95 {:.2} ms\n",
            latencies.len(),
            percentile(&latencies, 50.0),
            percentile(&latencies, 95.0)
        );
        if json {
            eprint!("{line}");
        } else {
            write!(out, "{line}")?;
        }
        if live_report {
            let report = converter.live_report();
            let calls = converter
                .neural_stats()
                .map(|stats| stats.calls())
                .unwrap_or(0);
            let n = report.questions.len().max(1);
            let key_p99 = percentile(&report.keys, 99.0);
            let key_max = report.keys.iter().fold(0.0f64, |acc, v| acc.max(*v));
            let fragment_rate = if report.fragments_shown == 0 {
                0.0
            } else {
                report.fragments_changed as f64 * 100.0 / report.fragments_shown as f64
            };
            let settled_rate = if report.settled_shown == 0 {
                0.0
            } else {
                report.settled_changed as f64 * 100.0 / report.settled_shown as f64
            };
            let idle_rate = report.idle_events as f64 / n as f64;
            let correction_rate = report.corrections as f64 / n as f64;
            let replaced_rate = if report.corrections == 0 {
                0.0
            } else {
                report.correction_adopted as f64 * 100.0 / report.corrections as f64
            };
            let lines = format!(
                "live-report：模型呼叫 {calls} 次（{:.2}／題），統計轉換 {} 次（{:.2}／題），\
                 神經請求 {} 次，採用 {}\n\
                 live-report：每鍵 p50 {:.2} ms，p95 {:.2} ms，p99 {:.2} ms，max {:.2} ms\n\
                 live-report：每題同步累積 p50 {:.2} ms，p95 {:.2} ms\n\
                 live-report：停頓 {:.2} 次／題，閒置處理 p50 {:.2} ms／p95 {:.2} ms\n\
                 live-report：補正嘗試 {:.2} 次／題，替換 {} 次（{:.1}%），\
                 過期丟棄 {}，超預算丟棄 {}\n\
                 live-report：已顯示片段變動率 {:.2}%（{}／{}），\
                 已穩定片段變動率 {:.2}%（{}／{}）\n",
                calls as f64 / n as f64,
                report.conversions,
                report.conversions as f64 / n as f64,
                report.neural_requests,
                report.neural_adopted,
                percentile(&report.keys, 50.0),
                percentile(&report.keys, 95.0),
                key_p99,
                key_max,
                percentile(&report.questions, 50.0),
                percentile(&report.questions, 95.0),
                idle_rate,
                percentile(&report.idles, 50.0),
                percentile(&report.idles, 95.0),
                correction_rate,
                report.correction_adopted,
                replaced_rate,
                report.stale_discards,
                report.late_discards,
                fragment_rate,
                report.fragments_changed,
                report.fragments_shown,
                settled_rate,
                report.settled_changed,
                report.settled_shown,
            );
            if json {
                eprint!("{lines}");
            } else {
                write!(out, "{lines}")?;
            }
        }
    }
    Ok(())
}

/// 依 `--corpus` 選出要跑的題庫。
///
/// 名稱比對以目錄掃描為準：`<testdata>/ja/*.json` 每份題庫都會被載入，
/// 沒有寫死的題庫清單。`corpus` 是既有檔案路徑時直接讀那一個檔案，方便
/// 拿小型子集對照。
pub(crate) fn select_ja_corpora(
    testdata: &Path,
    corpus: &str,
) -> Result<(RuleSet, Vec<JaCorpusEntry>), CliError> {
    let ja_dir = testdata.join("ja");
    let rules_path = ja_dir.join("rules.json");
    let rules = load_rules(&rules_path)
        .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", rules_path.display())))?;
    if Path::new(corpus).is_file() {
        let entry = load_ja_corpus(Path::new(corpus))
            .map_err(|err| CliError::eval(format!("讀取 {corpus} 失敗：{err}")))?;
        return Ok((rules, vec![entry]));
    }
    let entries = load_ja_corpus_dir(&ja_dir, &rules)
        .map_err(|err| CliError::eval(format!("讀取日文題庫失敗：{err}")))?;
    let selected: Vec<_> = entries
        .iter()
        .filter(|entry| entry.corpus.name == corpus)
        .cloned()
        .collect();
    if selected.is_empty() {
        let names: Vec<&str> = entries
            .iter()
            .map(|entry| entry.corpus.name.as_str())
            .collect();
        return Err(CliError::eval(format!(
            "{} 沒有題庫 {corpus:?}；目錄裡有：{}",
            ja_dir.display(),
            names.join("、")
        )));
    }
    Ok((rules, selected))
}

/// 跑模糊輸入題庫。
///
/// 注音走產品預設的 `select` 模糊音設定：開候選時合併近音，不改自動顯示；
/// 日文走同一個統計轉換器的 N-best。沒有日文 pack 時日文案例仍留在分母，
/// 候選指標全部算未命中，`no_decoder` 記在降級原因。
pub fn fuzzy(testdata: Option<PathBuf>, json: bool, out: &mut dyn Write) -> Result<(), CliError> {
    let golden = data::golden_dir(testdata.as_deref())?;
    let dir = data::testdata_dir(testdata)?;
    let path = dir.join("fuzzy/fuzzy-input.json");
    let manifest_path = dir.join("fuzzy/fuzzy-input.manifest.json");
    let (corpus, sha) = load_fuzzy_input(&path)
        .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?;
    let (manifest, _manifest_sha) = load_fuzzy_manifest(&manifest_path)
        .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", manifest_path.display())))?;
    let problems = fuzzy_corpus_problems(&corpus, &sha, &manifest);
    if !problems.is_empty() {
        return Err(CliError::eval(format!(
            "manifest 與題庫不符：{}",
            problems.join("；")
        )));
    }

    let resources = data::load_zh_resources(&golden.join("zh/data"))?;
    let root = data::data_root(&dir);
    let ja = data::load_ja_decoder(&root).ok().map(Arc::new);
    let pack = data::resolve_ja_pack(&root, None).ok();
    let config = FuzzyConfig::all(FuzzyMode::Select);

    let mut report = FuzzyReport::new(corpus.name.clone(), sha.clone(), corpus.seed);
    report.engine = FuzzyEngineInfo {
        data_dir: dir.display().to_string(),
        lexicon_sha256: file_sha256(&golden.join("zh/data/lexicon.tsv")),
        lm_sha256: file_sha256(&golden.join("zh/data/lm.tsv")),
        japanese_pack: pack.as_ref().map(|path| ht_eval::FuzzyPackInfo {
            path: path.display().to_string(),
            sha256: file_sha256(path),
            entries: 0,
        }),
        models: "none".to_string(),
        models_used: false,
        quality: manifest.quality.clone(),
    };
    report.config = FuzzyRunConfig {
        top_n: FUZZY_TOP_N,
        fuzzy: config.key(),
        ranker: "score.Ranker statistical fallback (no model)".to_string(),
        models: "none".to_string(),
        quality: manifest.quality.clone(),
    };

    for item in &corpus.items {
        let started = Instant::now();
        let mut case = FuzzyCaseResult {
            id: item.id.clone(),
            language: item.language.clone(),
            kind: item.kind.clone(),
            reference: item.surface.clone(),
            input: item.input.clone(),
            noisy_reading: item.noisy_reading.clone(),
            pending: item.pending.clone(),
            ..FuzzyCaseResult::default()
        };
        let mut degraded = Vec::new();
        match item.language.as_str() {
            "zh" => run_fuzzy_zh(item, &resources, config, &mut case, &mut degraded),
            "ja" => run_fuzzy_ja(item, ja.as_ref(), &mut case, &mut degraded),
            other => degraded.push(format!("unknown_language:{other}")),
        }
        case.degraded = !degraded.is_empty();
        case.degraded_reason = degraded.join(",");
        case.duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        report.cases.push(case);
    }
    report.summarize();

    if json {
        writeln!(
            out,
            "{}",
            report
                .to_json_pretty()
                .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
    } else {
        write!(out, "{}", report.to_table())?;
    }
    Ok(())
}

/// 跑混合輸入題庫。
///
/// 每個案例都走 [`ht_core::mixed::Router`] 的完整轉換：注音片段用注音詞典、
/// 日文片段用日文解碼器、英文照原樣。比對同時看片段邊界、語言、書寫系統與
/// 表面文字，最後再比整句輸出。`--data` 未指定時，先找 `<資料根>/build-zh`
/// 的二進位資料包，找不到才退回 `golden/zh/data` 的固定詞庫。
pub fn mixed(
    testdata: Option<PathBuf>,
    data: Option<PathBuf>,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let golden = data::golden_dir(testdata.as_deref())?;
    let dir = data::testdata_dir(testdata)?;
    let suite = load_golden_mixed(&golden.join("mixed"))
        .map_err(|err| CliError::eval(format!("讀取混合 golden 失敗：{err}")))?;
    let root = data::data_root(&dir);
    let resources = match data {
        Some(path) => data::load_zh_bin_resources(&path)?,
        None => match data::load_zh_bin_from_root(&root)? {
            Some(resources) => resources,
            None => data::load_zh_resources(&golden.join("zh/data"))?,
        },
    };
    let ja = data::load_ja_decoder(&root)
        .ok()
        .map(|decoder| decoder.with_prefer_hiragana(true));
    let english = ht_core::mixed::English::load_default();
    let mut router = Router::new()
        .with_zh(&resources.lexicon, &resources.ctx)
        .with_english(&english);
    if let Some(decoder) = &ja {
        router = router.with_ja(decoder);
    }

    let mut passed = 0usize;
    let mut items = Vec::with_capacity(suite.cases().len());
    for case in suite.cases() {
        let mut mismatches = Vec::new();
        let result = router
            .convert(&case.input)
            .map_err(|err| CliError::eval(format!("{}：轉換失敗：{err}", case.name)))?;
        if result.surface != case.output {
            mismatches.push(format!(
                "整句：期望 {:?}，得到 {:?}",
                case.output, result.surface
            ));
        }
        if result.segments.len() != case.segments.len() {
            mismatches.push(format!(
                "片段數：期望 {}，得到 {}",
                case.segments.len(),
                result.segments.len()
            ));
        }
        for (i, (got, want)) in result.segments.iter().zip(&case.segments).enumerate() {
            let start = byte_of_rune(&case.input, want.span.start);
            let end = byte_of_rune(&case.input, want.span.end);
            if (got.input_start, got.input_end) != (start, end) {
                mismatches.push(format!(
                    "片段 {i} 邊界：期望 {start}..{end}，得到 {}..{}",
                    got.input_start, got.input_end
                ));
            }
            let mode = mode_of(&want.language.language);
            if got.mode != mode {
                mismatches.push(format!("片段 {i} 語言：期望 {mode:?}，得到 {:?}", got.mode));
            }
            let script = script_of(&want.script);
            if got.script != script {
                mismatches.push(format!(
                    "片段 {i} 書寫系統：期望 {script:?}，得到 {:?}",
                    got.script
                ));
            }
            if got.surface != want.surface {
                mismatches.push(format!(
                    "片段 {i} 文字：期望 {:?}，得到 {:?}",
                    want.surface, got.surface
                ));
            }
        }
        let ok = mismatches.is_empty();
        if ok {
            passed += 1;
        }
        items.push((case, result, mismatches));
    }

    let total = items.len();
    if json {
        let cases: Vec<serde_json::Value> = items
            .iter()
            .map(|(case, result, mismatches)| {
                let segments: Vec<serde_json::Value> = result
                    .segments
                    .iter()
                    .map(|segment| {
                        serde_json::json!({
                            "input_start": segment.input_start,
                            "input_end": segment.input_end,
                            "mode": segment.mode.code(),
                            "script": segment.script.as_str(),
                            "surface": segment.surface,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "name": case.name,
                    "input": case.input,
                    "expected": case.output,
                    "actual": result.surface,
                    "passed": mismatches.is_empty(),
                    "mismatches": mismatches,
                    "segments": segments,
                })
            })
            .collect();
        let report = serde_json::json!({
            "suite": "mixed",
            "passed": passed,
            "total": total,
            "cases": cases,
        });
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
        return Ok(());
    }

    writeln!(out, "mixed golden：通過 {passed}/{total}")?;
    for (case, result, mismatches) in &items {
        if mismatches.is_empty() {
            writeln!(out, "  ✓ {}：{:?}", case.name, result.surface)?;
        } else {
            writeln!(out, "  ✗ {}：{:?}", case.name, result.surface)?;
            for mismatch in mismatches {
                writeln!(out, "      {mismatch}")?;
            }
        }
    }
    Ok(())
}

/// 案例的 `language` 欄位轉成路由用的 [`Mode`]。
fn mode_of(language: &str) -> ht_core::Lang {
    match language {
        "zh" | "zh-Hant" | "zh-Hans" => ht_core::Lang::Zh,
        "ja" => ht_core::Lang::Ja,
        _ => ht_core::Lang::En,
    }
}

/// golden 的 `script` 欄位轉成 [`Script`]；注音 fixture 用 `zhuyin`。
fn script_of(name: &str) -> Script {
    match name {
        "zhuyin" | "bopomofo" => Script::Bopomofo,
        other => Script::from_name(other).unwrap_or(Script::Other),
    }
}

/// rune 位移換成 UTF-8 位元組位移。
fn byte_of_rune(text: &str, n: usize) -> usize {
    text.char_indices()
        .nth(n)
        .map_or(text.len(), |(index, _)| index)
}

/// 把 golden 案例的引擎選項套進 session 設定。
///
/// 涵蓋 `ht-core` 已實作的選項；簡繁轉換除了掛上 converter，還要在
/// [`Session::new`] 之後開 `output_simplified`，送出時才會真的轉簡體。
/// 補全門檻仍留在分類表說明。
fn apply_options(
    config: &mut SessionConfig,
    options: &ht_eval::GoldenOptions,
    paging: bool,
    converter: Option<&Arc<ht_core::zhconv::Converter>>,
) {
    config.ctrl_punct = options.ctrl_punct;
    config.cjk_latin_space = options.cjk_latin_space;
    if options.simplified {
        config.simplified = converter.cloned();
    }
    // 翻頁案例需要第二頁的候選；其餘維持預設 5 個，避免長句 k-best 變慢。
    if paging {
        config.max_candidates = 13;
    }
    config.rerank = options.rerank.as_ref().map(|rerank| RerankOptions {
        weight: rerank.weight,
        prefer: rerank.prefer.clone(),
        prefer_score: rerank.prefer_score,
    });
    config.punct_mark = options
        .punct
        .as_ref()
        .and_then(|punct| punct.mark.chars().next());
    // 題庫沒有指定模糊音時沿用產品預設（四組全開）；有指定才整組覆寫。
    if !options.fuzzy.is_empty() {
        config.fuzzy_pairs = options
            .fuzzy
            .iter()
            .filter_map(|(id, mode)| fuzzy_pair(id, mode))
            .collect();
    }
}

/// 把題庫的個人化種子套進 session 設定。
///
/// golden 的 seed 只用來自訂詞與既有詞頻；每個案例都從乾淨的 store 開始，
/// 不讀使用者目錄，因此重跑結果固定。
fn apply_seed(config: &mut SessionConfig, seed: Option<&ht_eval::GoldenSeed>) {
    let Some(seed) = seed else {
        return;
    };
    // 收集成一批有序操作再一次提交（寫入走 learn::writer）；順序與逐筆呼叫相同：
    // 先全部自訂詞，再全部單字證據。
    let mut ops: Vec<LearnOp> = Vec::new();
    for vocab in &seed.vocab {
        for reading in &vocab.readings {
            ops.push(LearnOp::Vocab {
                word: vocab.text.clone(),
                reading: Some(reading.clone()),
            });
        }
    }
    for (word, units) in &seed.unigrams {
        ops.push(LearnOp::Seed {
            word: word.clone(),
            units: *units,
        });
    }
    writer::commit(&mut config.personal, &ops);
}

/// 模糊音配對 id 對應到兩個注音符號；只接受 `select` 模式。
fn fuzzy_pair(id: &str, mode: &str) -> Option<(char, char)> {
    if mode != "select" {
        return None;
    }
    match id {
        "z-zh" => Some(('ㄗ', 'ㄓ')),
        "c-ch" => Some(('ㄘ', 'ㄔ')),
        "s-sh" => Some(('ㄙ', 'ㄕ')),
        "en-eng" => Some(('ㄣ', 'ㄥ')),
        _ => None,
    }
}

/// 模糊題庫一次取幾個候選。
const FUZZY_TOP_N: usize = 8;

/// 注音案例：展開近音與無聲調讀音，合併各變體的 N-best。
fn run_fuzzy_zh(
    item: &ht_eval::FuzzyItem,
    resources: &data::ZhResources,
    config: FuzzyConfig,
    case: &mut FuzzyCaseResult,
    degraded: &mut Vec<String>,
) {
    if item.noisy_reading.is_empty() {
        degraded.push("no_reading".to_string());
        set_fuzzy_empty(case);
        case.miss_class = "noise".to_string();
        return;
    }
    let syllables = ht_core::zh::syllable::parse_reading(&item.noisy_reading);
    if syllables.is_empty() {
        degraded.push("no_reading".to_string());
        set_fuzzy_empty(case);
        case.miss_class = "noise".to_string();
        return;
    }
    let variants = config.variants(&syllables);
    let mut best: BTreeMap<String, i32> = BTreeMap::new();
    for variant in &variants {
        let readings: Vec<String> = variant
            .syllables
            .iter()
            .map(|syl| syl.as_str().to_string())
            .collect();
        let Ok(lattice) = Lattice::build(&readings, &resources.lexicon, &resources.ctx) else {
            continue;
        };
        let decoder = Decoder::new(&resources.lexicon, &resources.ctx);
        let (hypotheses, _) = decoder.nbest(&lattice, &Locks::new(), false, FUZZY_TOP_N);
        for hypothesis in hypotheses {
            let cost = hypothesis
                .cost
                .saturating_mul(10)
                .saturating_add(variant.cost_tenths as i32);
            best.entry(hypothesis.text)
                .and_modify(|old| *old = (*old).min(cost))
                .or_insert(cost);
        }
    }
    let mut ranked: Vec<(String, i32)> = best.into_iter().collect();
    ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let surfaces: Vec<String> = ranked.into_iter().map(|(surface, _)| surface).collect();
    if surfaces.is_empty() {
        degraded.push("no_candidates".to_string());
    }
    case.rank = rank_of(&surfaces, &item.surface);
    case.raw_top5 = surfaces.iter().take(5).cloned().collect();
    case.output = surfaces.first().cloned().unwrap_or_default();
    case.intended = case.output == item.surface;
    if case.output.is_empty() {
        degraded.push("no_commit".to_string());
    }
    case.fallback_rank = case.rank;
    case.fallback_top5 = case.raw_top5.clone();
    case.fallback_intended = case.fallback_rank == 1;
    case.fallback_outcome = if surfaces.is_empty() {
        "none".to_string()
    } else {
        "fallback".to_string()
    };
    if case.rank == 0 {
        case.miss_class = classify_zh_miss(item, resources, &variants);
    }
}

/// 分類注音失誤：規則沒展開、詞典沒有、或候選排序把答案擠出前五。
fn classify_zh_miss(
    item: &ht_eval::FuzzyItem,
    resources: &data::ZhResources,
    variants: &[zh_fuzzy::Variant],
) -> String {
    use ht_core::lattice::Lexicon;
    let mut original_reachable = false;
    let mut surface_reachable = false;
    for variant in variants {
        let reading = variant
            .syllables
            .iter()
            .map(|syl| syl.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if reading == item.reading {
            original_reachable = true;
        }
        if resources
            .lexicon
            .lookup(&reading)
            .iter()
            .any(|entry| entry.surface == item.surface)
        {
            surface_reachable = true;
            break;
        }
    }
    if surface_reachable {
        "ranking".to_string()
    } else if original_reachable {
        "dictionary".to_string()
    } else if item.kind == "near-sound" {
        "rule".to_string()
    } else {
        "noise".to_string()
    }
}

/// 日文案例：統計轉換器的 N-best，加上羅馬字工作階段的實際提交。
fn run_fuzzy_ja(
    item: &ht_eval::FuzzyItem,
    decoder: Option<&Arc<ht_core::ja::decode::JaDecoder>>,
    case: &mut FuzzyCaseResult,
    degraded: &mut Vec<String>,
) {
    let mut romaji = RomajiInput::new();
    let mut unhandled = 0;
    for ch in item.input.chars() {
        if romaji.press(Key::char(ch, false)) == RomajiEvent::Rejected {
            unhandled += 1;
        }
    }
    if unhandled > 0 || !item.pending.is_empty() {
        degraded.push("unhandled_keys".to_string());
    }
    if item.noisy_reading.is_empty() {
        degraded.push("no_reading".to_string());
        set_fuzzy_empty(case);
        case.miss_class = "dictionary".to_string();
        return;
    }
    let Some(decoder) = decoder else {
        degraded.push("no_decoder".to_string());
        set_fuzzy_empty(case);
        case.miss_class = "dictionary".to_string();
        return;
    };
    let results = decoder.nbest(&item.noisy_reading, &JaContext::default(), FUZZY_TOP_N);
    let surfaces: Vec<String> = results
        .iter()
        .map(|result| result.surface.clone())
        .filter(|surface| !surface.is_empty())
        .collect();
    if surfaces.is_empty() {
        degraded.push("no_candidates".to_string());
    }
    case.rank = rank_of(&surfaces, &item.surface);
    case.raw_top5 = surfaces.iter().take(5).cloned().collect();
    case.fallback_rank = case.rank;
    case.fallback_top5 = case.raw_top5.clone();
    case.fallback_intended = case.fallback_rank == 1;
    case.fallback_outcome = if surfaces.is_empty() {
        "none".to_string()
    } else {
        "fallback".to_string()
    };

    let mut session = Session::new(ht_core::session::SessionConfig {
        mode: Mode::Mixed,
        ja_only: true,
        max_candidates: FUZZY_TOP_N,
        ja: Some(Arc::clone(decoder)),
        ..ht_core::session::SessionConfig::default()
    });
    for ch in item.input.chars() {
        session.press(Key::char(ch, false));
    }
    session.press(Key::new(KeyCode::Enter, None, false));
    case.output = session.commit();
    case.intended = case.output == item.surface;
    if case.output.is_empty() {
        degraded.push("no_commit".to_string());
    }
    if case.rank == 0 {
        case.miss_class = "dictionary".to_string();
    }
}

fn set_fuzzy_empty(case: &mut FuzzyCaseResult) {
    case.rank = 0;
    case.raw_top5.clear();
    case.output.clear();
    case.intended = false;
    case.fallback_rank = 0;
    case.fallback_top5.clear();
    case.fallback_intended = false;
    case.fallback_outcome = "none".to_string();
}

fn file_sha256(path: &Path) -> String {
    let Ok(raw) = std::fs::read(path) else {
        return String::new();
    };
    ht_eval::sha256_hex(&raw)
}

/// 一個 golden 步驟結束時的畫面狀態：組字、游標與候選清單（顯示順序）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct GoldenStep {
    preedit: String,
    cursor_rune: usize,
    cursor_utf16: usize,
    /// 這一步候選窗是否開著（`navigating`）；bless 用它決定要不要寫 candidates。
    navigating: bool,
    candidates: Vec<String>,
}

fn capture_step(session: &Session) -> GoldenStep {
    let snapshot = session.snapshot();
    GoldenStep {
        preedit: snapshot.preedit.clone(),
        cursor_rune: snapshot.cursor_rune,
        cursor_utf16: snapshot.cursor_utf16,
        navigating: snapshot.navigating,
        candidates: snapshot
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect(),
    }
}

/// 跑完一個 golden 案例的結果：commit 串接與每一步的畫面狀態。
struct DriveOutcome {
    commits: Vec<String>,
    steps: Vec<GoldenStep>,
    /// 每一步的來源（`syllables ㄐㄧㄣ`、`key Down` 等），bless 寫回註解用。
    labels: Vec<String>,
    /// 每一步是否直接產生 commit（Enter 送出、選單）。
    step_commits: Vec<Option<String>>,
}

/// 跑一個 golden 案例，回傳依序的 commit 與每一步狀態。步驟切分與
/// expected JSONL 相同：`syllables` 每個音節一步，其餘 action 一步。
fn drive_case(session: &mut Session, actions: &[GoldenAction]) -> Result<DriveOutcome, String> {
    let mut commits = Vec::new();
    let mut steps = Vec::new();
    let mut labels = Vec::new();
    let mut step_commits: Vec<Option<String>> = Vec::new();
    for action in actions {
        if !action.syllables.is_empty() {
            type_syllables(
                session,
                &action.syllables,
                &mut steps,
                &mut labels,
                &mut step_commits,
            )?;
        } else if !action.bare.is_empty() {
            type_bare(session, &action.bare)?;
            steps.push(capture_step(session));
            labels.push(format!("bare {}", action.bare));
            step_commits.push(None);
        } else if !action.keys.is_empty() {
            for ch in action.keys.chars() {
                session.press(Key::char(ch, false));
            }
            steps.push(capture_step(session));
            labels.push(format!("keys {}", action.keys));
            step_commits.push(None);
        } else if !action.key.is_empty() {
            let mut commit = None;
            if let Some(key) = named_key(&action.key)? {
                session.press(key);
                if key.code == KeyCode::Enter {
                    let text = session.commit();
                    if !text.is_empty() {
                        commits.push(text.clone());
                        commit = Some(text);
                    }
                }
            }
            steps.push(capture_step(session));
            labels.push(format!("key {}", action.key));
            step_commits.push(commit);
        } else if let Some(request) = &action.request {
            apply_request(session, request)?;
            steps.push(capture_step(session));
            labels.push(format!("request {}", request));
            step_commits.push(None);
        }
    }
    Ok(DriveOutcome {
        commits,
        steps,
        labels,
        step_commits,
    })
}

fn type_syllables(
    session: &mut Session,
    reading: &str,
    steps: &mut Vec<GoldenStep>,
    labels: &mut Vec<String>,
    step_commits: &mut Vec<Option<String>>,
) -> Result<(), String> {
    let keyboard = Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard
            .keys(&syllable)
            .map_err(|err| format!("音節 {} 沒有按鍵：{err}", syllable.as_str()))?;
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
        steps.push(capture_step(session));
        labels.push(format!("syllables {}", syllable.as_str()));
        step_commits.push(None);
    }
    Ok(())
}

/// 直接打注音符號：把符號換成標準排列的按鍵。
///
/// `bare` 沒有聲調，遇到類別順序回頭或 `'` 分隔符就視為下一個音節，補一聲
/// 完成後再繼續。
fn type_bare(session: &mut Session, bare: &str) -> Result<(), String> {
    let mut current: Vec<char> = Vec::new();
    let mut last = ht_core::zh::syllable::Class::None;
    let flush = |session: &mut Session, current: &mut Vec<char>| -> Result<(), String> {
        if current.is_empty() {
            return Ok(());
        }
        for &symbol in current.iter() {
            let key =
                reverse_key(symbol).ok_or_else(|| format!("注音符號 {symbol:?} 沒有對應按鍵"))?;
            session.press(Key::char(key, false));
        }
        session.press(Key::new(KeyCode::Space, None, false));
        current.clear();
        Ok(())
    };
    for ch in bare.chars() {
        if ch == '\'' {
            flush(session, &mut current)?;
            last = ht_core::zh::syllable::Class::None;
            continue;
        }
        let class = class_of(ch);
        if class == ht_core::zh::syllable::Class::None {
            continue;
        }
        if !current.is_empty() && class <= last {
            flush(session, &mut current)?;
        }
        current.push(ch);
        last = class;
    }
    flush(session, &mut current)?;
    Ok(())
}

fn reverse_key(symbol: char) -> Option<char> {
    ('!'..='~').find(|key| Keyboard::standard().symbol(*key) == Some(symbol))
}

/// 具名鍵對照；回傳 `Ok(None)` 代表不需要送鍵（目前沒有這種鍵）。
fn named_key(name: &str) -> Result<Option<Key>, String> {
    let code = match name {
        "Enter" => KeyCode::Enter,
        "Escape" => KeyCode::Escape,
        "Backspace" => KeyCode::Backspace,
        "Delete" => KeyCode::Delete,
        "ShiftDelete" => {
            return Ok(Some(Key::new(KeyCode::Delete, None, true)));
        }
        "ShiftBackspace" => {
            return Ok(Some(Key::new(KeyCode::Backspace, None, true)));
        }
        "Tab" => KeyCode::Tab,
        "Space" => KeyCode::Space,
        "Left" => KeyCode::ArrowLeft,
        "Right" => KeyCode::ArrowRight,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Ctrl+," => {
            return Ok(Some(
                Key::new(KeyCode::Char(','), Some(','), false).with_ctrl(),
            ));
        }
        other => {
            let mut chars = other.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return Ok(Some(Key::char(ch, false)));
            }
            return Err(format!("按鍵 {other:?}"));
        }
    };
    Ok(Some(Key::new(code, None, false)))
}

/// Go 參考實作的候選頁面大小。
///
/// 題庫的 `page` 動作是照 Go 版錄的，當時一頁 10 項。產品現在也是每頁
/// [`ht_core::session::PAGE_SIZE`] 項（目前 10），這裡只把題庫頁碼換算成
/// 候選索引，讓 golden 維持原本「第二頁第 2 項」的語意。
const GOLDEN_PAGE_SIZE: usize = 10;

fn apply_request(session: &mut Session, request: &serde_json::Value) -> Result<(), String> {
    let kind = request
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    match kind {
        "select" => {
            let index = request
                .get("index")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as usize;
            session.select(index);
            Ok(())
        }
        "page" => {
            let index = request
                .get("index")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as usize;
            // 題庫頁碼是 Go 版的 10 項分頁；換成候選索引後直接指定高亮。
            session.select(index * GOLDEN_PAGE_SIZE);
            Ok(())
        }
        "toggle" => {
            // 中英切換由外殼保存；golden 的 toggle 動作不進引擎。
            Ok(())
        }
        "forget" => {
            let word = request
                .get("word")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            session.forget_word(word);
            Ok(())
        }
        other => Err(format!("請求 {other:?}")),
    }
}

/// EVAL-2 重 bless：`HT_BLESS_ZH_GOLDEN=1` 時啟用。
fn bless_enabled() -> bool {
    matches!(
        std::env::var("HT_BLESS_ZH_GOLDEN"),
        Ok(value) if !value.is_empty() && value != "0"
    )
}

/// 用目前行為重寫一個 golden 的 expected JSONL。
///
/// 只保留檔頭的 `# case:`／`# note:`，逐步重寫 `# step` 與 JSON：preedit
/// （style 統一 `normal`）、cursor、候選窗開著時（`navigating`）的候選
/// text，以及這一步直接送出的 commit。理由要寫回 README，不能只改檔案。
fn write_blessed_golden(path: &Path, name: &str, drive: &DriveOutcome) -> Result<(), CliError> {
    let header: Vec<String> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .take_while(|line| line.starts_with('#') && !line.starts_with("# step"))
        .map(str::to_string)
        .collect();
    let mut out = String::new();
    if header.is_empty() {
        out.push_str(&format!("# case: {name}\n"));
    } else {
        for line in &header {
            out.push_str(line);
            out.push('\n');
        }
    }
    for (index, step) in drive.steps.iter().enumerate() {
        let label = drive.labels.get(index).map(String::as_str).unwrap_or("");
        out.push_str(&format!("# step {:02} {label}\n", index + 1));
        let preedit = if step.preedit.is_empty() {
            serde_json::json!([])
        } else {
            serde_json::json!([{ "text": step.preedit, "style": "normal" }])
        };
        let mut object = serde_json::Map::new();
        object.insert("revision".into(), serde_json::json!(0));
        object.insert("handled".into(), serde_json::json!(true));
        object.insert("preedit".into(), preedit);
        object.insert(
            "cursor".into(),
            serde_json::json!({ "rune": step.cursor_rune, "utf16": step.cursor_utf16 }),
        );
        if let Some(Some(commit)) = drive.step_commits.get(index) {
            object.insert("commit".into(), serde_json::json!(commit));
        }
        if step.navigating {
            let items: Vec<serde_json::Value> = step
                .candidates
                .iter()
                .enumerate()
                .map(|(id, text)| serde_json::json!({ "id": id, "text": text }))
                .collect();
            object.insert(
                "candidates".into(),
                serde_json::json!({
                    "items": items,
                    "page": 0,
                    "pages": 1,
                    "start": 0,
                    "length": 1,
                    "highlight": 0,
                }),
            );
        }
        object.insert("mode".into(), serde_json::json!("zhuyin"));
        out.push_str(&serde_json::Value::Object(object).to_string());
        out.push('\n');
    }
    std::fs::write(path, out)
        .map_err(|err| CliError::eval(format!("重 bless 失敗：{}：{err}", path.display())))
}

/// 讀 `expected/*.jsonl` 的所有 commit，依序串接。
fn read_expected(path: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let mut out = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(commit) = value.get("commit").and_then(|value| value.as_str()) {
                out.push_str(commit);
            }
        }
    }
    out
}

/// expected JSONL 的一步：組字、游標與候選（照錄製當下的協定快照）。
struct ExpectedStep {
    preedit: String,
    cursor_rune: usize,
    candidates: Option<Vec<String>>,
}

/// 讀 `expected/*.jsonl` 的每一步畫面狀態（略過 `#` 註解行）。
fn read_expected_steps(path: &Path) -> Vec<ExpectedStep> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut steps = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let preedit = value
            .get("preedit")
            .and_then(|preedit| preedit.as_array())
            .map(|segments| {
                segments
                    .iter()
                    .filter_map(|segment| segment.get("text").and_then(|text| text.as_str()))
                    .collect::<String>()
            })
            .unwrap_or_default();
        let cursor_rune = value
            .get("cursor")
            .and_then(|cursor| cursor.get("rune"))
            .and_then(|rune| rune.as_u64())
            .unwrap_or(0) as usize;
        let candidates = value.get("candidates").map(|candidates| {
            candidates
                .get("items")
                .and_then(|items| items.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(|text| text.as_str()))
                        .map(str::to_string)
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default()
        });
        steps.push(ExpectedStep {
            preedit,
            cursor_rune,
            candidates,
        });
    }
    steps
}

/// 逐步全比：步數、preedit、游標（rune）與候選清單（順序與內容）都要相同。
/// 回傳第一個不一致的說明。
///
/// expected JSONL 是前身 `0c-ime` 錄下的協定快照；2026-12-14 起改成逐步全比
/// （EVAL-2）。漂移的案例逐一重 bless 並在 `testdata/golden/zh/README.md` 與
/// 案例檔頭記理由；不允許用「只比 commit」掩蓋退步。
fn compare_golden_steps(actual: &[GoldenStep], expected: &[ExpectedStep]) -> Option<String> {
    let mut diffs: Vec<String> = Vec::new();
    if actual.len() != expected.len() {
        diffs.push(format!(
            "步數不符：實際 {} 步，expected {} 步",
            actual.len(),
            expected.len()
        ));
        return Some(diffs.join("；"));
    }
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        let step = index + 1;
        if got.preedit != want.preedit {
            diffs.push(format!(
                "第 {step} 步 preedit 應為 {:?}，實際 {:?}",
                want.preedit, got.preedit
            ));
        }
        if got.cursor_rune != want.cursor_rune {
            diffs.push(format!(
                "第 {step} 步游標應為 rune {}，實際 {}",
                want.cursor_rune, got.cursor_rune
            ));
        }
        if let Some(want_candidates) = &want.candidates {
            if got.candidates != *want_candidates {
                diffs.push(format!(
                    "第 {step} 步候選應為 {want_candidates:?}，實際 {:?}",
                    got.candidates
                ));
            }
        }
    }
    if diffs.is_empty() {
        None
    } else {
        Some(diffs.join("；"))
    }
}

fn case_reading(actions: &[GoldenAction]) -> String {
    for action in actions {
        if !action.syllables.is_empty() {
            return action.syllables.clone();
        }
        if !action.bare.is_empty() {
            return action.bare.clone();
        }
        if !action.keys.is_empty() {
            return action.keys.clone();
        }
    }
    String::new()
}

fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

fn engine_info(dir: &Path) -> EngineInfo {
    EngineInfo {
        name: format!("ht-cli {}", env!("CARGO_PKG_VERSION")),
        data: dir.display().to_string(),
        ..EngineInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_follow_protocol_names() {
        assert_eq!(
            named_key("Enter").unwrap().map(|key| key.code),
            Some(KeyCode::Enter)
        );
        assert_eq!(
            named_key("Down").unwrap().map(|key| key.code),
            Some(KeyCode::Down)
        );
        assert_eq!(
            named_key("Up").unwrap().map(|key| key.code),
            Some(KeyCode::Up)
        );
        assert_eq!(
            named_key("Left").unwrap().map(|key| key.code),
            Some(KeyCode::ArrowLeft)
        );
        assert_eq!(
            named_key("Right").unwrap().map(|key| key.code),
            Some(KeyCode::ArrowRight)
        );
        assert_eq!(
            named_key("3").unwrap().map(|key| key.code),
            Some(KeyCode::Char('3'))
        );
        assert_eq!(
            named_key("<").unwrap().map(|key| key.code),
            Some(KeyCode::Char('<'))
        );
        assert!(named_key("<").is_ok());
        let ctrl_comma = named_key("Ctrl+,")
            .unwrap()
            .expect("Ctrl+, 是 golden 具名鍵");
        assert_eq!(ctrl_comma.code, KeyCode::Char(','));
        assert!(ctrl_comma.ctrl);
        assert_eq!(
            named_key("Ctrl+Shift+,").unwrap_err(),
            "按鍵 \"Ctrl+Shift+,\""
        );
    }

    #[test]
    fn selects_corpus_by_directory_scan() {
        let dir = std::env::temp_dir().join(format!("ht-cli-ja-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ja")).unwrap();
        let sample_a = r#"{"name":"sample-a","license":"CC0","source":"t",
                "items":[{"id":"a","reading":"あい","surface":"愛"}]}"#;
        std::fs::write(dir.join("ja/sample_a.json"), sample_a).unwrap();
        let sha = ht_eval::sha256_hex(sample_a.as_bytes());
        std::fs::write(
            dir.join("ja/rules.json"),
            format!(
                r#"{{"schema":1,"version":"t","top_n":5,"timeout_ms":100,
                    "corpora":{{"sample-a":{{"file":"sample_a.json",
                    "sha256":"{sha}","count":1}}}}}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("ja/sample_b.json"),
            r#"{"name":"sample-b","license":"CC0","source":"t",
                "items":[{"id":"b","reading":"うみ","surface":"海"}]}"#,
        )
        .unwrap();
        let (_, picked) = select_ja_corpora(&dir, "sample-b").unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].corpus.name, "sample-b");
        assert_eq!(picked[0].corpus.items.len(), 1);
        let err = select_ja_corpora(&dir, "missing").unwrap_err().to_string();
        assert!(err.contains("sample-a"), "{err}");
        assert!(err.contains("sample-b"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zh_golden_runs_all_cases() {
        let mut out = Vec::new();
        zh_golden(GoldenOptions::default(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.lines()
                .any(|line| line.split_whitespace().next() == Some("zh-golden")),
            "要有 zh-golden 的統計列：\n{text}"
        );
        assert!(
            text.lines().any(|line| line == "通過 43/43"),
            "43 個案例都要通過：\n{text}"
        );
    }

    #[test]
    fn zh_golden_gate_requires_all_cases() {
        assert!(golden_gate(43, 43).is_none());
        let short = golden_gate(42, 43).expect("少一題要失敗");
        assert!(short.contains("42/43"), "{short}");
        let wrong_count = golden_gate(42, 42).expect("案例數不是 43 要失敗");
        assert!(wrong_count.contains("43"), "{wrong_count}");
    }

    /// 鎖住現行注音候選的相對順序與第一名；expected JSONL 已逐步全比，
    /// 這裡再對選字模型關閉時的排序做一次明確斷言。
    #[test]
    fn zh_golden_candidate_order_is_locked() {
        let dir = data::golden_testdata_dir(None).expect("golden 目錄");
        let golden_dir = dir.join("golden/zh");
        let suite = load_golden_zh(&golden_dir).expect("載入 zh golden");
        let resources =
            data::load_zh_resources(&golden_dir.join("data")).expect("載入 golden 詞庫");
        data::disable_select_model();
        let drive_named = |name: &str| -> Vec<Vec<String>> {
            let case = suite
                .cases()
                .iter()
                .find(|case| case.name == name)
                .unwrap_or_else(|| panic!("找不到案例 {name}"));
            let mut config = data::zh_session_config(Mode::Mixed, &resources);
            apply_options(&mut config, &case.options, false, None);
            apply_seed(&mut config, case.seed.as_ref());
            let mut session = Session::new(config);
            session.set_output_simplified(case.options.simplified);
            let outcome = drive_case(&mut session, &case.actions).expect("驅動案例");
            outcome
                .steps
                .into_iter()
                .map(|step| step.candidates)
                .filter(|candidates| !candidates.is_empty())
                .collect()
        };
        // 選字模型是全域狀態、與其他測試並行時清單長度可能不同；鎖的是
        // 注音候選的相對順序與第一名，不鎖 Mixed 混入項的精確位置。
        let assert_order = |name: &str, want: &[&str]| {
            let got = &drive_named(name)[0];
            assert_eq!(
                got.first().map(String::as_str),
                want.first().copied(),
                "{name} 第一名：{got:?}"
            );
            let positions: Vec<usize> = want
                .iter()
                .map(|item| {
                    got.iter()
                        .position(|candidate| candidate == item)
                        .unwrap_or_else(|| panic!("{name} 候選應含 {item}：{got:?}"))
                })
                .collect();
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{name} 候選相對順序應為 {want:?}：{got:?}"
            );
        };
        assert_order("candidates-first-tone", &["機", "基", "積", "雞"]);
        assert_order("fuzzy-select", &["宗", "中", "ㄗㄨㄥ"]);
        assert_order("learning-select-preference", &["景", "井", "警", "ㄐㄧㄥˇ"]);
    }

    #[test]
    fn fuzzy_reports_language_and_kind_groups() {
        let dir = ht_testdata::require_data!("ht-testdata/fuzzy/fuzzy-input.json");
        let testdata = dir.parent().and_then(Path::parent).unwrap().to_path_buf();
        let mut out = Vec::new();
        fuzzy(Some(testdata), true, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["corpus"], "fuzzy-input");
        assert_eq!(report["cases"].as_array().unwrap().len(), 919);
        let groups = report["groups"].as_array().unwrap();
        assert!(groups.iter().any(|group| {
            group["language"] == "zh" && group["kind"] == "near-sound" && group["n"] == 43
        }));
        assert!(groups.iter().any(|group| {
            group["language"] == "ja" && group["kind"] == "wrong-key" && group["n"] == 200
        }));
        let all = groups
            .iter()
            .find(|group| group["language"].is_null() && group["kind"].is_null())
            .expect("缺少全體合計");
        assert_eq!(all["n"], 919);
        assert_eq!(all["raw"]["n"], 919);
        assert_eq!(all["fallback"]["n"], 919);
    }

    #[test]
    fn fuzzy_near_sound_reaches_reference() {
        let dir = ht_testdata::require_data!("ht-testdata/fuzzy/fuzzy-input.json");
        let testdata = dir.parent().and_then(Path::parent).unwrap().to_path_buf();
        let mut out = Vec::new();
        fuzzy(Some(testdata), true, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        let group = report["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["language"] == "zh" && group["kind"] == "near-sound")
            .expect("缺少 zh/near-sound");
        assert_eq!(group["n"], 43);
        assert_eq!(group["raw"]["top1"], 43);
        assert_eq!(group["raw"]["top5"], 43);
    }

    #[test]
    fn fuzzy_rejects_manifest_mismatch() {
        let dir = ht_testdata::require_data!("ht-testdata/fuzzy/fuzzy-input.json");
        let source = dir.parent().and_then(Path::parent).unwrap();
        let work = std::env::temp_dir().join(format!("ht-cli-fuzzy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("fuzzy")).unwrap();
        std::fs::copy(&dir, work.join("fuzzy/fuzzy-input.json")).unwrap();
        let manifest = source.join("fuzzy/fuzzy-input.manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(manifest).unwrap()).unwrap();
        value["sha256"] = serde_json::Value::String("0".repeat(64));
        std::fs::write(
            work.join("fuzzy/fuzzy-input.manifest.json"),
            serde_json::to_string(&value).unwrap(),
        )
        .unwrap();
        let mut out = Vec::new();
        let err = fuzzy(Some(work.clone()), false, &mut out).unwrap_err();
        assert!(err.to_string().contains("manifest"), "{err}");
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn mixed_golden_compares_surfaces_and_boundaries() {
        let Some(root) = ht_testdata::root() else {
            ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
            return;
        };
        if !root.join("build-zh-bigram/manifest.json").is_file() {
            ht_testdata::report_missing("缺少注音 bigram 二進位資料包，跳過");
            return;
        }
        let mut out = Vec::new();
        mixed(None, None, false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("mixed golden：通過 6/6"), "{text}");
        assert!(
            text.contains("✓ long-word-cross-segment-zhuyin：\"麻婆豆腐\""),
            "{text}"
        );
        assert!(
            text.contains("✓ long-word-cross-segment-kana：\"東京大学\""),
            "{text}"
        );
        assert!(
            text.contains("✓ long-word-cross-segment-zhuyin-three-pieces：\"中華民國\""),
            "{text}"
        );
        assert!(
            text.contains("✓ scenario-a-primary-ja：\"私は大雞巴です is a good sentence\""),
            "{text}"
        );
        assert!(
            text.contains("✓ scenario-b-primary-zh：\"私は大雞巴です is a good sentence\""),
            "{text}"
        );
    }

    #[test]
    fn expected_commits_concatenate() {
        let dir = std::env::temp_dir().join(format!("ht-cli-expected-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.jsonl");
        std::fs::write(
            &path,
            "{\"commit\":\"我\"}\n{\"handled\":true}\n{\"commit\":\"想\"}\n",
        )
        .unwrap();
        assert_eq!(read_expected(&path), "我想");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
