//! 把 BopoMola 可散布詞庫併進 HachiType 詞庫的開發用轉檔器。
//!
//! **不進 release pack**：`installer/build.ps1` 只建 `--bin` 清單內的出貨
//! target，這支不在其中；shadow 產物目錄也不在 `ht-data` 的 catalog，資料包
//! 不會收。所以這支工具與它的產物都只在開發階段存在。
//!
//! 用法：
//!
//! ```sh
//! cargo run -p ht-cli --bin zh-lexmerge -- \
//!   --bopomola <bopomola 參考 repo> \
//!   --data <資料根目錄> \
//!   --out <資料根目錄>/build-zh-merged
//! ```
//!
//! B+ 模式：`--score-from-lm`（預設輸出 `build-zh-merged-b`）。新詞 `prw`
//! 以我們的 lm unigram 為準；lm 沒登錄且同讀音已有 ht 候選時，詞條成本被
//! 墊到既有第一名 + epsilon 之後，並用與引擎同式的 Viterbi 補一次路徑級
//! 墊高（避免多詞路徑被新詞擠掉）。不加這個旗標時維持舊 A 行為。
//!
//! 合併規則、softmax、簡轉繁、衝突報告都在 `ht_data::zh::merge`（有測試）；
//! 這裡只做讀檔、寫檔與 LM 重建的接線。LM 重建用「抽出既有 unigram／bigram
//! → 加新詞偽計數 → `Compact::build` → `encode`」，`ht_core::lm` 的
//! round-trip 測試驗證既有資料位元組不變。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ht_cli::cli::CliError;
use ht_cli::zh_manifest::counts_json;
use ht_core::lm::Compact;
use ht_data::zh::encode::{encode_lexicon, Sample};
use ht_data::zh::ledger::{
    chars_origin_map, check_origins, collect_origins, parse_ledger, validate_ledger,
    words_origin_map,
};
use ht_data::zh::merge::{
    base_tier, build_s2t, merge, parse_bopo_tsv, parse_mcbpmf, tier, HtEntry, MergeParams,
    MergedEntry, ScoreMode, DEFAULT_DISPLACE_EPSILON, DEFAULT_PSEUDO_UNI,
};
use ht_data::zh::{Lexicon, Lm};

/// 新詞的偽計數 unigram：固定 1e-6。
///
/// 界限：落在既有分佈 [min 3.56e-8, max 0.0427] 內、約 p85。理由：低於常用
/// 詞（我=0.005）不擠掉既有 top1，高於 UNSEEN（1e-8）讓新詞仍可被選取。
/// 所有合成值在報告裡可追溯。
const PSEUDO_COUNT: f64 = DEFAULT_PSEUDO_UNI;

/// T2／T3 新詞的 unigram 佔位值預設。
///
/// 它不是「偽計數」——那組詞沒有真實頻率；它只是讓詞面留在 LM 裡，成本
/// 落在候選截斷線內，不要因為 UNSEEN 而整批消失。取 1e-7：比 T1 的
/// 1e-6 低一個數量級，排序仍由 prw／bigram 主導。
const DEFAULT_PSEUDO_LOW: f64 = 1.0e-7;

/// `BigramPrunePolicy` 字串：manifest 與 report.txt 共用。
const BIGRAM_PRUNE_POLICY: &str = "min-count：只砍 bopomola-counts.tsv 有列出、且原始次數 \
< BigramMinCount 的 bigram；沒有列出的 pair（chewing-v4 獨有）保留；0 表示不砍。";

/// `PseudoUnigramPolicy` 字串：manifest 與 report.txt 共用同一份措辭。
fn pseudo_policy(pseudo_low: f64, pseudo_added: usize, low_added: usize, no_uni: usize) -> String {
    if pseudo_low > 0.0 {
        format!(
            "T1 新詞（有真實頻率）偽計數 {PSEUDO_COUNT:e}；T2／T3 新詞寫佔位 unigram \
             {pseudo_low:e}（只寫 unigram、不建 bigram，不改變它們的分數來源）。\
             本次 T1 新詞 {pseudo_added}、T2／T3 佔位 {low_added}。"
        )
    } else {
        format!(
            "只給 T1 新詞（有真實頻率）偽計數 {PSEUDO_COUNT:e}；T2／T3 新詞不進 LM，\
             引擎用 UNSEEN=1e-8。本次 T1 新詞 {pseudo_added}、T2／T3 無 unigram {no_uni}。"
        )
    }
}

/// overlay-add 要排除的標籤（CC BY-ND 3.0 TW，不可改作）。
const OVERLAY_EXCLUDE: &[&str] = &["萌典補詞"];

/// manifest `TierSource`：tier 規則的字串描述（可重現、可對照帳本）。
///
/// 與 [`ht_data::zh::merge::base_tier`]／[`ht_data::zh::merge::bopo_entry_tier`]
/// 同一套規則；這裡是給人的文件。
const TIER_SOURCE: &str = "基底詞條（chars.tsv／words.tsv）：origin 含 curated→T1；\
origin 是 CDC／政府名錄（cc-cedict、gov-agencies、moe-schools、nhi-hospitals、\
moi-places、moi-villages）→T2；origin 只有 cns11643 或含 mcbopomofo-rare→T3；\
在基底 LM 有真實頻率（uni>平滑地板）→T1；其餘→T2。規則產生（不在 TSV）的讀音\
繼承同詞面主讀音（prw 最大）的 tier。BopoMola 詞條：分數封頂\
（-7.17149945／-7.04116568／-6.60980192）→T2，否則→T1。T2／T3 新詞寫較低的\
佔位 unigram（預設 1e-7，`--pseudo-low` 可調，0 表示不寫）；不建 bigram。";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("zh-lexmerge：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), CliError> {
    let options = Options::parse(std::env::args().skip(1).collect())?;

    // 0. 來源帳本＋chars/words origin：build 的硬性檢查。
    //    chars/words 的每個 origin 都必須在帳本裡、pin 非空；缺一個就失敗。
    let sources_dir = options.data.join("lexicon");
    let ledger_path = sources_dir.join("sources").join("ledger.tsv");
    let ledger_text = read_file(&ledger_path)
        .map_err(|err| CliError::data(format!("來源帳本 {ledger_path:?}：{err}")))?;
    let ledger = parse_ledger(&ledger_text)
        .map_err(|err| CliError::data(format!("解析 {}：{err}", ledger_path.display())))?;
    // 授權白名單／pin 非 TBD／ND 排除／BopoMola 查帳（check_origins 也會
    // 再驗一次；這裡先擋，讓錯誤訊息指向帳本本身）。
    validate_ledger(&ledger).map_err(|errors| {
        let detail: Vec<String> = errors.iter().map(ToString::to_string).collect();
        CliError::data(format!("來源帳本驗證失敗：{}", detail.join("；")))
    })?;
    // BopoMola 實際來源：讀 checkout 的 commit 與輸入檔 hash，不寫死。
    let bopo_provenance = bopo_provenance(&options.bopomola)?;
    eprintln!("BopoMola 實際來源：{bopo_provenance}");
    // 帳本裡 bopomola* 列的 pin 必須與實際 commit 相符（前綴比對）；
    // 實際 commit 讀不到時只記錄 hash，不假裝對過帳。
    if let Some(commit) = bopo_provenance_commit(&bopo_provenance) {
        for row in ledger
            .iter()
            .filter(|r| r.origin.to_ascii_lowercase().starts_with("bopomola"))
        {
            let pin = row.pin.trim();
            if pin.len() >= 7
                && pin.bytes().all(|b| b.is_ascii_hexdigit())
                && !commit.starts_with(pin)
                && !pin.starts_with(&commit)
            {
                return Err(CliError::data(format!(
                    "帳本 {} 的 pin {pin} 與 BopoMola 實際 commit {commit} 不符；先更新帳本再合併",
                    row.origin
                )));
            }
        }
    }
    let chars_map = chars_origin_map(
        &read_file(&sources_dir.join("chars.tsv"))
            .map_err(|err| CliError::data(format!("chars.tsv：{err}")))?,
    )
    .map_err(|err| CliError::data(format!("解析 chars.tsv：{err}")))?;
    let words_map = words_origin_map(
        &read_file(&sources_dir.join("words.tsv"))
            .map_err(|err| CliError::data(format!("words.tsv：{err}")))?,
    )
    .map_err(|err| CliError::data(format!("解析 words.tsv：{err}")))?;
    let tsv_origins = collect_origins(&chars_map, &words_map);
    check_origins(&tsv_origins, &ledger).map_err(|errors| {
        let detail: Vec<String> = errors.iter().map(ToString::to_string).collect();
        CliError::data(format!(
            "chars/words 的 {} 個 origin 不在帳本（或 pin 空白）：{}",
            errors.len(),
            detail.join("；")
        ))
    })?;
    let ledger_sha = ht_data::zh::format::sha256_hex(ledger_text.as_bytes());
    eprintln!(
        "來源帳本 {} 個 origin；chars/words 的 {} 個 origin 全部在帳本且已 pin。ledger SHA-256 {}…。",
        ledger.len(),
        tsv_origins.len(),
        &ledger_sha[..16]
    );

    // 1. 讀基底詞庫（`lexicon/base/`，合并前的 0c-compile 產物）＋算每個詞條的
    //    tier。基底 LM 的「沒有頻率」平滑地板＝最小 unigram；`uni > floor` 即有
    //    真實頻率。規則產生（不在 TSV）的讀音繼承同詞面主讀音的 tier。
    let base_dir = options.data.join("lexicon").join("base");
    let lexicon_path = base_dir.join("lexicon.bin");
    let lexicon = Lexicon::open(&lexicon_path)
        .map_err(|err| CliError::data(format!("{lexicon_path:?}：{err}")))?;
    let lm_path = base_dir.join("lm.bin");
    let lm = Lm::open(&lm_path).map_err(|err| CliError::data(format!("{lm_path:?}：{err}")))?;
    let freq_floor = lm
        .unigrams()
        .map(|(_, prob)| prob)
        .fold(f64::INFINITY, f64::min);
    eprintln!("基底 LM 平滑地板（沒有頻率的詞共享此值）{freq_floor:e}。");

    // origin 映射：(詞面, 讀音) → origins（chars＋words 聯集）。
    let mut origin_map: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    for (key, origins) in chars_map.iter().chain(words_map.iter()) {
        origin_map
            .entry(key.clone())
            .or_default()
            .extend(origins.iter().cloned());
    }

    // 第一遍：收集所有基底詞條（詞面、讀音、prw、flags、TSV origin）。
    struct BaseRow {
        surface: String,
        reading: Vec<String>,
        prw: f32,
        flags: u8,
        origins: Option<BTreeSet<String>>,
    }
    let mut rows: Vec<BaseRow> = Vec::with_capacity(lexicon.len());
    for entry in lexicon.entries() {
        let reading = lexicon.reading_units(entry.index);
        let reading_owned: Vec<String> = reading.iter().map(|u| u.to_string()).collect();
        let origins = origin_map
            .get(&(entry.surface.to_string(), reading.join(" ")))
            .cloned();
        rows.push(BaseRow {
            surface: entry.surface.to_string(),
            reading: reading_owned,
            prw: entry.prw,
            flags: u8::from(entry.correction) | (u8::from(entry.rare) << 1),
            origins,
        });
    }

    // 每個詞面的主讀音（prw 最大；同 prw 取讀音字串最小）的 tier，供規則產生
    // 的讀音繼承。主讀音一定在 TSV（有 origin）。
    struct SurfaceBest {
        prw: f32,
        reading: String,
        tier: u8,
    }
    let mut surface_best: HashMap<&str, SurfaceBest> = HashMap::new();
    for row in &rows {
        let Some(origins) = &row.origins else {
            continue;
        };
        let has_freq = lm.uni(&row.surface) > freq_floor;
        let t = base_tier(
            &origins.iter().map(String::as_str).collect::<Vec<_>>(),
            has_freq,
        );
        let reading_str = row.reading.join(" ");
        let better = match surface_best.get(row.surface.as_str()) {
            None => true,
            Some(best) => row.prw > best.prw || (row.prw == best.prw && reading_str < best.reading),
        };
        if better {
            surface_best.insert(
                row.surface.as_str(),
                SurfaceBest {
                    prw: row.prw,
                    reading: reading_str,
                    tier: t,
                },
            );
        }
    }

    // 第二遍：算出每個詞條的 tier（TSV 用規則；規則產生繼承詞面主讀音）。
    let mut existing: Vec<HtEntry> = Vec::with_capacity(rows.len());
    for row in &rows {
        let tier = match &row.origins {
            Some(origins) => {
                let has_freq = lm.uni(&row.surface) > freq_floor;
                base_tier(
                    &origins.iter().map(String::as_str).collect::<Vec<_>>(),
                    has_freq,
                )
            }
            None => surface_best
                .get(row.surface.as_str())
                .map(|best| best.tier)
                .unwrap_or(tier::UNSET),
        };
        existing.push(HtEntry {
            surface: row.surface.clone(),
            reading: row.reading.clone(),
            prw: row.prw,
            flags: row.flags,
            tier,
        });
    }
    let char_table: BTreeSet<String> = existing
        .iter()
        .filter(|entry| entry.surface.chars().count() == 1)
        .map(|entry| entry.surface.clone())
        .collect();
    eprintln!("基底詞條 {}，單字 {}。", existing.len(), char_table.len());

    // 2. 簡轉繁映射（OpenCC TSCharacters 反向，只收唯一且簡≠繁）。
    let s2t_path = options.data.join("opencc").join("TSCharacters.txt");
    let s2t_text = std::fs::read_to_string(&s2t_path)
        .map_err(|err| CliError::data(format!("{s2t_path:?}：{err}")))?;
    let s2t = build_s2t(&s2t_text);
    eprintln!("簡轉繁映射 {} 筆。", s2t.len());

    // 3. 解析 BopoMola 檔案。
    let bopo = read_bopo(&options.bopomola)?;
    // ND 雙重排除的第二層：標籤排除在 read_bopo，帳本授權排除在
    // validate_ledger；這裡再斷言產物裡沒有萌典補詞 origin。
    if bopo.iter().any(|e| e.origin.contains("萌典補詞")) {
        return Err(CliError::data(
            "BopoMola 輸入仍含萌典補詞（CC BY-ND）詞條，拒絕合併".into(),
        ));
    }
    // 每個 bopomola origin 都要能在帳本查到（查帳本）。
    {
        let bopo_origins: BTreeSet<String> = bopo.iter().map(|e| e.origin.clone()).collect();
        check_origins(&bopo_origins, &ledger).map_err(|errors| {
            let detail: Vec<String> = errors.iter().map(ToString::to_string).collect();
            CliError::data(format!("BopoMola origin 查帳本失敗：{}", detail.join("；")))
        })?;
    }
    eprintln!("BopoMola 詞條 {} 筆。", bopo.len());

    // 4. 合併。基底 LM（`lexicon/base/lm.bin`，無偽計數）已在步驟 1 載入。
    //    uni_lookup：既有詞查 Lm，新詞回傳偽計數（由呼叫端決定）。
    let existing_surfaces: BTreeSet<&str> = existing
        .iter()
        .map(|entry| entry.surface.as_str())
        .collect();
    // 我們的 lm 有哪些詞面：用來區分「有真頻率」與「完全未登錄」。
    let lm_surfaces: std::collections::HashSet<&str> =
        lm.unigrams().map(|(surface, _)| surface).collect();
    let params = MergeParams {
        char_table: &char_table,
        s2t: &s2t,
        score_mode: if options.score_from_lm {
            ScoreMode::FromLm
        } else {
            ScoreMode::Upstream
        },
        pseudo_uni: PSEUDO_COUNT,
        displace_epsilon: DEFAULT_DISPLACE_EPSILON,
    };
    let mut result = merge(&existing, &bopo, &params, &|surface| {
        lm_surfaces.contains(surface).then(|| lm.uni(surface))
    })
    .map_err(|err| CliError::data(format!("合併失敗：{err}")))?;
    eprintln!(
        "合并後詞條 {}，新詞詞面 {}，補讀音 {}，丟棄 {}，簡轉繁 {}，擠掉 {}，墊高 {}。",
        result.entries.len(),
        result.report.counts.new_surfaces,
        result.report.counts.added_readings,
        result.report.counts.dropped,
        result.report.counts.converted,
        result.report.counts.displaced,
        result.report.counts.clamped,
    );

    // 4b. 路徑級 displacement：merge 只看單一詞條，但引擎候選是整條讀音的
    //     路徑。對 lm 沒登錄的新詞，用舊詞庫跑一次與引擎同式的 Viterbi，
    //     取得同讀音既有候選第一名的成本上界，再把新詞墊到它之後。
    let path_clamps = if options.score_from_lm {
        path_clamp_entries(&existing, &mut result.entries, &lm_surfaces, &lm)?
    } else {
        Vec::new()
    };
    eprintln!("路徑級墊高 {} 筆。", path_clamps.len());

    // 5. 寫 shadow lexicon.bin：tier 寫進 flags 的 bit 2–3。
    std::fs::create_dir_all(&options.out)
        .map_err(|err| CliError::data(format!("建立 {:?}：{err}", options.out)))?;
    let samples: Vec<Sample> = result
        .entries
        .iter()
        .map(|entry| {
            let refs: Vec<&str> = entry.reading.iter().map(String::as_str).collect();
            Sample::tiered(&entry.surface, &refs, entry.prw, entry.flags, entry.tier)
        })
        .collect();
    let lexicon_bytes = encode_lexicon(&samples);
    let lexicon_out = options.out.join("lexicon.bin");
    std::fs::write(&lexicon_out, &lexicon_bytes)
        .map_err(|err| CliError::data(format!("寫入 {lexicon_out:?}：{err}")))?;
    eprintln!("shadow lexicon.bin：{} 位元組。", lexicon_bytes.len());

    // 6. 重建 shadow lm.bin：抽出基底 unigram／bigram，T1 新詞偽計數，
    //    T2/T3 新詞佔位（`--pseudo-low`，0 表示不寫），可選低頻 bigram 剪枝。
    let counts_sha = if options.bigram_min_count > 0 {
        let path = options.bigram_counts.as_ref().ok_or_else(|| {
            CliError::Usage("--bigram-min-count > 0 時必須給 --bigram-counts".into())
        })?;
        let bytes =
            std::fs::read(path).map_err(|err| CliError::data(format!("{path:?}：{err}")))?;
        Some(ht_data::zh::format::sha256_hex(&bytes))
    } else {
        None
    };
    let rebuilt_lm = rebuild_lm(
        &lm_path,
        &result.entries,
        &existing_surfaces,
        options.pseudo_low,
        options.bigram_min_count,
        options.bigram_counts.as_deref(),
        &options.bigram_exclude,
    )?;
    let lm_bytes = rebuilt_lm.bytes;
    let lm_out = options.out.join("lm.bin");
    std::fs::write(&lm_out, &lm_bytes)
        .map_err(|err| CliError::data(format!("寫入 {lm_out:?}：{err}")))?;
    eprintln!("shadow lm.bin：{} 位元組。", lm_bytes.len());

    // 7. 各 tier 筆數（flags bit 2–3 的實際分佈）。
    let mut tier_counts = [0usize; 4]; // [未分層, T1, T2, T3]
    for entry in &result.entries {
        tier_counts[entry.tier as usize] += 1;
    }

    // 8. manifest.json。
    write_manifest(
        &options,
        &lexicon_bytes,
        &lm_bytes,
        &result,
        rebuilt_lm.bigrams,
        rebuilt_lm.words,
        path_clamps.len(),
        &ledger_sha,
        &tier_counts,
        rebuilt_lm.t1_added,
        rebuilt_lm.low_added,
        rebuilt_lm.no_uni,
        rebuilt_lm.pruned,
        counts_sha.as_deref(),
        &options.bigram_exclude,
        options.bigram_exclude_inline_len,
        options.bigram_exclude_file.as_ref(),
        rebuilt_lm.excluded,
        &bopo_provenance,
    )?;

    // 9. 衝突報告。
    write_report(
        &options,
        &result,
        &path_clamps,
        &ledger,
        &tier_counts,
        rebuilt_lm.words,
        rebuilt_lm.t1_added,
        rebuilt_lm.low_added,
        rebuilt_lm.no_uni,
        rebuilt_lm.pruned,
        counts_sha.as_deref(),
        &options.bigram_exclude,
        options.bigram_exclude_inline_len,
        options.bigram_exclude_file.as_ref(),
        rebuilt_lm.excluded,
        &lm_bytes,
        &lexicon_bytes,
        rebuilt_lm.bigrams,
    )?;

    Ok(())
}

/// 一筆路徑級墊高。
struct PathClamp {
    /// 讀音（空白分隔）。
    reading: String,
    /// 新詞詞面。
    surface: String,
    /// 既有第一名成本（引擎單位）。
    old_cost: i64,
    /// 墊高前的新詞成本（引擎單位）。
    natural_cost: i64,
    /// 墊高後的目標成本下限。
    floor: i64,
    /// 調整前的 `prw`。
    prw_before: f32,
    /// 調整後的 `prw`。
    prw_after: f32,
}

/// 路徑級 displacement 檢查。
///
/// 引擎的候選是整條讀音的路徑，可能由多個既有詞條接起來（例如「那些月繳」
/// 是「那些」＋「月」＋「繳」）。merge 只看單一詞條的 (詞面, 讀音)，抓不到
/// 這種情形，所以這裡用既有詞庫跑一次與引擎同式的 Viterbi，取得同讀音既有
/// 候選第一名的成本，再把 lm 沒登錄的新詞墊到它之後。
fn path_clamp_entries(
    existing: &[HtEntry],
    entries: &mut [MergedEntry],
    lm_surfaces: &std::collections::HashSet<&str>,
    lm: &Lm,
) -> Result<Vec<PathClamp>, CliError> {
    // 與引擎載入路徑同式的 ScoreContext（unknown_cost 30,000，其餘預設）。
    // 不再讀 shipped 資料包，讓 build 只依賴 `lexicon/base/`＋帳本＋TSV。
    let ctx = ht_core::score::ScoreContext {
        unknown_cost: 30_000,
        ..ht_core::score::ScoreContext::default()
    };
    let index = PathIndex::build(existing, lm);
    let mut cache: std::collections::HashMap<String, Option<i64>> =
        std::collections::HashMap::new();
    let mut clamps = Vec::new();
    let mut checked = 0usize;
    for entry in entries.iter_mut() {
        if entry.origin == "ht" || lm_surfaces.contains(entry.surface.as_str()) {
            continue;
        }
        let reading_str = entry.reading.join(" ");
        let best = *cache
            .entry(reading_str.clone())
            .or_insert_with(|| index.best_path(&entry.reading, lm, &ctx));
        checked += 1;
        let Some(old_cost) = best else {
            continue;
        };

        let units = entry.reading.len();
        let len_adj = ctx.length_adjustment(units) as i64;
        let uni = PSEUDO_COUNT;
        let interp = (1.0 - ctx.bigram_mu) * uni;
        let lm_adj = ht_core::score::probability_cost(interp) as i64
            - ht_core::score::probability_cost(uni) as i64;
        let base = ht_core::score::probability_cost(uni) as i64 + len_adj + lm_adj;
        let natural_cost = ht_core::score::probability_cost(entry.prw as f64) as i64 + base;
        let floor = old_cost + DEFAULT_DISPLACE_EPSILON;
        if natural_cost >= floor {
            continue;
        }
        let target_delta = floor - base;
        let prw_before = entry.prw;
        entry.prw = prw_for_cost(target_delta);
        let final_cost = ht_core::score::probability_cost(entry.prw as f64) as i64 + base;
        clamps.push(PathClamp {
            reading: reading_str,
            surface: entry.surface.clone(),
            old_cost,
            natural_cost,
            floor,
            prw_before,
            prw_after: entry.prw,
        });
        if final_cost < floor {
            eprintln!(
                "警告：{} 墊高後仍低於下限（{} < {}）",
                clamps.last().unwrap().surface,
                final_cost,
                floor
            );
        }
    }
    eprintln!("路徑級檢查 {} 筆新詞。", checked);
    Ok(clamps)
}

/// 既有詞庫的讀音索引；`best_path` 用它跑與引擎同式的 Viterbi。
struct PathIndex {
    by_reading: std::collections::HashMap<String, Vec<PathEntry>>,
}

/// 一個既有詞條在 Viterbi 裡的一步。
struct PathEntry {
    surface: String,
    dict_cost: i64,
    penalty: i64,
}

impl PathIndex {
    fn build(existing: &[HtEntry], lm: &Lm) -> PathIndex {
        // 單字詞條：非主要讀音要加引擎的 3000 懲罰。
        let mut cheapest: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
        for entry in existing {
            let dict_cost = ht_core::score::probability_cost(entry.prw as f64) as i64
                + ht_core::score::probability_cost(lm.uni(&entry.surface)) as i64;
            let slot = cheapest.entry(entry.surface.as_str()).or_insert(dict_cost);
            *slot = (*slot).min(dict_cost);
        }
        let mut by_reading: std::collections::HashMap<String, Vec<PathEntry>> =
            std::collections::HashMap::new();
        for entry in existing {
            let dict_cost = ht_core::score::probability_cost(entry.prw as f64) as i64
                + ht_core::score::probability_cost(lm.uni(&entry.surface)) as i64;
            let is_single_char = entry.reading.len() == 1 && entry.surface.chars().count() == 1;
            let penalty = if is_single_char
                && cheapest
                    .get(entry.surface.as_str())
                    .is_some_and(|cheapest| dict_cost > *cheapest)
            {
                3000
            } else {
                0
            };
            by_reading
                .entry(entry.reading.join(" "))
                .or_default()
                .push(PathEntry {
                    surface: entry.surface.clone(),
                    dict_cost,
                    penalty,
                });
        }
        PathIndex { by_reading }
    }

    /// 用既有詞庫拼出整條讀音的最小成本；沒有完整詞庫路徑回傳 `None`。
    ///
    /// 不含 bigram（一律用 `(1-μ)·uni` 的內插下限）。bigram 只會讓實際成本
    /// 更低，所以這個值是既有路徑成本的**上界**；拿它當新詞下界是保守做法，
    /// 保證新詞不會擠到既有候選前面，代價是可能墊得比實際需要更高。
    fn best_path(
        &self,
        reading: &[String],
        lm: &Lm,
        ctx: &ht_core::score::ScoreContext,
    ) -> Option<i64> {
        let n = reading.len();
        let mut costs: Vec<Option<i64>> = vec![None; n + 1];
        costs[0] = Some(0);
        let max_units = if ctx.max_word_units == 0 {
            n
        } else {
            ctx.max_word_units.min(n)
        };
        for start in 0..n {
            let Some(cost) = costs[start] else {
                continue;
            };
            for len in 1..=max_units.min(n - start) {
                let key = reading[start..start + len].join(" ");
                let Some(candidates) = self.by_reading.get(&key) else {
                    continue;
                };
                let connection = if start == 0 { 0 } else { 1 };
                let length_adj = ctx.length_adjustment(len) as i64;
                for candidate in candidates {
                    let uni = lm.uni(&candidate.surface);
                    let interp = (1.0 - ctx.bigram_mu) * uni;
                    let lm_adj = ht_core::score::probability_cost(interp) as i64
                        - ht_core::score::probability_cost(uni) as i64;
                    let total = cost
                        + candidate.dict_cost
                        + candidate.penalty
                        + length_adj
                        + connection
                        + lm_adj;
                    let slot = &mut costs[start + len];
                    if slot.is_none_or(|best| total < best) {
                        *slot = Some(total);
                    }
                }
            }
        }
        costs[n]
    }
}

/// 回傳 `probability_cost(prw) >= delta` 的最大 `prw`（成本剛好跨過門檻）。
fn prw_for_cost(delta: i64) -> f32 {
    let mut d = delta.max(1);
    while d <= 100_000 {
        let prw = (-(d as f64) / 1000.0).exp() as f32;
        if prw > 0.0 && prw <= 1.0 && ht_core::score::probability_cost(prw as f64) as i64 >= delta {
            return prw;
        }
        d += 1;
    }
    f32::from_bits(1)
}

/// BopoMola 實際來源字串：`bopomola@<實際 commit> inputs-sha256:<hash>`。
/// commit 讀 git checkout 的 HEAD；不是 checkout 就寫明 unknown，
/// 但輸入檔 hash 一律實算，不寫死任何 commit。
fn bopo_provenance(bopomola: &Path) -> Result<String, CliError> {
    let commit = std::process::Command::new("git")
        .arg("-C")
        .arg(bopomola)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|c| c.len() >= 7 && c.bytes().all(|b| b.is_ascii_hexdigit()));
    let lexicon_dir = bopomola.join("data").join("lexicon");
    let packs_dir = bopomola.join("data").join("packs");
    let mut digest_input = Vec::new();
    for path in [
        lexicon_dir.join("overlay-add.tsv"),
        lexicon_dir.join("sandhi-add.tsv"),
        lexicon_dir.join("names-add.tsv"),
        packs_dir.join("acg-add.tsv"),
        packs_dir.join("it-add.tsv"),
        packs_dir.join("beauty-add.tsv"),
        lexicon_dir.join("mcbpmf-data.txt"),
    ] {
        let bytes =
            std::fs::read(&path).map_err(|err| CliError::data(format!("{path:?}：{err}")))?;
        digest_input.extend_from_slice(path.to_string_lossy().as_bytes());
        digest_input.extend_from_slice(&bytes);
    }
    let hash = ht_data::zh::format::sha256_hex(&digest_input);
    Ok(match commit {
        Some(commit) => format!("bopomola@{commit} inputs-sha256:{hash}"),
        None => format!("bopomola@unknown-non-git-checkout inputs-sha256:{hash}"),
    })
}

fn bopo_provenance_commit(provenance: &str) -> Option<String> {
    let rest = provenance.strip_prefix("bopomola@")?;
    let commit = rest.split_whitespace().next()?;
    (commit.len() >= 7 && commit.bytes().all(|b| b.is_ascii_hexdigit())).then(|| commit.to_string())
}

/// 讀 BopoMola 各檔。
fn read_bopo(bopomola: &Path) -> Result<Vec<ht_data::zh::merge::BopoEntry>, CliError> {
    let mut out = Vec::new();
    let lexicon_dir = bopomola.join("data").join("lexicon");
    let packs_dir = bopomola.join("data").join("packs");

    let parse = |path: &Path, exclude: &[&str]| -> Result<Vec<_>, CliError> {
        let text = read_file(path)?;
        parse_bopo_tsv(&text, exclude)
            .map_err(|err| CliError::data(format!("解析 {}：{err}", path.display())))
    };

    // overlay-add：排除萌典補詞。
    out.extend(parse(
        &lexicon_dir.join("overlay-add.tsv"),
        OVERLAY_EXCLUDE,
    )?);
    // sandhi-add：全收。
    out.extend(parse(&lexicon_dir.join("sandhi-add.tsv"), &[])?);
    // names-add：全收。
    out.extend(parse(&lexicon_dir.join("names-add.tsv"), &[])?);
    // 主題包：acg／it／beauty。
    out.extend(parse(&packs_dir.join("acg-add.tsv"), &[])?);
    out.extend(parse(&packs_dir.join("it-add.tsv"), &[])?);
    out.extend(parse(&packs_dir.join("beauty-add.tsv"), &[])?);
    // mcbpmf 差分：ht 已既有基底，merge 的 ht 為準會處理差分。
    let mcbpmf_path = lexicon_dir.join("mcbpmf-data.txt");
    let mcbpmf_text = read_file(&mcbpmf_path)?;
    out.extend(
        parse_mcbpmf(&mcbpmf_text)
            .map_err(|err| CliError::data(format!("解析 {}：{err}", mcbpmf_path.display())))?,
    );
    Ok(out)
}

fn read_file(path: &Path) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|err| CliError::data(format!("{path:?}：{err}")))
}

/// `rebuild_lm` 的結果。
struct RebuiltLm {
    bytes: Vec<u8>,
    bigrams: usize,
    words: usize,
    t1_added: usize,
    low_added: usize,
    no_uni: usize,
    /// 被 min-count 砍掉的 bigram 數。
    pruned: usize,
    /// 被 `--bigram-exclude` 實際砍掉的 bigram 數。
    excluded: usize,
}

/// 重建 shadow lm.bin。抽出基底 LM 的 unigram 與 bigram，T1 新詞給偽計數、
/// T2／T3 新詞寫佔位值（`pseudo_low`，0 表示不寫）；`bigram_min_count > 0`
/// 時先用原始 pair 次數砍掉低頻 bigram；`bigram_exclude` 的 pair 一律砍掉。
fn rebuild_lm(
    lm_path: &Path,
    entries: &[ht_data::zh::merge::MergedEntry],
    existing_surfaces: &BTreeSet<&str>,
    pseudo_low: f64,
    bigram_min_count: u32,
    bigram_counts: Option<&Path>,
    bigram_exclude: &[(String, String)],
) -> Result<RebuiltLm, CliError> {
    let bytes =
        std::fs::read(lm_path).map_err(|err| CliError::data(format!("{lm_path:?}：{err}")))?;
    let compact = Compact::decode(&bytes)
        .map_err(|err| CliError::data(format!("解碼 {lm_path:?}：{err}")))?;
    let lm = Lm::open(lm_path).map_err(|err| CliError::data(format!("開啟 {lm_path:?}：{err}")))?;

    let mut uni: HashMap<String, f64> = HashMap::new();
    for (word, prob) in lm.unigrams() {
        uni.insert(word.to_string(), prob);
    }
    let mut bi: HashMap<(String, String), f64> = HashMap::new();
    compact.each_bigram(|left, right, prob| {
        bi.insert((left.to_string(), right.to_string()), prob);
    });
    eprintln!("基底 LM：{} 詞、{} bigram。", uni.len(), bi.len());
    let pruned = if bigram_min_count > 0 {
        let counts = bigram_counts.ok_or_else(|| {
            CliError::Usage("--bigram-min-count > 0 時必須給 --bigram-counts".into())
        })?;
        prune_bigrams(&mut bi, &uni, bigram_min_count, counts)?
    } else {
        0
    };
    let excluded = exclude_bigrams(&mut bi, bigram_exclude);

    // 新詞面（不在既有詞面集合、非 ht）：T1→偽計數；T2/T3→佔位值（可設 0 關閉）。
    let mut new_surfaces: BTreeSet<&str> = BTreeSet::new();
    let mut tier1_surfaces: BTreeSet<&str> = BTreeSet::new();
    for entry in entries {
        if entry.origin == "ht" {
            continue;
        }
        if existing_surfaces.contains(entry.surface.as_str()) {
            continue;
        }
        new_surfaces.insert(entry.surface.as_str());
        if entry.tier == tier::T1 {
            tier1_surfaces.insert(entry.surface.as_str());
        }
    }
    let mut added = 0usize;
    let mut low_added = 0usize;
    for surface in &new_surfaces {
        if uni.contains_key(*surface) {
            continue;
        }
        if tier1_surfaces.contains(surface) {
            uni.insert((*surface).to_string(), PSEUDO_COUNT);
            added += 1;
        } else if pseudo_low > 0.0 {
            uni.insert((*surface).to_string(), pseudo_low);
            low_added += 1;
        }
    }
    let no_uni = new_surfaces.len() - added - low_added;
    eprintln!(
        "新詞 unigram：T1 偽計數 {} 詞；T2/T3 佔位 {} 詞；沒有 unigram {} 詞。",
        added, low_added, no_uni
    );

    let rebuilt =
        Compact::build(&uni, &bi).map_err(|err| CliError::data(format!("重建 LM：{err}")))?;
    let bigrams = rebuilt.bigrams();
    let words = uni.len();
    Ok(RebuiltLm {
        bytes: rebuilt.encode(),
        bigrams,
        words,
        t1_added: added,
        low_added,
        no_uni,
        pruned,
        excluded,
    })
}

/// 丟掉 `--bigram-exclude` 指定的 pair，回傳真的砍掉幾筆。
///
/// 只砍清單裡真的存在於基底 LM 的 pair；清單有、LM 沒有的不算。
fn exclude_bigrams(bi: &mut HashMap<(String, String), f64>, exclude: &[(String, String)]) -> usize {
    let mut removed = 0;
    for (left, right) in exclude {
        if bi.remove(&(left.clone(), right.clone())).is_some() {
            removed += 1;
        }
    }
    if !exclude.is_empty() {
        eprintln!(
            "bigram exclude：清單 {} 筆，實際砍掉 {removed} 筆。",
            exclude.len()
        );
    }
    removed
}

/// 解析 `--bigram-exclude`：`前詞=後詞[,前詞=後詞...]`。
fn parse_exclude(text: &str) -> Result<Vec<(String, String)>, CliError> {
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((left, right)) = item.split_once('=') else {
            return Err(CliError::Usage(format!(
                "--bigram-exclude 的每一項都要是 前詞=後詞：{item}"
            )));
        };
        if left.is_empty() || right.is_empty() || right.contains('=') {
            return Err(CliError::Usage(format!(
                "--bigram-exclude 的每一項都要是 前詞=後詞：{item}"
            )));
        }
        out.push((left.to_string(), right.to_string()));
    }
    Ok(out)
}

/// 丟掉原始 pair 次數低於 `min_count` 的 bigram，回傳砍掉的筆數。
///
/// 次數來源是 `bopomola-counts.tsv`（`前詞\t後詞\t整數次數`）。**只砍檔案裡\
/// 有列出、且次數 < `min_count` 的 pair**；沒有列出的 pair（chewing-v4 獨有）
/// 保留——那份檔案沒有牠們的次數，砍掉等於擅自刪掉另一個來源的證據。
fn prune_bigrams(
    bi: &mut HashMap<(String, String), f64>,
    uni: &HashMap<String, f64>,
    min_count: u32,
    counts_path: &Path,
) -> Result<usize, CliError> {
    use std::io::{BufRead, BufReader};

    let index: HashMap<&str, u32> = uni
        .keys()
        .enumerate()
        .map(|(i, word)| (word.as_str(), i as u32))
        .collect();
    let file = std::fs::File::open(counts_path)
        .map_err(|err| CliError::data(format!("{counts_path:?}：{err}")))?;
    // 同一組 pair 可能分好幾行（不同來源合併前），先加總再判斷。
    let mut counts: HashMap<(u32, u32), u32> = HashMap::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|err| CliError::data(format!("{counts_path:?}：{err}")))?;
        if line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(prev), Some(next), Some(count)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Some(&left), Some(&right)) = (index.get(prev), index.get(next)) else {
            continue;
        };
        let count: u32 = match count.parse() {
            Ok(value) => value,
            Err(_) => continue,
        };
        *counts.entry((left, right)).or_default() += count;
    }

    let before = bi.len();
    bi.retain(
        |(left, right), _| match (index.get(left.as_str()), index.get(right.as_str())) {
            (Some(&l), Some(&r)) => counts.get(&(l, r)).is_none_or(|count| *count >= min_count),
            _ => true,
        },
    );
    let pruned = before - bi.len();
    eprintln!("bigram min-count：< {min_count} 砍掉 {pruned} 筆（次數來源 {counts_path:?}）。");
    Ok(pruned)
}

/// 寫 manifest.json：除了 size／SHA-256／counts，還記錄 tier 規則（TierSource）、
/// 各層筆數（TierCounts）、PseudoUnigram 的用途、以及帳本 SHA-256。
#[allow(clippy::too_many_arguments)]
fn write_manifest(
    options: &Options,
    lexicon_bytes: &[u8],
    lm_bytes: &[u8],
    result: &ht_data::zh::merge::MergeResult,
    bigram_count: usize,
    lm_words: usize,
    path_clamped: usize,
    ledger_sha: &str,
    tier_counts: &[usize; 4],
    pseudo_added: usize,
    low_added: usize,
    no_uni: usize,
    bigram_pruned: usize,
    bigram_counts_sha: Option<&str>,
    bigram_exclude: &[(String, String)],
    bigram_exclude_inline_len: usize,
    bigram_exclude_file: Option<&ExcludeFile>,
    bigram_excluded: usize,
    bopo_provenance: &str,
) -> Result<(), CliError> {
    // 沿用基底 pack（`lexicon/base/manifest.json`）的 0c-compile options，
    // 再加 merge／tier 註記。不讀 shipped `build-zh-bigram/`，讓 build 自足。
    let base_manifest_path = options
        .data
        .join("lexicon")
        .join("base")
        .join("manifest.json");
    let mut options_value = serde_json::json!({});
    if base_manifest_path.is_file() {
        let base_text = read_file(&base_manifest_path)?;
        let base_manifest: serde_json::Value = serde_json::from_str(&base_text)
            .map_err(|err| CliError::data(format!("解析基底 manifest：{err}")))?;
        if let Some(obj) = base_manifest.get("options").and_then(|v| v.as_object()) {
            options_value = serde_json::json!(obj);
        }
    }
    if let Some(obj) = options_value.as_object_mut() {
        obj.insert(
            "MergedFrom".to_string(),
            serde_json::json!(format!("{bopo_provenance}（tiered shadow）")),
        );
        obj.insert(
            "ScoreMode".to_string(),
            serde_json::json!(if options.score_from_lm {
                "from-lm"
            } else {
                "upstream"
            }),
        );
        obj.insert("PseudoUnigram".to_string(), serde_json::json!(PSEUDO_COUNT));
        obj.insert(
            "PseudoUnigramT2T3".to_string(),
            serde_json::json!(options.pseudo_low),
        );
        obj.insert(
            "PseudoUnigramPolicy".to_string(),
            serde_json::json!(pseudo_policy(
                options.pseudo_low,
                pseudo_added,
                low_added,
                no_uni
            )),
        );
        obj.insert(
            "DisplaceEpsilon".to_string(),
            serde_json::json!(DEFAULT_DISPLACE_EPSILON),
        );
        obj.insert("PathClamped".to_string(), serde_json::json!(path_clamped));
        obj.insert("TierSource".to_string(), serde_json::json!(TIER_SOURCE));
        obj.insert(
            "TierCounts".to_string(),
            serde_json::json!({
                "unset": tier_counts[0],
                "T1": tier_counts[1],
                "T2": tier_counts[2],
                "T3": tier_counts[3],
            }),
        );
        obj.insert("NoUnigramWords".to_string(), serde_json::json!(no_uni));
        for (key, value) in
            bigram_prune_options(options.bigram_min_count, bigram_pruned, bigram_counts_sha)
                .as_object()
                .expect("bigram_prune_options 固定回傳物件")
        {
            obj.insert(key.clone(), value.clone());
        }
        for (key, value) in bigram_exclude_options(
            bigram_exclude,
            bigram_exclude_inline_len,
            bigram_exclude_file,
            bigram_excluded,
        )
        .as_object()
        .expect("bigram_exclude_options 固定回傳物件")
        {
            obj.insert(key.clone(), value.clone());
        }
        obj.insert("LedgerSha256".to_string(), serde_json::json!(ledger_sha));
    }

    let words: BTreeSet<&str> = result
        .entries
        .iter()
        .map(|entry| entry.surface.as_str())
        .collect();
    let manifest = serde_json::json!({
        "format": 1,
        "files": {
            "lexicon.bin": {
                "sha256": ht_data::zh::format::sha256_hex(lexicon_bytes),
                "size": lexicon_bytes.len(),
            },
            "lm.bin": {
                "sha256": ht_data::zh::format::sha256_hex(lm_bytes),
                "size": lm_bytes.len(),
            },
        },
        "counts": counts_json(result.entries.len(), words.len(), lm_words, bigram_count),
        "options": options_value,
    });
    let manifest_path = options.out.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|err| CliError::data(format!("序列化 manifest：{err}")))?;
    std::fs::write(&manifest_path, text)
        .map_err(|err| CliError::data(format!("寫入 {manifest_path:?}：{err}")))?;
    eprintln!("寫入 {manifest_path:?}。");
    Ok(())
}

/// 寫衝突報告（每類前 50 筆）＋來源 pin 清單＋各 tier 筆數＋丟棄理由。
#[allow(clippy::too_many_arguments)]
fn write_report(
    options: &Options,
    result: &ht_data::zh::merge::MergeResult,
    path_clamps: &[PathClamp],
    ledger: &[ht_data::zh::ledger::LedgerRow],
    tier_counts: &[usize; 4],
    lm_words: usize,
    pseudo_added: usize,
    low_added: usize,
    no_uni: usize,
    bigram_pruned: usize,
    bigram_counts_sha: Option<&str>,
    bigram_exclude: &[(String, String)],
    bigram_exclude_inline_len: usize,
    bigram_exclude_file: Option<&ExcludeFile>,
    bigram_excluded: usize,
    lm_bytes: &[u8],
    lexicon_bytes: &[u8],
    bigram_count: usize,
) -> Result<(), CliError> {
    let mut text = String::new();
    let counts = &result.report.counts;

    // 產物摘要：拿到 report.txt 就能對 SHA，不必另外開 manifest。
    text.push_str(&format!(
        "== 產物 ==\n  lm.bin sha256：{}；大小 {} 位元組；bigram 數 {}\n  \
         lexicon.bin sha256：{}；大小 {} 位元組\n",
        ht_data::zh::format::sha256_hex(lm_bytes),
        lm_bytes.len(),
        bigram_count,
        ht_data::zh::format::sha256_hex(lexicon_bytes),
        lexicon_bytes.len(),
    ));

    // 來源 pin 清單（帳本）。
    text.push_str("== 來源 pin 清單（sources/ledger.tsv）==\n");
    for row in ledger {
        text.push_str(&format!(
            "  {}｜{}｜pin {}｜{}｜tier {}｜{}\n",
            row.origin, row.upstream, row.pin, row.license, row.tier, row.note
        ));
    }

    // 各 tier 筆數。
    text.push_str(&format!(
        "\n== 各 tier 筆數（flags bit 2–3）==\n  未分層：{}\n  T1：{}\n  T2：{}\n  T3：{}\n\
         \n== LM tier 政策 ==\n  lm_words：{}\n  PseudoUnigram（T1）：{}\n  PseudoUnigramT2T3：{}\n  T1 新詞數：{}\n  T2／T3 佔位數：{}\n  T2／T3 無 unigram 數：{}\n  PseudoUnigramPolicy：{}\n",
        tier_counts[0],
        tier_counts[1],
        tier_counts[2],
        tier_counts[3],
        lm_words,
        PSEUDO_COUNT,
        options.pseudo_low,
        pseudo_added,
        low_added,
        no_uni,
        pseudo_policy(options.pseudo_low, pseudo_added, low_added, no_uni),
    ));
    text.push_str(&bigram_prune_report(
        options.bigram_min_count,
        bigram_pruned,
        bigram_counts_sha,
    ));
    text.push_str(&bigram_exclude_report(
        bigram_exclude,
        bigram_exclude_inline_len,
        bigram_exclude_file,
        bigram_excluded,
    ));

    text.push_str(&format!(
        "\nBopoMola 合併報告（評分模式：{}）\n\
         \n\
         既有詞條：{}\n\
         BopoMola 輸入：{}\n\
         合并後詞條：{}\n\
         新詞詞面：{}\n\
         補給既有詞面的讀音：{}\n\
         丟棄的詞：{}\n\
         簡轉繁觸發：{}\n\
         新詞擠掉舊第一名：{}\n\
         墊到既有第一名之後：{}\n\
         路徑級墊高（引擎候選）：{}\n\
         偽計數 unigram：{}\n\
         墊高 epsilon（毫成本）：{}\n",
        if options.score_from_lm {
            "from-lm（B+）"
        } else {
            "upstream（A）"
        },
        counts.existing,
        counts.bopo_total,
        result.entries.len(),
        counts.new_surfaces,
        counts.added_readings,
        counts.dropped,
        counts.converted,
        counts.displaced,
        counts.clamped,
        path_clamps.len(),
        PSEUDO_COUNT,
        DEFAULT_DISPLACE_EPSILON,
    ));

    text.push_str("\n== 詞面同名不同讀音（前 50）==\n");
    for extra in result.report.extra_readings.iter().take(50) {
        text.push_str(&format!(
            "  {}：補讀音 {}（{}\n",
            extra.surface,
            extra.readings.join("、"),
            extra.origin
        ));
    }

    text.push_str("\n== 缺單字讀音而丟棄的詞（前 50）==\n");
    for dropped in result.report.dropped.iter().take(50) {
        text.push_str(&format!(
            "  {}：缺字 {}（{}\n",
            dropped.surface,
            dropped.missing_chars.iter().collect::<String>(),
            dropped.origin
        ));
    }

    text.push_str("\n== 新詞擠掉舊第一名（前 50）==\n");
    for disp in result.report.displaced.iter().take(50) {
        text.push_str(&format!(
            "  {}：新「{}」prw={} cost={} < 舊「{}」prw={} cost={}\n",
            disp.reading,
            disp.new_surface,
            disp.new_prw,
            disp.new_cost,
            disp.old_surface,
            disp.old_prw,
            disp.old_cost
        ));
    }

    text.push_str("\n== B+ 墊到既有第一名之後（前 50）==\n");
    for clamp in result.report.clamped.iter().take(50) {
        text.push_str(&format!(
            "  {}：新「{}」{} prw {}→{} cost {}→≥{}\n",
            clamp.reading,
            clamp.surface,
            if clamp.in_lm {
                "lm 有詞但頻率沒比較高"
            } else {
                "lm 未登錄"
            },
            clamp.prw_before,
            clamp.prw_after,
            clamp.natural_cost,
            clamp.floor
        ));
    }

    text.push_str("\n== 路徑級墊高（前 50）==\n");
    for clamp in path_clamps.iter().take(50) {
        text.push_str(&format!(
            "  {}：新「{}」cost {}→≥{}（舊第一名 cost {}）prw {}→{}\n",
            clamp.reading,
            clamp.surface,
            clamp.natural_cost,
            clamp.floor,
            clamp.old_cost,
            clamp.prw_before,
            clamp.prw_after
        ));
    }

    let report_path = options.out.join("report.txt");
    std::fs::write(&report_path, &text)
        .map_err(|err| CliError::data(format!("寫入 {report_path:?}：{err}")))?;
    eprintln!("寫入 {report_path:?}。");
    Ok(())
}

/// bigram 剪枝寫進 manifest `options` 的鍵。
fn bigram_prune_options(
    min_count: u32,
    pruned: usize,
    counts_sha: Option<&str>,
) -> serde_json::Value {
    let mut obj = serde_json::json!({
        "BigramMinCount": min_count,
        "BigramPruned": pruned,
        "BigramPrunePolicy": BIGRAM_PRUNE_POLICY,
    });
    if let Some(sha) = counts_sha {
        obj["BigramCountsSha256"] = serde_json::json!(sha);
    }
    obj
}

/// bigram 剪枝寫進 report.txt 的段落。
fn bigram_prune_report(min_count: u32, pruned: usize, counts_sha: Option<&str>) -> String {
    format!(
        "\n== bigram min-count 剪枝 ==\n  BigramMinCount：{min_count}\n  BigramPruned：{pruned}\n  \
         BigramCountsSha256：{}\n  BigramPrunePolicy：{}\n",
        counts_sha.unwrap_or("（未剪枝）"),
        BIGRAM_PRUNE_POLICY,
    )
}

/// bigram 排除寫進 manifest `options` 的鍵。
///
/// 清單來自檔案時只記 SHA-256 與 pair 數，不把幾百萬對塞進 manifest；
/// `BigramExcluded` 仍然是命令列 `--bigram-exclude` 的內容。
fn bigram_exclude_options(
    exclude: &[(String, String)],
    inline_len: usize,
    file: Option<&ExcludeFile>,
    excluded: usize,
) -> serde_json::Value {
    let list: Vec<String> = exclude[..inline_len]
        .iter()
        .map(|(left, right)| format!("{left}|{right}"))
        .collect();
    let mut obj = serde_json::json!({
        "BigramExcluded": list,
        "BigramExcludedDropped": excluded,
    });
    if let Some(file) = file {
        obj["BigramExcludeFileSha256"] = serde_json::json!(file.sha256);
        obj["BigramExcludeFilePairs"] = serde_json::json!(file.pairs.len());
    }
    obj
}

/// bigram 排除寫進 report.txt 的段落。
fn bigram_exclude_report(
    exclude: &[(String, String)],
    inline_len: usize,
    file: Option<&ExcludeFile>,
    excluded: usize,
) -> String {
    let list: Vec<String> = exclude[..inline_len]
        .iter()
        .map(|(left, right)| format!("{left}|{right}"))
        .collect();
    let file_line = file.map_or_else(String::new, |file| {
        format!(
            "  BigramExcludeFileSha256：{}\n  BigramExcludeFilePairs：{}\n",
            file.sha256,
            file.pairs.len()
        )
    });
    format!(
        "\n== bigram 明確排除 ==\n  BigramExcluded：{}\n{file_line}  BigramExcludedDropped：{excluded}\n",
        if list.is_empty() {
            "（無）".to_string()
        } else {
            list.join("、")
        }
    )
}

/// 排清單檔案（`--bigram-exclude-file`）：一行一對 `前詞=後詞`，
/// 空行與 `#` 開頭的註解略過。回傳解析出的 pair、檔案 SHA-256 與 pair 數。
fn parse_exclude_file(path: &Path) -> Result<ExcludeFile, CliError> {
    let bytes = std::fs::read(path).map_err(|err| CliError::data(format!("{path:?}：{err}")))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|err| CliError::data(format!("{path:?} 不是 UTF-8：{err}")))?;
    let mut pairs = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parsed = parse_exclude(line)
            .map_err(|err| CliError::Usage(format!("{}:{}：{err}", path.display(), number + 1)))?;
        if parsed.len() != 1 {
            return Err(CliError::Usage(format!(
                "{}:{}：排除清單一行只能有一對 前詞=後詞",
                path.display(),
                number + 1
            )));
        }
        pairs.push(parsed.remove(0));
    }
    let sha256 = ht_data::zh::format::sha256_hex(&bytes);
    Ok(ExcludeFile { pairs, sha256 })
}

/// `--bigram-exclude-file` 的解析結果。
#[derive(Debug, Clone)]
struct ExcludeFile {
    /// 檔案裡的 pair，順序照檔案。
    pairs: Vec<(String, String)>,
    /// 整檔 SHA-256。
    sha256: String,
}

struct Options {
    bopomola: PathBuf,
    data: PathBuf,
    out: PathBuf,
    /// 使用 B+ 模式：新詞分數以我們的 lm unigram 為準（預設關，維持 A）。
    score_from_lm: bool,
    /// T2／T3 新詞的 unigram 佔位值；`0` 表示不寫（引擎用 UNSEEN）。
    ///
    /// 預設 1e-7：明顯低於 T1 的 1e-6，但仍是 LM 裡存在的值，避免候選
    /// 因 UNSEEN 落在第 32 名之後而整批被截掉。
    pseudo_low: f64,
    /// 丟掉原始 pair 次數低於此值的 bigram；`0` 表示不砍。
    bigram_min_count: u32,
    /// bopomola 原始整數次數（`bopomola-counts.tsv`）；`--bigram-min-count > 0` 時必填。
    bigram_counts: Option<PathBuf>,
    /// 明確排除的 bigram（前詞, 後詞）；空清單表示不排除。
    ///
    /// 前 `bigram_exclude_inline_len` 筆是命令列 `--bigram-exclude`，其後是
    /// `--bigram-exclude-file` 的內容；manifest 只把命令列那一段列出來。
    bigram_exclude: Vec<(String, String)>,
    /// 命令列 `--bigram-exclude` 的筆數。
    bigram_exclude_inline_len: usize,
    /// `--bigram-exclude-file` 的解析結果（SHA-256 與 pair 數記進 manifest）。
    bigram_exclude_file: Option<ExcludeFile>,
}

impl Options {
    fn parse(args: Vec<String>) -> Result<Self, CliError> {
        // 外部參考 repo 與資料根目錄都是 repo 的兄弟目錄（由 git 共同目錄
        // 推出）；不在 git 工作區時留下空路徑，由讀檔端報錯。
        let mut bopomola =
            ht_testdata::shared_root().map_or_else(PathBuf::new, |root| root.join("ref/bopomola"));
        let mut data = ht_testdata::repo_data_root().map_or_else(PathBuf::new, Path::to_path_buf);
        let mut out: Option<PathBuf> = None;
        let mut score_from_lm = false;
        let mut pseudo_low = DEFAULT_PSEUDO_LOW;
        let mut bigram_min_count = 0u32;
        let mut bigram_counts: Option<PathBuf> = None;
        let mut bigram_exclude: Vec<(String, String)> = Vec::new();
        let mut bigram_exclude_file: Option<ExcludeFile> = None;
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--bopomola" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--bopomola 需要一個值".into()))?;
                    bopomola = PathBuf::from(v);
                }
                "--data" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--data 需要一個值".into()))?;
                    data = PathBuf::from(v);
                }
                "--out" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--out 需要一個值".into()))?;
                    out = Some(PathBuf::from(v));
                }
                "--score-from-lm" => {
                    score_from_lm = true;
                }
                "--bigram-min-count" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--bigram-min-count 需要一個值".into()))?;
                    bigram_min_count = v.parse().map_err(|_| {
                        CliError::Usage(format!("--bigram-min-count 不是非負整數：{v}"))
                    })?;
                }
                "--bigram-counts" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--bigram-counts 需要一個值".into()))?;
                    bigram_counts = Some(PathBuf::from(v));
                }
                "--bigram-exclude" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--bigram-exclude 需要一個值".into()))?;
                    bigram_exclude.extend(parse_exclude(&v)?);
                }
                "--bigram-exclude-file" => {
                    let v = iter.next().ok_or_else(|| {
                        CliError::Usage("--bigram-exclude-file 需要一個值".into())
                    })?;
                    if bigram_exclude_file.is_some() {
                        return Err(CliError::Usage("--bigram-exclude-file 只能給一次".into()));
                    }
                    let file = parse_exclude_file(Path::new(&v))?;
                    bigram_exclude.extend(file.pairs.iter().cloned());
                    bigram_exclude_file = Some(file);
                }
                "--pseudo-low" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--pseudo-low 需要一個值".into()))?;
                    let value: f64 = v
                        .parse()
                        .map_err(|_| CliError::Usage(format!("--pseudo-low 不是數字：{v}")))?;
                    if !value.is_finite() || value < 0.0 || value > 1.0 {
                        return Err(CliError::Usage(format!(
                            "--pseudo-low 要在 0..=1（0 表示不寫）：{v}"
                        )));
                    }
                    pseudo_low = value;
                }
                other => {
                    return Err(CliError::Usage(format!("不認得的參數 {other}")));
                }
            }
        }
        if bigram_min_count > 0 && bigram_counts.is_none() {
            return Err(CliError::Usage(
                "--bigram-min-count > 0 時必須給 --bigram-counts".into(),
            ));
        }
        let out = out.unwrap_or_else(|| data.join("build-zh-tier"));
        let bigram_exclude_inline_len = bigram_exclude.len()
            - bigram_exclude_file
                .as_ref()
                .map_or(0, |file| file.pairs.len());
        Ok(Options {
            bopomola,
            data,
            out,
            score_from_lm,
            pseudo_low,
            bigram_min_count,
            bigram_counts,
            bigram_exclude,
            bigram_exclude_inline_len,
            bigram_exclude_file,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("zh-lexmerge-{name}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_tiny(uni: &[(&str, f64)], bi: &[(&str, &str, f64)]) -> Vec<u8> {
        let uni: HashMap<String, f64> = uni.iter().map(|(w, p)| ((*w).to_string(), *p)).collect();
        let bi: HashMap<(String, String), f64> = bi
            .iter()
            .map(|(a, b, p)| (((*a).to_string(), (*b).to_string()), *p))
            .collect();
        Compact::build(&uni, &bi).unwrap().encode()
    }

    fn decode_bigrams(bytes: &[u8]) -> Vec<(String, String)> {
        let compact = Compact::decode(bytes).unwrap();
        let mut out = Vec::new();
        compact.each_bigram(|left, right, _| out.push((left.to_string(), right.to_string())));
        out
    }

    #[test]
    fn bigram_min_count_zero_is_byte_identical() {
        let dir = temp_dir("mincount0");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(
                &[("甲", 0.01), ("乙", 0.001), ("丙", 0.002)],
                &[("甲", "乙", 0.5), ("甲", "丙", 0.2)],
            ),
        )
        .unwrap();
        let counts = dir.join("counts.tsv");
        std::fs::write(&counts, "甲\t乙\t3\n甲\t丙\t900\n").unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();

        let without = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &[]).unwrap();
        let with = rebuild_lm(&base, &[], &empty, 0.0, 0, Some(&counts), &[]).unwrap();
        assert_eq!(without.bytes, with.bytes, "N=0 時有沒有 counts 都必須一樣");
        assert_eq!(without.pruned, 0);
        assert_eq!(with.pruned, 0);
        assert_eq!(decode_bigrams(&without.bytes).len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_min_count_prunes_low_count_pairs_only() {
        let dir = temp_dir("mincount");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(
                &[
                    ("甲", 0.01),
                    ("乙", 0.001),
                    ("丙", 0.002),
                    ("丁", 0.003),
                    ("戊", 0.004),
                ],
                &[("甲", "乙", 0.5), ("甲", "丙", 0.2), ("丁", "戊", 0.1)],
            ),
        )
        .unwrap();
        let counts = dir.join("counts.tsv");
        // 甲→乙 只有 5 次；甲→丙 1000 次；丁→戊 沒列出（chewing 獨有）。
        std::fs::write(&counts, "甲\t乙\t5\n甲\t丙\t1000\n").unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();

        let built = rebuild_lm(&base, &[], &empty, 0.0, 50, Some(&counts), &[]).unwrap();
        assert_eq!(built.pruned, 1, "只砍 甲→乙");
        let pairs = decode_bigrams(&built.bytes);
        assert!(!pairs.contains(&("甲".to_string(), "乙".to_string())));
        assert!(pairs.contains(&("甲".to_string(), "丙".to_string())));
        assert!(
            pairs.contains(&("丁".to_string(), "戊".to_string())),
            "counts 沒列出的 pair 要保留"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_prune_is_recorded_in_manifest_and_report() {
        let options = bigram_prune_options(100, 7, Some("abc123"));
        assert_eq!(options["BigramMinCount"], 100);
        assert_eq!(options["BigramPruned"], 7);
        assert_eq!(options["BigramCountsSha256"], "abc123");
        let report = bigram_prune_report(100, 7, Some("abc123"));
        assert!(report.contains("BigramMinCount：100"), "{report}");
        assert!(report.contains("BigramPruned：7"), "{report}");
        assert!(report.contains("abc123"), "{report}");
    }

    #[test]
    fn bigram_exclude_only_named_pair() {
        let dir = temp_dir("exclude");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(
                &[("甲", 0.01), ("乙", 0.001), ("丙", 0.002)],
                &[("甲", "乙", 0.5), ("甲", "丙", 0.2)],
            ),
        )
        .unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();
        let exclude = vec![("甲".to_string(), "乙".to_string())];

        let built = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &exclude).unwrap();
        assert_eq!(built.pruned, 0);
        assert_eq!(built.excluded, 1);
        let pairs = decode_bigrams(&built.bytes);
        assert!(!pairs.contains(&("甲".to_string(), "乙".to_string())));
        assert!(pairs.contains(&("甲".to_string(), "丙".to_string())));

        // 清單裡有、基底 LM 沒有的 pair 不算砍掉，輸出也不變。
        let missing = vec![("乙".to_string(), "甲".to_string())];
        let other = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &missing).unwrap();
        assert_eq!(other.excluded, 0);
        assert_eq!(
            other.bytes,
            rebuild_lm(&base, &[], &empty, 0.0, 0, None, &[])
                .unwrap()
                .bytes
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_min_count_and_exclude_compose() {
        let dir = temp_dir("compose");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(
                &[("甲", 0.01), ("乙", 0.001), ("丙", 0.002), ("丁", 0.003)],
                &[("甲", "乙", 0.5), ("甲", "丙", 0.2), ("甲", "丁", 0.1)],
            ),
        )
        .unwrap();
        let counts = dir.join("counts.tsv");
        std::fs::write(&counts, "甲\t乙\t5\n甲\t丙\t1000\n甲\t丁\t1000\n").unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();
        let exclude = vec![("甲".to_string(), "丙".to_string())];

        let built = rebuild_lm(&base, &[], &empty, 0.0, 50, Some(&counts), &exclude).unwrap();
        assert_eq!(built.pruned, 1, "甲→乙 次數 5 < 50");
        assert_eq!(built.excluded, 1, "甲→丙 在排除清單");
        let pairs = decode_bigrams(&built.bytes);
        assert!(!pairs.contains(&("甲".to_string(), "乙".to_string())));
        assert!(!pairs.contains(&("甲".to_string(), "丙".to_string())));
        assert!(pairs.contains(&("甲".to_string(), "丁".to_string())));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_exclude_empty_is_byte_identical() {
        let dir = temp_dir("exclude-empty");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(&[("甲", 0.01), ("乙", 0.001)], &[("甲", "乙", 0.5)]),
        )
        .unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();
        let a = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &[]).unwrap();
        let b = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &[]).unwrap();
        assert_eq!(a.bytes, b.bytes);
        assert_eq!(a.excluded, 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_exclude_is_recorded_in_manifest_and_report() {
        let exclude = vec![
            ("店".to_string(), "藝".to_string()),
            ("電".to_string(), "億".to_string()),
        ];
        let options = bigram_exclude_options(&exclude, 2, None, 2);
        assert_eq!(options["BigramExcluded"][0], "店|藝");
        assert_eq!(options["BigramExcluded"][1], "電|億");
        assert_eq!(options["BigramExcludedDropped"], 2);
        let report = bigram_exclude_report(&exclude, 2, None, 2);
        assert!(report.contains("店|藝"), "{report}");
        assert!(report.contains("電|億"), "{report}");
        assert!(report.contains("BigramExcludedDropped：2"), "{report}");
    }

    #[test]
    fn bigram_exclude_file_is_recorded_without_full_list() {
        let dir = temp_dir("exclude-file-meta");
        let path = dir.join("exclude.txt");
        std::fs::write(&path, "# 註解\n甲=乙\n\n丙=丁\n").unwrap();
        let file = parse_exclude_file(&path).unwrap();
        assert_eq!(file.pairs.len(), 2);
        assert_eq!(file.pairs[0].0, "甲");
        assert_eq!(file.pairs[1].1, "丁");
        assert_eq!(file.sha256.len(), 64);

        let exclude = file.pairs.clone();
        let options = bigram_exclude_options(&exclude, 0, Some(&file), 2);
        assert_eq!(options["BigramExcluded"].as_array().unwrap().len(), 0);
        assert_eq!(options["BigramExcludeFilePairs"], 2);
        assert_eq!(options["BigramExcludeFileSha256"], file.sha256);
        let report = bigram_exclude_report(&exclude, 0, Some(&file), 2);
        assert!(report.contains("BigramExcludeFilePairs：2"), "{report}");
        assert!(
            !report.contains("甲|乙"),
            "檔案內容不應整份塞進報告：{report}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_exclude_file_rejects_bad_line() {
        let dir = temp_dir("exclude-file-bad");
        let path = dir.join("exclude.txt");
        std::fs::write(&path, "甲=乙\n這行壞掉\n").unwrap();
        let err = parse_exclude_file(&path).expect_err("壞行要報錯");
        assert!(err.to_string().contains(":2"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_exclude_file_and_inline_compose() {
        let dir = temp_dir("exclude-file-compose");
        let base = dir.join("lm.bin");
        std::fs::write(
            &base,
            build_tiny(
                &[("甲", 0.01), ("乙", 0.001), ("丙", 0.002), ("丁", 0.003)],
                &[("甲", "乙", 0.5), ("甲", "丙", 0.2), ("甲", "丁", 0.1)],
            ),
        )
        .unwrap();
        let path = dir.join("exclude.txt");
        std::fs::write(&path, "甲=乙\n甲=丙\n").unwrap();
        let file = parse_exclude_file(&path).unwrap();
        let empty: BTreeSet<&str> = BTreeSet::new();

        let from_file = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &file.pairs).unwrap();
        let inline = vec![
            ("甲".to_string(), "乙".to_string()),
            ("甲".to_string(), "丙".to_string()),
        ];
        let from_inline = rebuild_lm(&base, &[], &empty, 0.0, 0, None, &inline).unwrap();
        assert_eq!(from_file.bytes, from_inline.bytes);
        assert_eq!(from_file.excluded, 2);
        let pairs = decode_bigrams(&from_file.bytes);
        assert!(pairs.contains(&("甲".to_string(), "丁".to_string())));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bigram_exclude_parses_comma_list() {
        assert_eq!(
            parse_exclude("甲=乙, 丙=丁").unwrap(),
            vec![
                ("甲".to_string(), "乙".to_string()),
                ("丙".to_string(), "丁".to_string())
            ]
        );
        assert!(parse_exclude("甲").is_err());
        assert!(parse_exclude("甲=").is_err());
        assert_eq!(parse_exclude("").unwrap().len(), 0);
    }

    #[test]
    fn bigram_min_count_requires_counts_file() {
        assert!(Options::parse(vec!["--bigram-min-count".into(), "50".into()]).is_err());
        assert!(Options::parse(vec![
            "--bigram-min-count".into(),
            "50".into(),
            "--bigram-counts".into(),
            "/tmp/x.tsv".into(),
        ])
        .is_ok());
    }
}
