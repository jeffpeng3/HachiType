//! 命令列解析與分派。
//!
//! 解析刻意手寫，與 `ht-engine` 的風格一致；錯誤訊息只描述使用者看得到的
//! 參數，不洩漏內部路徑。

use std::io::Write;
use std::path::PathBuf;

use ht_core::Mode;

use crate::bopomola_cmd::{JudgeVersion, Split};

/// 日文評測的左文來源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeftMode {
    /// 不給左文；與前身評測相同，基準可重現。
    #[default]
    Off,
    /// 把前一題的第一名接到左文，模擬連續輸入。
    Rolling,
}

/// `--neural` 的三種模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NeuralMode {
    /// 低呼叫版：`gap < 472.5` 且 `mean_candidates > 5.98`。
    #[default]
    Auto,
    /// 品質優先版：只看 `gap < 460`。
    Quality,
    /// 完全關閉，回到統計路徑。
    Off,
}

impl NeuralMode {
    /// 命令列字串；與 `--neural` 的取值一致。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Quality => "quality",
            Self::Off => "off",
        }
    }
}

/// 逐字変換的觸發設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveTriggerSpec {
    /// 未轉換假名的長度門檻；0 關閉。
    pub min_units: usize,
    /// 助詞、標點或詞典完整詞觸發。
    pub boundary: bool,
    /// 停頓觸發；由評測在句尾與標點後模擬。
    pub idle: bool,
}

impl Default for LiveTriggerSpec {
    /// 預設每鍵轉換，三個自動觸發都關閉。
    fn default() -> Self {
        Self {
            min_units: 0,
            boundary: false,
            idle: false,
        }
    }
}

impl LiveTriggerSpec {
    /// 是否為每鍵轉換。
    pub fn every_key(self) -> bool {
        self.min_units == 0 && !self.boundary && !self.idle
    }
}

/// 逐字変換的神經處理範圍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveScope {
    /// 整段未鎖定尾端。
    Whole,
    /// 只處理最後一個未鎖定文節。
    Clause,
}

/// 命令列錯誤。
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// 參數不合法。
    #[error("{0}")]
    Usage(String),
    /// 檔案或資料集讀取失敗。
    #[error("{0}")]
    Data(String),
    /// 轉換或評測失敗。
    #[error("{0}")]
    Eval(String),
    /// 輸出寫入失敗。
    #[error("寫出結果失敗：{0}")]
    Io(#[from] std::io::Error),
}

impl CliError {
    /// 建立資料錯誤。
    pub fn data(message: impl Into<String>) -> Self {
        Self::Data(message.into())
    }

    /// 建立評測錯誤。
    pub fn eval(message: impl Into<String>) -> Self {
        Self::Eval(message.into())
    }
}

/// 解析後要執行的動作。
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// 跑注音 golden 的 45 個案例。
    EvalZhGolden {
        /// `ht-testdata` 目錄；未指定時用 `HT_TESTDATA`。
        testdata: Option<PathBuf>,
        /// 改用注音二進位資料包（`lexicon.bin`、`lm.bin`）跑題庫。
        data: Option<PathBuf>,
        /// 覆寫 bigram 語言模型；未指定時用資料包內的 `lm.bin`。
        lm: Option<PathBuf>,
        /// bigram 內插權重 μ。
        mu: Option<f64>,
        /// 印出 bigram 查詢次數與命中次數。
        stats: bool,
        /// 輸出 JSON 而非表格。
        json: bool,
        /// 啟用注音選字模型重排。
        select_model: bool,
    },
    /// 跑一個日文題庫。
    EvalJa {
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// `ja/` 目錄裡的題庫名稱，或直接給題庫 `.json` 路徑。
        corpus: String,
        /// 日文 pack；未指定時由 `HT_JA_PACK` 與資料根目錄決定。
        pack: Option<PathBuf>,
        /// 左文來源：`off` 不給左文，`rolling` 用前一題的輸出當左文。
        left: LeftMode,
        /// 是否啟用 Jinen 神經轉換：`auto`（預設）、`quality` 或 `off`。
        neural: NeuralMode,
        /// 是否走逐字変換（ライブ変換）；與 `--neural` 的組合共用同一份門檻。
        live: bool,
        /// 逐字変換的觸發條件；`None` 用預設自動変換。
        live_trigger: Option<LiveTriggerSpec>,
        /// 神經處理範圍；`None` 由觸發條件決定。
        live_scope: Option<LiveScope>,
        /// 停頓後才做神經補正。
        live_deferred: bool,
        /// 強制即時補正，不做停頓等待。
        live_inline: bool,
        /// 延遲整句轉換：打字只顯示假名，停頓後才轉。
        live_sentence: bool,
        /// 停頓毫秒數；只用於延遲整句。
        live_idle_ms: u64,
        /// 前綴快取模式（對照實驗）。
        live_prefix_cache: bool,
        /// 前綴快取保留幾個文節。
        live_cache_keep: usize,
        /// 補正推論預算（毫秒）。
        live_budget_ms: u64,
        /// 補正的額外嚴格倍率；套用在成本差門檻上。
        live_correction_ratio: f32,
        /// 尾端保留幾個文節不鎖定。
        live_keep_tail: usize,
        /// 印出逐字変換的詳細量測。
        live_report: bool,
        /// 輸出 JSON。
        json: bool,
        /// 輸出含逐題結果的 JSON。
        items: bool,
    },
    /// 跑模糊輸入題庫。
    EvalFuzzy {
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 輸出 JSON。
        json: bool,
    },
    /// 跑混合輸入 golden 的 6 個案例。
    EvalMixed {
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
        data: Option<PathBuf>,
        /// 輸出 JSON。
        json: bool,
    },
    /// 單句轉換並列出 N-best。
    Convert {
        /// 讀音（注音音節或かな）。
        reading: String,
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 注音二進位資料包目錄（`lexicon.bin`、`lm.bin`、`manifest.json`）。
        data: Option<PathBuf>,
        /// 覆寫 bigram 語言模型；未指定時用資料包內的 `lm.bin`。
        lm: Option<PathBuf>,
        /// bigram 內插權重 μ；未指定時用前身預設 0.7。
        mu: Option<f64>,
        /// 印出 bigram 查詢次數與命中次數。
        stats: bool,
        /// 取幾個候選。
        n: usize,
        /// 輸出 JSON。
        json: bool,
        /// 顯示候選詞性；不加時輸出與原本相同。
        pos: bool,
        /// 啟用注音選字模型重排。
        select_model: bool,
        /// 個人化學習資料目錄；未指定時不載入。
        user_data: Option<PathBuf>,
        /// 指定轉換模式；目前只有 `en` 會走英文候選。
        mode: Option<Mode>,
        /// 日文轉換後要把第幾個候選記進學習（1 起算）；未指定時記首選。
        pick: Option<usize>,
    },
    /// 印出 SentencePiece unigram 與最長前綴匹配的切法對照。
    TokenizeJa {
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// tokenizer 檔；未指定時用資料根目錄的 SentencePiece 模型。
        vocab: Option<PathBuf>,
        /// 要切分的文字；空的時候從 stdin 逐行讀。
        texts: Vec<String>,
        /// 只印兩種切法不同的句子。
        diff: bool,
        /// 輸出 JSON。
        json: bool,
    },
    /// 對檔案中的每行讀音做轉換並計時（`bench-perf`）。
    BenchPerf {
        /// 每行一個讀音。
        file: PathBuf,
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 注音二進位資料包目錄；指定時只跑注音資料包。
        data: Option<PathBuf>,
        /// 每行重複次數。
        repeat: usize,
        /// 輸出 JSON。
        json: bool,
    },
    /// 產生資料根目錄的 `manifest.json`。
    DataManifest {
        /// 資料根目錄。
        root: PathBuf,
        /// 輸出檔；未指定時寫 `<root>/manifest.json`。
        out: Option<PathBuf>,
        /// 資料內容版本標籤；未指定時用 UTC 日期。
        version: Option<String>,
    },
    /// 驗證資料根目錄的 manifest。
    DataVerify {
        /// 資料根目錄。
        root: PathBuf,
        /// manifest 路徑；未指定時讀 `<root>/manifest.json`。
        manifest: Option<PathBuf>,
        /// 輸出 JSON。
        json: bool,
    },
    /// 列出下載項（`shipped: false`）的狀態。
    DataStatus {
        /// 資料根目錄。
        root: PathBuf,
        /// manifest 路徑；未指定時讀 `<root>/manifest.json`。
        manifest: Option<PathBuf>,
        /// 輸出 JSON。
        json: bool,
    },
    /// 研究用：把一段拉丁輸入切成羅馬字與注音，並量測逐鍵延遲。
    MixedSplit {
        /// 要切分的輸入；`--keys` 可重複指定。
        keys: Vec<String>,
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
        data: Option<PathBuf>,
        /// 逐鍵量測延遲。
        incremental: bool,
        /// 每個前綴重複次數。
        repeat: usize,
        /// 另外印出 tokenize、DP 與後處理三個階段。
        steps: bool,
        /// 輸出 JSON。
        json: bool,
    },
    /// 研究用：大規模比對離線 DP 與正式路由的分詞差異。
    MixedDiff {
        /// 產生器種子。
        seed: u64,
        /// 要產生的輸入數量。
        count: usize,
        /// 每桶輸出的代表案例數。
        top: usize,
        /// `ht-testdata` 目錄。
        testdata: Option<PathBuf>,
        /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
        data: Option<PathBuf>,
        /// 輸出 JSON。
        json: bool,
        /// 把不一致案例寫成 JSON 檔。
        cases: Option<PathBuf>,
    },
    /// 研究用：用真實語料比對離線 DP 與正式路由的分詞差異。
    CorpusDiff {
        /// `ht-testdata` 目錄。
        source: Option<PathBuf>,
        /// 最多量測幾筆；0 表示全部。
        limit: usize,
        /// 每桶輸出的代表案例數。
        top: usize,
        /// 輸出 JSON。
        json: bool,
        /// 把不一致案例寫成 JSON 檔。
        cases: Option<PathBuf>,
    },
    /// 跑 BopoMola 評測集，量 ht 的 baseline（`bench`）。
    Bench {
        /// 評測集根目錄；未指定時用 repo 的 `testdata/eval/bopomola`。
        root: Option<PathBuf>,
        /// 直接讀單一管線格式檔（`前文|句子|讀音`）；集合名稱＝檔名 stem。
        /// 與 `--root`、`--write-split`、`--split`（非預設）互斥。
        file: Option<PathBuf>,
        /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
        data: Option<PathBuf>,
        /// 取幾個候選；oracle 與平均候選排名用這個深度。
        top: usize,
        /// 輸出 JSON 而非表格。
        json: bool,
        /// 把逐題候選清單與正解排名寫成 JSON 檔（評測用，不影響一般輸出）。
        cases: Option<PathBuf>,
        /// 把逐列統計寫成 rowstats 檔。
        rowstats: Option<PathBuf>,
        /// 用精確比對（改動前的行為）；預設寬鬆對照。
        exact: bool,
        /// 判準版本：`v1`（預設）／`v2`（寬鬆對照＋合法寫法表）。
        judge: JudgeVersion,
        /// 逐列可接受答案的目錄（`accept/*.tsv`）；預設不讀。
        accept: Option<PathBuf>,
        /// 切分：`all`（預設）／`tune`／`holdout`。
        split: Split,
        /// 產生切分清單到這個目錄，而不是評測。
        write_split: Option<PathBuf>,
        /// 啟用注音選字（zh-select）重排；baseline 預設關閉。
        select_model: bool,
        /// 選字模型前文：送已 commit 左文尾端幾個字；`0`＝不送（預設）。
        select_context: usize,
        /// 選字模型只重排前幾名；`0`＝全部（預設）。
        select_gate: usize,
        /// 量測每題 nbest 延遲（p50／p95）；預設不印，輸出逐位元組不變。
        latency: bool,
    },
    /// 走引擎實際路徑重播 BopoMola 評測集，量每百字選字次數與省鍵。
    Replay {
        /// 評測集根目錄；未指定時用 repo 的 `testdata/eval/bopomola`。
        root: Option<PathBuf>,
        /// 引擎資料根目錄（含 `build-zh/` 與 `build-zh-bigram/`）。
        data_root: Option<PathBuf>,
        /// 覆寫 bigram 語言模型；對照舊 lm 時用。
        lm: Option<PathBuf>,
        /// 候選深度；同時是 OOV 的 oracle@N。
        top: usize,
        /// 輸出 JSON 而非表格。
        json: bool,
        /// 逐題明細（TSV）輸出路徑。
        per_case: Option<PathBuf>,
        /// 逐列統計輸出路徑。
        rowstats: Option<PathBuf>,
        /// 用精確比對；預設寬鬆對照。
        exact: bool,
        /// 重用同一個 session；`--no-reuse` 每題重開。
        reuse: bool,
        /// 啟用 zh-select 神經重排；預設關閉。
        select_model: bool,
    },
    /// 顯示說明。
    Help,
    /// 顯示版本。
    Version,
    /// 對空白 session 執行一個引擎指令；本機驗證 action 用。
    Command {
        /// `symbol_menu` 或 `emoji_palette`。
        action: String,
    },
}

/// 解析參數。
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Command::Help);
    };
    match first {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "eval" => parse_eval(&args[1..]),
        "convert" => parse_convert(&args[1..]),
        "tokenize" => parse_tokenize(&args[1..]),
        "bench" => parse_bench(&args[1..]),
        "bench-perf" => parse_bench_perf(&args[1..]),
        "data" => parse_data(&args[1..]),
        "mixed-split" => parse_mixed_split(&args[1..]),
        "mixed-diff" => parse_mixed_diff(&args[1..]),
        "corpus-diff" => parse_corpus_diff(&args[1..]),
        "replay" => parse_replay(&args[1..]),
        "command" => {
            let action = args.get(1).ok_or_else(|| {
                CliError::Usage("command 需要一個 action，例如 symbol_menu".to_string())
            })?;
            Ok(Command::Command {
                action: action.clone(),
            })
        }
        other => Err(CliError::Usage(format!("不認得的子命令 {other}"))),
    }
}

fn parse_eval(args: &[String]) -> Result<Command, CliError> {
    let Some(kind) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "eval 需要 zh-golden、ja、fuzzy 或 mixed".to_string(),
        ));
    };
    let rest = &args[1..];
    let mut testdata = None;
    let mut corpus = "modern-500".to_string();
    let mut pack = None;
    let mut data = None;
    let mut lm = None;
    let mut mu = None;
    let mut stats = false;
    let mut backend = false;
    let mut left = LeftMode::Off;
    let mut neural = None;
    let mut live = false;
    let mut no_live = false;
    let mut live_trigger: Option<LiveTriggerSpec> = None;
    let mut live_scope = None;
    let mut live_deferred = false;
    let mut live_inline = false;
    let mut live_sentence = false;
    let mut live_idle_ms = 300u64;
    let mut live_prefix_cache = false;
    let mut live_cache_keep = 1usize;
    let mut live_budget_ms = 35u64;
    let mut live_correction_ratio = 0.5f32;
    let mut live_keep_tail = 1usize;
    let mut live_report = false;
    let mut json = false;
    let mut items = false;
    let mut select_model = None;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(rest, index, "--testdata")?));
            }
            "--corpus" => {
                index += 1;
                corpus = value(rest, index, "--corpus")?.to_string();
            }
            "--pack" => {
                index += 1;
                pack = Some(PathBuf::from(value(rest, index, "--pack")?));
            }
            "--select-model" => {
                index += 1;
                select_model = Some(switch(
                    value(rest, index, "--select-model")?,
                    "--select-model",
                )?);
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(rest, index, "--data")?));
            }
            "--lm" => {
                index += 1;
                lm = Some(PathBuf::from(value(rest, index, "--lm")?));
            }
            "--mu" => {
                index += 1;
                mu = Some(parse_mu(value(rest, index, "--mu")?)?);
            }
            "--stats" => stats = true,
            "--backend" => {
                index += 1;
                parse_backend(value(rest, index, "--backend")?)?;
                backend = true;
            }
            "--left" => {
                index += 1;
                left = match value(rest, index, "--left")? {
                    "off" => LeftMode::Off,
                    "rolling" => LeftMode::Rolling,
                    other => {
                        return Err(CliError::Usage(format!(
                            "--left 只接受 off 或 rolling，實際為 {other}"
                        )));
                    }
                };
            }
            "--neural" => {
                index += 1;
                neural = Some(parse_neural(value(rest, index, "--neural")?)?);
            }
            "--live" => live = true,
            "--no-live" => no_live = true,
            "--live-trigger" => {
                index += 1;
                live_trigger = Some(parse_live_trigger(value(rest, index, "--live-trigger")?)?);
            }
            "--live-scope" => {
                index += 1;
                live_scope = Some(match value(rest, index, "--live-scope")? {
                    "whole" => LiveScope::Whole,
                    "clause" => LiveScope::Clause,
                    other => {
                        return Err(CliError::Usage(format!(
                            "--live-scope 只接受 whole 或 clause，實際為 {other}"
                        )));
                    }
                });
            }
            "--live-deferred" => live_deferred = true,
            "--live-inline" => live_inline = true,
            "--live-sentence" => live_sentence = true,
            "--live-idle-ms" => {
                index += 1;
                live_idle_ms = value(rest, index, "--live-idle-ms")?
                    .parse()
                    .map_err(|_| CliError::Usage("--live-idle-ms 需要整數毫秒".to_string()))?;
            }
            "--live-prefix-cache" => live_prefix_cache = true,
            "--live-cache-keep" => {
                index += 1;
                live_cache_keep = value(rest, index, "--live-cache-keep")?
                    .parse()
                    .map_err(|_| CliError::Usage("--live-cache-keep 需要整數".to_string()))?;
            }
            "--live-budget-ms" => {
                index += 1;
                live_budget_ms = value(rest, index, "--live-budget-ms")?
                    .parse()
                    .map_err(|_| CliError::Usage("--live-budget-ms 需要整數毫秒".to_string()))?;
            }
            "--live-correction-ratio" => {
                index += 1;
                live_correction_ratio = value(rest, index, "--live-correction-ratio")?
                    .parse()
                    .map_err(|_| {
                        CliError::Usage("--live-correction-ratio 需要 0 到 1 的數字".to_string())
                    })?;
            }
            "--live-keep-tail" => {
                index += 1;
                live_keep_tail = value(rest, index, "--live-keep-tail")?
                    .parse()
                    .map_err(|_| CliError::Usage("--live-keep-tail 需要正整數".to_string()))?;
            }
            "--live-report" => live_report = true,
            "--json" => json = true,
            "--items" => items = true,
            other => return Err(CliError::Usage(format!("eval 不認得的參數 {other}"))),
        }
        index += 1;
    }
    let live_extra = live_trigger.is_some()
        || live_scope.is_some()
        || live_deferred
        || live_inline
        || live_sentence
        || live_prefix_cache
        || live_idle_ms != 300
        || live_cache_keep != 1
        || live_report
        || (live_correction_ratio - 0.5).abs() > f32::EPSILON
        || live_keep_tail != 1;
    if live_extra && no_live {
        return Err(CliError::Usage(
            "--no-live 不能與逐字変換的細部旗標併用".to_string(),
        ));
    }
    if live && no_live {
        return Err(CliError::Usage(
            "--live 與 --no-live 不能同時指定".to_string(),
        ));
    }
    match kind {
        "zh-golden" => {
            reject_ja_flags(left, neural, live, live_extra, "eval zh-golden")?;
            reject_items(items, "eval zh-golden")?;
            Ok(Command::EvalZhGolden {
                testdata,
                data,
                lm,
                mu,
                stats,
                select_model: select_model.unwrap_or(true),
                json,
            })
        }
        "ja" => {
            reject_zh_flags(data, lm, mu, stats, "eval ja")?;
            Ok(Command::EvalJa {
                testdata,
                corpus,
                pack,
                left,
                neural: neural.unwrap_or(NeuralMode::Auto),
                live: !no_live,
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
            })
        }
        "fuzzy" => {
            reject_zh_flags(data, lm, mu, stats, "eval fuzzy")?;
            reject_ja_flags(left, neural, live, live_extra, "eval fuzzy")?;
            reject_backend(backend, "eval fuzzy")?;
            reject_items(items, "eval fuzzy")?;
            Ok(Command::EvalFuzzy { testdata, json })
        }
        "mixed" => {
            reject_ja_flags(left, neural, live, live_extra, "eval mixed")?;
            reject_backend(backend, "eval mixed")?;
            reject_items(items, "eval mixed")?;
            Ok(Command::EvalMixed {
                testdata,
                data,
                json,
            })
        }
        other => Err(CliError::Usage(format!("eval 不認得的題庫 {other}"))),
    }
}

/// 只有注音題庫接受 `--data`、`--lm` 與 `--mu`。
fn reject_zh_flags(
    data: Option<PathBuf>,
    lm: Option<PathBuf>,
    mu: Option<f64>,
    stats: bool,
    command: &str,
) -> Result<(), CliError> {
    if data.is_some() || lm.is_some() || mu.is_some() || stats {
        return Err(CliError::Usage(format!(
            "{command} 不接受 --data、--lm、--mu 或 --stats"
        )));
    }
    Ok(())
}

/// `--backend` 只有注音 golden 與日文題庫接受。
fn reject_backend(backend: bool, command: &str) -> Result<(), CliError> {
    if backend {
        return Err(CliError::Usage(format!("{command} 不接受 --backend")));
    }
    Ok(())
}

/// `--backend` 只接受 `candle`；ORT 後端已移除，其他值直接回錯，
/// 不靜默忽略。
fn parse_backend(value: &str) -> Result<(), CliError> {
    if value == ht_infer::BACKEND_NAME {
        return Ok(());
    }
    Err(CliError::Usage(format!(
        "--backend 只接受 {}，實際為 {value}",
        ht_infer::BACKEND_NAME
    )))
}

/// 只有日文題庫接受 `--left`、`--neural` 與 `--live`。
fn reject_ja_flags(
    left: LeftMode,
    neural: Option<NeuralMode>,
    live: bool,
    live_extra: bool,
    command: &str,
) -> Result<(), CliError> {
    if left != LeftMode::Off {
        return Err(CliError::Usage(format!("{command} 不接受 --left")));
    }
    if neural.is_some() {
        return Err(CliError::Usage(format!("{command} 不接受 --neural")));
    }
    if live || live_extra {
        return Err(CliError::Usage(format!("{command} 不接受 --live 系列參數")));
    }
    Ok(())
}

/// `--items` 只有日文題庫輸出逐題結果，其他子命令不接受。
fn reject_items(items: bool, command: &str) -> Result<(), CliError> {
    if items {
        return Err(CliError::Usage(format!("{command} 不接受 --items")));
    }
    Ok(())
}

/// 解析 bigram 內插權重，範圍與前身 `Params.Mu` 相同。
fn parse_mu(value: &str) -> Result<f64, CliError> {
    let mu: f64 = value
        .parse()
        .map_err(|_| CliError::Usage("--mu 需要 0 到 1 的數字".to_string()))?;
    if !(0.0..=1.0).contains(&mu) {
        return Err(CliError::Usage("--mu 必須介於 0 與 1".to_string()));
    }
    Ok(mu)
}

fn parse_convert(args: &[String]) -> Result<Command, CliError> {
    let mut reading = None;
    let mut testdata = None;
    let mut data = None;
    let mut lm = None;
    let mut mu = None;
    let mut stats = false;
    let mut n = 5usize;
    let mut json = false;
    let mut pos = false;
    let mut select_model = true;
    let mut user_data = None;
    let mut mode = None;
    let mut pick = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(args, index, "--testdata")?));
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(args, index, "--data")?));
            }
            "--select-model" => {
                index += 1;
                select_model = switch(value(args, index, "--select-model")?, "--select-model")?;
            }
            "--backend" => {
                index += 1;
                parse_backend(value(args, index, "--backend")?)?;
            }
            "--lm" => {
                index += 1;
                lm = Some(PathBuf::from(value(args, index, "--lm")?));
            }
            "--mu" => {
                index += 1;
                mu = Some(parse_mu(value(args, index, "--mu")?)?);
            }
            "--n" => {
                index += 1;
                n = value(args, index, "--n")?
                    .parse()
                    .map_err(|_| CliError::Usage("--n 需要正整數".to_string()))?;
                if n == 0 {
                    return Err(CliError::Usage("--n 必須大於 0".to_string()));
                }
            }
            "--stats" => stats = true,
            "--json" => json = true,
            "--pos" => pos = true,
            "--mode" => {
                index += 1;
                mode = Some(parse_convert_mode(value(args, index, "--mode")?)?);
            }
            "--user-data" => {
                index += 1;
                user_data = Some(PathBuf::from(value(args, index, "--user-data")?));
            }
            "--pick" => {
                index += 1;
                let picked: usize = value(args, index, "--pick")?
                    .parse()
                    .map_err(|_| CliError::Usage("--pick 需要正整數".to_string()))?;
                if picked == 0 {
                    return Err(CliError::Usage("--pick 從 1 起算".to_string()));
                }
                pick = Some(picked);
            }
            other if other.starts_with("--") => {
                return Err(CliError::Usage(format!("convert 不認得的參數 {other}")));
            }
            other => {
                if reading.is_some() {
                    return Err(CliError::Usage("convert 只接受一個讀音".to_string()));
                }
                reading = Some(other.to_string());
            }
        }
        index += 1;
    }
    let reading = reading.ok_or_else(|| CliError::Usage("convert 需要一個讀音".to_string()))?;
    Ok(Command::Convert {
        reading,
        testdata,
        data,
        lm,
        mu,
        stats,
        n,
        json,
        pos,
        select_model,
        user_data,
        mode,
        pick,
    })
}

/// 解析 `convert --mode`；目前只支援英文候選。
fn parse_convert_mode(value: &str) -> Result<Mode, CliError> {
    match value {
        // 英文直出已併入 Mixed；`--mode en` 保留為英文候選的除錯入口。
        "en" => Ok(Mode::Mixed),
        other => Err(CliError::Usage(format!(
            "convert --mode 只接受 en，收到 {other:?}"
        ))),
    }
}

/// 解析 `mixed-split`：研究用的拉丁切分與逐鍵延遲量測。
fn parse_mixed_split(args: &[String]) -> Result<Command, CliError> {
    let mut keys = Vec::new();
    let mut testdata = None;
    let mut data = None;
    let mut incremental = false;
    let mut repeat = 1usize;
    let mut steps = false;
    let mut json = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--keys" => {
                index += 1;
                keys.push(value(args, index, "--keys")?.to_string());
            }
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(args, index, "--testdata")?));
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(args, index, "--data")?));
            }
            "--incremental" => incremental = true,
            "--steps" => steps = true,
            "--repeat" => {
                index += 1;
                let text = value(args, index, "--repeat")?;
                repeat = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--repeat 必須是整數：{text}")))?;
                if repeat == 0 {
                    return Err(CliError::Usage("--repeat 至少 1".to_string()));
                }
            }
            "--json" => json = true,
            other => {
                return Err(CliError::Usage(format!("mixed-split 不認得的參數 {other}")));
            }
        }
        index += 1;
    }
    if keys.is_empty() {
        return Err(CliError::Usage(
            "mixed-split 需要至少一個 --keys".to_string(),
        ));
    }
    Ok(Command::MixedSplit {
        keys,
        testdata,
        data,
        incremental,
        repeat,
        steps,
        json,
    })
}

/// 解析 `mixed-diff`：大規模比對兩種分詞方式。
fn parse_mixed_diff(args: &[String]) -> Result<Command, CliError> {
    let mut seed = 1u64;
    let mut count = 20_000usize;
    let mut top = 3usize;
    let mut testdata = None;
    let mut data = None;
    let mut json = false;
    let mut cases = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--seed" => {
                index += 1;
                let text = value(args, index, "--seed")?;
                seed = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--seed 必須是整數：{text}")))?;
            }
            "--count" => {
                index += 1;
                let text = value(args, index, "--count")?;
                count = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--count 必須是整數：{text}")))?;
                if count == 0 {
                    return Err(CliError::Usage("--count 至少 1".to_string()));
                }
            }
            "--top" => {
                index += 1;
                let text = value(args, index, "--top")?;
                top = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--top 必須是整數：{text}")))?;
                if top == 0 {
                    return Err(CliError::Usage("--top 至少 1".to_string()));
                }
            }
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(args, index, "--testdata")?));
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(args, index, "--data")?));
            }
            "--json" => json = true,
            "--cases" => {
                index += 1;
                cases = Some(PathBuf::from(value(args, index, "--cases")?));
            }
            other => {
                return Err(CliError::Usage(format!("mixed-diff 不認得的參數 {other}")));
            }
        }
        index += 1;
    }
    Ok(Command::MixedDiff {
        seed,
        count,
        top,
        testdata,
        data,
        json,
        cases,
    })
}

/// 解析 `corpus-diff`：用真實語料比對兩種分詞方式。
fn parse_corpus_diff(args: &[String]) -> Result<Command, CliError> {
    let mut source = None;
    let mut limit = 0usize;
    let mut top = 5usize;
    let mut json = false;
    let mut cases = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--source" => {
                index += 1;
                source = Some(PathBuf::from(value(args, index, "--source")?));
            }
            "--limit" => {
                index += 1;
                let text = value(args, index, "--limit")?;
                limit = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--limit 必須是整數：{text}")))?;
            }
            "--top" => {
                index += 1;
                let text = value(args, index, "--top")?;
                top = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--top 必須是整數：{text}")))?;
                if top == 0 {
                    return Err(CliError::Usage("--top 至少 1".to_string()));
                }
            }
            "--json" => json = true,
            "--cases" => {
                index += 1;
                cases = Some(PathBuf::from(value(args, index, "--cases")?));
            }
            other => {
                return Err(CliError::Usage(format!("corpus-diff 不認得的參數 {other}")));
            }
        }
        index += 1;
    }
    Ok(Command::CorpusDiff {
        source,
        limit,
        top,
        json,
        cases,
    })
}

/// 解析 `bench` 子命令（BopoMola 評測集）。
fn parse_bench(args: &[String]) -> Result<Command, CliError> {
    let mut root = None;
    let mut file = None;
    let mut data = None;
    let mut top = 32usize;
    let mut json = false;
    let mut cases = None;
    let mut rowstats = None;
    let mut exact = false;
    let mut judge = JudgeVersion::V1;
    let mut accept = None;
    let mut split = Split::All;
    let mut write_split = None;
    let mut select_model = false;
    let mut select_context = 0usize;
    let mut select_gate = 0usize;
    let mut latency = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                index += 1;
                root = Some(PathBuf::from(value(args, index, "--root")?));
            }
            "--file" => {
                index += 1;
                file = Some(PathBuf::from(value(args, index, "--file")?));
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(args, index, "--data")?));
            }
            "--top" => {
                index += 1;
                let text = value(args, index, "--top")?;
                top = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--top 必須是整數：{text}")))?;
                if top == 0 {
                    return Err(CliError::Usage("--top 至少 1".to_string()));
                }
            }
            "--json" => json = true,
            "--cases" => {
                index += 1;
                cases = Some(PathBuf::from(value(args, index, "--cases")?));
            }
            "--rowstats" => {
                index += 1;
                rowstats = Some(PathBuf::from(value(args, index, "--rowstats")?));
            }
            "--exact" => exact = true,
            "--judge" => {
                index += 1;
                let text = value(args, index, "--judge")?;
                judge = JudgeVersion::parse(text)
                    .ok_or_else(|| CliError::Usage(format!("--judge 必須是 v1 或 v2：{text}")))?;
            }
            "--accept" => {
                index += 1;
                accept = Some(PathBuf::from(value(args, index, "--accept")?));
            }
            "--split" => {
                index += 1;
                let text = value(args, index, "--split")?;
                split = Split::parse(text).ok_or_else(|| {
                    CliError::Usage(format!("--split 必須是 all、tune 或 holdout：{text}"))
                })?;
            }
            "--write-split" => {
                index += 1;
                write_split = Some(PathBuf::from(value(args, index, "--write-split")?));
            }
            "--select-model" => {
                index += 1;
                select_model = switch(value(args, index, "--select-model")?, "--select-model")?;
            }
            "--select-context" => {
                index += 1;
                let text = value(args, index, "--select-context")?;
                select_context = text.parse().map_err(|_| {
                    CliError::Usage(format!("--select-context 需要整數字數：{text}"))
                })?;
            }
            "--select-gate" => {
                index += 1;
                let text = value(args, index, "--select-gate")?;
                select_gate = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--select-gate 需要整數名次：{text}")))?;
            }
            "--latency" => latency = true,
            other => {
                return Err(CliError::Usage(format!("bench 不認得的參數 {other}")));
            }
        }
        index += 1;
    }
    // --file 與 --root／--write-split／--split（非預設）互斥。
    if file.is_some() {
        if root.is_some() {
            return Err(CliError::Usage(
                "--file 與 --root 不能併用；--file 直接讀單一檔案".to_string(),
            ));
        }
        if write_split.is_some() {
            return Err(CliError::Usage(
                "--file 與 --write-split 不能併用".to_string(),
            ));
        }
        if split != Split::All {
            return Err(CliError::Usage(
                "--file 與 --split 不能併用；外部檔案不切分".to_string(),
            ));
        }
    }
    Ok(Command::Bench {
        root,
        file,
        data,
        top,
        json,
        cases,
        rowstats,
        exact,
        judge,
        accept,
        split,
        write_split,
        select_model,
        select_context,
        select_gate,
        latency,
    })
}

/// 解析 `replay` 子命令。
fn parse_replay(args: &[String]) -> Result<Command, CliError> {
    let mut root = None;
    let mut data_root = None;
    let mut lm = None;
    let mut top = 32usize;
    let mut json = false;
    let mut per_case = None;
    let mut rowstats = None;
    let mut exact = false;
    let mut reuse = true;
    let mut select_model = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                index += 1;
                root = Some(PathBuf::from(value(args, index, "--root")?));
            }
            "--data-root" => {
                index += 1;
                data_root = Some(PathBuf::from(value(args, index, "--data-root")?));
            }
            "--lm" => {
                index += 1;
                lm = Some(PathBuf::from(value(args, index, "--lm")?));
            }
            "--top" => {
                index += 1;
                let text = value(args, index, "--top")?;
                top = text
                    .parse()
                    .map_err(|_| CliError::Usage(format!("--top 必須是整數：{text}")))?;
                if top == 0 {
                    return Err(CliError::Usage("--top 至少 1".to_string()));
                }
            }
            "--json" => json = true,
            "--per-case" => {
                index += 1;
                per_case = Some(PathBuf::from(value(args, index, "--per-case")?));
            }
            "--rowstats" => {
                index += 1;
                rowstats = Some(PathBuf::from(value(args, index, "--rowstats")?));
            }
            "--exact" => exact = true,
            "--no-reuse" => reuse = false,
            "--select-model" => {
                index += 1;
                select_model = match value(args, index, "--select-model")? {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(CliError::Usage(format!(
                            "--select-model 只接受 on 或 off：{other}"
                        )))
                    }
                };
            }
            other => {
                return Err(CliError::Usage(format!("replay 不認得的參數 {other}")));
            }
        }
        index += 1;
    }
    Ok(Command::Replay {
        root,
        data_root,
        lm,
        top,
        json,
        per_case,
        rowstats,
        exact,
        reuse,
        select_model,
    })
}

/// 解析 `on`／`off` 開關。
fn switch(value: &str, flag: &str) -> Result<bool, CliError> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        other => Err(CliError::Usage(format!(
            "{flag} 只接受 on 或 off，收到 {other:?}"
        ))),
    }
}

/// 解析 `--neural` 的 `auto`／`quality`／`off`。
fn parse_neural(value: &str) -> Result<NeuralMode, CliError> {
    match value {
        "auto" => Ok(NeuralMode::Auto),
        "quality" => Ok(NeuralMode::Quality),
        "off" => Ok(NeuralMode::Off),
        other => Err(CliError::Usage(format!(
            "--neural 只接受 auto、quality 或 off，收到 {other:?}"
        ))),
    }
}

/// 解析 `--live-trigger`：逗號分隔的 `length:N`、`boundary`、`idle`。
///
/// 空字串或 `key` 代表每鍵轉換。`length:0` 視為關閉長度觸發。
fn parse_live_trigger(value: &str) -> Result<LiveTriggerSpec, CliError> {
    let mut spec = LiveTriggerSpec::default();
    if value.is_empty() || value == "key" {
        return Ok(spec);
    }
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if part == "boundary" {
            spec.boundary = true;
        } else if part == "idle" {
            spec.idle = true;
        } else if let Some(units) = part.strip_prefix("length:") {
            let units: usize = units
                .parse()
                .map_err(|_| CliError::Usage(format!("--live-trigger 的長度必須是整數：{part}")))?;
            spec.min_units = units;
        } else {
            return Err(CliError::Usage(format!(
                "--live-trigger 只接受 length:N、boundary、idle 或 key，收到 {part:?}"
            )));
        }
    }
    Ok(spec)
}

/// 解析 `tokenize ja`。
fn parse_tokenize(args: &[String]) -> Result<Command, CliError> {
    let Some(kind) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("tokenize 需要 ja".to_string()));
    };
    if kind != "ja" {
        return Err(CliError::Usage(format!("tokenize 只支援 ja，收到 {kind}")));
    }
    let rest = &args[1..];
    let mut testdata = None;
    let mut vocab = None;
    let mut texts = Vec::new();
    let mut diff = false;
    let mut json = false;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(rest, index, "--testdata")?));
            }
            "--vocab" => {
                index += 1;
                vocab = Some(PathBuf::from(value(rest, index, "--vocab")?));
            }
            "--text" => {
                index += 1;
                texts.push(value(rest, index, "--text")?.to_string());
            }
            "--diff" => diff = true,
            "--json" => json = true,
            other => return Err(CliError::Usage(format!("tokenize 不認得的參數 {other}"))),
        }
        index += 1;
    }
    Ok(Command::TokenizeJa {
        testdata,
        vocab,
        texts,
        diff,
        json,
    })
}

fn parse_bench_perf(args: &[String]) -> Result<Command, CliError> {
    let mut file = None;
    let mut testdata = None;
    let mut data = None;
    let mut repeat = 20usize;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--testdata" => {
                index += 1;
                testdata = Some(PathBuf::from(value(args, index, "--testdata")?));
            }
            "--data" => {
                index += 1;
                data = Some(PathBuf::from(value(args, index, "--data")?));
            }
            "--repeat" => {
                index += 1;
                repeat = value(args, index, "--repeat")?
                    .parse()
                    .map_err(|_| CliError::Usage("--repeat 需要正整數".to_string()))?;
                if repeat == 0 {
                    return Err(CliError::Usage("--repeat 必須大於 0".to_string()));
                }
            }
            "--json" => json = true,
            other if other.starts_with("--") => {
                return Err(CliError::Usage(format!("bench-perf 不認得的參數 {other}")));
            }
            other => {
                if file.is_some() {
                    return Err(CliError::Usage("bench-perf 只接受一個檔案".to_string()));
                }
                file = Some(PathBuf::from(other));
            }
        }
        index += 1;
    }
    let file = file.ok_or_else(|| CliError::Usage("bench-perf 需要一個檔案".to_string()))?;
    Ok(Command::BenchPerf {
        file,
        testdata,
        data,
        repeat,
        json,
    })
}

fn parse_data(args: &[String]) -> Result<Command, CliError> {
    let Some(kind) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "data 需要 manifest、verify 或 status".to_string(),
        ));
    };
    let rest = &args[1..];
    let (mut root, mut out, mut version, mut manifest, mut json) = (None, None, None, None, false);
    let mut quiet = false;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(value(rest, index, "--out")?));
            }
            "--version" => {
                index += 1;
                version = Some(value(rest, index, "--version")?.to_string());
            }
            "--manifest" => {
                index += 1;
                manifest = Some(PathBuf::from(value(rest, index, "--manifest")?));
            }
            "--json" => json = true,
            "--quiet" => quiet = true,
            other if other.starts_with("--") => {
                return Err(CliError::Usage(format!("data {kind} 不認得的參數 {other}")));
            }
            other => {
                if root.is_some() {
                    return Err(CliError::Usage("data 只接受一個資料根目錄".to_string()));
                }
                root = Some(PathBuf::from(other));
            }
        }
        index += 1;
    }
    let root = root.ok_or_else(|| CliError::Usage(format!("data {kind} 需要資料根目錄")))?;
    match kind {
        "manifest" => {
            if manifest.is_some() || json || quiet {
                return Err(CliError::Usage(
                    "data manifest 只接受 --out 與 --version".to_string(),
                ));
            }
            Ok(Command::DataManifest { root, out, version })
        }
        "verify" => {
            if out.is_some() || version.is_some() || quiet {
                return Err(CliError::Usage(
                    "data verify 只接受 --manifest 與 --json".to_string(),
                ));
            }
            Ok(Command::DataVerify {
                root,
                manifest,
                json,
            })
        }
        "status" => {
            if out.is_some() || version.is_some() || quiet {
                return Err(CliError::Usage(
                    "data status 只接受 --manifest 與 --json".to_string(),
                ));
            }
            Ok(Command::DataStatus {
                root,
                manifest,
                json,
            })
        }
        "download" => Err(CliError::Usage(
            "data download 已移除：manifest 的檔案全部隨安裝包散布，不需要下載；可用 data status 查狀態"
                .to_string(),
        )),
        other => Err(CliError::Usage(format!(
            "data 只支援 manifest、verify 或 status，收到 {other}"
        ))),
    }
}

fn value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, CliError> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| CliError::Usage(format!("{flag} 需要一個值")))
}

/// 執行命令並把結果寫到 `out`。
pub fn run(args: &[String], out: &mut dyn Write) -> Result<(), CliError> {
    let command = parse(args)?;
    run_command(&command, out)
}

/// 執行已解析的命令。
pub fn run_command(command: &Command, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        Command::MixedSplit {
            keys,
            testdata,
            data,
            incremental,
            repeat,
            steps,
            json,
        } => crate::split_cmd::run(
            keys,
            testdata.clone(),
            data.clone(),
            *incremental,
            *repeat,
            *steps,
            *json,
            out,
        ),
        Command::MixedDiff {
            seed,
            count,
            top,
            testdata,
            data,
            json,
            cases,
        } => crate::diff_cmd::run(
            &crate::diff_cmd::DiffOptions {
                seed: *seed,
                count: *count,
                top: *top,
                testdata: testdata.clone(),
                data: data.clone(),
                json: *json,
                cases: cases.clone(),
            },
            out,
        ),
        Command::CorpusDiff {
            source,
            limit,
            top,
            json,
            cases,
        } => crate::corpus_cmd::run(
            &crate::corpus_cmd::CorpusOptions {
                source: source.clone(),
                limit: *limit,
                top: *top,
                json: *json,
                cases: cases.clone(),
            },
            out,
        ),
        Command::Bench {
            root,
            file,
            data,
            top,
            json,
            cases,
            rowstats,
            exact,
            judge,
            accept,
            split,
            write_split,
            select_model,
            select_context,
            select_gate,
            latency,
        } => crate::bopomola_cmd::run(
            &crate::bopomola_cmd::BopomolaOptions {
                root: root.clone(),
                file: file.clone(),
                data: data.clone(),
                top: *top,
                json: *json,
                cases: cases.clone(),
                rowstats: rowstats.clone(),
                exact: *exact,
                judge: *judge,
                accept: accept.clone(),
                split: *split,
                write_split: write_split.clone(),
                select_model: *select_model,
                select_context: *select_context,
                select_gate: *select_gate,
                latency: *latency,
            },
            out,
        ),
        Command::Replay {
            root,
            data_root,
            lm,
            top,
            json,
            per_case,
            rowstats,
            exact,
            reuse,
            select_model,
        } => crate::replay_cmd::run(
            &crate::replay_cmd::ReplayOptions {
                root: root.clone(),
                data_root: data_root.clone(),
                lm: lm.clone(),
                top: *top,
                json: *json,
                per_case: per_case.clone(),
                rowstats: rowstats.clone(),
                exact: *exact,
                reuse: *reuse,
                select_model: *select_model,
            },
            out,
        ),
        Command::Help => {
            write!(out, "{}", usage())?;
            Ok(())
        }
        Command::Version => {
            writeln!(out, "ht-cli {}", env!("CARGO_PKG_VERSION"))?;
            Ok(())
        }
        Command::Command { action } => {
            let mut session =
                ht_core::session::Session::new(ht_core::session::SessionConfig::default());
            let handled = session.command(action);
            match session.menu_tab() {
                Some(tab) => writeln!(out, "handled={handled} menu={tab}")?,
                None => writeln!(out, "handled={handled}")?,
            }
            Ok(())
        }
        Command::EvalZhGolden {
            testdata,
            data,
            lm,
            mu,
            stats,
            json,
            select_model,
        } => crate::eval_cmd::zh_golden(
            crate::eval_cmd::GoldenOptions {
                testdata: testdata.clone(),
                data: data.clone(),
                lm: lm.clone(),
                mu: *mu,
                stats: *stats,
                json: *json,
                select_model: *select_model,
            },
            out,
        ),
        Command::EvalJa {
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
        } => crate::eval_cmd::ja(
            crate::eval_cmd::JaOptions {
                testdata: testdata.clone(),
                corpus: corpus.clone(),
                pack: pack.clone(),
                left: *left,
                neural: *neural,
                live: *live,
                live_trigger: *live_trigger,
                live_scope: *live_scope,
                live_deferred: *live_deferred,
                live_inline: *live_inline,
                live_sentence: *live_sentence,
                live_idle_ms: *live_idle_ms,
                live_prefix_cache: *live_prefix_cache,
                live_cache_keep: *live_cache_keep,
                live_budget_ms: *live_budget_ms,
                live_correction_ratio: *live_correction_ratio,
                live_keep_tail: *live_keep_tail,
                live_report: *live_report,
                json: *json,
                items: *items,
            },
            out,
        ),
        Command::EvalFuzzy { testdata, json } => {
            crate::eval_cmd::fuzzy(testdata.clone(), *json, out)
        }
        Command::EvalMixed {
            testdata,
            data,
            json,
        } => crate::eval_cmd::mixed(testdata.clone(), data.clone(), *json, out),
        Command::Convert {
            reading,
            testdata,
            data,
            lm,
            mu,
            stats,
            n,
            json,
            pos,
            select_model,
            user_data,
            mode,
            pick,
        } => crate::converter::convert(
            crate::converter::ConvertOptions {
                testdata: testdata.clone(),
                data: data.clone(),
                lm: lm.clone(),
                mu: *mu,
                stats: *stats,
                n: *n,
                json: *json,
                pos: *pos,
                select_model: *select_model,
                user_data: user_data.clone(),
                mode: *mode,
                pick: *pick,
            },
            reading,
            out,
        ),
        Command::TokenizeJa {
            testdata,
            vocab,
            texts,
            diff,
            json,
        } => crate::tokenize::ja(
            crate::tokenize::TokenizeOptions {
                testdata: testdata.clone(),
                vocab: vocab.clone(),
                texts: texts.clone(),
                diff: *diff,
                json: *json,
            },
            out,
        ),
        Command::BenchPerf {
            file,
            testdata,
            data,
            repeat,
            json,
        } => crate::bench::run(testdata.clone(), data.clone(), file, *repeat, *json, out),
        Command::DataManifest {
            root,
            out: target,
            version,
        } => crate::manifest_cmd::manifest(root, target.as_deref(), version.as_deref(), out),
        Command::DataVerify {
            root,
            manifest,
            json,
        } => crate::manifest_cmd::verify(root, manifest.as_deref(), *json, out),
        Command::DataStatus {
            root,
            manifest,
            json,
        } => crate::download_cmd::status(root, manifest.as_deref(), *json, out),
    }
}

/// 命令列說明。
pub fn usage() -> String {
    format!(
        "ht-cli {}（開發工具）\n\n\
         用法：\n  \
         ht-cli eval zh-golden --testdata <dir> [--data <dir>] [--lm <lm.bin>] [--mu <0..1>] [--stats] [--select-model on|off] [--backend candle] [--json]\n  \
         ht-cli eval ja --testdata <dir> --corpus modern-500 [--pack <pack>] \
         [--backend candle] \
         [--left off|rolling] [--neural auto|quality|off] [--no-live] [--live] [--live-trigger <spec>] \
         [--live-scope whole|clause] [--live-deferred] [--live-budget-ms <ms>] \
         [--live-correction-ratio <0..1>] [--live-keep-tail <n>] [--live-report] [--json] [--items]\n  \
         ht-cli eval fuzzy --testdata <dir> [--json]\n  \
         ht-cli eval mixed --testdata <dir> [--data <dir>] [--json]\n  \
         ht-cli mixed-split --keys <字串>... [--testdata <dir>] [--data <dir>] [--incremental] [--repeat 1] [--steps] [--json]\n  \
         ht-cli mixed-diff [--seed 1] [--count 20000] [--top 3] [--testdata <dir>] [--data <dir>] [--json] [--cases <file>]\n  \
         ht-cli corpus-diff [--source <dir>] [--limit 0] [--top 5] [--json] [--cases <file>]\n  \
         ht-cli bench [--root <dir>] [--file <tsv>] [--data <dir>] [--top 32] [--json] [--cases <file>] [--rowstats <file>] [--exact] [--judge v1|v2] [--accept <dir>] [--split all|tune|holdout] [--write-split <dir>]\n  \
         ht-cli replay [--root <dir>] [--data-root <dir>] [--lm <lm.bin>] [--top 32] [--per-case <file>] [--rowstats <file>] [--json] [--exact] [--no-reuse] [--select-model on|off]\n  \
         ht-cli convert <reading> [--mode en] [--testdata <dir>] [--data <dir>] [--lm <lm.bin>] [--mu <0..1>] [--stats] [--n 5] [--select-model on|off] [--backend candle] [--user-data <dir>] [--pick <n>] [--json]\n  \
         ht-cli tokenize ja [--testdata <dir>] [--vocab <model>] [--text <字串>]... [--diff] [--json]\n  \
         ht-cli bench-perf <file> [--testdata <dir>] [--data <dir>] [--repeat 20] [--json]\n\
         ht-cli command <symbol_menu|emoji_palette>\n\n\
         ht-cli data manifest <root> [--out <manifest.json>] [--version <標籤>]\n  \
         ht-cli data verify <root> [--manifest <manifest.json>] [--json]\n  \
         ht-cli data status <root> [--manifest <manifest.json>] [--json]\n\n\
         --backend 只接受 candle；ORT 已移除，其他值會直接報錯。\n\
         --testdata 預設讀 HT_TESTDATA，再退回外部資料根目錄（repo 的兄弟目錄，由 git 推出）下的 ht-testdata。\n\
         --corpus 是 ja/ 目錄裡的題庫名稱；目錄下每份題庫 json 都會被掃到。\n\
         --data 指向注音二進位資料包（lexicon.bin、lm.bin、manifest.json）；\n\
         指定時注音走真實詞庫並自動載入同目錄的 lm.bin。\n\
         --lm 覆寫 bigram 語言模型；--mu 是 bigram 與 unigram 的內插權重（預設 0.7）。\n\
         --select-model on 需要 zh-select 的 candle 權重；預設 on，可用 off 關閉。\n\
         --neural 選 Jinen 神經轉換：auto（預設，gap < 472.5 且平均候選數 > 5.98）、quality（只看 gap < 460）、off。\n\
         --no-live 回到整句変換；日文預設走逐字変換（ライブ変換），可與 --neural 併用。\n\
         --live-trigger 以逗號組合 length:N、boundary、idle；省略等於每鍵轉換。\n\
         --live-sentence 延遲整句轉換；--live-idle-ms 是停頓門檻（預設 300）。\n\
         --live-deferred 停頓後才補正尾巴；--live-inline 強制即時補正；--live-budget-ms 是預算。\n\
         --live-prefix-cache 用前綴快取（對照）。\n\
         --live-scope clause 只讓模型補最後一個片段；--live-keep-tail 保留幾個片段不鎖定。\n\
         --live-report 印出每鍵延遲、呼叫次數、補正率與已顯示片段變動率。\n\
         --user-data 指定個人資料目錄；日文學習寫進同一個 personal.json，--pick 記下第幾個候選。\n\
         data manifest 會實際算大小與 SHA-256；下載項不存在就略過，隨附檔缺少則失敗。\n\
         data verify 逐檔檢查存在、大小與 SHA-256；缺少隨附檔或內容不符會回傳非零。\n\
         data status 只查下載項（shipped: false），列出已存在、缺少或雜湊不符。\n\
         資料包完整隨安裝包散布，沒有下載子命令。缺少下載項不影響引擎啟動，只會降級。\n\
         bench 預設用寬鬆對照（單字對照＋variants.tsv 最長匹配）；--exact 回到精確比對。\n\
         bench 的 variants.tsv 路徑讀 HT_VARIANTS，沒設用 <共用資料根>/ref/bopomola/eval/variants.tsv。\n\
         bench --rowstats <file> 輸出每列 列號<TAB>對錯<TAB>錯字數<TAB>正解字數（只有數字、tab、換行）。\n\
         bench --split tune|holdout 用 split/ 的固定切分清單過濾（預設 all，輸出與舊版相同）；\n\
         調參只看 tune，宣稱改善用 --split holdout。--write-split <dir> 產生清單（seed=20261212）。\n\
         replay 走引擎實際路徑（load_engine_data → Session::press）；picks＝第一名顯示與正解不同的字數，\
         kyss＝1−Σ(讀音鍵＋選字鍵)÷Σ(讀音鍵＋正解字數)，OOV＝正解不在前 --top 名候選。\n\
         replay 預設重用 session（每題 reset）並關閉 zh-select；--no-reuse 每題重開、--select-model on 開啟模型。\n",
        env!("CARGO_PKG_VERSION")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn parses_zh_golden_with_json() {
        assert_eq!(
            parse(&args(&[
                "eval",
                "zh-golden",
                "--testdata",
                "/tmp/t",
                "--json"
            ]))
            .unwrap(),
            Command::EvalZhGolden {
                testdata: Some(PathBuf::from("/tmp/t")),
                data: None,
                lm: None,
                mu: None,
                stats: false,
                json: true,
                select_model: true,
            }
        );
    }

    #[test]
    fn parses_ja_with_default_corpus() {
        assert_eq!(
            parse(&args(&["eval", "ja"])).unwrap(),
            Command::EvalJa {
                testdata: None,
                corpus: "modern-500".to_string(),
                pack: None,
                left: LeftMode::Off,
                neural: NeuralMode::Auto,
                live: true,
                live_trigger: None,
                live_scope: None,
                live_deferred: false,
                live_inline: false,
                live_sentence: false,
                live_idle_ms: 300,
                live_prefix_cache: false,
                live_cache_keep: 1,
                live_budget_ms: 35,
                live_correction_ratio: 0.5,
                live_keep_tail: 1,
                live_report: false,
                json: false,
                items: false,
            }
        );
    }

    #[test]
    fn parses_ja_neural_switch() {
        for (value, want) in [
            ("auto", NeuralMode::Auto),
            ("quality", NeuralMode::Quality),
            ("off", NeuralMode::Off),
        ] {
            let Command::EvalJa { neural, .. } =
                parse(&args(&["eval", "ja", "--neural", value])).unwrap()
            else {
                panic!("要解析成 eval ja");
            };
            assert_eq!(neural, want, "--neural {value}");
        }
        let Command::EvalJa { neural, .. } = parse(&args(&["eval", "ja"])).unwrap() else {
            panic!("要解析成 eval ja");
        };
        assert_eq!(neural, NeuralMode::Auto, "預設是低呼叫版");
        assert!(parse(&args(&["eval", "ja", "--neural", "maybe"])).is_err());
        assert!(parse(&args(&["eval", "fuzzy", "--neural", "off"])).is_err());
    }

    /// `--live` 只給日文題庫，且可與 `--neural off` 併用。
    #[test]
    fn parses_ja_live_switch() {
        let Command::EvalJa {
            live, neural, json, ..
        } = parse(&args(&["eval", "ja", "--live"])).unwrap()
        else {
            panic!("要解析成 eval ja");
        };
        assert!(live);
        assert_eq!(neural, NeuralMode::Auto, "沒給 --neural 時是低呼叫版");
        assert!(!json);

        let Command::EvalJa { live, neural, .. } =
            parse(&args(&["eval", "ja", "--live", "--neural", "off"])).unwrap()
        else {
            panic!("要解析成 eval ja");
        };
        assert!(live);
        assert_eq!(neural, NeuralMode::Off);

        assert!(parse(&args(&["eval", "fuzzy", "--live"])).is_err());
        assert!(parse(&args(&["eval", "zh-golden", "--live"])).is_err());
        assert!(parse(&args(&["eval", "mixed", "--live"])).is_err());
    }

    #[test]
    fn parses_ja_pack_and_corpus_path() {
        assert_eq!(
            parse(&args(&[
                "eval",
                "ja",
                "--corpus",
                "/tmp/subset.json",
                "--pack",
                "/tmp/ja.pack",
            ]))
            .unwrap(),
            Command::EvalJa {
                testdata: None,
                corpus: "/tmp/subset.json".to_string(),
                pack: Some(PathBuf::from("/tmp/ja.pack")),
                left: LeftMode::Off,
                neural: NeuralMode::Auto,
                live: true,
                live_trigger: None,
                live_scope: None,
                live_deferred: false,
                live_inline: false,
                live_sentence: false,
                live_idle_ms: 300,
                live_prefix_cache: false,
                live_cache_keep: 1,
                live_budget_ms: 35,
                live_correction_ratio: 0.5,
                live_keep_tail: 1,
                live_report: false,
                json: false,
                items: false,
            }
        );
    }

    #[test]
    fn parses_ja_backend_switch() {
        // `--backend candle` 是唯一合法的值；ORT 已移除。
        assert_eq!(
            parse(&args(&["eval", "ja", "--backend", "candle"])).unwrap(),
            Command::EvalJa {
                testdata: None,
                corpus: "modern-500".to_string(),
                pack: None,
                left: LeftMode::Off,
                neural: NeuralMode::Auto,
                live: true,
                live_trigger: None,
                live_scope: None,
                live_deferred: false,
                live_inline: false,
                live_sentence: false,
                live_idle_ms: 300,
                live_prefix_cache: false,
                live_cache_keep: 1,
                live_budget_ms: 35,
                live_correction_ratio: 0.5,
                live_keep_tail: 1,
                live_report: false,
                json: false,
                items: false,
            }
        );
        for value in ["ort", "tensorrt"] {
            let err = parse(&args(&["eval", "ja", "--backend", value])).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("--backend 只接受 candle，實際為 {value}")
            );
        }
        assert!(parse(&args(&["eval", "fuzzy", "--backend", "candle"])).is_err());
    }

    #[test]
    fn parses_ja_items_output() {
        assert_eq!(
            parse(&args(&["eval", "ja", "--items"])).unwrap(),
            Command::EvalJa {
                testdata: None,
                corpus: "modern-500".to_string(),
                pack: None,
                left: LeftMode::Off,
                neural: NeuralMode::Auto,
                live: true,
                live_trigger: None,
                live_scope: None,
                live_deferred: false,
                live_inline: false,
                live_sentence: false,
                live_idle_ms: 300,
                live_prefix_cache: false,
                live_cache_keep: 1,
                live_budget_ms: 35,
                live_correction_ratio: 0.5,
                live_keep_tail: 1,
                live_report: false,
                json: false,
                items: true,
            }
        );
        assert!(parse(&args(&["eval", "zh-golden", "--items"])).is_err());
        assert!(parse(&args(&["eval", "mixed", "--items"])).is_err());
    }

    #[test]
    fn parses_convert_reading_and_n() {
        assert_eq!(
            parse(&args(&["convert", "ㄨㄛˇ", "--n", "3"])).unwrap(),
            Command::Convert {
                reading: "ㄨㄛˇ".to_string(),
                testdata: None,
                data: None,
                lm: None,
                mu: None,
                stats: false,
                n: 3,
                json: false,
                pos: false,
                select_model: true,
                user_data: None,
                mode: None,
                pick: None,
            }
        );
    }

    #[test]
    fn parses_convert_pos_flag() {
        assert_eq!(
            parse(&args(&["convert", "きょう", "--pos"])).unwrap(),
            Command::Convert {
                reading: "きょう".to_string(),
                testdata: None,
                data: None,
                lm: None,
                mu: None,
                stats: false,
                n: 5,
                json: false,
                pos: true,
                select_model: true,
                user_data: None,
                mode: None,
                pick: None,
            }
        );
    }

    #[test]
    fn parses_convert_pick_and_user_data() {
        let parsed = parse(&args(&[
            "convert",
            "きょう",
            "--user-data",
            "/tmp/opencode/ja-user",
            "--pick",
            "2",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            Command::Convert {
                reading: "きょう".to_string(),
                testdata: None,
                data: None,
                lm: None,
                mu: None,
                stats: false,
                n: 5,
                json: false,
                pos: false,
                select_model: true,
                user_data: Some(PathBuf::from("/tmp/opencode/ja-user")),
                mode: None,
                pick: Some(2),
            }
        );
        assert!(parse(&args(&["convert", "きょう", "--pick", "0"])).is_err());
        assert!(parse(&args(&["convert", "きょう", "--pick", "x"])).is_err());
    }

    #[test]
    fn parses_select_model_switch() {
        assert_eq!(
            parse(&args(&["convert", "ㄨㄛˇ", "--select-model", "on"])).unwrap(),
            Command::Convert {
                reading: "ㄨㄛˇ".to_string(),
                testdata: None,
                data: None,
                lm: None,
                mu: None,
                stats: false,
                n: 5,
                json: false,
                pos: false,
                select_model: true,
                user_data: None,
                mode: None,
                pick: None,
            }
        );
        assert_eq!(
            parse(&args(&["eval", "zh-golden", "--select-model", "off"])).unwrap(),
            Command::EvalZhGolden {
                testdata: None,
                data: None,
                lm: None,
                mu: None,
                stats: false,
                json: false,
                select_model: false,
            }
        );
        assert!(parse(&args(&["convert", "ㄨㄛˇ", "--select-model", "auto"])).is_err());
    }

    #[test]
    fn parses_convert_backend() {
        assert!(parse(&args(&["convert", "わたし", "--backend", "candle"])).is_ok());
        let err = parse(&args(&["convert", "わたし", "--backend", "ort"])).unwrap_err();
        assert_eq!(err.to_string(), "--backend 只接受 candle，實際為 ort");
    }

    #[test]
    fn parses_bigram_flags() {
        let parsed = parse(&args(&[
            "convert",
            "ㄨㄛˇ",
            "--data",
            "/tmp/pack",
            "--lm",
            "/tmp/lm.bin",
            "--mu",
            "0.5",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            Command::Convert {
                reading: "ㄨㄛˇ".to_string(),
                testdata: None,
                data: Some(PathBuf::from("/tmp/pack")),
                lm: Some(PathBuf::from("/tmp/lm.bin")),
                mu: Some(0.5),
                stats: false,
                n: 5,
                json: false,
                pos: false,
                select_model: true,
                user_data: None,
                mode: None,
                pick: None,
            }
        );
        assert!(parse(&args(&["convert", "ㄚ", "--mu", "1.5"])).is_err());
        assert!(parse(&args(&["eval", "ja", "--lm", "/tmp/lm.bin"])).is_err());
        assert!(parse(&args(&["eval", "fuzzy", "--data", "/tmp/pack"])).is_err());
    }

    #[test]
    fn rejects_renamed_subcommand_names() {
        // 舊名 `bopomola` 已移除，改叫 `bench`。
        assert!(parse(&args(&["bopomola"])).is_err());
        assert!(parse(&args(&["bench", "--testdata", "/tmp"])).is_err());
        // `bench --repeat` 是舊 `bench`（延遲量測）的旗標，現在叫 `bench-perf`。
        assert!(parse(&args(&["bench", "--repeat", "20"])).is_err());
        assert!(parse(&args(&["bench", "/tmp/readings.txt"])).is_err());
        // 新名字都要能用。
        assert!(parse(&args(&["bench"])).is_ok());
        assert!(parse(&args(&["bench-perf", "/tmp/readings.txt"])).is_ok());
    }

    #[test]
    fn rejects_missing_values() {
        assert!(parse(&args(&["convert"])).is_err());
        assert!(parse(&args(&["eval", "zh-golden", "--testdata"])).is_err());
        assert!(parse(&args(&["bench-perf"])).is_err());
        assert!(parse(&args(&["eval", "nope"])).is_err());
    }

    #[test]
    fn parses_tokenize_ja_texts() {
        assert_eq!(
            parse(&args(&[
                "tokenize",
                "ja",
                "--text",
                "東京都",
                "--text",
                "大阪",
                "--diff",
                "--json",
            ]))
            .unwrap(),
            Command::TokenizeJa {
                testdata: None,
                vocab: None,
                texts: vec!["東京都".to_string(), "大阪".to_string()],
                diff: true,
                json: true,
            }
        );
        assert!(parse(&args(&["tokenize"])).is_err());
        assert!(parse(&args(&["tokenize", "zh"])).is_err());
        assert!(parse(&args(&["tokenize", "ja", "--text"])).is_err());
    }

    #[test]
    fn parses_data_manifest_and_verify() {
        assert_eq!(
            parse(&args(&[
                "data",
                "manifest",
                "/data/root",
                "--out",
                "/tmp/manifest.json",
                "--version",
                "2026-11-20",
            ]))
            .unwrap(),
            Command::DataManifest {
                root: PathBuf::from("/data/root"),
                out: Some(PathBuf::from("/tmp/manifest.json")),
                version: Some("2026-11-20".to_string()),
            }
        );
        assert_eq!(
            parse(&args(&[
                "data",
                "verify",
                "/data/root",
                "--manifest",
                "/tmp/manifest.json",
                "--json",
            ]))
            .unwrap(),
            Command::DataVerify {
                root: PathBuf::from("/data/root"),
                manifest: Some(PathBuf::from("/tmp/manifest.json")),
                json: true,
            }
        );
        assert!(parse(&args(&["data"])).is_err());
        assert!(parse(&args(&["data", "manifest"])).is_err());
        assert!(parse(&args(&["data", "manifest", "/data", "--json"])).is_err());
        assert!(parse(&args(&["data", "verify", "/data", "--out", "/tmp/x"])).is_err());
    }

    #[test]
    fn parses_data_status() {
        assert_eq!(
            parse(&args(&[
                "data",
                "status",
                "/data/root",
                "--manifest",
                "/tmp/manifest.json",
                "--json",
            ]))
            .unwrap(),
            Command::DataStatus {
                root: PathBuf::from("/data/root"),
                manifest: Some(PathBuf::from("/tmp/manifest.json")),
                json: true,
            }
        );
        // 旗標只在對應的子命令有效。
        assert!(parse(&args(&["data", "status", "/data", "--quiet"])).is_err());
        assert!(parse(&args(&["data", "nope", "/data"])).is_err());
        // download 子命令已移除。
        assert!(parse(&args(&["data", "download", "/data/root"])).is_err());
        assert!(parse(&args(&["data", "download", "/data/root", "--quiet"])).is_err());
    }

    #[test]
    fn parses_bench_rowstats_and_exact() {
        assert_eq!(
            parse(&args(&["bench", "--rowstats", "/tmp/rows.tsv", "--exact",])).unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: Some(PathBuf::from("/tmp/rows.tsv")),
                exact: true,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::All,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        // 預設是寬鬆對照。
        assert_eq!(
            parse(&args(&["bench"])).unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::All,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
    }

    #[test]
    fn parses_bench_select_context_and_gating() {
        // 四個新旗標都能解析；預設值是全關（與 baseline 逐位元組相同）。
        let command = parse(&args(&[
            "bench",
            "--select-model",
            "on",
            "--select-context",
            "8",
            "--select-gate",
            "3",
            "--latency",
        ]))
        .unwrap();
        let Command::Bench {
            select_model,
            select_context,
            select_gate,
            latency,
            ..
        } = command
        else {
            panic!("應解析成 bench");
        };
        assert!(select_model);
        assert_eq!(select_context, 8);
        assert_eq!(select_gate, 3);
        assert!(latency);
        // `--select-context` 只接受整數。
        assert!(parse(&args(&["bench", "--select-context", "eight"])).is_err());
        // `--select-model` 只接受 on／off。
        assert!(parse(&args(&["bench", "--select-model", "yes"])).is_err());
    }

    #[test]
    fn parses_bench_split_and_write_split() {
        assert_eq!(
            parse(&args(&["bench", "--split", "holdout"])).unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::Holdout,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        assert_eq!(
            parse(&args(&["bench", "--split", "tune"])).unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::Tune,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        assert_eq!(
            parse(&args(&["bench", "--write-split", "/tmp/split"])).unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::All,
                write_split: Some(PathBuf::from("/tmp/split")),
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        // 只收三個值，其他一律當使用錯誤。
        assert!(parse(&args(&["bench", "--split", "dev"])).is_err());
        assert!(parse(&args(&["bench", "--split"])).is_err());
        assert!(parse(&args(&["bench", "--write-split"])).is_err());
    }

    #[test]
    fn parses_bench_file() {
        // --file 讀單一檔案；集合名稱由執行時從檔名 stem 取。
        assert_eq!(
            parse(&args(&["bench", "--file", "/tmp/fresh.tsv"])).unwrap(),
            Command::Bench {
                root: None,
                file: Some(PathBuf::from("/tmp/fresh.tsv")),
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::All,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        // --file 可與 --cases／--rowstats／--json／--exact 併用。
        assert_eq!(
            parse(&args(&[
                "bench",
                "--file",
                "/tmp/f.tsv",
                "--cases",
                "/tmp/c.json",
                "--rowstats",
                "/tmp/r.tsv",
                "--json",
                "--exact",
            ]))
            .unwrap(),
            Command::Bench {
                root: None,
                file: Some(PathBuf::from("/tmp/f.tsv")),
                data: None,
                top: 32,
                json: true,
                cases: Some(PathBuf::from("/tmp/c.json")),
                rowstats: Some(PathBuf::from("/tmp/r.tsv")),
                exact: true,
                judge: JudgeVersion::V1,
                accept: None,
                split: Split::All,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        // --file 與 --root／--write-split／--split（非預設）互斥。
        assert!(parse(&args(&["bench", "--file", "/tmp/f.tsv", "--root", "/tmp"])).is_err());
        assert!(parse(&args(&[
            "bench",
            "--file",
            "/tmp/f.tsv",
            "--write-split",
            "/tmp/s"
        ]))
        .is_err());
        assert!(parse(&args(&[
            "bench",
            "--file",
            "/tmp/f.tsv",
            "--split",
            "holdout"
        ]))
        .is_err());
        // --split all 是預設，不與 --file 互斥。
        assert!(parse(&args(&["bench", "--file", "/tmp/f.tsv", "--split", "all"])).is_ok());
        // --file 缺值是錯誤。
        assert!(parse(&args(&["bench", "--file"])).is_err());
    }

    #[test]
    fn parses_bench_judge_and_accept() {
        assert_eq!(
            parse(&args(&[
                "bench",
                "--judge",
                "v2",
                "--accept",
                "/tmp/accept"
            ]))
            .unwrap(),
            Command::Bench {
                root: None,
                file: None,
                data: None,
                top: 32,
                json: false,
                cases: None,
                rowstats: None,
                exact: false,
                judge: JudgeVersion::V2,
                accept: Some(PathBuf::from("/tmp/accept")),
                split: Split::All,
                write_split: None,
                select_model: false,
                select_context: 0,
                select_gate: 0,
                latency: false,
            }
        );
        // 只收 v1／v2，其他一律當使用錯誤。
        assert!(parse(&args(&["bench", "--judge", "v3"])).is_err());
        assert!(parse(&args(&["bench", "--judge"])).is_err());
        assert!(parse(&args(&["bench", "--accept"])).is_err());
    }

    #[test]
    fn parses_bench_perf_defaults_and_flags() {
        assert_eq!(
            parse(&args(&["bench-perf", "/tmp/readings.txt"])).unwrap(),
            Command::BenchPerf {
                file: PathBuf::from("/tmp/readings.txt"),
                testdata: None,
                data: None,
                repeat: 20,
                json: false,
            }
        );
        assert_eq!(
            parse(&args(&[
                "bench-perf",
                "/tmp/readings.txt",
                "--data",
                "/tmp/pack",
                "--repeat",
                "3",
                "--json",
            ]))
            .unwrap(),
            Command::BenchPerf {
                file: PathBuf::from("/tmp/readings.txt"),
                testdata: None,
                data: Some(PathBuf::from("/tmp/pack")),
                repeat: 3,
                json: true,
            }
        );
        assert!(parse(&args(&["bench-perf", "/tmp/r.txt", "--repeat", "0"])).is_err());
        assert!(parse(&args(&["bench-perf", "--bogus"])).is_err());
        assert!(parse(&args(&["bench-perf", "/tmp/a", "/tmp/b"])).is_err());
    }

    #[test]
    fn parses_replay_flags_and_defaults() {
        assert_eq!(
            parse(&args(&["replay"])).unwrap(),
            Command::Replay {
                root: None,
                data_root: None,
                lm: None,
                top: 32,
                json: false,
                per_case: None,
                rowstats: None,
                exact: false,
                reuse: true,
                select_model: false,
            }
        );
        assert_eq!(
            parse(&args(&[
                "replay",
                "--data-root",
                "/data/root",
                "--lm",
                "/tmp/old.lm",
                "--per-case",
                "/tmp/per.tsv",
                "--top",
                "16",
                "--no-reuse",
                "--select-model",
                "on",
            ]))
            .unwrap(),
            Command::Replay {
                root: None,
                data_root: Some(PathBuf::from("/data/root")),
                lm: Some(PathBuf::from("/tmp/old.lm")),
                top: 16,
                json: false,
                per_case: Some(PathBuf::from("/tmp/per.tsv")),
                rowstats: None,
                exact: false,
                reuse: false,
                select_model: true,
            }
        );
        assert!(parse(&args(&["replay", "--select-model", "yes"])).is_err());
        assert!(parse(&args(&["replay", "--top", "0"])).is_err());
        assert!(parse(&args(&["replay", "----bogus"])).is_err());
    }

    #[test]
    fn help_and_version_are_recognized() {
        assert_eq!(parse(&args(&["--help"])).unwrap(), Command::Help);
        assert_eq!(parse(&args(&["-V"])).unwrap(), Command::Version);
        assert_eq!(parse(&[]).unwrap(), Command::Help);
    }
}
